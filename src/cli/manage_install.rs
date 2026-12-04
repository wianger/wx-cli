//! 更新和卸载（仅 Windows）：都交给安装器做

use anyhow::{ensure, Context, Result};
use std::process::Command;

const REPO: &str = "wianger/wx-cli";
const SETUP: &str = "wx-setup.exe";

pub(super) fn update() -> Result<()> {
    let tag = gh(&["release", "view", "--json", "tagName", "--jq", ".tagName"])?;
    let current = concat!("v", env!("CARGO_PKG_VERSION"));
    if tag == current {
        println!("已是最新版 {}", current);
        return Ok(());
    }
    let dir = std::env::temp_dir();
    let target = dir.to_string_lossy();
    gh(&["release", "download", &tag, "-p", SETUP, "-D", &target, "--clobber"])?;
    Command::new(dir.join(SETUP)).spawn().context("无法启动安装器")?;
    println!("已下载 {}，正在安装", tag);
    Ok(())
}

pub(super) fn uninstall(yes: bool) -> Result<()> {
    let uninstaller = std::env::current_exe()?.with_file_name("uninstall.exe");
    ensure!(
        uninstaller.is_file(),
        "这个 wx 不是用安装器装的，直接删除 wx.exe 和 {} 即可",
        crate::config::cli_dir().display()
    );
    // 卸载程序会自己询问；/S 是不询问
    Command::new(uninstaller)
        .args(yes.then_some("/S"))
        .spawn()
        .context("无法启动卸载程序")?;
    Ok(())
}

fn gh(args: &[&str]) -> Result<String> {
    let output = Command::new("gh")
        .args(args)
        .args(["--repo", REPO])
        .output()
        .context("找不到 gh，请先安装 GitHub CLI，或到 Release 页面下载安装器")?;
    ensure!(
        output.status.success(),
        "读取 GitHub Release 失败：{}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
