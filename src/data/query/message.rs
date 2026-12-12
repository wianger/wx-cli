//! 把数据库里的消息整理成输出

use super::*;

/// 消息表里的一行，正文已解压。
pub(crate) struct RawMessage {
    pub local_id: i64,
    pub local_type: i64,
    pub create_time: i64,
    pub sender_id: i64,
    pub content: String,
}

/// 列的顺序：local_id, local_type, create_time, real_sender_id, message_content, WCDB_CT_message_content
pub(crate) fn read_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawMessage> {
    Ok(RawMessage {
        local_id: row.get(0)?,
        local_type: row.get(1)?,
        create_time: row.get(2)?,
        sender_id: row.get(3)?,
        content: decompress_message(&get_content_bytes(row, 4), row.get(5).unwrap_or(0)),
    })
}

/// 把消息整理成输出时需要的会话信息。
pub(crate) struct ChatContext<'a> {
    pub username: &'a str,
    pub is_group: bool,
    pub id2u: &'a HashMap<i64, String>,
    pub names: &'a Names,
    pub group_nicknames: &'a HashMap<String, String>,
}

impl ChatContext<'_> {
    /// 自己发的显示「我」；私聊里对方发的显示对方的名字。
    fn sender(&self, raw: &RawMessage, username: &str) -> String {
        if matches!(type_code(raw.local_type), 10000 | 10002) {
            return String::new(); // 系统提示没有发送者
        }
        let username = match username {
            "" if !self.is_group => self.username,
            _ => username,
        };
        sender_display(username, "", self.names, self.group_nicknames)
    }

    /// 是不是自己发的。系统提示、读不到发送者或自己的账号时为 None。
    fn is_self(&self, raw: &RawMessage, sender_username: &str) -> Option<bool> {
        if matches!(type_code(raw.local_type), 10000 | 10002) || self.names.me.is_empty() {
            return None;
        }
        let sender = match self.id2u.get(&raw.sender_id) {
            Some(sender) if !sender.is_empty() && !self.is_group => sender,
            _ => sender_username,
        };
        (!sender.is_empty()).then(|| sender == self.names.me)
    }

    pub(crate) fn message(&self, raw: &RawMessage) -> Value {
        let content = raw.content.as_str();
        let sender_username =
            sender_username(raw.sender_id, content, self.is_group, self.username, self.id2u);
        let mut msg = json!({
            "timestamp": raw.create_time,
            "time": fmt_time(raw.create_time, "%Y-%m-%d %H:%M"),
            "sender": self.sender(raw, &sender_username),
            "is_self": self.is_self(raw, &sender_username),
            "content": fmt_content(raw.local_type, content, self.is_group, &sender_username),
        });
        attach_type_fields(&mut msg, raw.local_type, content);
        // 群里同名的成员靠 wxid 区分
        if self.is_group && !sender_username.is_empty() {
            msg["sender_username"] = json!(sender_username);
        }
        if let Some(url) = appmsg_url_for_message(raw.local_type, content) {
            msg["url"] = json!(url);
        }
        if appmsg_type_code(content) == Some(6) {
            // 之后由 files::locate 换成本地路径
            msg["file"] = json!({
                "name": extract_xml_text(content, "title").map(display_text),
                "size": extract_xml_text(content, "totallen").and_then(|n| n.parse::<u64>().ok()),
            });
        }
        if type_code(raw.local_type) == 43 {
            // 之后由 files::locate_videos 换成本地路径
            msg["file"] = json!({ "video": raw.local_id, "chat": self.username });
        }
        if let Some(id) = AttachmentId::for_message(
            type_code(raw.local_type),
            raw.local_id,
            raw.create_time,
            self.username,
        ) {
            msg["attachment_id"] = json!(id.to_string());
        }
        msg
    }
}

pub(crate) fn load_id2u(conn: &Connection) -> HashMap<i64, String> {
    let mut map = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT rowid, user_name FROM Name2Id") {
        let _ = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map(|rows| {
                for r in rows.flatten() {
                    map.insert(r.0, r.1);
                }
            });
    }
    map
}

