//! 读微信数据库：每条命令自己打开数据库、读联系人，查完就退出。

pub mod db;
pub mod files;
pub mod meta;
pub mod new_messages;
pub mod query;

use anyhow::Result;
use serde_json::Value;

use crate::config;
use new_messages::Progress;

/// 一次查询
pub enum Request {
    Sessions {
        limit: usize,
        unread: bool,
        /// 会话类型（见 chat_type_of），空表示全部
        filter: Vec<String>,
    },
    History {
        /// None 表示所有聊天
        chat: Option<String>,
        limit: usize,
        since: Option<i64>,
        until: Option<i64>,
        msg_type: Option<i64>,
    },
    Search {
        keyword: String,
        chats: Option<Vec<String>>,
        limit: usize,
        since: Option<i64>,
        until: Option<i64>,
        msg_type: Option<i64>,
    },
    Contacts {
        query: Option<String>,
        limit: usize,
    },
    Members {
        chat: String,
    },
    NewMessages {
        /// 上次返回的进度；None 表示第一次
        progress: Option<Progress>,
        limit: usize,
    },
    Favorites {
        limit: usize,
        /// 类型过滤：1=文本,2=图片,4=视频,5=文章,8=文件,14=聊天记录,18=笔记
        fav_type: Option<i64>,
        /// 内容关键词搜索
        query: Option<String>,
    },
    /// 公众号文章推送（biz_message_*.db 分片）
    BizArticles {
        limit: usize,
        /// 公众号名称过滤（模糊匹配 display name，None = 全部）
        account: Option<String>,
        since: Option<i64>,
        until: Option<i64>,
        /// 只看有未读消息的公众号，每个公众号取最新 1 篇
        unread: bool,
    },
    /// 朋友圈
    Sns {
        /// 正文里的关键词
        keyword: Option<String>,
        /// 只看某个人
        user: Option<String>,
        /// 看点赞和评论通知，而不是帖子
        notifications: bool,
        limit: usize,
        since: Option<i64>,
        until: Option<i64>,
    },
    /// 解密单个附件，写到 `output`
    Extract {
        attachment_id: String,
        output: String,
        overwrite: bool,
    },
}

/// 密钥里属于某一类分片（`meta::MESSAGE_SHARD` / `meta::BIZ_SHARD`）的数据库
fn shard_keys(db: &db::Db, prefix: &str) -> Vec<String> {
    let mut keys: Vec<String> = db.rel_keys().filter(|k| meta::is_shard_key(k, prefix)).cloned().collect();
    keys.sort();
    keys
}

/// 执行一次查询，返回要显示的数据
pub fn run(req: Request) -> Result<Value> {
    use Request::*;

    let cfg = config::load_config()?;
    let db = db::Db::new(cfg.db_dir.clone(), config::load_keys(&cfg.keys_file)?);
    // 导出附件用不到联系人，不用读
    if let Extract { attachment_id, output, overwrite } = req {
        return crate::attachment::extract(&db, &attachment_id, &output, overwrite);
    }
    let mut names = query::load_names(&db).unwrap_or_else(|e| {
        eprintln!("[wx] 加载联系人失败，结果里只显示 username: {e:#}");
        query::Names::default()
    });
    names.msg_db_keys = shard_keys(&db, meta::MESSAGE_SHARD);
    names.biz_msg_db_keys = shard_keys(&db, meta::BIZ_SHARD);

    // 缺哪一类分片的密钥会让这次的结果不完整
    let shards = match &req {
        Sessions { .. } | History { .. } | Search { .. } | NewMessages { .. } => Some(meta::MESSAGE_SHARD),
        BizArticles { .. } => Some(meta::BIZ_SHARD),
        _ => None,
    };

    let mut data = match req {
        Sessions { limit, unread, filter } => query::q_sessions(&db, &names, limit, unread, &filter),
        History { chat, limit, since, until, msg_type } => {
            query::q_history(&db, &names, chat.as_deref(), limit, since, until, msg_type)
        }
        Search { keyword, chats, limit, since, until, msg_type } => {
            query::q_search(&db, &names, &keyword, chats, limit, since, until, msg_type)
        }
        Contacts { query, limit } => query::q_contacts(&names, query.as_deref(), limit),
        Members { chat } => query::q_members(&db, &names, &chat),
        NewMessages { progress, limit } => new_messages::new_messages(&db, &names, progress, limit),
        Favorites { limit, fav_type, query } => query::q_favorites(&db, &names, limit, fav_type, query),
        BizArticles { limit, account, since, until, unread } => {
            query::q_biz_articles(&db, &names, limit, account, since, until, unread)
        }
        Sns { keyword, user, notifications, limit, since, until } => {
            if notifications {
                query::q_sns_notifications(&db, &names, limit, since, until)
            } else {
                let (keyword, user) = (keyword.as_deref(), user.as_deref());
                query::q_sns_feed(&db, &names, keyword, limit, since, until, user)
            }
        }
        Extract { .. } => unreachable!("上面已经处理"),
    }?;

    if let Some(account_dir) = db.db_dir().parent() {
        let (file_dir, video_dir) = (account_dir.join("msg").join("file"), account_dir.join("msg").join("video"));
        for key in ["messages", "results"] {
            if let Some(messages) = data.get_mut(key).and_then(|v| v.as_array_mut()) {
                files::locate(messages, &file_dir);
                files::locate_videos(messages, &video_dir, || db.open("message/message_resource.db").ok()?);
            }
        }
    }
    let missing = shards.and_then(|prefix| {
        let known = if prefix == meta::BIZ_SHARD { &names.biz_msg_db_keys } else { &names.msg_db_keys };
        meta::missing_keys_warning(db.db_dir(), known, &db.stale_keys(), prefix)
    });
    if let (Some(missing), Some(obj)) = (missing, data.as_object_mut()) {
        let warning = obj.entry("warning").or_insert_with(|| "".into());
        *warning = format!("{}；{}", missing, warning.as_str().unwrap_or(""))
            .trim_end_matches('；')
            .into();
    }
    Ok(data)
}
