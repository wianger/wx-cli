//! 搜索消息

use super::*;

/// 通过 message_fts.db 的 `*_content` 表做关键词搜索（不依赖 MMFtsTokenizer）。
///
/// 列布局：c0=acontent, c1=message_local_id, c2=sort_seq, c3=local_type,
/// c4=session_id, c5=sender_id, c6=create_time
pub(crate) async fn search_via_fts(
    db: &Db,
    names: &Names,
    keyword: &str,
    limit: usize,
    since: Option<i64>,
    until: Option<i64>,
) -> Result<Option<Value>> {
    const FTS_REL: &str = "message/message_fts.db";
    if db.key_hex(FTS_REL).is_none() {
        return Ok(None);
    }
    let Some(conn) = db.open(FTS_REL).await? else {
        return Ok(None);
    };

    let kw = keyword.to_string();
    let since2 = since;
    let until2 = until;
    let limit2 = limit;
    let names_map = names.map.clone();
    let me = names.me.clone();

    let (mut results, truncated) = tokio::task::spawn_blocking(move || {
        let mut id2name: HashMap<i64, String> = HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT rowid, username FROM name2id")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows.flatten() {
                id2name.insert(row.0, row.1);
            }
        }

        let like = format!("%{}%", escape_like_pattern(&kw));
        let content_tables = [
            "message_fts_v4_0_content",
            "message_fts_v4_1_content",
            "message_fts_v4_2_content",
            "message_fts_v4_3_content",
        ];
        let mut hits: Vec<(i64, i64, i64, i64, i64, String, i64)> = Vec::new();
        // (create_time, sort_seq, session_id, sender_id, local_type, snippet, local_id)

        for table in content_tables {
            let exists: bool = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?",
                    [table],
                    |r| r.get::<_, i64>(0),
                )
                .is_ok();
            if !exists {
                continue;
            }
            let mut clauses = vec!["c0 LIKE ? ESCAPE '\\'".to_string()];
            let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
            params.push(Box::new(like.clone()));
            if let Some(s) = since2 {
                clauses.push("c6 >= ?".into());
                params.push(Box::new(s));
            }
            if let Some(u) = until2 {
                clauses.push("c6 <= ?".into());
                params.push(Box::new(u));
            }
            let sql = format!(
                "SELECT c0, c1, c2, c3, c4, c5, c6 FROM [{}] WHERE {} ORDER BY c6 DESC LIMIT ?",
                table,
                clauses.join(" AND ")
            );
            // 多 content 表时多取一些，最终再 truncate
            params.push(Box::new((limit2 * 4) as i64));
            let params_ref: Vec<&dyn rusqlite::types::ToSql> =
                params.iter().map(|p| p.as_ref()).collect();
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_ref.as_slice(), |r| {
                Ok((
                    r.get::<_, String>(0).unwrap_or_default(),
                    r.get::<_, i64>(1).unwrap_or(0),
                    r.get::<_, i64>(2).unwrap_or(0),
                    r.get::<_, i64>(3).unwrap_or(0),
                    r.get::<_, i64>(4).unwrap_or(0),
                    r.get::<_, i64>(5).unwrap_or(0),
                    r.get::<_, i64>(6).unwrap_or(0),
                ))
            })?;
            for row in rows.flatten() {
                let (snippet, local_id, sort_seq, local_type, session_id, sender_id, create_time) =
                    row;
                hits.push((
                    create_time,
                    sort_seq,
                    session_id,
                    sender_id,
                    local_type,
                    snippet,
                    local_id,
                ));
            }
        }

        hits.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        let truncated = hits.len() > limit2;
        hits.truncate(limit2);

        let mut out = Vec::new();
        for (ts, _sort_seq, session_id, sender_id, local_type, snippet, local_id) in hits {
            let talker = id2name
                .get(&session_id)
                .cloned()
                .unwrap_or_else(|| format!("session:{}", session_id));
            let sender_u = id2name.get(&sender_id).cloned().unwrap_or_default();
            let display = names_map
                .get(&talker)
                .cloned()
                .unwrap_or_else(|| talker.clone());
            let sender_display = if sender_u.is_empty() {
                String::new()
            } else {
                names_map
                    .get(&sender_u)
                    .cloned()
                    .unwrap_or_else(|| sender_u.clone())
            };
            let mut row = json!({
                "timestamp": ts,
                "time": fmt_time(ts, "%Y-%m-%d %H:%M"),
                "chat": display,
                "username": talker,
                "sender": sender_display,
                "is_self": (!me.is_empty() && !sender_u.is_empty()).then(|| sender_u == me),
                "content": snippet,
                "type": fmt_type(local_type),
                "source": "message_fts",
                "local_id": local_id,
            });
            // FTS 片段无完整 XML 时 appmsg_type 可能缺失；type_code/type_id 仍可机读
            attach_type_fields(&mut row, local_type, &snippet);
            out.push(row);
        }
        Ok::<_, anyhow::Error>((out, truncated))
    })
    .await??;
    // 和逐个分片扫描的结果一样带上会话类型
    for row in &mut results {
        let chat_type = chat_type_of(row["username"].as_str().unwrap_or_default(), names);
        row["chat_type"] = json!(chat_type);
        row["is_group"] = json!(chat_type == "group");
    }

    Ok(Some(json!({
        "keyword": keyword,
        "count": results.len(),
        "results": results,
        "truncated": truncated,
    })))
}

