//! `wx watch` — 一直运行，有新消息就马上输出，每条一行

use super::transport;
use crate::ipc::Request;
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

/// 一次最多取多少条；取满时马上接着取，不会漏
const BATCH: usize = 200;

type Progress = HashMap<String, i64>;

pub fn cmd_watch(interval_ms: u64, json: bool) -> Result<()> {
    let interval = Duration::from_millis(interval_ms.max(200));
    let db = crate::config::load_config()
        .context("请先 wx init")?
        .db_dir
        .join("session");
    // 从现在开始：之前的消息用 new-messages 看
    let (_, mut progress) = fetch(None, 0)?;
    eprintln!("正在等待新消息，按 Ctrl+C 退出");

    let mut seen = None;
    // 会话列表可能比消息本身先写入，所以变化之后的下一轮再查一次
    let mut recheck = false;
    loop {
        let now = Some((modified(&db.join("session.db")), modified(&db.join("session.db-wal"))));
        if now != seen || recheck {
            match fetch(Some(progress.clone()), BATCH) {
                Ok((messages, next)) => {
                    recheck = now != seen;
                    seen = now;
                    for msg in &messages {
                        print_message(msg, json)?;
                    }
                    progress = next;
                    if messages.len() >= BATCH {
                        seen = None;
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
        state: progress,
        limit,
        with_meta: false,
        debug_source: false,
    })?
    .data;
    Ok((
        serde_json::from_value(data["messages"].take())?,
        serde_json::from_value(data["new_state"].take())?,
    ))
}

fn print_message(msg: &Value, json: bool) -> Result<()> {
    let text = |key: &str| msg[key].as_str().unwrap_or("").replace('\n', " ");
    let mut out = std::io::stdout().lock();
    if json {
        writeln!(out, "{}", msg)?;
    } else {
        let sender = match text("sender") {
            s if s.is_empty() => s,
            s => format!("{s}: "),
        };
        writeln!(out, "{} [{}] {}{}", text("time"), text("chat"), sender, text("content"))?;
    }
    out.flush()?;
    Ok(())
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}
