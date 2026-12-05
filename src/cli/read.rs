//! 读公众号文章的正文
//!
//! 微信本地只有标题和链接，正文要打开网页。用电脑上的浏览器打开，不登录微信；
//! 微信要求验证时不绕过，打开窗口由用户自己完成。

use super::{history::parse_time, transport};
use crate::{config, ipc::Request};
use anyhow::{bail, ensure, Context, Result};
use dom_query::Document;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const SITE: &str = "https://mp.weixin.qq.com/";

struct Article {
    title: String,
    account: String,
    time: String,
    url: String,
}

pub fn cmd_read(url: Option<String>, limit: usize, output: Option<PathBuf>) -> Result<()> {
    if let Some(dir) = &output {
        std::fs::create_dir_all(dir)?;
    }
    if let Some(url) = url {
        let page = open(&url)?;
        let text = |id: &str| page.select(id).text().trim().to_string();
        let article = Article {
            title: text("#activity-name"),
            account: text("#js_name"),
            time: text("#publish_time"),
            url,
        };
        return show(&article, &page, output.as_deref());
    }

    let mut articles = todays_articles()?;
    if let Some(dir) = &output {
        articles.retain(|article| !dir.join(article.file_name()).exists());
    }
    eprintln!("今天有 {} 篇没读，这次读 {} 篇", articles.len(), limit.min(articles.len()));
    for (i, article) in articles.iter().take(limit).enumerate() {
        if i > 0 {
            std::thread::sleep(Duration::from_secs(5));
        }
        show(article, &open(&article.url)?, output.as_deref())?;
    }
    Ok(())
}

/// 关注的公众号今天发的文章
fn todays_articles() -> Result<Vec<Article>> {
    let today = jiff::ZonedDateTime::now().strftime("%Y-%m-%d").to_string();
    let data = transport::send(Request::BizArticles {
        limit: 500,
        account: None,
        since: Some(parse_time(&today)?),
        until: None,
        unread: false,
    })?
    .data;
    let get = |row: &Value, key: &str| row[key].as_str().unwrap_or("").to_string();
    let rows = data["articles"].as_array().context("没有读到文章列表")?;
    Ok(rows
        .iter()
        .map(|row| Article {
            title: get(row, "title"),
            account: get(row, "account"),
            time: get(row, "time"),
            url: get(row, "url"),
        })
        .collect())
}