/// 搜索消息
pub async fn q_search(
    db: &Db,
    names: &Names,
    keyword: &str,
    chats: Option<Vec<String>>,
    limit: usize,
    since: Option<i64>,
    until: Option<i64>,
    msg_type: Option<i64>,
) -> Result<Value> {
    // --in 的聊天名先换成 username；找不到或有歧义时直接报错，而不是返回 0 条
    let chats = match chats {
        Some(list) => {
            let mut unames = Vec::new();
            for chat in &list {
                unames.push(resolve_username(db, names, chat).await?);
            }
            Some(unames)
        }
        None => None,
    };

    // 没指定聊天时用 message_fts.db 的 content 表（LIKE），不用逐表扫描所有 message_N；
    // 再按索引里的消息编号取原消息，输出和 --in 一样（链接、文件路径、群昵称）。
    // 自定义 tokenizer 的 MATCH 路径需要 MMFtsTokenizer，这里用 content 表兜底。
    if msg_type.is_none() && chats.is_none() {
        match search_via_fts(db, names, keyword, limit, since, until).await {
            Ok(Some(mut v)) => {
                if let Some(hits) = v["results"].as_array_mut() {
                    original_messages(db, names, hits).await?;
                }
                return Ok(v);
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("[search] FTS 路径失败，回退全库扫描: {:#}", e);
            }
        }
    }

    // 要查的消息表：分片 -> [(表名, 会话 username)]
    let mut targets: HashMap<String, Vec<(String, String)>> = HashMap::new();
    if let Some(unames) = chats {
        for uname in unames {
            for shard in find_msg_shards(db, names, &uname, None, None).await? {
                let tables = targets.entry(shard.rel_key).or_default();
                tables.push((shard.table, uname.clone()));
            }
        }
    } else {
        for rel_key in &names.msg_db_keys {
            let Some(conn) = db.open(rel_key).await? else {
                continue;
            };
            let (tables, id2u) = tokio::task::spawn_blocking(move || {
                let tables: Vec<String> = conn
                    .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'Msg_%'")?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok::<_, anyhow::Error>((tables, load_id2u(&conn)))
            })
            .await??;
            // 没保存到通讯录的群不在联系人表里，用这个库自己的 Name2Id 认出是哪个聊天
            let unknown: HashMap<String, String> = id2u
                .into_values()
                .map(|uname| (format!("{:x}", md5::compute(&uname)), uname))
                .collect();
            let tables = tables
                .into_iter()
                .filter(|table| is_msg_table(table))
                .map(|table| {
                    let hash = &table[4..];
                    let uname = names.md5_to_uname.get(hash).or_else(|| unknown.get(hash)).cloned();
                    (table, uname.unwrap_or_default())
                });
            targets.insert(rel_key.clone(), tables.collect());
        }
    }

    let groups = targets
        .values()
        .flatten()
        .map(|(_, uname)| uname.clone())
        .filter(|uname| uname.contains("@chatroom"))
        .collect();
    let group_nicknames = Arc::new(load_group_nickname_maps(db, groups).await.unwrap_or_default());

    // 各分片并发查询
    let mut tasks = tokio::task::JoinSet::new();
    for (rel_key, tables) in targets {
        let Some(conn) = db.open(&rel_key).await? else {
            continue;
        };
        let keyword = keyword.to_string();
        let names = names.clone();
        let group_nicknames = Arc::clone(&group_nicknames);
        tasks.spawn_blocking(move || {
            let empty = HashMap::new();
            let mut found = Vec::new();
            let id2u = load_id2u(&conn); // 同一分片的表共用一份
            for (table, uname) in &tables {
                let chat_type = chat_type_of(uname, &names);
                let rows = search_in_table(
                    &conn,
                    &id2u,
                    table,
                    uname,
                    chat_type == "group",
                    &names,
                    group_nicknames.get(uname).unwrap_or(&empty),
                    &keyword,
                    since,
                    until,
                    msg_type,
                    // 多取一条，才知道是不是还有
                    limit + 1,
                )
                .with_context(|| format!("搜索 {} 失败", rel_key))?;
                let chat = names.map.get(uname).unwrap_or(uname);
                for mut row in rows {
                    row["chat"] = json!(chat);
                    row["username"] = json!(uname);
                    row["chat_type"] = json!(chat_type);
                    row["is_group"] = json!(chat_type == "group");
                    found.push(row);
                }
            }
            Ok::<_, anyhow::Error>(found)
        });
    }
    let mut results: Vec<Value> = Vec::new();
    while let Some(found) = tasks.join_next().await {
        results.extend(found??);
    }

    results.sort_by_key(|r| std::cmp::Reverse(r["timestamp"].as_i64().unwrap_or(0)));
    let truncated = results.len() > limit;
    results.truncate(limit);
    Ok(json!({
        "keyword": keyword,
        "count": results.len(),
        "results": results,
        "truncated": truncated,
    }))
}

