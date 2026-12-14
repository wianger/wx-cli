use anyhow::Result;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;

/// 日期、日期加时间，或 Unix 秒
pub fn parse_time(s: &str) -> Result<i64> {
    if let Ok(n) = s.parse::<i64>() {
        // 20260415 这种 8 位日期别当成 1970 年的 Unix 秒
        anyhow::ensure!(s.len() >= 9, "无法解析时间 '{s}'，日期请写成 YYYY-MM-DD，比如 2026-04-15");
        return Ok(n);
    }
    if let Ok(date) = Date::strptime("%Y-%m-%d", s) {
        return local_timestamp(date.at(0, 0, 0, 0));
    }
    for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"] {
        if let Ok(time) = DateTime::strptime(fmt, s) {
            return local_timestamp(time);
        }
    }
    anyhow::bail!(
        "无法解析时间 '{}'，支持 YYYY-MM-DD / YYYY-MM-DD HH:MM / YYYY-MM-DD HH:MM:SS / Unix 秒",
        s
    )
}

/// 同 parse_time，只写日期时算到当天最后一秒，只写到分钟时算到这一分钟最后一秒
pub fn parse_time_end(s: &str) -> Result<i64> {
    if let Ok(date) = Date::strptime("%Y-%m-%d", s) {
        return local_timestamp(date.at(23, 59, 59, 0));
    }
    if DateTime::strptime("%Y-%m-%d %H:%M", s).is_ok() {
        return Ok(parse_time(s)? + 59);
    }
    parse_time(s)
}

fn local_timestamp(time: DateTime) -> Result<i64> {
    Ok(time.to_zoned_datetime(TimeZone::system())?.timestamp().as_second())
}

const APPMSG_LINK: i64 = (5 << 32) | 49;
const APPMSG_FILE: i64 = (6 << 32) | 49;

/// `--type` 能写的名字：消息类型表，加上 appmsg 的两个子类型
pub fn msg_type_names() -> String {
    use crate::data::query::MSG_TYPES;
    let names: Vec<&str> = MSG_TYPES.iter().map(|(_, id)| *id).chain(["link", "file"]).collect();
    names.join("、")
}

/// 消息类型转成 local_type；未知类型报错，不能悄悄不过滤
pub fn parse_msg_type(s: &str) -> Result<i64> {
    use crate::data::query::MSG_TYPES;
    let code = match s {
        // 微信 4.x 的 local_type 高 32 位是 appmsg 子类型：5 链接，6 文件
        "link" => Some(APPMSG_LINK),
        "file" => Some(APPMSG_FILE),
        // 也可以直接写数字
        other if !other.is_empty() && other.chars().all(|c| c.is_ascii_digit()) => other.parse().ok(),
        other => MSG_TYPES.iter().find(|(_, id)| *id == other).map(|(code, _)| *code),
    };
    code.ok_or_else(|| anyhow::anyhow!("未知消息类型 '{s}'，可选 {}，或数字编号", msg_type_names()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_msg_type_accepts_slugs_and_codes() {
        let parse = |s| parse_msg_type(s).ok();
        assert_eq!(parse("text"), Some(1));
        assert_eq!(parse("appmsg"), Some(49));
        assert_eq!(parse("file"), Some((6 << 32) | 49));
        assert_eq!(parse("link"), Some((5 << 32) | 49));
        assert_eq!(parse("49"), Some(49));
        assert_eq!(parse("revoke"), Some(10002));
        assert!(parse_msg_type("not-a-type").unwrap_err().to_string().contains("text、image"));
    }
}
