//! 在命令自己的浏览器实例中读取用户已通过验证的页面。

use crate::config;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(500);

// 只读取当前已显示的正文，验证码显示期间继续等待用户操作。是不是这篇文章由 `same_article` 判断。
const ARTICLE_HTML: &str = r#"(() => {
    if (document.readyState === 'loading') return null;
    const visible = element => {
        if (!element || !element.getClientRects().length) return false;
        const style = getComputedStyle(element);
        return style.visibility === 'visible' && Number(style.opacity) > 0;
    };
    const challenges = document.querySelectorAll('.tcaptcha-transform, iframe[id^="tcaptcha_iframe"]');
    if (Array.from(challenges).some(visible)) return null;
    const body = Array.from(document.querySelectorAll('#js_content, #js_image_content'))
        .find(element => visible(element) && ((element.innerText || '').trim() || element.querySelector('img')));
    return body ? {href: location.href, html: document.documentElement.outerHTML} : null;
})()"#;

pub(super) fn command() -> Command {
    command_with_profile(&config::cli_dir().join("browser"))
}

pub(super) fn lock_profile() -> Result<File> {
    let dir = config::cli_dir();
    fs::create_dir_all(&dir)?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("browser.lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => bail!("已有 wx read 正在使用浏览器，请等当前读取结束"),
        Err(TryLockError::Error(error)) => Err(error).context("无法锁定 wx read 的浏览器资料目录"),
    }
}

fn command_with_profile(profile: &Path) -> Command {
    let mut path = PathBuf::from(if cfg!(target_os = "macos") {
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
    } else {
        "google-chrome"
    });
    if let Some(dir) = std::env::var_os("ProgramFiles(x86)") {
        path = PathBuf::from(dir).join(r"Microsoft\Edge\Application\msedge.exe");
    }
    let mut command = Command::new(path);
    // 继续使用 wx read 的独立资料目录，保留浏览器自己的验证状态。
    command.arg(format!("--user-data-dir={}", profile.display()));
    command
}

pub(super) struct VerificationWindow {
    process: Option<Child>,
    connection: DevTools,
    target: String,
    session: String,
    /// 从链接认不出窗口里是不是要读的那篇（长短链接混用），要再对标题
    pub(super) unsure: bool,
}

impl VerificationWindow {
    pub(super) fn open(url: &str) -> Result<Self> {
        Self::launch(command(), url)
    }

