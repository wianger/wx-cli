use anyhow::{bail, Context, Result};
use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

use crate::config;
use crate::ipc::{Request, Response};

const STARTUP_TIMEOUT_SECS: u64 = 15;
const STOP_TIMEOUT_SECS: u64 = 5;

/// 本程序文件的版本、大小和修改时间。只替换了 wx 而没改版本号，也能认出 daemon 是旧程序
pub fn exe_stamp() -> String {
    let Ok(meta) = std::env::current_exe().and_then(std::fs::metadata) else {
        return String::new();
    };
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    format!("{} {} {}", env!("CARGO_PKG_VERSION"), meta.len(), modified)
}

const HUNG: &str = "wx-daemon 没有响应。请结束卡住的 wx 进程（Windows：任务管理器里结束 wx.exe；\
                    Mac/Linux：pkill -x wx）后重试";

/// 检查 daemon 时最多等这么久
const PING_TIMEOUT: Duration = Duration::from_secs(2);

enum Ping {
    NotRunning,
    /// 连上了但没在 PING_TIMEOUT 内回复
    Hung,
    /// 在运行，带着 Ping 的回复（`pid`、启动时的 `exe`）
    Alive(serde_json::Value),
}

fn ping() -> Ping {
    #[cfg(unix)]
    let resp = ping_unix();
    #[cfg(windows)]
    let resp = ping_windows();
    #[cfg(not(any(unix, windows)))]
    let resp: Result<Response> = Err(anyhow::anyhow!("不支持当前平台"));
    match resp {
        Ok(resp) if resp.ok && resp.data.get("pong").and_then(|p| p.as_bool()) == Some(true) => {
            Ping::Alive(resp.data)
        }
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| {
            matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
        }) => Ping::Hung,
        _ => Ping::NotRunning,
    }
}

/// 检查 daemon 是否存活（卡住的也算，免得再启动一个）
pub fn is_alive() -> bool {
    !matches!(ping(), Ping::NotRunning)
}

/// 正在运行的 daemon 的 PID；没运行是 None，卡住了报错。不会启动或重启 daemon
pub fn daemon_pid() -> Result<Option<u64>> {
    match ping() {
        Ping::NotRunning => Ok(None),
        Ping::Hung => bail!(HUNG),
        Ping::Alive(data) => Ok(Some(data["pid"].as_u64().unwrap_or(0))),
    }
}

/// 确保 daemon 运行，必要时自动启动；wx 升级或替换过就换掉旧的 daemon
pub fn ensure_daemon() -> Result<()> {
    match ping() {
        Ping::NotRunning => eprintln!("启动 wx-daemon..."),
        Ping::Hung => bail!(HUNG),
        Ping::Alive(data) => {
            let own = exe_stamp();
            if own.is_empty() || data["exe"].as_str() == Some(own.as_str()) {
                return Ok(());
            }
            eprintln!("wx 已更新，重启 wx-daemon...");
            stop_daemon()?;
        }
    }
    start_daemon()
}

/// 停止 daemon（如果正在运行），等它退出后返回
pub fn stop_daemon() -> Result<()> {
    match ping() {
        Ping::NotRunning => return Ok(()),
        // 卡住的 daemon 收不到退出请求，发了也只会一直等
        Ping::Hung => bail!(HUNG),
        Ping::Alive(_) => {}
    }
    // daemon 回应后立即退出，连接可能先断开，所以只看它是不是真的停了
    let _ = send_raw(Request::Shutdown);
    let deadline = std::time::Instant::now() + Duration::from_secs(STOP_TIMEOUT_SECS);
    while std::time::Instant::now() < deadline {
        // 先等再查：进程退出后 Windows 还要一点时间才释放 exe 文件
        std::thread::sleep(Duration::from_millis(200));
        if !is_alive() {
            return Ok(());
        }
    }
    bail!("wx-daemon 没有停止（如果刚手动替换过 wx，请直接结束旧的 wx 进程）")
}

/// 密钥或配置变了：停掉正在运行的 daemon，下次查询会用新的设置启动
pub fn restart_daemon_later() {
    if let Err(e) = stop_daemon() {
        eprintln!("警告: {:#}；停掉之前，查询仍用旧的设置", e);
    }
}

/// daemon 的日志接着上次写，超过 1 MB 就清空重写
fn open_log() -> Result<std::fs::File> {
    let path = config::log_path();
    let open = || {
        std::fs::create_dir_all(config::cli_dir())?;
        if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > 1 << 20) {
            std::fs::write(&path, "")?;
        }
        std::fs::OpenOptions::new().create(true).append(true).open(&path)
    };
    open().with_context(|| format!("无法写入 {}", path.display()))
}