pub(crate) fn contact_display(
    uid: &str,
    nick: &str,
    remark: &str,
    names_map: &HashMap<String, String>,
) -> String {
    if !remark.is_empty() {
        remark.to_string()
    } else if !nick.is_empty() {
        nick.to_string()
    } else {
        names_map
            .get(uid)
            .cloned()
            .unwrap_or_else(|| uid.to_string())
    }
}

pub(crate) fn sender_display(
    username: &str,
    fallback_sender_name: &str,
    names: &Names,
    group_nicknames: &HashMap<String, String>,
) -> String {
    if username.is_empty() {
        return String::new();
    }
    // 自己发的显示自己的微信名，不用群昵称；是不是自己看 is_self
    if username == names.me {
        return names.map.get(username).cloned().unwrap_or_else(|| ME.into());
    }
    group_nicknames
        .get(username)
        .filter(|s| !s.is_empty())
        .cloned()
        .or_else(|| names.map.get(username).cloned())
        .or_else(|| {
            if fallback_sender_name.is_empty() {
                None
            } else {
                Some(fallback_sender_name.to_string())
            }
        })
        .unwrap_or_else(|| username.to_string())
}

pub(crate) fn sender_username(
    real_sender_id: i64,
    content: &str,
    is_group: bool,
    chat_username: &str,
    id2u: &HashMap<i64, String>,
) -> String {
    let sender_uname = id2u.get(&real_sender_id).cloned().unwrap_or_default();
    if !is_group {
        if !sender_uname.is_empty() && sender_uname != chat_username {
            return sender_uname;
        }
        return String::new();
    }
    if !sender_uname.is_empty() && sender_uname != chat_username {
        return sender_uname;
    }
    split_group_prefix(content, "")
        .map(|(sender, _)| sender.to_string())
        .unwrap_or_default()
}

/// 读取消息内容列（兼容 TEXT 和 BLOB 两种存储类型）
///
/// SQLite 中 message_content 在未压缩时为 TEXT，zstd 压缩后为 BLOB。
/// rusqlite 的 Vec<u8> FromSql 只接受 BLOB，读 TEXT 会静默返回空。
pub(crate) fn get_content_bytes(row: &rusqlite::Row<'_>, idx: usize) -> Vec<u8> {
    // 先尝试 BLOB，再 fallback 到 TEXT→bytes
    row.get::<_, Vec<u8>>(idx)
        .or_else(|_| row.get::<_, String>(idx).map(|s| s.into_bytes()))
        .unwrap_or_default()
}

pub(crate) fn decompress_message(data: &[u8], ct: i64) -> String {
    if ct == 4 && !data.is_empty() {
        // zstd 压缩
        if let Ok(dec) = zstd::decode_all(data) {
            return String::from_utf8_lossy(&dec).into_owned();
        }
    }
    String::from_utf8_lossy(data).into_owned()
}

pub(crate) fn decompress_or_str(data: &[u8]) -> String {
    if data.is_empty() {
        return String::new();
    }
    // 尝试 zstd 解压
    if let Ok(dec) = zstd::decode_all(data) {
        if let Ok(s) = String::from_utf8(dec) {
            return s;
        }
    }
    String::from_utf8_lossy(data).into_owned()
}

/// 拆开群消息正文开头的「发送者微信号:\n」，返回 (微信号, 正文)。
///
/// 自己发的消息没有这个前缀，正文第一行却可能以冒号结尾（「TODO:\n买票」），
/// 所以第一行必须是发送者（`sender`，未知时传空串）或像微信号才算前缀。
pub(crate) fn split_group_prefix<'a>(content: &'a str, sender: &str) -> Option<(&'a str, &'a str)> {
    let (head, body) = content.split_once(":\n")?;
    let id_chars = head
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_-@.".contains(&b));
    let is_sender = head == sender
        || id_chars && (head.starts_with("wxid_") || sender.is_empty() && head.len() >= 6);
    is_sender.then_some((head, body))
}

pub(crate) fn strip_group_prefix<'a>(content: &'a str, sender: &str) -> &'a str {
    split_group_prefix(content, sender).map_or(content, |(_, body)| body)
}

