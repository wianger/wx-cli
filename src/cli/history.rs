use anyhow::Result;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;

/// 支持 Unix 秒时间戳数字，或与 parse_time 相同的日期字符串。
pub fn parse_time_or_unix(s: &str) -> Result<i64> {
    if let Ok(n) = s.parse::<i64>() {
        if n > 1_000_000_000 {
            return Ok(n);
        }
    }
    parse_time(s)
}

pub fn parse_time(s: &str) -> Result<i64> {
    if let Ok(date) = Date::strptime("%Y-%m-%d", s) {
        return local_timestamp(date.at(0, 0, 0, 0));
    }
    for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"] {
        if let Ok(time) = DateTime::strptime(fmt, s) {
            return local_timestamp(time);
        }
    }
    anyhow::bail!(
        "无法解析时间 '{}'，支持 YYYY-MM-DD / YYYY-MM-DD HH:MM / YYYY-MM-DD HH:MM:SS",
        s
    )
}

/// 只写日期时算到当天最后一秒
pub fn parse_time_end(s: &str) -> Result<i64> {
    match Date::strptime("%Y-%m-%d", s) {
        Ok(date) => local_timestamp(date.at(23, 59, 59, 0)),
        Err(_) => parse_time(s),
    }
}

fn local_timestamp(time: DateTime) -> Result<i64> {
    Ok(time.to_zoned_datetime(TimeZone::system())?.timestamp().as_second())
}

pub const APPMSG_LINK: i64 = (5 << 32) | 49;
pub const APPMSG_FILE: i64 = (6 << 32) | 49;

/// 将消息类型字符串转为 local_type 整数，未知类型返回 None
pub fn parse_msg_type(s: &str) -> Option<i64> {
    use crate::daemon::query::MSG_TYPES;
    match s {
        // 微信 4.x 的 local_type 高 32 位是 appmsg 子类型：5 链接，6 文件
        "link" => Some(APPMSG_LINK),
        "file" => Some(APPMSG_FILE),
        // 允许 agent 直接传数字 type_code
        other if !other.is_empty() && other.chars().all(|c| c.is_ascii_digit()) => other.parse().ok(),
        other => MSG_TYPES.iter().find(|(_, id, _)| *id == other).map(|(code, ..)| *code),
    }
}

/// Agent-first：未知 `--type` 必须失败，禁止静默忽略过滤器。
pub fn parse_msg_type_required(s: &str) -> Result<i64> {
    parse_msg_type(s).ok_or_else(|| {
        anyhow::anyhow!(
            "未知消息类型 '{}'。支持: text, image, voice, video, card, sticker, location, \
             link, file, appmsg, call, system, revoke，或数字 type_code",
            s
        )
    })
}

#[cfg(test)]
mod msg_type_tests {
    use super::*;

    #[test]
    fn parse_msg_type_accepts_slugs_and_codes() {
        assert_eq!(parse_msg_type("text"), Some(1));
        assert_eq!(parse_msg_type("appmsg"), Some(49));
        assert_eq!(parse_msg_type("file"), Some((6 << 32) | 49));
        assert_eq!(parse_msg_type("link"), Some((5 << 32) | 49));
        assert_eq!(parse_msg_type("49"), Some(49));
        assert_eq!(parse_msg_type("revoke"), Some(10002));
        assert!(parse_msg_type("not-a-type").is_none());
    }

    #[test]
    fn parse_msg_type_required_errors_on_unknown() {
        assert!(parse_msg_type_required("nope").is_err());
        assert_eq!(parse_msg_type_required("image").unwrap(), 3);
    }
}