impl Article {
    fn file_name(&self) -> String {
        let name: String = format!("{} - {}", self.account, self.title)
            .chars()
            .map(|c| if c.is_control() || r#"\/:*?"<>|#^[]"#.contains(c) { ' ' } else { c })
            .take(100)
            .collect();
        name.split_whitespace().collect::<Vec<_>>().join(" ") + ".md"
    }
}

fn show(article: &Article, page: &Document, output: Option<&Path>) -> Result<()> {
    let Some(text) = markdown(page) else {
        eprintln!("没有文字正文，跳过：{}", article.title);
        return Ok(());
    };
    let Article { title, account, time, url } = article;
    let Some(dir) = output else {
        println!("# {title}\n{account} {time}\n{url}\n\n{text}\n");
        return Ok(());
    };
    let path = dir.join(article.file_name());
    let day = time.get(..10).unwrap_or(time);
    // JSON 字符串也是合法的 YAML，标题里有引号也不会出错
    let front = format!(
        "---\ntitle: {}\nurl: {}\nauthor: {}\npublished: {}\n---",
        json!(title),
        json!(url),
        json!(account),
        json!(day)
    );
    std::fs::write(&path, format!("{front}\n\n{text}\n"))?;
    println!("已保存到 {}", path.display());
    Ok(())
}

fn markdown(page: &Document) -> Option<String> {
    let content = page.select("#js_content");
    content.select("script, style").remove();
    // 图片滚动到才加载，真实地址在 data-src
    for img in content.select("img[data-src]").iter() {
        img.set_attr("src", &img.attr_or("data-src", ""));
    }
    let text = content.nodes().first()?.md(None);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn open(url: &str) -> Result<Document> {
    let url = url.replacen("http://", "https://", 1);
    ensure!(url.starts_with(SITE), "只能读公众号文章，链接要以 {} 开头", SITE);
    let (page, html) = fetch(&url)?;
    match kind(&page, &html) {
        Page::Article => return Ok(page),
        Page::Other => {
            let title = page.select("title").text();
            bail!("打开的不是文章页面（网页标题：{}），文章可能已被删除", title.trim());
        }
        Page::Verify => {}
    }
    // 不绕过验证：把窗口打开到前台，用户验证完关掉窗口后再读一次
    let wait = Duration::from_secs(600);
    eprintln!("微信要求验证。已打开 Edge 窗口，请在里面完成验证后关掉窗口，之后会自动继续（最多等 10 分钟）");
    let started = Instant::now();
    let mut window = verification_window(&url)?;
    while window.try_wait()?.is_none() {
        if started.elapsed() > wait {
            bail!("等了 10 分钟验证窗口还没关。完成验证并关掉窗口后再运行一次");
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    // 秒退说明窗口交给了已经开着的 Edge，等不到它关
    ensure!(
        started.elapsed() > Duration::from_secs(3),
        "微信要求验证。请在打开的浏览器窗口里完成，关掉窗口后再运行一次"
    );
    let (page, html) = fetch(&url)?;
    match kind(&page, &html) {
        Page::Article => Ok(page),
        _ => bail!("验证后还是打不开文章。请稍后再试"),
    }
}

/// 在前台打开一个看得见的窗口
fn verification_window(url: &str) -> Result<std::process::Child> {
    #[cfg(windows)]
    // SAFETY: 只是允许任何进程把窗口放到前台
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    Ok(browser().args(["--new-window", url]).spawn()?)
}

fn fetch(url: &str) -> Result<(Document, String)> {
    let output = browser()
        .args(["--headless", "--disable-gpu", "--virtual-time-budget=8000", "--dump-dom", url])
        .output()
        .context("没有找到浏览器（Windows 用 Edge，macOS 和 Linux 用 Chrome）")?;
    let html = String::from_utf8_lossy(&output.stdout);
    ensure!(!html.trim().is_empty(), "浏览器没有返回网页。如果验证窗口还开着，请关掉再试");
    Ok((Document::from(html.as_ref()), html.into_owned()))
}

#[derive(Debug, PartialEq)]
enum Page {
    Article,
    /// 微信要求先验证（环境异常、访问太频繁时的验证码）
    Verify,
    Other,
}

fn kind(page: &Document, html: &str) -> Page {
    if page.select("#js_content, #activity-name").exists() {
        Page::Article
    } else if ["环境异常", "tcaptcha", "尝试太多"].iter().any(|mark| html.contains(mark)) {
        Page::Verify
    } else if page.select("#js_image_content, .rich_media").exists() {
        Page::Article // 只有图片的文章
    } else {
        Page::Other
    }
}

/// 单独的浏览器资料目录：不碰用户平时的登录状态，验证结果也能保留
fn browser() -> Command {
    let mut path = PathBuf::from(if cfg!(target_os = "macos") {
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
    } else {
        "google-chrome"
    });
    if let Some(dir) = std::env::var_os("ProgramFiles(x86)") {
        path = PathBuf::from(dir).join(r"Microsoft\Edge\Application\msedge.exe");
    }
    let mut command = Command::new(path);
    let profile = config::cli_dir().join("browser");
    command.arg(format!("--user-data-dir={}", profile.display()));
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn article_becomes_markdown() {
        let page = Document::from(
            r#"<h1>页面标题</h1><div id="js_content"><script>x()</script><p>第一段</p>
            <p><img data-src="https://a/b.png" src="data:,"></p><p><strong>重点</strong></p></div>"#,
        );
        let text = markdown(&page).unwrap();
        assert!(text.starts_with("第一段"), "{text}");
        assert!(text.contains("(https://a/b.png)") && text.contains("**重点**"), "{text}");
        assert!(markdown(&Document::from("<p>没有正文</p>")).is_none());
    }

    /// 验证码页不能当成没有正文的文章
    #[test]
    fn verification_page_is_not_an_article() {
        let check = |html: &str| kind(&Document::from(html), html);
        let captcha = r#"<title>微信公众平台</title><p>尝试太多了</p>
            <iframe id="tcaptcha_iframe_dy"></iframe>"#;
        assert_eq!(check(captcha), Page::Verify);
        assert_eq!(check("<p>当前环境异常，完成验证后即可继续访问</p>"), Page::Verify);
        assert_eq!(check(r#"<h1 id="activity-name">标题</h1><div id="js_content"><p>正文</p></div>"#), Page::Article);
        let images_only = r#"<div class="rich_media"><div id="js_image_content"><img src="a"></div></div>"#;
        assert_eq!(check(images_only), Page::Article);
        assert_eq!(check("<title>该内容已被发布者删除</title>"), Page::Other);
    }

    #[test]
    fn file_name_is_safe() {
        let article = Article {
            title: "a/b: \"c\"?\n[d]".into(),
            account: "号".into(),
            time: String::new(),
            url: String::new(),
        };
        assert_eq!(article.file_name(), "号 - a b c d.md");
    }
}
