//! 上次检查之后的新消息
//!
//! 进度按消息编号记，不按时间：每张消息表的 local_id 只增不减，后到的一定更大，
//! 所以同一秒晚到的、网络慢迟到的消息都不会漏。最大编号在 sqlite_sequence 里，
//! 每个分片查一次就知道哪些聊天有新消息。

use super::db::Db;
use super::query::{load_group_nickname_maps, load_id2u, read_message, session_timestamps};
use super::query::{chat_type_of, ChatContext, Names};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const DAY: i64 = 24 * 3600;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Progress {
    /// 上次检查的时间
    checked_at: i64,
    /// 分片 -> 消息表 -> 看到的最大 local_id
    seen: HashMap<String, HashMap<String, i64>>,
}

struct Found {
    shard: String,
    table: String,
    local_id: i64,
    message: Value,
}

/// 返回 `{ messages, progress }`，最多 `limit` 条，多出来的下次返回。
///
/// 第一次（`progress` 为 None）从 24 小时前开始；`limit` 为 0 时只记下当前进度。
pub async fn new_messages(
    db: &Db,
    names: &Names,
    progress: Option<Progress>,
    limit: usize,
) -> Result<Value> {
    let now = jiff::Timestamp::now().as_second();
    let first_run = progress.is_none();
    let old = progress.unwrap_or_default();
    // 从手机同步过来的陈年旧消息也有新编号，不算新消息
    let since = if first_run { now - DAY } else { old.checked_at - DAY };
    // 第一次没有编号可比，只看最近活跃的聊天
    let active: HashMap<String, String> = session_timestamps(db)
        .await?
        .into_iter()
        .filter(|(_, last)| !first_run || *last > since)
        .map(|(uname, _)| (format!("{:x}", md5::compute(&uname)), uname))
        .collect();
    let username = |table: &str| {
        let hash = table.strip_prefix("Msg_")?;
        active
            .get(hash)
            .or_else(|| names.md5_to_uname.get(hash).filter(|_| !first_run))
            .cloned()
    };

    let mut next = Progress { checked_at: now, seen: HashMap::new() };
    let mut changed = Vec::new();
    for shard in &names.msg_db_keys {
        let Some(conn) = db.open(shard).await? else {
            continue;
        };
        let (conn, current) = tokio::task::spawn_blocking(move || {
            let current = conn
                .prepare("SELECT name, seq FROM sqlite_sequence WHERE name LIKE 'Msg_%'")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<HashMap<String, i64>>>()?;
            Ok::<_, anyhow::Error>((conn, current))
        })
        .await??;
        let seen = old.seen.get(shard);
        let tables: Vec<(String, String, i64)> = current
            .iter()
            .filter_map(|(table, max)| {
                let last = seen.and_then(|seen| seen.get(table)).copied().unwrap_or(0);
                (*max > last).then(|| Some((table.clone(), username(table)?, last)))?
            })
            .collect();
        next.seen.insert(shard.clone(), current);
        if limit > 0 && !tables.is_empty() {
            changed.push((shard.clone(), conn, tables));
        }
    }

    let groups: HashSet<String> = changed
        .iter()
        .flat_map(|(_, _, tables)| tables)
        .map(|(_, uname, _)| uname.clone())
        .filter(|uname| uname.contains("@chatroom"))
        .collect();
    let nicknames = Arc::new(load_group_nickname_maps(db, groups).await.unwrap_or_default());

    let mut found: Vec<Found> = Vec::new();
    for (shard, conn, tables) in changed {
        let nicknames = Arc::clone(&nicknames);
        let names = names.clone();
        let rows = tokio::task::spawn_blocking(move || {
            let id2u = load_id2u(&conn);
            let empty = HashMap::new();
            let mut found = Vec::new();
            for (table, uname, last) in tables {
                let chat_type = chat_type_of(&uname, &names);
                let chat = ChatContext {
                    username: &uname,
                    is_group: chat_type == "group",
                    id2u: &id2u,
                    names: &names,
                    group_nicknames: nicknames.get(&uname).unwrap_or(&empty),
                };
                // 多取一条，才知道有没有取完
                let sql = format!(
                    "SELECT local_id, local_type, create_time, real_sender_id,
                            message_content, WCDB_CT_message_content
                     FROM [{table}] WHERE local_id > ? AND create_time > ?
                     ORDER BY local_id LIMIT ?"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map((last, since, limit as i64 + 1), read_message)?;
                for row in rows {
                    let row = row?;
                    let mut message = chat.message(&row);
                    message["chat"] = json!(names.display(&uname));
                    message["username"] = json!(uname);
                    message["is_group"] = json!(chat.is_group);
                    message["chat_type"] = json!(chat_type);
                    found.push(Found {
                        shard: shard.clone(),
                        table: table.clone(),
                        local_id: row.local_id,
                        message,
                    });
                }
            }
            Ok::<_, anyhow::Error>(found)
        })
        .await??;
        found.extend(rows);
    }

    found.sort_by(|a, b| {
        let key = |f: &Found| f.message["timestamp"].as_i64();
        key(a).cmp(&key(b)).then_with(|| (&a.table, a.local_id).cmp(&(&b.table, b.local_id)))
    });
    let truncated = found.len() > limit;
    // 这次放不下的：把那张表的进度退回去，下次再返回
    for rest in found.drain(limit.min(found.len())..) {
        if let Some(seen) = next.seen.get_mut(&rest.shard).and_then(|s| s.get_mut(&rest.table)) {
            *seen = (*seen).min(rest.local_id - 1);
        }
    }
    let messages: Vec<Value> = found.into_iter().map(|f| f.message).collect();
    Ok(json!({
        "count": messages.len(),
        "messages": messages,
        "truncated": truncated,
        "progress": next,
    }))
}