/// WeChat `local_type` 低 32 位（高位常是 WCDB/业务 flag）。
pub fn type_code(t: i64) -> i64 {
    (t as u64 & 0xFFFFFFFF) as i64
}

/// 消息类型：local_type 低 32 位、英文名（和命令行 `--type` 一致）、中文名
pub const MSG_TYPES: [(i64, &str); 11] = [
    (1, "text"),
    (3, "image"),
    (34, "voice"),
    (42, "card"),
    (43, "video"),
    (47, "sticker"),
    (48, "location"),
    (49, "appmsg"), // 链接/文件/引用/合并… 见 appmsg_type
    (50, "call"),
    (10000, "system"),
    (10002, "revoke"),
];

/// 英文名；未知类型为 `type_<code>`
pub fn type_id(t: i64) -> String {
    let code = type_code(t);
    MSG_TYPES.iter().find(|(c, _)| *c == code).map_or(format!("type_{code}"), |(_, id)| id.to_string())
}

/// 类型字段：`type` 是英文名（和 `--type` 的写法一致），链接/文件类再带 `appmsg_type`
pub fn attach_type_fields(msg: &mut Value, local_type: i64, content: &str) {
    if let Some(obj) = msg.as_object_mut() {
        obj.insert("type".into(), json!(type_id(local_type)));
        if type_code(local_type) == 49 {
            if let Some(at) = appmsg_type_code(content) {
                obj.insert("appmsg_type".into(), json!(at));
            }
        }
    }
}

/// 标签后面接上 XML 属性里的文字，如“[位置] 地点名 地址”
fn with_attrs(label: &str, xml: &str, tag: &str, attrs: &[&str]) -> String {
    let mut text = label.to_string();
    for attr in attrs {
        // 没有地点名时，微信填的是“[位置]”
        let value = extract_xml_attr(xml, tag, attr).map(display_text);
        if let Some(value) = value.filter(|value| value != label) {
            text += " ";
            text += &value;
        }
    }
    text
}

pub(crate) fn fmt_content(
    local_type: i64,
    content: &str,
    is_group: bool,
    sender: &str,
) -> String {
    let base = (local_type as u64 & 0xFFFFFFFF) as i64;
    match base {
        3 => return "[图片]".into(),
        34 => return "[语音]".into(),
        43 => return "[视频]".into(),
        47 => return "[表情]".into(),
        50 => return "[通话]".into(),
        // 66 是企业微信的名片
        42 | 66 => return with_attrs("[名片]", content, "msg", &["nickname"]),
        48 => return with_attrs("[位置]", content, "location", &["poiname", "label"]),
        10000 => return parse_sysmsg(content),
        // 微信 4.x 的撤回提示是系统消息（10000），这个类型实际没遇到过
        10002 => return "[撤回了一条消息]".into(),
        _ => {}
    }

    let text = if is_group {
        strip_group_prefix(content, sender)
    } else {
        content
    };

    if base == 49 && text.contains("<appmsg") {
        if let Some(parsed) = parse_appmsg(text) {
            return parsed;
        }
    }
    text.to_string()
}

/// 解析系统消息 XML（群通知等）
/// 系统消息（入群、撤回、红包、拍一拍等），不截断。
/// 群里的系统消息前面带 `群号:\n`；大部分是 `sysmsgtemplate`：模板里的 `$名字$`
/// 换成 link_list 里同名 link 的成员昵称，多人用 separator（默认“、”）连起来。
pub(crate) fn parse_sysmsg(raw: &str) -> String {
    let body = strip_group_prefix(raw, "").trim();
    if !body.starts_with('<') {
        return format!("[系统] {body}");
    }
    let text = Document::parse(body).ok().and_then(|doc| {
        let root = doc.root_element();
        match root.descendants().find(|n| n.has_tag_name("content_template")) {
            Some(template) => render_sysmsg_template(template),
            None => xml_text(root.descendants().find(|n| n.has_tag_name("content"))),
        }
    });
    match text {
        Some(text) => format!("[系统] {text}"),
        None => "[系统消息]".into(),
    }
}