    fn launch(mut browser: Command, url: &str) -> Result<Self> {
        #[cfg(windows)]
        // SAFETY: 允许刚启动的浏览器把用户需要操作的窗口置于前台。
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        let mut child = browser
            .args([
                "--no-startup-window",
                "--no-first-run",
                "--disable-background-mode",
                "--disable-extensions",
                "--disable-sync",
                "--remote-debugging-address=127.0.0.1",
                "--remote-debugging-port=0",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("无法启动用于手工验证的浏览器")?;
        match Self::open_target(&mut child, url) {
            Ok(mut window) => {
                window.process = Some(child);
                Ok(window)
            }
            Err(error) => {
                // 初始化失败时，只回收本次启动且尚未交给用户操作的进程。
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }

    fn open_target(child: &mut Child, url: &str) -> Result<Self> {
        let mut connection = DevTools::connect(&debugger_endpoint(child)?)?;
        let created = connection.call(
            "Target.createTarget",
            json!({"url": url, "newWindow": true}),
            None,
        )?;
        let target = created["targetId"]
            .as_str()
            .context("浏览器未返回文章标签页")?
            .to_string();
        let attached = connection.call(
            "Target.attachToTarget",
            json!({"targetId": target, "flatten": true}),
            None,
        )?;
        let session = attached["sessionId"]
            .as_str()
            .context("浏览器未返回文章标签页的连接")?
            .to_string();
        Ok(Self {
            process: None,
            connection,
            target,
            session,
            unsure: false,
        })
    }

    pub(super) fn article_html(&mut self, article_url: &str, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let page = self.connection.call(
                "Runtime.evaluate",
                json!({"expression": ARTICLE_HTML, "returnByValue": true}),
                Some(&self.session),
            );
            match page {
                Ok(page) => {
                    let value = &page["result"]["value"];
                    if let (Some(href), Some(html)) = (value["href"].as_str(), value["html"].as_str()) {
                        // 跳到了别的文章就继续等：可能还在跳转，也可能用户点开了别的链接
                        if let Some(same) = same_article(article_url, href) {
                            if same {
                                return Ok(html.to_string());
                            }
                        } else {
                            self.unsure = true;
                            return Ok(html.to_string());
                        }
                    }
                }
                Err(error)
                    if [
                        "Execution context was destroyed",
                        "Cannot find default execution context",
                    ]
                    .iter()
                    .any(|message| error.to_string().contains(message)) => {}
                Err(error) => {
                    return Err(error).context("无法读取验证窗口，窗口可能已被关闭。请重新运行 wx read");
                }
            }
            std::thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(POLL_INTERVAL),
            );
        }
        bail!("等待正文出现超时，已关闭验证窗口。请重新运行 wx read")
    }

    pub(super) fn close(mut self) -> Result<()> {
        let only_article = matches!(self.has_other_pages(), Ok(false));
        self.connection
            .call("Target.closeTarget", json!({"targetId": self.target}), None)?;
        if !only_article || matches!(self.has_other_pages(), Ok(true)) {
            // 用户在这个浏览器里另开了网页，留给用户自己关。
            self.process = None;
        } else {
            let _ = self.connection.call("Browser.close", json!({}), None);
            if let Some(mut process) = self.process.take() {
                let deadline = Instant::now() + Duration::from_secs(3);
                while process.try_wait()?.is_none() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(100));
                }
                if process.try_wait()?.is_none() && !matches!(self.has_other_pages(), Ok(true)) {
                    // 释放仍被本次专用实例占用的资料目录，让下一篇可以继续读取。
                    process.kill()?;
                    process.wait()?;
                }
            }
        }
        Ok(())
    }

    fn has_other_pages(&mut self) -> Result<bool> {
        let result = self.connection.call("Target.getTargets", json!({}), None)?;
        let targets = result["targetInfos"]
            .as_array()
            .context("浏览器未返回标签页列表")?;
        Ok(targets
            .iter()
            .any(|target| target["type"] == "page" && target["targetId"] != self.target))
    }
}

