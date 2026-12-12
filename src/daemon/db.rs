use anyhow::{Context, Result};
use rusqlite::Connection;
use std::collections::HashMap;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::crypto::sqlcipher;

/// 微信的加密数据库：每次查询都用 SQLCipher 只读打开原文件，不在磁盘上留解密副本。
pub struct Db {
    db_dir: PathBuf,
    /// rel_key -> enc_key(hex)
    all_keys: HashMap<String, String>,
    /// 密钥已失效、打开时被跳过的消息分片；wx init 后 daemon 会重启，这里随之清空
    stale: Mutex<BTreeSet<String>>,
}

impl Db {
    pub fn new(db_dir: PathBuf, all_keys: HashMap<String, String>) -> Self {
        Db { db_dir, all_keys, stale: Mutex::default() }
    }

    /// 数据库根目录（即 `<wxchat_base>/db_storage`）。
    /// 上层（attachment resolver）需要 `db_dir.parent()` 来定位 `msg/attach/...` 解密图片。
    pub fn db_dir(&self) -> &Path {
        &self.db_dir
    }

    /// 加密源路径（`db_storage/...`）。
    pub fn source_path(&self, rel_key: &str) -> PathBuf {
        self.db_dir.join(
            rel_key
                .replace('\\', std::path::MAIN_SEPARATOR_STR)
                .replace('/', std::path::MAIN_SEPARATOR_STR),
        )
    }

    /// 加密源（主库, WAL）的 mtime，用来判断内容有没有变。
    pub fn source_stamp(&self, rel_key: &str) -> (u64, u64) {
        let path = self.source_path(rel_key);
        let mut wal = path.clone().into_os_string();
        wal.push("-wal");
        (mtime_nanos(&path), mtime_nanos(Path::new(&wal)))
    }

    /// 有密钥的数据库
    pub fn rel_keys(&self) -> impl Iterator<Item = &String> {
        self.all_keys.keys()
    }

    pub fn key_hex(&self, rel_key: &str) -> Option<String> {
        self.all_keys.get(rel_key).cloned()
    }

    /// 打开查询用连接；没有密钥或文件不存在时返回 None。
    /// 消息分片的密钥失效时也返回 None（记下来，结果里提醒），别的分片照常查；
    /// 其他库的密钥失效直接报错。
    pub fn open(&self, rel_key: &str) -> Result<Option<Connection>> {
        let Some(key_hex) = self.key_hex(rel_key) else {
            return Ok(None);
        };
        let src = self.source_path(rel_key);
        if !src.exists() {
            return Ok(None);
        }
        match sqlcipher::open_encrypted_readonly(&src, &key_hex) {
            Ok(conn) => Ok(Some(conn)),
            Err(e) if sqlcipher::is_wrong_key(&e) => {
                use super::meta::{is_shard_key, BIZ_SHARD, MESSAGE_SHARD};
                if is_shard_key(rel_key, MESSAGE_SHARD) || is_shard_key(rel_key, BIZ_SHARD) {
                    self.stale.lock().unwrap().insert(rel_key.replace('\\', "/"));
                    return Ok(None);
                }
                Err(e.context(format!(
                    "{} 的密钥已失效，请运行 {}",
                    rel_key,
                    crate::config::RECOMMENDED_KEY_EXTRACT_HINT
                )))
            }
            Err(e) => Err(e),
        }
    }

    /// 密钥已失效、被跳过的消息分片
    pub fn stale_keys(&self) -> Vec<String> {
        self.stale.lock().unwrap().iter().cloned().collect()
    }

    /// 同 `open`，打不开就报错。
    pub fn open_required(&self, rel_key: &str) -> Result<Connection> {
        self.open(rel_key)?
            .with_context(|| format!("无法打开 {}（没有密钥或文件不存在）", rel_key))
    }
}

fn mtime_nanos(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|t| {
            t.duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64
        })
        .unwrap_or(0)
}
