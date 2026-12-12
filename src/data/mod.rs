//! 读微信数据库：每条命令自己打开数据库、读联系人，查完就退出。

pub mod db;
pub mod files;
pub mod meta;
pub mod new_messages;
pub mod query;

use anyhow::Result;
use serde_json::Value;

use crate::config;

/// 密钥里属于某一类分片（`meta::MESSAGE_SHARD` / `meta::BIZ_SHARD`）的数据库
fn shard_keys(db: &db::Db, prefix: &str) -> Vec<String> {
    let mut keys: Vec<String> = db.rel_keys().filter(|k| meta::is_shard_key(k, prefix)).cloned().collect();
    keys.sort();
    keys
}

/// 打开数据库（不读联系人）
pub fn open() -> Result<db::Db> {
    let cfg = config::load_config()?;
    Ok(db::Db::new(cfg.db_dir.clone(), config::load_keys(&cfg.keys_file)?))
}

/// 打开数据库、读联系人，执行 `query`，再补上本地文件路径和缺密钥的提醒。
/// `shards` 是这个查询要读的那一类分片（缺密钥时结果不完整），不读分片时为 None。
pub fn run(shards: Option<&str>, query: impl FnOnce(&db::Db, &query::Names) -> Result<Value>) -> Result<Value> {
    let db = open()?;
    let mut names = query::load_names(&db).unwrap_or_else(|e| {
        eprintln!("[wx] 加载联系人失败，结果里只显示 username: {e:#}");
        query::Names::default()
    });
    names.msg_db_keys = shard_keys(&db, meta::MESSAGE_SHARD);
    names.biz_msg_db_keys = shard_keys(&db, meta::BIZ_SHARD);
    let mut data = query(&db, &names)?;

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
