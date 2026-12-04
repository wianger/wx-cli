use anyhow::{Context, Result};
use rusqlite::Connection;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use crate::crypto::sqlcipher;

/// 微信的加密数据库：每次查询都用 SQLCipher 只读打开原文件，不在磁盘上留解密副本。
pub struct Db {
    db_dir: PathBuf,
    /// rel_key -> enc_key(hex)。`RwLock` 以便 `ReloadConfig` 热更新密钥。
    all_keys: RwLock<HashMap<String, String>>,
}

impl Db {
    pub fn new(db_dir: PathBuf, all_keys: HashMap<String, String>) -> Self {
        Db {
            db_dir,
            all_keys: RwLock::new(all_keys),
        }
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

    pub fn key_hex(&self, rel_key: &str) -> Option<String> {
        self.all_keys
            .read()
            .ok()
            .and_then(|g| g.get(rel_key).cloned())
    }

    /// 热替换密钥映射（`ReloadConfig` / `wx key set`）。
    pub fn replace_keys(&self, new_keys: HashMap<String, String>) {
        if let Ok(mut g) = self.all_keys.write() {
            *g = new_keys;
        }
    }

    /// 打开查询用连接；没有密钥或文件不存在时返回 None。
    pub async fn open(&self, rel_key: &str) -> Result<Option<Connection>> {
        let Some(key_hex) = self.key_hex(rel_key) else {
            return Ok(None);
        };
        let src = self.source_path(rel_key);
        if !src.exists() {
            return Ok(None);
        }
        tokio::task::spawn_blocking(move || sqlcipher::open_encrypted_readonly(&src, &key_hex))
            .await
            .context("打开数据库的任务失败")?
            .map(Some)
    }

    /// 同 `open`，打不开就报错。
    pub async fn open_required(&self, rel_key: &str) -> Result<Connection> {
        self.open(rel_key)
            .await?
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
