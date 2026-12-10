//! 聊天记录

use super::*;

/// 聊天的消息表：`Msg_` 加上 username 的 md5（32 位小写十六进制）
pub(crate) fn is_msg_table(name: &str) -> bool {
    name.strip_prefix("Msg_").is_some_and(|hash| {
        hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

#[derive(Debug, Clone)]
pub(crate) struct MessageShard {
    pub rel_key: String,
    pub table: String,
    pub max_ts: i64,
}

/// 查询聊天记录
pub async fn q_history(
    db: &Db,
    names: &Names,
    // None 表示所有聊天
    chat: Option<&str>,
    limit: usize,
    since: Option<i64>,
    until: Option<i64>,
    // 游标：create_time 严格小于该值（向更旧翻页）
    older_than: Option<i64>,
    msg_type: Option<i64>,
) -> Result<Value> {
    let Some(chat) = chat else {
        return history_of_all(db, names, limit, since, until, older_than, msg_type).await;
    };
    let username = resolve_username(db, names, chat).await?;
    history_of(db, names, &username, limit, since, until, older_than, msg_type).await
}

/// 按用户名取一页聊天记录。
pub(crate) async fn history_of(
    db: &Db,
    names: &Names,
    username: &str,
    limit: usize,
    since: Option<i64>,
    until: Option<i64>,
    older_than: Option<i64>,
    msg_type: Option<i64>,
) -> Result<Value> {
    let display = names.display(username);
    let chat_type = chat_type_of(username, names);
    let is_group = chat_type == "group";

    // older_than 收紧时间窗，便于分片路由跳过无关库
    let eff_since = since;
    let eff_until = match (until, older_than) {
        (Some(u), Some(a)) => Some(u.min(a.saturating_sub(1))),
        (u, None) => u,
        (None, Some(a)) => Some(a.saturating_sub(1)),
    };

    // 按时间路由分片：避免为「最近 N 条」解密全部 message_*.db
    let shards = find_msg_shards(db, names, username, eff_since, eff_until).await?;

    let mut all_msgs: Vec<Value> = Vec::new();
    let mut has_more = false;
    let group_nicknames = if is_group {
        load_group_nicknames(db, username)
            .await
            .unwrap_or_default()
    } else {
        HashMap::new()
    };
    // 无时间窗/类型过滤时，可按分片 max_ts 做安全早停（见 history_can_early_stop）
    let allow_early_stop = since.is_none()
        && until.is_none()
        && older_than.is_none()
        && msg_type.is_none();
    for (idx, shard) in shards.iter().enumerate() {
        let rel = shard.rel_key.clone();
        let tname = shard.table.clone();
        let uname = username.to_string();
        let is_group2 = is_group;
        let names = names.clone();
        let group_nicknames2 = group_nicknames.clone();
        let since2 = eff_since;
        let until2 = eff_until;
        let older2 = older_than;
        let limit2 = limit;

        let conn = match db.open(&rel).await? {
            Some(v) => v,
            None => continue,
        };

        let msgs: Vec<Value> = tokio::task::spawn_blocking(move || {
            let per_db_cap = limit2 + SAME_SECOND_MAX;
            query_messages_conn(
                &conn,
                &tname,
                &uname,
                is_group2,
                &names,
                &group_nicknames2,
                since2,
                until2,
                older2,
                msg_type,
                per_db_cap,
            )
        })
        .await??;

        all_msgs.extend(msgs);

        if allow_early_stop {
            all_msgs.sort_by_key(|m| std::cmp::Reverse(m["timestamp"].as_i64().unwrap_or(0)));
            let top_min = all_msgs
                .iter()
                .take(limit.max(1))
                .filter_map(|m| m["timestamp"].as_i64())
                .min();
            let next_max = shards.get(idx + 1).map(|s| s.max_ts);
            if history_can_early_stop(limit, all_msgs.len(), top_min, next_max) {
                has_more = next_max.is_some();
                break;
            }
        }
    }

    all_msgs.sort_by_key(|m| std::cmp::Reverse(m["timestamp"].as_i64().unwrap_or(0)));
    let page_end = whole_seconds_end(&all_msgs, limit);
    has_more |= page_end < all_msgs.len();
    all_msgs.truncate(page_end);
    all_msgs.reverse();
    let mut out = json!({
        "chat": display,
        "username": username,
        "is_group": is_group,
        "chat_type": chat_type,
        "count": all_msgs.len(),
        // 时间范围内还有没显示的：加大 -n，或用 --older-than 往前翻
        "has_more": has_more,
        "messages": all_msgs,
    });
    if has_more {
        out["next"] = next_page(&out["messages"]);
    }
    // 会话列表里的时间比查到的最新一条晚很多，多半是漏了数据
    if allow_early_stop && !shards.is_empty() {
        let newest = shards.first().map_or(0, |s| s.max_ts);
        let expected = session_last_timestamp(db, username).await.unwrap_or(0);
        if expected - newest > STALE_SECS {
            out["warning"] = json!(format!(
                "会话列表显示最新消息在 {}，但只查到 {}，结果可能不完整",
                fmt_time(expected, "%Y-%m-%d %H:%M"),
                fmt_time(newest, "%Y-%m-%d %H:%M"),
            ));
        }
    }
    Ok(out)
}

pub(crate) const STALE_SECS: i64 = 24 * 3600;

/// 同一秒里最多可能有多少条消息（一次最多逐条转发 100 条），取数据时多取这么多。
pub(crate) const SAME_SECOND_MAX: usize = 100;

/// 前 `n` 条消息的结尾位置，延伸到同一秒的消息取完为止。
///
/// 翻页游标只精确到秒，同一秒的消息拆到两页会漏掉后一半。
pub(crate) fn whole_seconds_end(msgs: &[Value], n: usize) -> usize {
    if n == 0 || n >= msgs.len() {
        return n.min(msgs.len());
    }
    let last = &msgs[n - 1]["timestamp"];
    n + msgs[n..].iter().take_while(|m| &m["timestamp"] == last).count()
}


/// history 跨分片早停：堆已满 `needed` 且下一分片 max_ts 严格小于堆内最旧消息。
///
/// 若 `next_shard_max_ts` 为 None（无更多分片），可停。
/// 重叠时间窗时禁止「凑够条数就停」，否则会丢掉仍可能进入 top-N 的消息。
pub(crate) fn history_can_early_stop(
    needed: usize,
    collected_count: usize,
    collected_top_min_ts: Option<i64>,
    next_shard_max_ts: Option<i64>,
) -> bool {
    if collected_count < needed {
        return false;
    }
    let Some(min_ts) = collected_top_min_ts else {
        return false;
    };
    match next_shard_max_ts {
        None => true,
        Some(next_max) => next_max < min_ts,
    }
}

/// 全局堆已满 `needed` 条，且剩余会话的 last_timestamp 都严格小于堆内最旧消息 → 可早停。
pub(crate) fn timeline_can_early_stop(
    needed: usize,
    collected_count: usize,
    top_needed_min_ts: Option<i64>,
    remaining_sessions_max_last_ts: i64,
) -> bool {
    if collected_count < needed {
        return false;
    }
    let Some(min_ts) = top_needed_min_ts else {
        return false;
    };
    // 更冷会话不可能再贡献进 top-needed（按 create_time 排序）
    remaining_sessions_max_last_ts < min_ts
}

/// 从已收集消息中取时间最新的 `needed` 条的最小 timestamp（用于早停判定）。
pub(crate) fn timeline_top_needed_min_ts(timestamps: &[i64], needed: usize) -> Option<i64> {
    if needed == 0 || timestamps.is_empty() {
        return None;
    }
    let mut ts: Vec<i64> = timestamps.to_vec();
    ts.sort_by_key(|t| std::cmp::Reverse(*t));
    if ts.len() < needed {
        return None;
    }
    ts.into_iter().take(needed).min()
}

/// 所有聊天的消息按时间合在一起。
///
/// 每个消息库只打开一次，各个聊天都用这几个连接查；联系人表也只复制一次。
pub(crate) async fn history_of_all(
    db: &Db,
    names: &Names,
    limit: usize,
    since: Option<i64>,
    until: Option<i64>,
    older_than: Option<i64>,
    msg_type: Option<i64>,
) -> Result<Value> {
    let needed = limit.max(1);

    // 时间范围内可能有消息的会话全部查，最近活跃的在前，便于早停
    let mut sessions = session_timestamps(db).await?;
    sessions.retain(|(_, last)| since.map_or(true, |s| *last >= s));
    sessions.sort_by_key(|(_, last)| std::cmp::Reverse(*last));

    let mut conns = Vec::new();
    for rel_key in &names.msg_db_keys {
        conns.extend(db.open(rel_key).await?);
    }
    let groups = sessions
        .iter()
        .map(|(uname, _)| uname.clone())
        .filter(|uname| uname.contains("@chatroom"))
        .collect();
    let group_nicknames = load_group_nickname_maps(db, groups).await.unwrap_or_default();
    let until = match (until, older_than) {
        (Some(u), Some(a)) => Some(u.min(a.saturating_sub(1))),
        (u, None) => u,
        (None, Some(a)) => Some(a.saturating_sub(1)),
    };
    let names = names.clone();

    tokio::task::spawn_blocking(move || {
        // 每个库里有哪些聊天的消息表
        let mut shards = Vec::new();
        for conn in &conns {
            let tables: HashSet<String> = conn
                .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'Msg_%'")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            shards.push((conn, tables));
        }
        let empty = HashMap::new();
        let mut all: Vec<Value> = Vec::new();
        let mut sessions_queried = 0usize;
        // 某个聊天自己就有超过一页的消息
        let mut more_in_a_chat = false;

        for (idx, (uname, _)) in sessions.iter().enumerate() {
            sessions_queried += 1;
            let table = format!("Msg_{:x}", md5::compute(uname.as_bytes()));
            let chat_type = chat_type_of(uname, &names);
            let is_group = chat_type == "group";
            let nicknames = group_nicknames.get(uname).unwrap_or(&empty);
            // 最坏情况下这一页全来自同一个会话，所以每个会话都要取够 needed 条
            let mut msgs = Vec::new();
            for (conn, tables) in &shards {
                if tables.contains(&table) {
                    msgs.extend(query_messages_conn(
                        conn,
                        &table,
                        uname,
                        is_group,
                        &names,
                        nicknames,
                        since,
                        until,
                        None,
                        msg_type,
                        needed + SAME_SECOND_MAX,
                    )?);
                }
            }
            msgs.sort_by_key(|m| std::cmp::Reverse(m["timestamp"].as_i64().unwrap_or(0)));
            let end = whole_seconds_end(&msgs, needed);
            more_in_a_chat |= end < msgs.len();
            msgs.truncate(end);
            for mut row in msgs {
                row["chat"] = json!(names.display(uname));
                row["username"] = json!(uname);
                row["is_group"] = json!(is_group);
                row["chat_type"] = json!(chat_type);
                all.push(row);
            }

            // 早停：堆内 top-needed 已满，且更冷会话 last_ts 进不了堆
            let ts: Vec<i64> = all
                .iter()
                .filter_map(|m| m["timestamp"].as_i64())
                .collect();
            let top_min = timeline_top_needed_min_ts(&ts, needed);
            let remaining_max = sessions.get(idx + 1).map_or(0, |(_, last)| *last);
            if timeline_can_early_stop(needed, ts.len(), top_min, remaining_max) {
                break;
            }
        }

        all.sort_by_key(|m| std::cmp::Reverse(m["timestamp"].as_i64().unwrap_or(0)));
        let has_more = whole_seconds_end(&all, needed) < all.len()
            || sessions_queried < sessions.len()
            || more_in_a_chat;
        all.truncate(whole_seconds_end(&all, needed));
        all.reverse();

        let mut out = json!({
            "count": all.len(),
            "has_more": has_more,
            "messages": all,
        });
        if has_more {
            out["next"] = next_page(&out["messages"]);
        }
        Ok::<_, anyhow::Error>(out)
    })
    .await?
}

/// 继续翻页要加的参数
pub(crate) fn next_page(messages: &Value) -> Value {
    match messages.as_array().and_then(|messages| messages.first()) {
        Some(oldest) => json!(format!("--older-than {}", oldest["timestamp"])),
        None => Value::Null,
    }
}

/// 定位 talker 所在消息分片。
///
/// 每次都打开全部分片读该表当前的时间范围，再按 since/until 过滤。
/// 不要把时间范围缓存到磁盘：微信先写 WAL，主库 mtime 可能长时间不变，
/// 过期的范围会让新消息被静默跳过；在线打开一个分片只需几毫秒。
pub(crate) async fn find_msg_shards(
    db: &Db,
    names: &Names,
    username: &str,
    since: Option<i64>,
    until: Option<i64>,
) -> Result<Vec<MessageShard>> {
    let table_name = format!("Msg_{:x}", md5::compute(username.as_bytes()));

    let mut results: Vec<MessageShard> = Vec::new();

    for rel_key in &names.msg_db_keys {
        let conn = match db.open(rel_key).await? {
            Some(v) => v,
            None => continue,
        };
        let tname = table_name.clone();
        let (min_ts, max_ts): (Option<i64>, Option<i64>) =
            tokio::task::spawn_blocking(move || {
                let table_exists: bool = conn
                    .query_row(
                        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?",
                        [&tname],
                        |row| row.get::<_, i64>(0),
                    )
                    .is_ok();
                if !table_exists {
                    return Ok::<_, anyhow::Error>((None, None));
                }
                let max_ts: Option<i64> = conn
                    .query_row(
                        &format!("SELECT MAX(create_time) FROM [{}]", tname),
                        [],
                        |row| row.get(0),
                    )
                    .ok()
                    .flatten();
                let min_ts: Option<i64> = conn
                    .query_row(
                        &format!("SELECT MIN(create_time) FROM [{}]", tname),
                        [],
                        |row| row.get(0),
                    )
                    .ok()
                    .flatten();
                Ok((min_ts, max_ts))
            })
            .await??;

        if let (Some(s), Some(hi)) = (since, max_ts) {
            if hi < s {
                continue;
            }
        }
        if let (Some(u), Some(lo)) = (until, min_ts) {
            if lo > u {
                continue;
            }
        }

        if let Some(ts) = max_ts {
            results.push(MessageShard {
                rel_key: rel_key.clone(),
                table: table_name.clone(),
                max_ts: ts,
            });
        }
    }

    // 按最大时间戳降序排列（最新的优先）
    results.sort_by_key(|s| std::cmp::Reverse(s.max_ts));
    Ok(results)
}

pub(crate) fn query_messages_conn(
    conn: &Connection,
    table: &str,
    chat_username: &str,
    is_group: bool,
    names: &Names,
    group_nicknames: &HashMap<String, String>,
    since: Option<i64>,
    until: Option<i64>,
    // create_time < older_than（向更旧翻页）
    older_than: Option<i64>,
    msg_type: Option<i64>,
    limit: usize,
) -> Result<Vec<Value>> {
    let id2u = load_id2u(conn);

    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(s) = since {
        clauses.push("create_time >= ?".into());
        params.push(Box::new(s));
    }
    if let Some(u) = until {
        clauses.push("create_time <= ?".into());
        params.push(Box::new(u));
    }
    if let Some(a) = older_than {
        clauses.push("create_time < ?".into());
        params.push(Box::new(a));
    }
    if let Some(t) = msg_type {
        push_msg_type_filter(&mut clauses, &mut params, t);
    }
    let where_clause = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };

    let sql = format!(
        "SELECT local_id, local_type, create_time, real_sender_id,
                message_content, WCDB_CT_message_content
         FROM [{}] {} ORDER BY create_time DESC, local_id DESC LIMIT ?",
        table, where_clause
    );

    params.push(Box::new(limit as i64));

    let params_ref: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params_ref.as_slice(), read_message)?
        .filter_map(|r| r.ok())
        .collect::<Vec<_>>();

    let chat = ChatContext {
        username: chat_username,
        is_group,
        id2u: &id2u,
        names,
        group_nicknames,
    };
    Ok(rows.into_iter().map(|row| chat.message(&row)).collect())
}

pub(crate) fn push_msg_type_filter(
    clauses: &mut Vec<String>,
    params: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
    msg_type: i64,
) {
    // 带子类型（如文件、链接）的精确匹配；只有低 32 位时按大类匹配
    if msg_type >> 32 != 0 {
        clauses.push("local_type = ?".into());
    } else {
        clauses.push("(local_type & 4294967295) = ?".into());
    }
    params.push(Box::new(msg_type));
}

#[cfg(test)]
mod timeline_helpers_tests {
    use super::{
        history_can_early_stop, timeline_can_early_stop, timeline_top_needed_min_ts,
    };

    #[test]
    fn history_early_stop_requires_next_shard_colder_than_heap_floor() {
        // needed=2, heap full, next shard max still hot → must NOT stop
        assert!(!history_can_early_stop(2, 2, Some(10), Some(99)));
        // next shard strictly colder → safe
        assert!(history_can_early_stop(2, 2, Some(100), Some(99)));
        // no more shards → stop
        assert!(history_can_early_stop(2, 2, Some(100), None));
        // heap not full → never
        assert!(!history_can_early_stop(3, 2, Some(100), Some(1)));
    }

    #[test]
    fn top_needed_min_ts_requires_full_heap() {
        let ts = [100, 90, 80, 70];
        assert_eq!(timeline_top_needed_min_ts(&ts, 3), Some(80));
        assert_eq!(timeline_top_needed_min_ts(&ts, 5), None);
        assert_eq!(timeline_top_needed_min_ts(&[], 1), None);
    }

    #[test]
    fn early_stop_only_when_heap_full_and_remaining_colder() {
        assert!(!timeline_can_early_stop(10, 5, Some(100), 50));
        assert!(!timeline_can_early_stop(10, 10, None, 50));
        // remaining session still as hot as heap min → cannot stop
        assert!(!timeline_can_early_stop(10, 10, Some(100), 100));
        // remaining strictly colder than heap floor → stop
        assert!(timeline_can_early_stop(10, 10, Some(100), 99));
    }
}

#[cfg(test)]
mod query_messages_tests {
    use super::*;

    #[test]
    fn query_messages_filters_appmsg_by_base_type() {
        let dir = crate::test_dir::TempDir::new("appmsg");
        let path = dir.join("test.db");
        {
            let conn = Connection::open(&path).expect("open temp db");
            conn.execute(
                "CREATE TABLE Msg_test (
                    local_id INTEGER,
                    local_type INTEGER,
                    create_time INTEGER,
                    real_sender_id INTEGER,
                    message_content TEXT,
                    WCDB_CT_message_content INTEGER
                )",
                [],
            )
            .expect("create message table");
            conn.execute(
                "INSERT INTO Msg_test VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    1_i64,
                    ((57_i64) << 32) | 49_i64,
                    1775146911_i64,
                    0_i64,
                    r#"<msg><appmsg><title>我也没有用ai啊</title><type>57</type><content /><refermsg><displayname>不再熬夜</displayname><content>昨天用 claude 爬小红书数据来着</content></refermsg></appmsg></msg>"#,
                    0_i64
                ],
            )
            .expect("insert quote message");
        }

        let rows = query_messages_conn(
            &Connection::open(&path).expect("open temp db"),
            "Msg_test",
            "wxid_r605h38n08mv22",
            false,
            &Names::default(),
            &HashMap::new(),
            None,
            None,
            None,
            Some(49),
            10,
        )
        .expect("query messages");

        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["content"].as_str(),
            Some("[引用] 我也没有用ai啊\n  \u{21b3} 不再熬夜: 昨天用 claude 爬小红书数据来着")
        );
    }

    #[test]
    fn query_messages_includes_stable_group_sender_identity() {
        let dir = crate::test_dir::TempDir::new("appmsg");
        let path = dir.join("test.db");
        {
            let conn = Connection::open(&path).expect("open temp db");
            conn.execute(
                "CREATE TABLE Name2Id (
                    user_name TEXT
                )",
                [],
            )
            .expect("create Name2Id table");
            conn.execute(
                "INSERT INTO Name2Id(rowid, user_name) VALUES (?1, ?2)",
                rusqlite::params![42_i64, "wxid_alice"],
            )
            .expect("insert Name2Id row");
            conn.execute(
                "CREATE TABLE Msg_test (
                    local_id INTEGER,
                    local_type INTEGER,
                    create_time INTEGER,
                    real_sender_id INTEGER,
                    message_content TEXT,
                    WCDB_CT_message_content INTEGER
                )",
                [],
            )
            .expect("create message table");
            conn.execute(
                "INSERT INTO Msg_test VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    1_i64,
                    1_i64,
                    1775146911_i64,
                    42_i64,
                    "hello",
                    0_i64
                ],
            )
            .expect("insert text message");
        }

        let names = HashMap::from([("wxid_alice".to_string(), "Alice Contact".to_string())]);
        let group_nicknames = HashMap::from([("wxid_alice".to_string(), "同名".to_string())]);
        let rows = query_messages_conn(
            &Connection::open(&path).expect("open temp db"),
            "Msg_test",
            "123@chatroom",
            true,
            &Names { map: names, ..Default::default() },
            &group_nicknames,
            None,
            None,
            None,
            None,
            10,
        )
        .expect("query messages");

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["sender"].as_str(), Some("同名"));
        assert_eq!(rows[0]["sender_username"].as_str(), Some("wxid_alice"));
        assert_eq!(rows[0]["sender_contact_display"].as_str(), Some("Alice Contact"));
        assert_eq!(rows[0]["sender_group_nickname"].as_str(), Some("同名"));
    }
}
