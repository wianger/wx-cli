use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub(super) fn update(file: Option<PathBuf>) -> Result<()> {
    let script = concat!(
        "$ErrorActionPreference = 'Stop'\n$installer = {\n",
        include_str!("../../install.ps1"),
        r#"
}
$options = @{
    UpdateExecutable = $env:WX_MANAGE_EXE
    ParentProcessId = [int]$env:WX_MANAGE_PID
    CurrentVersion = $env:WX_MANAGE_VERSION
    NoPath = $true
}
if ($env:WX_MANAGE_LOCAL_BINARY) {
    $options.BinaryPath = $env:WX_MANAGE_LOCAL_BINARY
}
& $installer @options
"#,
    );
    let mut command = powershell_helper(script)?;
    command.env("WX_MANAGE_VERSION", env!("CARGO_PKG_VERSION"));
    if let Some(file) = file {
        let file = std::path::absolute(file).context("无法解析更新文件路径")?;
        ensure!(file.is_file(), "更新文件不存在: {}", file.display());
        command.env("WX_MANAGE_LOCAL_BINARY", file);
    } else {
        command.env_remove("WX_MANAGE_LOCAL_BINARY");
    }
    command.spawn().context("无法启动 wx 更新程序")?;
    println!("已启动更新，结果将输出到当前终端。");
    Ok(())
}

pub(super) fn uninstall(yes: bool) -> Result<()> {
    let data_dir = crate::config::cli_dir();
    ensure!(data_dir.is_absolute(), "无法确定 wx-cli 用户数据目录");
    if !yes {
        println!(
            "将删除 wx 程序和 {}（包括配置和数据库密钥）。确定卸载？[y/N]",
            data_dir.display()
        );
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        ensure!(answer.trim().eq_ignore_ascii_case("y"), "已取消，没有删除任何东西");
    }
    let mut command = powershell_helper(include_str!("windows_uninstall.ps1"))?;
    super::transport::stop_daemon().context("卸载前无法停止 wx-daemon")?;
    command
        .env("WX_MANAGE_DATA", data_dir)
        .spawn()
        .context("无法启动 wx 卸载程序")?;
    println!("已启动卸载，结果将输出到当前终端。");
    Ok(())
}

fn powershell_helper(script: &str) -> Result<Command> {
    let exe = std::env::current_exe().context("无法确定 wx 可执行文件路径")?;
    let windows_dir = std::env::var_os("SystemRoot").context("无法确定 Windows 系统目录")?;
    let powershell =
        PathBuf::from(windows_dir).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    // Wait for wx to exit in the helper before changing the mapped executable.
    let mut command = Command::new(powershell);
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
        ])
        .arg(STANDARD.encode(utf16))
        .current_dir(std::env::temp_dir())
        .env("WX_MANAGE_EXE", exe)
        .env("WX_MANAGE_PID", std::process::id().to_string())
        .stdin(Stdio::null());
    Ok(command)
}
