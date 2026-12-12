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
pub fn q_history(
    db: &Db,
    names: &Names,
    // None 表示所有聊天
    chat: Option<&str>,
    limit: usize,
    since: Option<i64>,
    until: Option<i64>,
    msg_type: Option<i64>,
) -> Result<Value> {
    let Some(chat) = chat else {
        return history_of_all(db, names, limit, since, until, msg_type);
    };
    let username = resolve_username(db, names, chat)?;
    history_of(db, names, &username, limit, since, until, msg_type)
}

/// 按用户名取一页聊天记录。
pub(crate) fn history_of(
    db: &Db,
    names: &Names,
    username: &str,
    limit: usize,
    since: Option<i64>,
    until: Option<i64>,
    msg_type: Option<i64>,
) -> Result<Value> {
    let display = names.display(username);
    let chat_type = chat_type_of(username, names);
    let is_group = chat_type == "group";

    // 按时间路由分片：避免为「最近 N 条」解密全部 message_*.db
    let shards = find_msg_shards(db, names, username, since, until)?;

    let mut all_msgs: Vec<Value> = Vec::new();
    let mut has_more = false;
    let group_nicknames = if is_group {
        load_group_nicknames(db, username)
            
            .unwrap_or_default()
    } else {
        HashMap::new()
    };
    // 无时间窗/类型过滤时，可按分片的最新时间提前停
    let allow_early_stop = since.is_none() && until.is_none() && msg_type.is_none();
    for (idx, shard) in shards.iter().enumerate() {
        let Some(conn) = db.open(&shard.rel_key)? else {
            continue;
        };
        all_msgs.extend(query_messages_conn(
            &conn,
            &load_id2u(&conn),
            &shard.table,
            username,
            is_group,
            names,
            &group_nicknames,
            since,
            until,
            msg_type,
            limit + SAME_SECOND_MAX,
        )?);

        if allow_early_stop && all_msgs.len() >= limit {
            all_msgs.sort_by_key(|m| std::cmp::Reverse(timestamp(m)));
            // 已经够一页，而且下一个分片的消息都比第 limit 条更早：后面的分片进不了这一页
            let next_max = shards.get(idx + 1).map(|s| s.max_ts);
            if next_max.is_none_or(|next| next < timestamp(&all_msgs[limit - 1])) {
                has_more = next_max.is_some();
                break;
            }
        }
    }

    all_msgs.sort_by_key(|m| std::cmp::Reverse(timestamp(m)));
    let page_end = whole_seconds_end(&all_msgs, limit);
    has_more |= page_end < all_msgs.len();
    all_msgs.truncate(page_end);
    all_msgs.reverse();
    let mut out = json!({
        "chat": display,
        "username": username,
        "chat_type": chat_type,
        "count": all_msgs.len(),
        // 时间范围内还有没显示的：加大 -n，或用 --until 往前翻
        "has_more": has_more,
        "messages": all_msgs,
    });
    if has_more {
        out["next"] = next_page(&out["messages"]);
    }
    // 会话列表里的时间比查到的最新一条晚很多，多半是漏了数据
    if allow_early_stop && !shards.is_empty() {
        let newest = shards.first().map_or(0, |s| s.max_ts);
        let expected = session_last_timestamp(db, username).unwrap_or(0);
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


fn timestamp(msg: &Value) -> i64 {
    msg["timestamp"].as_i64().unwrap_or(0)
}

/// 所有聊天的消息按时间合在一起。
///
/// 每个消息库只打开一次，各个聊天都用这几个连接查；联系人表也只复制一次。
pub(crate) fn history_of_all(
    db: &Db,
    names: &Names,
    limit: usize,
    since: Option<i64>,
    until: Option<i64>,
    msg_type: Option<i64>,
) -> Result<Value> {
    let needed = limit;

    // 时间范围内可能有消息的会话全部查，最近活跃的在前，便于早停
    let mut sessions = session_timestamps(db)?;
    sessions.retain(|(_, last)| since.map_or(true, |s| *last >= s));
    sessions.sort_by_key(|(_, last)| std::cmp::Reverse(*last));

    let mut conns = Vec::new();
    for rel_key in &names.msg_db_keys {
        conns.extend(db.open(rel_key)?);
    }
    let groups = sessions
        .iter()
        .map(|(uname, _)| uname.clone())
        .filter(|uname| uname.contains("@chatroom"))
        .collect();
    let group_nicknames = load_group_nickname_maps(db, groups).unwrap_or_default();

    // 每个库里有哪些聊天的消息表；Name2Id 每个库只读一次
    let mut shards = Vec::new();
    for conn in &conns {
        let tables: HashSet<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'Msg_%'")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        shards.push((conn, tables, load_id2u(conn)));
    }
    let empty = HashMap::new();
    let mut all: Vec<Value> = Vec::new();
    let mut sessions_queried = 0usize;
    // 某个聊天自己就有超过一页的消息；或者合起来超过一页、截掉了更早的
    let mut more_in_a_chat = false;
    let mut cut = false;

    for (idx, (uname, _)) in sessions.iter().enumerate() {
        sessions_queried += 1;
        let table = format!("Msg_{:x}", md5::compute(uname.as_bytes()));
        let chat_type = chat_type_of(uname, &names);
        let is_group = chat_type == "group";
        let nicknames = group_nicknames.get(uname).unwrap_or(&empty);
        // 最坏情况下这一页全来自同一个会话，所以每个会话都要取够 needed 条
        let mut msgs = Vec::new();
        for (conn, tables, id2u) in &shards {
            if tables.contains(&table) {
                msgs.extend(query_messages_conn(
                    conn,
                    id2u,
                    &table,
                    uname,
                    is_group,
                    &names,
                    nicknames,
                    since,
                    until,
                    msg_type,
                    needed + SAME_SECOND_MAX,
                )?);
            }
        }
        msgs.sort_by_key(|m| std::cmp::Reverse(timestamp(m)));
        let end = whole_seconds_end(&msgs, needed);
        more_in_a_chat |= end < msgs.len();
        msgs.truncate(end);
        for mut row in msgs {
            row["chat"] = json!(names.display(uname));
            row["username"] = json!(uname);
            row["chat_type"] = json!(chat_type);
            all.push(row);
        }

        // 只留这一页要的；已经够一页、而且后面的聊天最新一条都更早时就不用再查了
        all.sort_by_key(|m| std::cmp::Reverse(timestamp(m)));
        let end = whole_seconds_end(&all, needed);
        cut |= end < all.len();
        all.truncate(end);
        let remaining_max = sessions.get(idx + 1).map_or(0, |(_, last)| *last);
        if all.len() >= needed && remaining_max < timestamp(&all[needed - 1]) {
            break;
        }
    }

    let has_more = cut || sessions_queried < sessions.len() || more_in_a_chat;
    all.reverse();

    let mut out = json!({
        "count": all.len(),
        "has_more": has_more,
        "messages": all,
    });
    if has_more {
        out["next"] = next_page(&out["messages"]);
    }
    Ok(out)
}

/// 继续翻页要加的参数
pub(crate) fn next_page(messages: &Value) -> Value {
    match messages.as_array().and_then(|messages| messages.first()) {
        Some(oldest) => json!(format!("--until {}", oldest["timestamp"].as_i64().unwrap_or(0) - 1)),
        None => Value::Null,
    }
}

/// 定位 talker 所在消息分片。
///
/// 每次都打开全部分片读该表当前的时间范围，再按 since/until 过滤。
/// 不要把时间范围缓存到磁盘：微信先写 WAL，主库 mtime 可能长时间不变，
/// 过期的范围会让新消息被静默跳过；在线打开一个分片只需几毫秒。
pub(crate) fn find_msg_shards(
    db: &Db,
    names: &Names,
    username: &str,
    since: Option<i64>,
    until: Option<i64>,
) -> Result<Vec<MessageShard>> {
    let table_name = format!("Msg_{:x}", md5::compute(username.as_bytes()));

    let mut results: Vec<MessageShard> = Vec::new();

    for rel_key in &names.msg_db_keys {
        let conn = match db.open(rel_key)? {
            Some(v) => v,
            None => continue,
        };
        let tname = &table_name;
        let table_exists = conn
            .query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?", [tname], |row| {
                row.get::<_, i64>(0)
            })
            .is_ok();
        if !table_exists {
            continue;
        }
        // create_time 没有索引，MAX/MIN 要整表扫，大群一次就是零点几秒；
        // sort_seq 有索引，顺序和 create_time 一致（真实数据 1389 张表核对过）
        let edge = |order: &str| -> Option<i64> {
            let sql = format!("SELECT create_time FROM [{tname}] ORDER BY sort_seq {order} LIMIT 1");
            conn.query_row(&sql, [], |row| row.get(0)).ok()
        };
        let (min_ts, max_ts) = (edge("ASC"), edge("DESC"));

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
    id2u: &HashMap<i64, String>,
    table: &str,
    chat_username: &str,
    is_group: bool,
    names: &Names,
    group_nicknames: &HashMap<String, String>,
    since: Option<i64>,
    until: Option<i64>,
    msg_type: Option<i64>,
    limit: usize,
) -> Result<Vec<Value>> {
    let mut filter = Filter::default();
    filter.and("create_time >= ?", since);
    filter.and("create_time <= ?", until);
    if let Some(t) = msg_type {
        filter.msg_type(t);
    }

    let sql = format!(
        "SELECT local_id, local_type, create_time, real_sender_id,
                message_content, WCDB_CT_message_content
         FROM [{}] {} ORDER BY create_time DESC, local_id DESC LIMIT ?",
        table,
        filter.sql()
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(filter.params(&[limit as i64]).as_slice(), read_message)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let chat = ChatContext {
        username: chat_username,
        is_group,
        id2u,
        names,
        group_nicknames,
    };
    Ok(rows.into_iter().map(|row| chat.message(&row)).collect())
}


#[cfg(test)]
mod query_messages_tests {
    use super::*;

    #[test]
    fn query_messages_filters_appmsg_by_base_type() {
        let conn = test_db::one_message(test_db::QUOTE_TYPE, 0, test_db::QUOTE_XML, 0);
        let rows = query_messages_conn(
            &conn, &load_id2u(&conn), "Msg_test", "wxid_r605h38n08mv22", false, &Names::default(), &HashMap::new(),
            None, None, Some(49), 10,
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["content"].as_str(), Some(test_db::QUOTE_SHOWN));
    }

    #[test]
    fn query_messages_includes_stable_group_sender_identity() {
        let conn = test_db::one_message(1, 42, "hello", 0);
        let names = HashMap::from([("wxid_alice".to_string(), "Alice Contact".to_string())]);
        let group_nicknames = HashMap::from([("wxid_alice".to_string(), "同名".to_string())]);
        let names = Names { map: names, ..Default::default() };
        let rows = query_messages_conn(
            &conn, &load_id2u(&conn), "Msg_test", "123@chatroom", true, &names, &group_nicknames, None, None, None, 10,
        )
        .unwrap();

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["sender"].as_str(), Some("同名"));
        assert_eq!(rows[0]["sender_username"].as_str(), Some("wxid_alice"));
    }
}
