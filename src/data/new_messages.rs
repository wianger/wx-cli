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

const DAY: i64 = 24 * 3600;

#[derive(Default, Serialize, Deserialize)]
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
/// 第一次（`progress` 为 None）从 24 小时前开始。
pub fn new_messages(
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
        ?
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
        let Some(conn) = db.open(shard)? else {
            // 打不开（密钥失效）就沿用旧进度，修好后不会把已看过的再给一遍
            if let Some(seen) = old.seen.get(shard) {
                next.seen.insert(shard.clone(), seen.clone());
            }
            continue;
        };
        let (conn, current) = {
            let current = conn
                .prepare("SELECT name, seq FROM sqlite_sequence WHERE name LIKE 'Msg_%'")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<HashMap<String, i64>>>()?;
            (conn, current)
        };
        let seen = old.seen.get(shard);
        let tables: Vec<(String, String, i64)> = current
            .iter()
            .filter_map(|(table, max)| {
                let last = seen.and_then(|seen| seen.get(table)).copied().unwrap_or(0);
                (*max > last).then(|| Some((table.clone(), username(table)?, last)))?
            })
            .collect();
        next.seen.insert(shard.clone(), current);
        if !tables.is_empty() {
            changed.push((shard.clone(), conn, tables));
        }
    }

    let groups: HashSet<String> = changed
        .iter()
        .flat_map(|(_, _, tables)| tables)
        .map(|(_, uname, _)| uname.clone())
        .filter(|uname| uname.contains("@chatroom"))
        .collect();
    let nicknames = load_group_nickname_maps(db, groups).unwrap_or_default();

    let mut found: Vec<Found> = Vec::new();
    // 有聊天一次没取完
    let mut cut = false;
    for (shard, conn, tables) in changed {
        let rows = {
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
                let (mut count, mut fetched) = (0, last);
                for row in rows {
                    let row = row?;
                    count += 1;
                    fetched = row.local_id;
                    let mut message = chat.message(&row);
                    message["chat"] = json!(names.display(&uname));
                    message["username"] = json!(uname);
                    message["chat_type"] = json!(chat_type);
                    found.push(Found {
                        shard: shard.clone(),
                        table: table.clone(),
                        local_id: row.local_id,
                        message,
                    });
                }
                // 取满了说明后面还有：进度只记到取到的这条，剩下的下次再取
                if count > limit {
                    cut = true;
                    if let Some(seen) = next.seen.get_mut(&shard).and_then(|s| s.get_mut(&table)) {
                        *seen = (*seen).min(fetched);
                    }
                }
            }
            found
        };
        found.extend(rows);
    }

    let by_time = |a: &Found, b: &Found| {
        let key = |f: &Found| f.message["timestamp"].as_i64();
        key(a).cmp(&key(b)).then_with(|| (&a.table, a.local_id).cmp(&(&b.table, b.local_id)))
    };
    found.sort_by(by_time);
    let rest = found.split_off(limit.min(found.len()));
    // 迟到的消息编号大、时间早。同一张表里编号比这次显示的更小的也一起显示，
    // 否则进度退回去以后，下次会把这次已经显示过的再给一遍
    let mut shown: HashMap<(&str, &str), i64> = HashMap::new();
    for f in &found {
        let max = shown.entry((&f.shard, &f.table)).or_insert(f.local_id);
        *max = (*max).max(f.local_id);
    }
    let (more, rest): (Vec<_>, Vec<_>) = rest
        .into_iter()
        .partition(|r| shown.get(&(r.shard.as_str(), r.table.as_str())).is_some_and(|&max| r.local_id < max));
    found.extend(more);
    found.sort_by(by_time);
    let truncated = cut || !rest.is_empty();
    // 没给完就不推进检查时间，否则积压里一天以前的消息下次会被当成旧消息丢掉
    if truncated {
        next.checked_at = since + DAY;
    }
    // 这次放不下的：把那张表的进度退回去，下次再返回
    for rest in rest {
        if let Some(seen) = next.seen.get_mut(&rest.shard).and_then(|s| s.get_mut(&rest.table)) {
            *seen = (*seen).min(rest.local_id - 1);
        }
    }
    let messages: Vec<Value> = found.into_iter().map(|f| f.message).collect();
    Ok(json!({
        "messages": messages,
        "truncated": truncated,
        "progress": next,
    }))
}