/// 把全文索引的命中换成原消息；找不到原消息的留着索引里的片段。
async fn original_messages(db: &Db, names: &Names, hits: &mut [Value]) -> Result<()> {
    let mut conns = Vec::new();
    for rel_key in &names.msg_db_keys {
        conns.extend(db.open(rel_key).await?);
    }
    let groups = hits
        .iter()
        .filter_map(|hit| hit["username"].as_str())
        .filter(|uname| uname.contains("@chatroom"))
        .map(str::to_string)
        .collect();
    let group_nicknames = load_group_nickname_maps(db, groups).await.unwrap_or_default();
    let names = names.clone();
    let mut owned = hits.to_vec();
    let owned = tokio::task::spawn_blocking(move || {
        let empty = HashMap::new();
        let mut id2u: HashMap<usize, HashMap<i64, String>> = HashMap::new();
        for hit in owned.iter_mut() {
            let local_id = hit.as_object_mut().and_then(|row| row.remove("local_id"));
            let (Some(uname), Some(local_id), Some(ts)) = (
                hit["username"].as_str().map(str::to_string),
                local_id.and_then(|id| id.as_i64()),
                hit["timestamp"].as_i64(),
            ) else {
                continue;
            };
            let table = format!("Msg_{:x}", md5::compute(uname.as_bytes()));
            for (index, conn) in conns.iter().enumerate() {
                let sql = format!(
                    "SELECT local_id, local_type, create_time, real_sender_id,
                            message_content, WCDB_CT_message_content
                     FROM [{table}] WHERE local_id = ? AND create_time = ?"
                );
                // 这个库里没有这个聊天的表时 prepare 会失败，换下一个库
                let Ok(mut stmt) = conn.prepare(&sql) else { continue };
                let Ok(raw) = stmt.query_row([local_id, ts], read_message) else { continue };
                let id2u = id2u.entry(index).or_insert_with(|| load_id2u(conn));
                let chat_type = chat_type_of(&uname, &names);
                let chat = ChatContext {
                    username: &uname,
                    is_group: chat_type == "group",
                    id2u,
                    names: &names,
                    group_nicknames: group_nicknames.get(&uname).unwrap_or(&empty),
                };
                let mut row = chat.message(&raw);
                row["chat"] = hit["chat"].clone();
                row["username"] = json!(uname);
                row["chat_type"] = json!(chat_type);
                row["is_group"] = json!(chat_type == "group");
                *hit = row;
                break;
            }
        }
        owned
    })
    .await?;
    hits.clone_from_slice(&owned);
    Ok(())
}

