use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// CLI 向 daemon 发送的请求（换行符分隔 JSON）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Ping,
    /// 让 daemon 退出
    Shutdown,
    Sessions {
        limit: usize,
        with_meta: bool,
        debug_source: bool,
    },
    History {
        chat: String,
        limit: usize,
        offset: usize,
        since: Option<i64>,
        until: Option<i64>,
        /// 游标：create_time < after_ts（向更旧翻页，传上一页最旧一条的 timestamp）
        after_ts: Option<i64>,
        /// 游标：create_time > before_ts（向更新翻页）
        before_ts: Option<i64>,
        msg_type: Option<i64>,
        with_meta: bool,
        debug_source: bool,
    },
    Search {
        keyword: String,
        chats: Option<Vec<String>>,
        limit: usize,
        since: Option<i64>,
        until: Option<i64>,
        msg_type: Option<i64>,
        with_meta: bool,
        debug_source: bool,
    },
    Contacts {
        query: Option<String>,
        limit: usize,
    },
    Unread {
        limit: usize,
        /// 按会话类型过滤：private / group / official / folded / all，支持多选
        filter: Option<Vec<String>>,
        with_meta: bool,
        debug_source: bool,
    },
    Members {
        chat: String,
    },
    NewMessages {
        /// 上次检查时各会话的 last_timestamp 快照（username -> ts）
        /// None 表示首次运行，会返回 new_state 供下次使用
        state: Option<HashMap<String, i64>>,
        limit: usize,
        with_meta: bool,
        debug_source: bool,
    },
    Stats {
        chat: String,
        since: Option<i64>,
        until: Option<i64>,
        with_meta: bool,
        debug_source: bool,
    },
    Favorites {
        limit: usize,
        /// 类型过滤：1=文本,2=图片,5=文章,19=名片,20=视频
        fav_type: Option<i64>,
        /// 内容关键词搜索
        query: Option<String>,
    },
    /// 朋友圈互动通知（点赞 + 评论）
    SnsNotifications {
        limit: usize,
        since: Option<i64>,
        until: Option<i64>,
        /// 包含已读通知（默认仅未读）
        include_read: bool,
    },
    /// 朋友圈时间线（按时间 / 作者筛选帖子）
    SnsFeed {
        limit: usize,
        since: Option<i64>,
        until: Option<i64>,
        /// 作者昵称 / 备注名 / 微信 username，模糊匹配
        user: Option<String>,
    },
    /// 查询公众号文章推送（biz_message_*.db 分片）
    BizArticles {
        limit: usize,
        /// 公众号名称过滤（模糊匹配 display name，None = 全部）
        account: Option<String>,
        since: Option<i64>,
        until: Option<i64>,
        /// 只看有未读消息的公众号，每个公众号取最新 1 篇
        unread: bool,
    },
    /// 朋友圈全文搜索（匹配 contentDesc）
    SnsSearch {
        keyword: String,
        limit: usize,
        since: Option<i64>,
        until: Option<i64>,
        user: Option<String>,
    },
    /// 列出某个会话里的图片附件
    /// 输出每条带 `attachment_id`（不透明 base64url 句柄），传给 `Extract` 时取回本体
    Attachments {
        chat: String,
        /// 类型过滤：当前仅支持 image
        kinds: Option<Vec<String>>,
        limit: usize,
        offset: usize,
        since: Option<i64>,
        until: Option<i64>,
        with_meta: bool,
        debug_source: bool,
    },
    /// 提取（解密）单个附件的本体到指定路径
    Extract {
        /// `Attachments` 返回的不透明 ID
        attachment_id: String,
        /// 写入的绝对路径（daemon 直接写盘，不经 socket 传 binary）
        output: String,
        /// 已存在时是否覆盖
        overwrite: bool,
    },
    /// 跨会话时间线（按时间合并多 chat 消息）
    Timeline {
        limit: usize,
        offset: usize,
        since: Option<i64>,
        until: Option<i64>,
        after_ts: Option<i64>,
        msg_type: Option<i64>,
        with_meta: bool,
        debug_source: bool,
    },
}

/// daemon 的响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(flatten)]
    pub data: Value,
}

impl Response {
    pub fn ok(data: Value) -> Self {
        Self {
            ok: true,
            error: None,
            data,
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(msg.into()),
            data: Value::Null,
        }
    }

    pub fn to_json_line(&self) -> anyhow::Result<String> {
        let s = serde_json::to_string(self)?;
        Ok(s + "\n")
    }
}
