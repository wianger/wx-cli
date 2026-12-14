//! 默认输出给人和 AI 读的纯文本，每条一行；`--json` 输出完整数据

use anyhow::{Context, Result};
use serde_json::Value;
use std::path::Path;

pub fn print(data: &Value, json: bool) -> Result<()> {
    warn(data);
    print!("{}", render(data, json)?);
    Ok(())
}

/// 存成文件（PowerShell 的 `>` 会弄乱中文）。警告和翻页提示照样显示在屏幕上。
pub fn save(data: &Value, json: bool, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).with_context(|| format!("创建目录失败：{}", parent.display()))?;
    }
    std::fs::write(path, render(data, json)?)
        .with_context(|| format!("写入失败：{}", path.display()))?;
    warn(data);
    if let Some(next) = data["next"].as_str() {
        eprintln!("[wx] 还有没保存的，继续看加 {next}");
    }
    println!("已保存到 {}", path.display());
    Ok(())
}

fn warn(data: &Value) {
    if let Some(warning) = data["warning"].as_str() {
        eprintln!("[wx] 警告：{}", warning);
    }
    if data["truncated"] == true {
        // 带 truncated 的命令里只有 new-messages 返回 messages，没显示的留到下次
        if data["messages"].is_array() {
            eprintln!("[wx] 还有没显示的，再运行一次继续看");
        } else {
            let shown = LISTS.iter().find_map(|(key, _)| data[*key].as_array()).map_or(0, Vec::len);
            eprintln!("[wx] 只显示了前 {shown} 条，看更多请调大 -n");
        }
    }
}

fn render(data: &Value, json: bool) -> Result<String> {
    if json {
        return Ok(serde_json::to_string_pretty(data)? + "\n");
    }
    Ok(text(data))
}

/// 把列表里的一项写成一行
type RowFormatter = fn(&Value) -> String;

/// 返回数据里的列表 -> 每一行怎么写
const LISTS: [(&str, RowFormatter); 9] = [
    ("messages", message),
    ("results", message),
    ("sessions", session),
    ("contacts", contact),
    ("members", member),
    ("items", favorite),
    ("articles", article),
    ("posts", post),
    ("notifications", notification),
];

fn text(data: &Value) -> String {
    let mut lines: Vec<String> = Vec::new();
    // 名字是模糊匹配的，说明实际查的是哪个聊天
    if let Some(chat) = data["chat"].as_str() {
        lines.push(format!("聊天：{chat}"));
    }
    for (key, line) in LISTS {
        if let Some(rows) = data[key].as_array() {
            for row in rows {
                // 正文有多行时，后面的行缩进，去掉空行
                let row = line(row);
                let parts: Vec<_> = row.lines().filter(|part| !part.trim().is_empty()).collect();
                lines.push(parts.join("\n    "));
            }
            if rows.is_empty() {
                // 带 truncated 的 messages 只有 new-messages
                let new = key == "messages" && data["truncated"].is_boolean();
                lines.push(if new { "没有新消息" } else { "没有结果" }.into());
            }
        }
    }
    if let Some(path) = data["output"].as_str() {
        lines.push(format!("已保存到 {}", path));
    }
    if let Some(note) = data["note"].as_str() {
        lines.push(note.into());
    }
    if let Some(next) = data["next"].as_str() {
        lines.push(format!("（还有没显示的，继续看加 {}）", next));
    }
    if let Some(time) = data["latest_local_post"].as_str() {
        lines.push(format!("（本地朋友圈更新到 {}）", time));
    }
    lines.join("\n") + "\n"
}

fn get<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or("")
}

/// 今年的日期省略年份
fn time(row: &Value) -> &str {
    let full = get(row, "time");
    full.strip_prefix(&format!("{}-", jiff::ZonedDateTime::now().year())).unwrap_or(full)
}

/// 非空时加上前后的字
fn wrap(before: &str, text: &str, after: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!("{before}{text}{after}")
    }
}

fn message(row: &Value) -> String {
    let file = match row.get("file") {
        Some(Value::String(path)) => format!(" {path}"),
        Some(_) => "（本地没有）".into(),
        None => String::new(),
    };
    // 自己发的消息显示的是自己的微信名，加个标记才分得清
    let me = if row["is_self"] == true { "（我）" } else { "" };
    format!(
        "{} {}{}{}{}{}{}",
        time(row),
        wrap("[", get(row, "chat"), "] "),
        wrap("", get(row, "sender"), &format!("{me}: ")),
        get(row, "content"),
        wrap(" ", get(row, "url"), ""),
        wrap(" ", get(row, "attachment_id"), ""),
        file,
    )
}