impl Drop for VerificationWindow {
    /// 没读成（超时、窗口被关、没有正文、输出失败）就关掉本次启动的浏览器，
    /// 否则它会占着资料目录，下一次 wx read 打不开浏览器。用户另开了网页时只关文章页。
    fn drop(&mut self) {
        if self.process.is_some() && matches!(self.has_other_pages(), Ok(true)) {
            // 用户在这个浏览器里另开了网页：只关文章这一页，浏览器留给用户
            let _ = self.connection.call("Target.closeTarget", json!({"targetId": self.target}), None);
            self.process = None;
        }
        if let Some(mut process) = self.process.take() {
            let _ = self.connection.call("Browser.close", json!({}), None);
            let deadline = Instant::now() + Duration::from_secs(3);
            while matches!(process.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

/// 两个链接是不是同一篇文章；长短链接混用时认不出，返回 None。
///
/// 长链接是 `/s?__biz=…&mid=…&idx=…&sn=…`，短链接是 `/s/<编号>`。
fn same_article(wanted: &str, current: &str) -> Option<bool> {
    fn parts(url: &str) -> Option<(&str, &str, Vec<(&str, String)>)> {
        let rest = url.split_once("://")?.1;
        let rest = rest.split('#').next().unwrap_or(rest);
        let (host, path_query) = rest.split_once('/').unwrap_or((rest, ""));
        let (path, query) = path_query.split_once('?').unwrap_or((path_query, ""));
        let params = query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(key, value)| (key, value.replace("%3D", "=").replace("%3d", "=")))
            .collect();
        Some((host, path.trim_end_matches('/'), params))
    }
    let (Some((wanted_host, wanted_path, wanted_params)), Some((host, path, params))) =
        (parts(wanted), parts(current))
    else {
        return Some(false);
    };
    if wanted_host != host {
        return Some(false);
    }
    if wanted_path.starts_with("s/") && path.starts_with("s/") {
        return Some(wanted_path == path);
    }
    if wanted_path != "s" || path != "s" {
        return None;
    }
    let get = |params: &[(&str, String)], key: &str| {
        params.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
    };
    let mut compared = false;
    for key in ["__biz", "mid", "idx", "sn"] {
        if let (Some(a), Some(b)) = (get(&wanted_params, key), get(&params, key)) {
            if a != b {
                return Some(false);
            }
            compared = true;
        }
    }
    compared.then_some(true)
}

fn debugger_endpoint(child: &mut Child) -> Result<String> {
    let stderr = child.stderr.take().context("无法读取浏览器启动信息")?;
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::new();
        while reader
            .read_until(b'\n', &mut line)
            .is_ok_and(|size| size > 0)
        {
            if let Some(endpoint) = String::from_utf8_lossy(&line)
                .trim()
                .strip_prefix("DevTools listening on ")
            {
                let _ = sender.send(endpoint.to_string());
                break;
            }
            line.clear();
        }
        // 窗口打开期间继续排空诊断输出，避免浏览器因管道写满而阻塞。
        let _ = io::copy(&mut reader, &mut io::sink());
    });
    receiver
        .recv_timeout(STARTUP_TIMEOUT)
        .context("无法连接验证浏览器。请关闭先前由 wx read 打开的浏览器窗口后再试")
}

struct DevTools {
    socket: WebSocket<TcpStream>,
    next_id: u64,
}

impl DevTools {
    fn connect(endpoint: &str) -> Result<Self> {
        let (port, path) = endpoint
            .strip_prefix("ws://127.0.0.1:")
            .and_then(|endpoint| endpoint.split_once('/'))
            .context("验证浏览器的调试地址不在本机回环接口上")?;
        ensure!(
            path.starts_with("devtools/browser/"),
            "无效的浏览器调试地址"
        );
        let address = SocketAddr::from(([127, 0, 0, 1], port.parse::<u16>()?));
        let stream = TcpStream::connect_timeout(&address, COMMAND_TIMEOUT)?;
        stream.set_read_timeout(Some(COMMAND_TIMEOUT))?;
        stream.set_write_timeout(Some(COMMAND_TIMEOUT))?;
        let (socket, _) = tungstenite::client(endpoint, stream)
            .map_err(|err| anyhow!("无法连接本机验证浏览器：{err}"))?;
        Ok(Self { socket, next_id: 1 })
    }

    fn call(&mut self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let mut request = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            request["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::Text(request.to_string().into()))?;
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        while Instant::now() < deadline {
            let Message::Text(message) = self.socket.read()? else {
                continue;
            };
            let response: Value = serde_json::from_str(message.as_str())?;
            if response["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(error) = response["error"]["message"].as_str() {
                bail!("浏览器操作 {method} 失败：{error}");
            }
            return Ok(response["result"].clone());
        }
        bail!("等待浏览器操作 {method} 超时")
    }
}

#[cfg(test)]
mod same_article_tests {
    use super::same_article;

    const LONG: &str = "https://mp.weixin.qq.com/s?__biz=MzA%3D%3D&mid=1&idx=1&sn=abc&chksm=x#rd";

