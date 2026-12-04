//! 图片和语音在聊天记录里的编号，如 `image.5123.1764831111.wxid_abc`。

use anyhow::{Context, Result};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentKind {
    Image,
    Voice,
}

/// 同一个聊天里 local_id 会被微信复用，所以要连 create_time 一起才能确定一条消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentId {
    pub kind: AttachmentKind,
    pub local_id: i64,
    pub create_time: i64,
    /// 会话 username
    pub chat: String,
}

impl AttachmentId {
    /// 图片和语音消息才有编号。`type_code` 是 local_type 的低 32 位。
    pub fn for_message(type_code: i64, local_id: i64, create_time: i64, chat: &str) -> Option<Self> {
        let kind = match type_code {
            3 => AttachmentKind::Image,
            34 => AttachmentKind::Voice,
            _ => return None,
        };
        Some(Self { kind, local_id, create_time, chat: chat.to_string() })
    }
}

impl fmt::Display for AttachmentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            AttachmentKind::Image => "image",
            AttachmentKind::Voice => "voice",
        };
        write!(f, "{}.{}.{}.{}", kind, self.local_id, self.create_time, self.chat)
    }
}

impl FromStr for AttachmentId {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let parse = || {
            let mut parts = s.trim().splitn(4, '.');
            let kind = match parts.next()? {
                "image" => AttachmentKind::Image,
                "voice" => AttachmentKind::Voice,
                _ => return None,
            };
            Some(Self {
                kind,
                local_id: parts.next()?.parse().ok()?,
                create_time: parts.next()?.parse().ok()?,
                chat: parts.next()?.to_string(),
            })
        };
        parse().context("编号不对，请原样复制聊天记录里的 attachment_id")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let id = AttachmentId::for_message(34, 5, 1_715_678_901, "a.b@chatroom").unwrap();
        assert_eq!(id.to_string(), "voice.5.1715678901.a.b@chatroom");
        assert_eq!(id.to_string().parse::<AttachmentId>().unwrap(), id);
        assert!(AttachmentId::for_message(1, 5, 1, "x").is_none());
        assert!("image.5.x.y".parse::<AttachmentId>().is_err());
    }
}
