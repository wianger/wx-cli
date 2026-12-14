//! 群成员和群昵称

use super::*;

/// 一个群的群昵称（username -> 群昵称）
pub(crate) fn load_group_nicknames(db: &Db, chat_username: &str) -> Result<HashMap<String, String>> {
    let mut maps = load_group_nickname_maps(db, HashSet::from([chat_username.to_string()]))?;
    Ok(maps.remove(chat_username).unwrap_or_default())
}

pub(crate) fn load_group_nickname_maps(
    db: &Db,
    chat_usernames: HashSet<String>,
) -> Result<HashMap<String, HashMap<String, String>>> {
    if chat_usernames.is_empty() {
        return Ok(HashMap::new());
    }
    let Some(conn) = db.open(CONTACT_DB)? else {
        return Ok(HashMap::new());
    };
    let mut out = HashMap::new();
    for chat in chat_usernames {
        let nicknames = load_group_nickname_map_from_conn(&conn, &chat);
        if !nicknames.is_empty() {
            out.insert(chat, nicknames);
        }
    }
    Ok(out)
}

pub(crate) fn load_group_nickname_map_from_conn(conn: &Connection, chat_username: &str) -> HashMap<String, String> {
    if !chat_username.contains("@chatroom") {
        return HashMap::new();
    }
    conn.query_row("SELECT ext_buffer FROM chat_room WHERE username = ?", [chat_username], |row| {
        row.get::<_, Option<Vec<u8>>>(0)
    })
    .ok()
    .flatten()
    .map(|buf| parse_group_nickname_map(&buf))
    .unwrap_or_default()
}

/// 群主和成员（username、昵称、备注），来自 contact.db 的 chat_room + chatroom_member；
/// 本地没有成员表或这个群时为 None
/// 群主和成员 wxid；没有成员表或查不到时为 None
fn group_members(conn: &Connection, chat_username: &str) -> Result<Option<(String, Vec<String>)>> {
    let has_table = conn
        .query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name='chatroom_member'", [], |_| Ok(()))
        .is_ok();
    let room = conn.query_row("SELECT id, owner FROM chat_room WHERE username = ?", [chat_username], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1).unwrap_or_default()))
    });
    let (true, Ok((room_id, owner))) = (has_table, room) else {
        return Ok(None);
    };
    let mut stmt = conn.prepare(
        "SELECT c.username
         FROM chatroom_member cm
         LEFT JOIN contact c ON c.id = cm.member_id
         WHERE cm.room_id = ?",
    )?;
    let members: Vec<String> = stmt
        .query_map([room_id], |row| Ok(row.get::<_, String>(0).unwrap_or_default()))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|uid| !uid.is_empty())
        .collect();
    Ok((!members.is_empty()).then_some((owner, members)))
}

pub(crate) fn decode_proto_varint(raw: &[u8], offset: usize) -> Option<(u64, usize)> {
    let mut value = 0u64;
    let mut shift = 0u32;
    let mut pos = offset;
    while pos < raw.len() {
        let byte = raw[pos];
        pos += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some((value, pos));
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
    None
}

pub(crate) fn proto_len_fields<'a>(raw: &'a [u8]) -> Vec<(u64, &'a [u8])> {
    let mut fields = Vec::new();
    let mut idx = 0usize;
    // 读到坏数据就停；varint 至少占 1 字节，idx 一定往前走
    while let Some((tag, next)) = decode_proto_varint(raw, idx) {
        idx = next;
        match tag & 0x07 {
            0 => match decode_proto_varint(raw, idx) {
                Some((_, next)) => idx = next,
                None => break,
            },
            // 定长 8 字节、4 字节
            1 | 5 => {
                idx += if tag & 0x07 == 1 { 8 } else { 4 };
                if idx > raw.len() {
                    break;
                }
            }
            2 => {
                let Some((size, next)) = decode_proto_varint(raw, idx) else {
                    break;
                };
                // 长度是数据里写的，坏数据可能大得离谱
                let Some(end) = usize::try_from(size).ok().and_then(|size| next.checked_add(size)) else {
                    break;
                };
                if end > raw.len() {
                    break;
                }
                fields.push((tag >> 3, &raw[next..end]));
                idx = end;
            }
            _ => break,
        }
    }
    fields
}