pub(crate) fn search_in_table(
    conn: &Connection,
    id2u: &HashMap<i64, String>,
    table: &str,
    chat_username: &str,
    is_group: bool,
    names: &Names,
    group_nicknames: &HashMap<String, String>,
    keyword: &str,
    since: Option<i64>,
    until: Option<i64>,
    msg_type: Option<i64>,
    limit: usize,
) -> Result<Vec<Value>> {
    let escaped_kw = escape_like_pattern(keyword);
    let keyword_lower = keyword.to_lowercase();
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    // 链接、文件等（49）显示的是从 XML 里取出的标题，压缩过的正文（ct=4）SQL 里看不到，
    // 这两种都取出来再比对
    clauses.push(
        "(message_content LIKE ? ESCAPE '\\' OR WCDB_CT_message_content = 4
          OR (local_type & 4294967295) = 49)"
            .into(),
    );
    params.push(Box::new(format!("%{}%", escaped_kw)));
    if let Some(s) = since {
        clauses.push("create_time >= ?".into());
        params.push(Box::new(s));
    }
    if let Some(u) = until {
        clauses.push("create_time <= ?".into());
        params.push(Box::new(u));
    }
    match msg_type {
        Some(t) => push_msg_type_filter(&mut clauses, &mut params, t),
        // 文字、名片、位置、链接和文件；图片等没有可搜的文字
        None => clauses.push("(local_type & 4294967295) IN (1, 42, 48, 49)".into()),
    }
    let where_clause = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT local_id, local_type, create_time, real_sender_id,
                message_content, WCDB_CT_message_content
         FROM [{}] {} ORDER BY create_time DESC",
        table, where_clause
    );
    let params_ref: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
    let mut stmt = conn.prepare(&sql)?;
    // 逐行读取，够数就停，不把整张表读进内存
    let rows = stmt
        .query_map(params_ref.as_slice(), read_message)?
        .filter_map(|r| r.ok());

    let chat = ChatContext {
        username: chat_username,
        is_group,
        id2u,
        names,
        group_nicknames,
    };
    let mut result = Vec::new();
    for row in rows {
        // 文字消息先看原文，省掉整理的时间
        let is_text = type_code(row.local_type) == 1;
        if is_text && !contains_search_text(&row.content, keyword, &keyword_lower) {
            continue;
        }
        let msg = chat.message(&row);
        // 只比对显示出来的内容和链接的简介，XML 里的标签和参数不算
        let matches = |text: &str| contains_search_text(text, keyword, &keyword_lower);
        let summary = || extract_xml_text(&row.content, "des").map(display_text);
        if !msg["content"].as_str().is_some_and(matches) && !summary().is_some_and(|s| matches(&s)) {
            continue;
        }
        result.push(msg);
        if result.len() >= limit {
            break;
        }
    }
    Ok(result)
}

pub(crate) fn contains_search_text(haystack: &str, keyword: &str, keyword_lower: &str) -> bool {
    haystack.contains(keyword)
        || (!keyword_lower.is_empty() && haystack.to_lowercase().contains(keyword_lower))
}