    #[test]
    fn long_links_compare_their_ids() {
        let same = "https://mp.weixin.qq.com/s?__biz=MzA==&mid=1&idx=1&sn=abc&scene=27";
        assert_eq!(same_article(LONG, same), Some(true));
        let other = "https://mp.weixin.qq.com/s?__biz=MzA==&mid=1&idx=2&sn=def";
        assert_eq!(same_article(LONG, other), Some(false));
        assert_eq!(same_article(LONG, "https://mp.weixin.qq.com/s?scene=1"), None);
    }

    #[test]
    fn short_links_compare_their_paths() {
        let short = "https://mp.weixin.qq.com/s/AbC";
        assert_eq!(same_article(short, "https://mp.weixin.qq.com/s/AbC?scene=1"), Some(true));
        assert_eq!(same_article(short, "https://mp.weixin.qq.com/s/XyZ"), Some(false));
    }

    #[test]
    fn mixed_links_cannot_tell() {
        assert_eq!(same_article(LONG, "https://mp.weixin.qq.com/s/AbC"), None);
        assert_eq!(same_article("https://mp.weixin.qq.com/s/AbC", LONG), None);
    }

    #[test]
    fn other_pages_are_not_the_article() {
        assert_eq!(same_article(LONG, "https://weixin.qq.com/s?sn=abc"), Some(false));
        assert_eq!(same_article(LONG, "about:blank"), Some(false));
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::cli::read::finish_article;
    use dom_query::Document;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    #[ignore = "需要桌面 Edge，使用本机网页模拟验证完成"]
    fn visible_browser_reads_and_saves_after_verification() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let origin = format!("http://{}", listener.local_addr()?);
        let url = format!("{origin}/article");
        std::thread::spawn(move || {
            let html = r#"<!doctype html><meta charset="utf-8">
                <h1 id="activity-name">测试文章</h1><p id="js_name">测试公众号</p>
                <iframe id="tcaptcha_iframe_fixture" srcdoc="验证中"></iframe>
                <div id="js_content"><p>验证尚未完成</p></div>
                <script>setTimeout(() => {
                    document.getElementById('tcaptcha_iframe_fixture').remove();
                    document.getElementById('js_content').innerText = '验证后的正文';
                }, 3000)</script>"#;
            for incoming in listener.incoming() {
                let mut stream = incoming.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut request = [0; 4096];
                let Ok(size) = stream.read(&mut request) else {
                    continue;
                };
                // 浏览器可能先预连再关闭，等待真正的文章请求。
                if !request[..size].starts_with(b"GET /article ") {
                    continue;
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len()).unwrap();
                break;
            }
        });

        let temp = std::env::temp_dir().canonicalize()?;
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir = temp.join(format!("wx-read-window-test-{stamp}"));
        fs::create_dir(&dir)?;
        let result = (|| -> Result<()> {
            let mut window =
                VerificationWindow::launch(command_with_profile(&dir.join("profile")), &url)?;
            let endpoint = window.connection.socket.get_ref().peer_addr()?;
            if window.article_html(&url, Duration::from_secs(1)).is_ok() {
                window.close()?;
                bail!("验证控件可见时不能读取正文");
            }
            let html = match window.article_html(&url, Duration::from_secs(8)) {
                Ok(html) => html,
                Err(error) => {
                    let _ = window.close();
                    return Err(error);
                }
            };
            let page = Document::from(html.as_str());
            finish_article(&url, None, Some(&dir), &page, Some(window))?;
            let saved = fs::read_to_string(dir.join("测试公众号 - 测试文章.md"))?;
            assert!(saved.contains("验证后的正文"));
            assert!(
                TcpStream::connect_timeout(&endpoint, Duration::from_secs(1)).is_err(),
                "保存后应释放本次启动的浏览器"
            );
            Ok(())
        })();
        let resolved = dir.canonicalize()?;
        if resolved.parent() == Some(temp.as_path()) && resolved.starts_with(&temp) {
            // Edge 关闭窗口后会有短暂的资料目录落盘。
            let deadline = Instant::now() + Duration::from_secs(3);
            while fs::remove_dir_all(&resolved).is_err() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        result
    }
}