pub(crate) fn proto_string_fields(raw: &[u8]) -> Vec<(u64, String)> {
    proto_len_fields(raw)
        .into_iter()
        .filter_map(|(field_no, value)| {
            if value.is_empty() || value.len() > 256 {
                return None;
            }
            let text = std::str::from_utf8(value).ok()?.trim().to_string();
            if text.is_empty() || text.chars().any(char::is_control) {
                return None;
            }
            Some((field_no, text))
        })
        .collect()
}

/// chat_room.ext_buffer 里每个成员一块：字段 1 是 username，字段 2 是群昵称（没设就没有）
pub(crate) fn parse_group_nickname_map(ext_buffer: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (_, chunk) in proto_len_fields(ext_buffer) {
        let strings = proto_string_fields(chunk);
        let Some((_, username)) = strings.iter().find(|(f, _)| *f == 1) else {
            continue;
        };
        if let Some((_, nickname)) = strings.iter().find(|(f, v)| *f == 2 && v != username) {
            out.entry(username.clone()).or_insert_with(|| nickname.clone());
        }
    }
    out
}

/// 查询群成员：优先从 contact.db 的 chatroom_member/chat_room 表获取完整列表，
/// 若表不存在则退化为从消息记录聚合有发言记录的成员
pub fn q_members(db: &Db, names: &Names, chat: &str) -> Result<Value> {
    let username = resolve_username(db, names, chat)?;

    if !username.contains("@chatroom") {
        anyhow::bail!("'{}' 不是群聊，无法查看群成员", names.display(&username));
    }

    let display = names.display(&username);

    // 优先路径：contact.db → chatroom_member + chat_room（完整成员列表）
    if let Some(conn) = db.open(CONTACT_DB)? {

        if let Some((owner, raw)) = group_members(&conn, &username)? {
            let group_nicknames = load_group_nickname_map_from_conn(&conn, &username);
            let mut members: Vec<Value> = raw
                .iter()
                .map(|uid| {
                    let contact_display = names.display(uid);
                    let group_nickname = group_nicknames.get(uid).cloned().unwrap_or_default();
                    let disp = if group_nickname.is_empty() { contact_display.clone() } else { group_nickname.clone() };
                    json!({
                        "username": uid,
                        "display": disp,
                        "contact_display": contact_display,
                        "group_nickname": group_nickname,
                        "is_owner": uid == &owner && !owner.is_empty(),
                    })
                })
                .collect();
            // 群主排首位，其余按 display 字典序
            members.sort_by_key(|m| (!m["is_owner"].as_bool().unwrap_or(false), m["display"].as_str().unwrap_or("").to_string()));
            return Ok(json!({
                "chat": display,
                "username": username,
                "members": members,
            }));
        }
    }

    // 没有成员表时：从消息记录里汇总发过言的成员；消息分片缺密钥时一并提醒
    let warning = |text: &str| {
        use crate::data::meta::{missing_keys_warning, MESSAGE_SHARD};
        match missing_keys_warning(db.db_dir(), &names.msg_db_keys, &db.stale_keys(), MESSAGE_SHARD) {
            Some(missing) => format!("{missing}；{text}"),
            None => text.to_string(),
        }
    };
    let shards = find_msg_shards(db, names, &username, None, None)?;
    if shards.is_empty() {
        return Ok(json!({
            "chat": display,
            "username": username,
            "members": [],
            "warning": warning("本地没有这个群的成员表，也没有这个群的消息"),
        }));
    }

    let mut sender_set: std::collections::HashSet<String> = std::collections::HashSet::new();
    for shard in &shards {
        let Some(conn) = db.open(&shard.rel_key)? else {
            continue;
        };
        let (tname, uname) = (&shard.table, &username);
        let id2u = load_id2u(&conn);
        let mut stmt = conn.prepare(&format!(
            "SELECT DISTINCT real_sender_id FROM [{}] WHERE real_sender_id > 0",
            tname
        ))?;
        let ids = stmt
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let senders: Vec<String> = ids
            .iter()
            .filter_map(|id| id2u.get(id))
            .filter(|u| *u != uname)
            .cloned()
            .collect();

        sender_set.extend(senders);
    }

    let group_nicknames = load_group_nicknames(db, &username).unwrap_or_default();
    let mut members: Vec<Value> = sender_set
        .iter()
        .map(|u| {
            let contact_display = names.map.get(u).cloned().unwrap_or_else(|| u.clone());
            let group_nickname = group_nicknames.get(u).cloned().unwrap_or_default();
            let display = if group_nickname.is_empty() {
                contact_display.clone()
            } else {
                group_nickname.clone()
            };
            json!({
                "username": u,
                "display": display,
                "contact_display": contact_display,
                "group_nickname": group_nickname,
                "is_owner": false,
            })
        })
        .collect();
    members.sort_by(|a, b| {
        a["display"]
            .as_str()
            .unwrap_or("")
            .cmp(b["display"].as_str().unwrap_or(""))
    });

    Ok(json!({
        "chat": display,
        "username": username,
        "members": members,
        "warning": warning("本地没有这个群的成员表，只列出了在本地消息里说过话的人"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                return out;
            }
        }
    }

    fn len_field(field_no: u64, bytes: &[u8]) -> Vec<u8> {
        let mut out = varint((field_no << 3) | 2);
        out.extend(varint(bytes.len() as u64));
        out.extend(bytes);
        out
    }

    fn string_field(field_no: u64, value: &str) -> Vec<u8> {
        len_field(field_no, value.as_bytes())
    }

    fn member_chunk(username: &str, group_nickname: &str) -> Vec<u8> {
        let mut member = Vec::new();
        member.extend(string_field(1, username));
        member.extend(string_field(2, group_nickname));
        len_field(1, &member)
    }

    #[test]
    fn parses_group_nickname_member_chunks() {
        let mut ext_buffer = Vec::new();
        ext_buffer.extend(member_chunk("wxid_alice", "Alice In Group"));
        ext_buffer.extend(member_chunk("bob_123456", "Bob Card"));

        let nicknames = parse_group_nickname_map(&ext_buffer);

        assert_eq!(
            nicknames.get("wxid_alice").map(String::as_str),
            Some("Alice In Group")
        );
        assert_eq!(
            nicknames.get("bob_123456").map(String::as_str),
            Some("Bob Card")
        );
    }

    #[test]
    fn group_nickname_may_contain_at_sign() {
        let ext_buffer = member_chunk("wxid_carol", "Carol@北京");

        let nicknames = parse_group_nickname_map(&ext_buffer);

        assert_eq!(nicknames.get("wxid_carol").map(String::as_str), Some("Carol@北京"));
    }

    #[test]
    fn ignores_non_card_string_fields_as_group_nicknames() {
        let mut ext_buffer = Vec::new();

        let mut member_without_card = Vec::new();
        member_without_card.extend(string_field(1, "wxid_alice"));
        member_without_card.extend(string_field(4, "owner_or_inviter"));
        ext_buffer.extend(len_field(1, &member_without_card));

        let mut member_with_card = Vec::new();
        member_with_card.extend(string_field(1, "wxid_bob"));
        member_with_card.extend(string_field(2, "Bob In Group"));
        member_with_card.extend(string_field(4, "owner_or_inviter"));
        ext_buffer.extend(len_field(1, &member_with_card));

        let nicknames = parse_group_nickname_map(&ext_buffer);

        assert!(!nicknames.contains_key("wxid_alice"));
        assert_eq!(
            nicknames.get("wxid_bob").map(String::as_str),
            Some("Bob In Group")
        );
    }
}
