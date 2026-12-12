//! 用 SQLCipher 只读打开微信的加密数据库，不在磁盘上留解密副本。
//!
//! 密钥是 32 字节的 raw key，用 SQLCipher 的 `x'<64hex>'` 写法（跳过 PBKDF2）。
//! 打开后读一次表结构：密钥不对就是这一步报错，wx init 也靠它判断候选密钥对不对。

use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

/// 用 32-byte hex 密钥只读打开加密 DB。
///
/// 成功后会探测 `sqlite_master` 校验密钥正确。
pub fn open_encrypted_readonly(path: &Path, key_hex: &str) -> Result<Connection> {
    if key_hex.len() != 64 || !key_hex.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("SQLCipher key 必须是 64 位 hex，实际 len={}", key_hex.len());
    }
    if !path.exists() {
        bail!("数据库不存在: {}", path.display());
    }

    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("打开加密 DB 失败: {}", path.display()))?;

    // 密钥不对时 SQLCipher 默认会往错误输出打日志；wx init 要逐个试候选密钥，关掉
    let _ = conn.execute_batch("PRAGMA cipher_log_level = NONE");
    // 原始密钥 x'<hex>'（跳过 PBKDF2）；salt 由 SQLCipher 从文件头读取。上面已确认全是 hex，拼进来是安全的
    conn.pragma_update(None, "key", format!("x'{}'", key_hex.to_lowercase()))?;
    // 密钥不对时第一次读才会报错
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0))
        .with_context(|| format!("SQLCipher 密钥不匹配: {}", path.display()))?;
    let _ = conn.execute_batch("PRAGMA query_only = ON");
    Ok(conn)
}

/// 密钥不对（SQLCipher 报 “file is not a database”）
pub fn is_wrong_key(err: &anyhow::Error) -> bool {
    err.chain().any(|e| {
        matches!(
            e.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::SqliteFailure(f, _)) if f.code == rusqlite::ErrorCode::NotADatabase
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_key_len() {
        let err = open_encrypted_readonly(Path::new("/nonexistent"), "abcd").unwrap_err();
        assert!(err.to_string().contains("64"));
    }
}