/// 启动 daemon 进程（自身二进制，设置 WX_DAEMON_MODE=1）
fn start_daemon() -> Result<()> {
    let exe = std::env::current_exe().context("无法获取当前可执行文件路径")?;
    let log = open_log()?;
    let mut cmd = std::process::Command::new(&exe);
    cmd.env("WX_DAEMON_MODE", "1")
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid() 在 fork 后的子进程中调用，使 daemon 脱离控制终端
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        disinherit_std_handles();
        cmd.creation_flags(0x00000008); // DETACHED_PROCESS
    }
    cmd.spawn().context("无法启动 daemon 进程")?;

    // 等待 daemon 就绪（最多 STARTUP_TIMEOUT_SECS 秒）
    let deadline = std::time::Instant::now() + Duration::from_secs(STARTUP_TIMEOUT_SECS);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(300));
        if is_alive() {
            return Ok(());
        }
    }

    bail!(
        "wx-daemon 启动超时（>{}s）\n请查看日志: {}",
        STARTUP_TIMEOUT_SECS,
        config::log_path().display()
    )
}

/// Windows 启动子进程时会把所有可继承句柄都传下去，包括调用方接在本进程 stdout 上的管道。
/// daemon 长期运行，管道就一直不关，读取 `wx` 输出的脚本会永远等不到 EOF。
#[cfg(windows)]
fn disinherit_std_handles() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{
        SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT,
    };
    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        // SAFETY: 只修改本进程标准句柄的继承标志；句柄无效时调用失败，忽略即可。
        let _ = unsafe {
            SetHandleInformation(HANDLE(handle), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
        };
    }
}

#[cfg(unix)]
fn ping_unix() -> Result<Response> {
    use std::os::unix::net::UnixStream;
    let sock_path = config::sock_path();
    let mut stream = UnixStream::connect(&sock_path)?;
    stream.set_read_timeout(Some(PING_TIMEOUT)).ok();
    stream.set_write_timeout(Some(PING_TIMEOUT)).ok();

    let req = serde_json::to_string(&Request::Ping)? + "\n";
    stream.write_all(req.as_bytes())?;

    let mut line = String::new();
    let mut reader = BufReader::new(&stream);
    reader.read_line(&mut line)?;

    Ok(serde_json::from_str(&line)?)
}

#[cfg(windows)]
fn ping_windows() -> Result<Response> {
    // named pipe 没有读超时，放到线程里等；超时就不管那个线程了，本进程很快会退出
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(ping_windows_blocking());
    });
    rx.recv_timeout(PING_TIMEOUT)
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))?
}

#[cfg(windows)]
fn ping_windows_blocking() -> Result<Response> {
    use interprocess::local_socket::{prelude::*, GenericNamespaced, Stream};

    let name = "wx-cli-daemon".to_ns_name::<GenericNamespaced>()?;
    let stream = Stream::connect(name)?;
    let mut reader = BufReader::new(stream);

    let req = serde_json::to_string(&Request::Ping)? + "\n";
    reader.get_mut().write_all(req.as_bytes())?;

    let mut line = String::new();
    reader.read_line(&mut line)?;

    Ok(serde_json::from_str(&line)?)
}

/// 向 daemon 发送请求并返回响应
pub fn send(req: Request) -> Result<Response> {
    ensure_daemon()?;
    send_raw(req)
}

fn send_raw(req: Request) -> Result<Response> {
    #[cfg(unix)]
    {
        send_unix(req)
    }
    #[cfg(windows)]
    {
        send_windows(req)
    }
    #[cfg(not(any(unix, windows)))]
    {
        bail!("不支持当前平台")
    }
}

#[cfg(unix)]
fn send_unix(req: Request) -> Result<Response> {
    use std::os::unix::net::UnixStream;
    let sock_path = config::sock_path();
    // 不设超时：和 Windows 一样等查询做完，卡死的 daemon 在发请求前的 ping 就发现了
    let mut stream = UnixStream::connect(&sock_path).context("连接 daemon socket 失败")?;

    let req_str = serde_json::to_string(&req)? + "\n";
    stream.write_all(req_str.as_bytes())?;

    let mut line = String::new();
    let mut reader = BufReader::new(&stream);
    reader.read_line(&mut line)?;

    let resp: Response = serde_json::from_str(&line).context("解析 daemon 响应失败")?;

    if !resp.ok {
        bail!("{}", resp.error.as_deref().unwrap_or("未知错误"));
    }

    Ok(resp)
}

#[cfg(windows)]
fn send_windows(req: Request) -> Result<Response> {
    use interprocess::local_socket::{prelude::*, GenericNamespaced, Stream};

    let name = "wx-cli-daemon"
        .to_ns_name::<GenericNamespaced>()
        .context("构造 pipe name 失败")?;
    let stream = Stream::connect(name).context("连接 daemon named pipe 失败")?;

    // interprocess::Stream 同时实现 Read + Write，但需要拆分读写端
    let mut reader = BufReader::new(stream);

    let req_str = serde_json::to_string(&req)? + "\n";
    reader.get_mut().write_all(req_str.as_bytes())?;

    let mut line = String::new();
    reader.read_line(&mut line)?;

    let resp: Response = serde_json::from_str(&line).context("解析 daemon 响应失败")?;

    if !resp.ok {
        bail!("{}", resp.error.as_deref().unwrap_or("未知错误"));
    }

    Ok(resp)
}
