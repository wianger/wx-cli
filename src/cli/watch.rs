//! `wx watch` — 一直运行，有新消息就马上输出，每条一行

use super::output;
use super::transport;
use crate::daemon::new_messages::Progress;
use crate::ipc::Request;
use anyhow::{Context, Result};
use serde_json::Value;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

/// 一次最多取多少条；取满时马上接着取，不会漏
const BATCH: usize = 200;

pub fn cmd_watch(interval_ms: u64, json: bool) -> Result<()> {
    let interval = Duration::from_millis(interval_ms.max(200));
    let db = crate::config::load_config()
        .context("请先 wx init")?
        .db_dir
        .join("message");
    // 从现在开始：之前的消息用 new-messages 看
    let (_, mut progress) = fetch(None, 0)?;
    eprintln!("正在等待新消息，按 Ctrl+C 退出");

    let mut seen = Vec::new();
    loop {
        let now = modified(&db);
        if now != seen {
            match fetch(Some(progress.clone()), BATCH) {
                Ok((messages, next)) => {
                    seen = now;
                    for msg in &messages {
                        print_message(msg, json)?;
                    }
                    progress = next;
                    if messages.len() >= BATCH {
                        seen.clear();
                        continue;
                    }
                }
                // 下一轮重试；进度没动，不会漏
                Err(e) => eprintln!("查询失败，稍后重试: {:#}", e),
            }
        }
        std::thread::sleep(interval);
    }
}

/// 取 `progress` 之后的新消息，返回 (消息, 新的进度)。
fn fetch(progress: Option<Progress>, limit: usize) -> Result<(Vec<Value>, Progress)> {
    let mut data = transport::send(Request::NewMessages {
        progress,
        limit,
    })?
    .data;
    Ok((
        serde_json::from_value(data["messages"].take())?,
        serde_json::from_value(data["progress"].take())?,
    ))
}

fn print_message(msg: &Value, json: bool) -> Result<()> {
    let mut out = std::io::stdout().lock();
    if json {
        writeln!(out, "{}", msg)?;
    } else {
        writeln!(out, "{}", output::message(msg).replace('\n', " "))?;
    }
    out.flush()?;
    Ok(())
}

/// 各消息数据库的修改时间，变了就说明可能有新消息。
fn modified(message_dir: &Path) -> Vec<(OsString, SystemTime)> {
    let files = std::fs::read_dir(message_dir).into_iter().flatten().flatten();
    let mut times: Vec<_> = files
        .filter(|file| {
            let name = file.file_name();
            let name = name.to_string_lossy();
            name.starts_with("message_") && (name.ends_with(".db") || name.ends_with(".db-wal"))
        })
        // 目录里缓存的时间可能是旧的，要直接问文件
        .filter_map(|file| {
            let time = std::fs::metadata(file.path()).and_then(|meta| meta.modified()).ok()?;
            Some((file.file_name(), time))
        })
        .collect();
    times.sort();
    times
}