fn session(row: &Value) -> String {
    let unread = match row["unread"].as_i64() {
        Some(n) if n > 0 => format!("（{n} 条未读）"),
        _ => String::new(),
    };
    format!(
        "{} {}{} | {}{}",
        time(row),
        get(row, "chat"),
        unread,
        wrap("", get(row, "last_sender"), ": "),
        crate::data::query::collapse_text(get(row, "summary"), 60),
    )
}

fn contact(row: &Value) -> String {
    format!("{}  {}", get(row, "display"), get(row, "username"))
}

fn member(row: &Value) -> String {
    let owner = if row["is_owner"] == true { "（群主）" } else { "" };
    format!("{}{}  {}", get(row, "display"), owner, get(row, "username"))
}

fn favorite(row: &Value) -> String {
    let url = wrap(" ", get(row, "url"), "");
    format!("{} [{}] {}{}", time(row), get(row, "type"), get(row, "preview"), url)
}

fn article(row: &Value) -> String {
    format!("{} [{}] {} {}", time(row), get(row, "account"), get(row, "title"), get(row, "url"))
}

fn post(row: &Value) -> String {
    let media = match row["media_count"].as_i64() {
        Some(n) if n > 0 => format!("（{n} 个图片或视频）"),
        _ => String::new(),
    };
    format!(
        "{} {}: {}{}{}",
        time(row),
        get(row, "author"),
        get(row, "content"),
        media,
        wrap(" @", get(row, "location"), ""),
    )
}

fn notification(row: &Value) -> String {
    let action = match get(row, "type") {
        "like" => "点赞".to_string(),
        _ => format!("评论: {}", get(row, "content")),
    };
    let post = wrap("（原帖: ", get(row, "feed_preview"), "）");
    format!("{} {} {}{}", time(row), get(row, "from_nickname"), action, post)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn one_line_per_message() {
        let data = json!({
            "chat": "张三",
            "next": "--until 1577808059",
            "messages": [
                { "time": "2020-01-01 00:01", "sender": "张三", "content": "[引用] 好\n  ↳ 我: 几点" },
                { "time": "2020-01-01 00:02", "chat": "群", "sender": "", "content": "[图片]", "attachment_id": "image.1" },
                { "time": "2020-01-01 00:03", "sender": "小王", "is_self": true, "content": "[文件] a.pdf", "file": null },
            ],
        });
        assert_eq!(
            render(&data, false).unwrap(),
            "聊天：张三\n\
             2020-01-01 00:01 张三: [引用] 好\n      ↳ 我: 几点\n\
             2020-01-01 00:02 [群] [图片] image.1\n\
             2020-01-01 00:03 小王（我）: [文件] a.pdf（本地没有）\n\
             （还有没显示的，继续看加 --until 1577808059）\n"
        );
        assert_eq!(render(&json!({ "contacts": [] }), false).unwrap(), "没有结果\n");
        assert_eq!(render(&json!({ "messages": [], "truncated": false }), false).unwrap(), "没有新消息\n");
    }

    #[test]
    fn other_kinds_render_one_line_each() {
        let one = |key: &str, row: serde_json::Value| render(&json!({ key: [row] }), false).unwrap();
        let t = "2020-01-01 00:01";
        assert_eq!(
            one("sessions", json!({ "time": t, "chat": "群", "unread": 3, "last_sender": "张三", "summary": "好" })),
            "2020-01-01 00:01 群（3 条未读） | 张三: 好\n"
        );
        assert_eq!(one("contacts", json!({ "display": "张三", "username": "wxid_a" })), "张三  wxid_a\n");
        assert_eq!(
            one("members", json!({ "display": "李四", "username": "wxid_b", "is_owner": true })),
            "李四（群主）  wxid_b\n"
        );
        assert_eq!(
            one("items", json!({ "time": t, "type": "article", "preview": "标题", "url": "https://a" })),
            "2020-01-01 00:01 [article] 标题 https://a\n"
        );
        assert_eq!(
            one("articles", json!({ "time": t, "account": "号", "title": "文", "url": "https://b" })),
            "2020-01-01 00:01 [号] 文 https://b\n"
        );
        assert_eq!(
            one("posts", json!({ "time": t, "author": "王五", "content": "晒图", "media_count": 2, "location": "北京" })),
            "2020-01-01 00:01 王五: 晒图（2 个图片或视频） @北京\n"
        );
        assert_eq!(
            one("notifications", json!({ "time": t, "from_nickname": "赵六", "type": "comment", "content": "赞", "feed_preview": "晒图" })),
            "2020-01-01 00:01 赵六 评论: 赞（原帖: 晒图）\n"
        );
    }
}