fn render_sysmsg_template(template: Node) -> Option<String> {
    let mut text = xml_text(xml_child(template, "template"))?;
    let links = xml_child(template, "link_list").into_iter().flat_map(|list| list.children());
    for link in links.filter(|n| n.has_tag_name("link")) {
        let Some(name) = link.attribute("name") else { continue };
        let members = xml_child(link, "memberlist").into_iter().flat_map(|list| list.children());
        let names: Vec<String> = members
            .filter(|n| n.has_tag_name("member"))
            .filter_map(|m| xml_text(xml_child(m, "nickname")).or_else(|| xml_text(xml_child(m, "username"))))
            .collect();
        let value = if names.is_empty() {
            xml_text(xml_child(link, "plain")).unwrap_or_default()
        } else {
            names.join(&xml_text(xml_child(link, "separator")).unwrap_or_else(|| "、".into()))
        };
        text = text.replace(&format!("${name}$"), &value);
    }
    Some(text)
}

pub(crate) fn fmt_time(ts: i64, fmt: &str) -> String {
    match jiff::Timestamp::from_second(ts) {
        Ok(time) => time.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime(fmt).to_string(),
        Err(_) => ts.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 别的群成员和自己同名时，靠 is_self 区分。
    #[test]
    fn is_self_tells_namesakes_apart() {
        use super::{ChatContext, Names, RawMessage};
        use std::collections::HashMap;
        let map = [("wxid_me", "小王"), ("wxid_b", "小王")];
        let names = Names {
            me: "wxid_me".into(),
            map: map.map(|(u, d)| (u.to_string(), d.to_string())).into(),
            ..Default::default()
        };
        let id2u = HashMap::from([(1, "wxid_me".to_string()), (2, "wxid_b".to_string())]);
        let nicknames = HashMap::from([("wxid_me".to_string(), "老王".to_string())]);
        let mut chat = ChatContext {
            username: "g@chatroom",
            is_group: true,
            id2u: &id2u,
            names: &names,
            group_nicknames: &nicknames,
        };
        let message = |chat: &ChatContext, sender_id, local_type| {
            chat.message(&RawMessage {
                local_id: 1,
                local_type,
                create_time: 0,
                sender_id,
                content: "hi".into(),
            })
        };
        let (mine, other) = (message(&chat, 1, 1), message(&chat, 2, 1));
        // 自己显示微信名，不用群昵称
        assert_eq!((&mine["sender"], &mine["is_self"]), (&json!("小王"), &json!(true)));
        assert_eq!((&other["sender"], &other["is_self"]), (&json!("小王"), &json!(false)));
        // 读不到发送者、系统提示：不知道
        assert!(message(&chat, 9, 1)["is_self"].is_null());
        assert!(message(&chat, 1, 10000)["is_self"].is_null());

        chat.is_group = false;
        chat.username = "wxid_b";
        assert_eq!(message(&chat, 1, 1)["is_self"], true);
        assert_eq!(message(&chat, 2, 1)["is_self"], false);
        assert!(message(&chat, 9, 1)["is_self"].is_null());
    }

    #[test]
    fn location_and_card_show_names() {
        let text = |kind, xml| super::fmt_content(kind, xml, true, "wxid_a");
        let place = r#"wxid_a:
<msg><location x="1" y="2" label="某路1号" poiname="A &amp; B" /></msg>"#;
        assert_eq!(text(48, place), "[位置] A & B 某路1号");
        let pin = r#"<msg><location x="1" label="某路1号" poiname="[位置]" /></msg>"#;
        assert_eq!(text(48, pin), "[位置] 某路1号");
        let card = r#"<msg username="wxid_b" nickname="小王" alias="" />"#;
        assert_eq!(text(42, card), "[名片] 小王");
    }

    #[test]
    fn type_code_masks_high_bits() {
        // high flags set (common WCDB pattern)
        let raw = 1i64 | (1i64 << 32);
        assert_eq!(type_code(raw), 1);
        assert_eq!(type_id(raw), "text");
    }

    #[test]
    fn type_id_matches_cli_slugs() {
        assert_eq!(type_id(49), "appmsg");
        assert_eq!(type_id(10002), "revoke");
        assert_eq!(type_id(999), "type_999");
    }

    #[test]
    fn appmsg_type_from_xml() {
        let xml = r#"<msg><appmsg><type>57</type><title>hi</title></appmsg></msg>"#;
        assert_eq!(appmsg_type_code(xml), Some(57));
        assert_eq!(appmsg_type_code("plain text"), None);
    }

    #[test]
    fn attach_type_fields_sets_agent_keys() {
        let mut msg = json!({});
        let xml = r#"wxid_x:\n<msg><appmsg><type>6</type></appmsg></msg>"#;
        attach_type_fields(&mut msg, 49, xml);
        assert_eq!(msg["type"], "appmsg");
        assert_eq!(msg["appmsg_type"], 6);
    }


    #[test]
    fn only_the_sender_line_is_removed() {
        let text = |content, is_group, sender| fmt_content(1, content, is_group, sender);
        assert_eq!(text("wxid_a1:\n你好", true, "wxid_a1"), "你好");
        assert_eq!(text("zhangsan:\nTODO:\n买票", true, "zhangsan"), "TODO:\n买票");
        assert_eq!(text("zhangsan:\n你好", true, ""), "你好"); // 发送者未知
        // 自己发的没有前缀，第一行是正文
        assert_eq!(text("TODO:\n买票", true, "wxid_me"), "TODO:\n买票");
        assert_eq!(text("Shopping:\n牛奶", true, "wxid_me"), "Shopping:\n牛奶");
        assert_eq!(text("明天 安排:\n开会", true, ""), "明天 安排:\n开会");
        assert_eq!(text("wxid_a1:\n你好", false, ""), "wxid_a1:\n你好");
    }

    #[test]
    fn system_messages_are_complete_and_templates_rendered() {
        let sys = |content: &str| fmt_content(10000, content, true, "");
        let template = r#"123456@chatroom:
<sysmsg type="sysmsgtemplate"><sysmsgtemplate><content_template type="tmpl_type_profile">
<plain><![CDATA[]]></plain>
<template><![CDATA["$username$"邀请"$names$"加入了群聊]]></template>
<link_list>
<link name="username" type="link_profile"><memberlist><member><username><![CDATA[wxid_a]]></username><nickname><![CDATA[张三]]></nickname></member></memberlist></link>
<link name="names" type="link_profile"><memberlist>
<member><username><![CDATA[wxid_b]]></username><nickname><![CDATA[李四]]></nickname></member>
<member><username><![CDATA[wxid_c]]></username><nickname><![CDATA[]]></nickname></member>
</memberlist><separator><![CDATA[、]]></separator></link>
</link_list></content_template></sysmsgtemplate></sysmsg>"#;
        assert_eq!(sys(template), r#"[系统] "张三"邀请"李四、wxid_c"加入了群聊"#);
        let long = "很长".repeat(40);
        assert_eq!(sys(&format!("123456@chatroom:\n{long}")), format!("[系统] {long}"));
        let revoke = r#"<sysmsg type="revokemsg"><revokemsg><content><![CDATA["张三" 撤回了一条消息]]></content></revokemsg></sysmsg>"#;
        assert_eq!(sys(revoke), r#"[系统] "张三" 撤回了一条消息"#);
    }

    #[test]
    fn entities_in_xml_are_decoded() {
        let xml = "<msg><appmsg><title>A &amp; B</title><type>57</type><refermsg><type>1</type>\
                   <displayname>C&amp;D</displayname><content>1 &lt; 2</content></refermsg></appmsg></msg>";
        assert_eq!(fmt_content(49, xml, false, ""), "[引用] A & B\n  ↳ C&D: 1 < 2");
        let xml = "<msg><appmsg><title><![CDATA[A &amp; B]]></title><type>5</type></appmsg></msg>";
        assert_eq!(fmt_content(49, xml, false, ""), "[链接] A & B");
    }
}
