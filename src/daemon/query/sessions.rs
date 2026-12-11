//! 会话列表

use super::*;

pub(crate) async fn session_last_timestamp(db: &Db, username: &str) -> Option<i64> {
    let conn = db.open(SESSION_DB).await.ok()??;
    let username = username.to_string();
    tokio::task::spawn_blocking(move || {
        conn.query_row(
            "SELECT last_timestamp FROM SessionTable WHERE username = ?",
            [&username],
            |row| row.get::<_, i64>(0),
        )
        .ok()
    })
    .await
    .ok()?
}

/// 查询最近会话列表
pub async fn q_sessions(
    db: &Db,
    names: &Names,
    limit: usize,
    unread_only: bool,
    chat_types: &[String],
) -> Result<Value> {
    let conn = db.open_required(SESSION_DB).await?;

    let rows: Vec<(String, i64, Vec<u8>, i64, i64, String, String)> =
        tokio::task::spawn_blocking(move || {
            let mut stmt = conn.prepare(
                "SELECT username, unread_count, summary, last_timestamp,
                    last_msg_type, last_msg_sender, last_sender_display_name
             FROM SessionTable
             WHERE last_timestamp > 0 AND unread_count >= ?
             ORDER BY last_timestamp DESC",
            )?;
            let rows = stmt
                .query_map([unread_only as i64], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1).unwrap_or(0),
                        get_content_bytes(row, 2),
                        row.get::<_, i64>(3).unwrap_or(0),
                        row.get::<_, i64>(4).unwrap_or(0),
                        row.get::<_, String>(5).unwrap_or_default(),
                        row.get::<_, String>(6).unwrap_or_default(),
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, anyhow::Error>(rows)
        })
        .await??;

    let mut rows: Vec<_> = rows
        .into_iter()
        .filter(|row| chat_types.is_empty() || chat_types.iter().any(|t| t == chat_type_of(&row.0, names)))
        .collect();
    let truncated = rows.len() > limit;
    rows.truncate(limit);

    // 群里最后发言人的群昵称：联系人库只开一次
    let groups = rows
        .iter()
        .filter(|row| row.0.contains("@chatroom") && !row.5.is_empty())
        .map(|row| row.0.clone())
        .collect();
    let group_nicknames = load_group_nickname_maps(db, groups).await.unwrap_or_default();

    let empty = HashMap::new();
    let mut results = Vec::new();
    for (username, unread, summary_bytes, ts, msg_type, sender, sender_name) in rows {
        let chat_type = chat_type_of(&username, names);
        let display = names.display(&username);
        let is_group = chat_type == "group";

        // 尝试 zstd 解压 summary
        let summary = decompress_or_str(&summary_bytes);
        let summary = if is_group { strip_group_prefix(&summary, &sender) } else { &summary };

        let sender_display = if is_group && !sender.is_empty() {
            let nicknames = group_nicknames.get(&username).unwrap_or(&empty);
            sender_display(&sender, &sender_name, names, nicknames)
        } else {
            String::new()
        };

        results.push(json!({
            "chat": display,
            "username": username,
            "is_group": is_group,
            "chat_type": chat_type,
            "unread": unread,
            "last_msg_type": fmt_type(msg_type),
            "last_sender": sender_display,
            "summary": summary,
            "timestamp": ts,
            "time": fmt_time(ts, "%Y-%m-%d %H:%M"),
        }));
    }
    Ok(json!({ "sessions": results, "truncated": truncated }))
}
