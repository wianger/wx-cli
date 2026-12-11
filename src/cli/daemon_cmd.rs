use crate::cli::transport;
use crate::cli::DaemonCommands;
use crate::config;
use anyhow::Result;

pub fn cmd_daemon(cmd: DaemonCommands) -> Result<()> {
    match cmd {
        DaemonCommands::Status => cmd_status(),
        DaemonCommands::Stop => cmd_stop(),
        DaemonCommands::Logs { lines } => cmd_logs(lines),
    }
}

fn cmd_status() -> Result<()> {
    match transport::daemon_pid()? {
        Some(pid) => println!("wx-daemon 运行中 (PID {})", pid),
        None => println!("wx-daemon 未运行"),
    }
    Ok(())
}

fn cmd_stop() -> Result<()> {
    if !transport::is_alive() {
        println!("daemon 未运行");
        return Ok(());
    }

    transport::stop_daemon()?;
    println!("已停止 wx-daemon");
    Ok(())
}

fn cmd_logs(lines: usize) -> Result<()> {
    let log = std::fs::read(config::log_path()).unwrap_or_default();
    let log = String::from_utf8_lossy(&log);
    let all: Vec<&str> = log.lines().collect();
    for line in &all[all.len().saturating_sub(lines)..] {
        println!("{}", line);
    }
    Ok(())
}