/// 转义 SQL LIKE 模式中的元字符。配合 `ESCAPE '\\'` 使用。
/// 反斜杠必须最先转义，否则后续替换出的 `\%` / `\_` 会被再次吞掉。
pub(crate) fn escape_like_pattern(s: &str) -> String {
    s.replace('\\', r"\\")
        .replace('%', r"\%")
        .replace('_', r"\_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_like_pattern_escapes_backslash_first() {
        // 反斜杠必须在 % / _ 之前转义；否则后面塞进去的 \% / \_ 会被再次双转义吃掉
        assert_eq!(escape_like_pattern("a\\b"), "a\\\\b");
        assert_eq!(escape_like_pattern("100%"), "100\\%");
        assert_eq!(escape_like_pattern("foo_bar"), "foo\\_bar");
    }

    #[test]
    fn escape_like_pattern_combined() {
        // \%_ 三个元字符同时出现
        let escaped = escape_like_pattern("a\\b%c_d");
        assert_eq!(escaped, "a\\\\b\\%c\\_d");
    }

    #[test]
    fn escape_like_pattern_no_special_chars_unchanged() {
        assert_eq!(escape_like_pattern("hello world"), "hello world");
        assert_eq!(escape_like_pattern("中文关键词"), "中文关键词");
        assert_eq!(escape_like_pattern(""), "");
    }

    #[test]
    fn search_in_table_includes_stable_group_sender_identity() {
        let conn = Connection::open_in_memory().expect("open in-memory db");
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
            rusqlite::params![1_i64, 1_i64, 1775146911_i64, 42_i64, "needle", 0_i64],
        )
        .expect("insert text message");

        let names = HashMap::from([("wxid_alice".to_string(), "Alice Contact".to_string())]);
        let group_nicknames = HashMap::from([("wxid_alice".to_string(), "同名".to_string())]);
        let rows = search_in_table(
            &conn,
            &load_id2u(&conn),
            "Msg_test",
            "123@chatroom",
            true,
            &Names { map: names, ..Default::default() },
            &group_nicknames,
            "needle",
            None,
            None,
            None,
            10,
        )
        .expect("search messages");

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["sender"].as_str(), Some("同名"));
        assert_eq!(rows[0]["sender_username"].as_str(), Some("wxid_alice"));
        assert_eq!(rows[0]["sender_contact_display"].as_str(), Some("Alice Contact"));
        assert_eq!(rows[0]["sender_group_nickname"].as_str(), Some("同名"));
    }

    /// q_attachments 是异步 + 依赖 Db，无法直接 unit-test 整条 pipeline。
    /// 这里锁住 attachment row 复用 `add_sender_identity` 后的最终 JSON 形状：
    /// 两个 group nickname 同为 "同名" 的成员，attachment 行可以通过 sender_username 区分。

    #[test]
    fn search_in_table_filters_appmsg_by_base_type() {
        let conn = Connection::open_in_memory().expect("open in-memory db");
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

        let rows = search_in_table(
            &conn,
            &load_id2u(&conn),
            "Msg_test",
            "wxid_r605h38n08mv22",
            false,
            &Names::default(),
            &HashMap::new(),
            "claude",
            None,
            None,
            Some(49),
            10,
        )
        .expect("search messages");

        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["content"].as_str(),
            Some("[引用] 我也没有用ai啊\n  \u{21b3} 不再熬夜: 昨天用 claude 爬小红书数据来着")
        );
    }

    #[test]
    fn search_in_table_matches_decompressed_formatted_appmsg_content() {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        conn.execute(
            "CREATE TABLE Msg_test (
                local_id INTEGER,
                local_type INTEGER,
                create_time INTEGER,
                real_sender_id INTEGER,
                message_content BLOB,
                WCDB_CT_message_content INTEGER
            )",
            [],
        )
        .expect("create message table");
        let xml = r#"<msg><appmsg><title>我也没有用ai啊</title><type>57</type><content /><refermsg><displayname>不再熬夜</displayname><content>昨天用 claude 爬小红书数据来着</content></refermsg></appmsg></msg>"#;
        let compressed = zstd::encode_all(xml.as_bytes(), 0).expect("compress appmsg xml");
        conn.execute(
            "INSERT INTO Msg_test VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                1_i64,
                ((57_i64) << 32) | 49_i64,
                1775146911_i64,
                0_i64,
                compressed,
                4_i64
            ],
        )
        .expect("insert compressed quote message");

        let rows = search_in_table(
            &conn,
            &load_id2u(&conn),
            "Msg_test",
            "wxid_r605h38n08mv22",
            false,
            &Names::default(),
            &HashMap::new(),
            "claude",
            None,
            None,
            Some(49),
            10,
        )
        .expect("search messages");

        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["content"].as_str(),
            Some("[引用] 我也没有用ai啊\n  \u{21b3} 不再熬夜: 昨天用 claude 爬小红书数据来着")
        );
    }
}
