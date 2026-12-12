//! 微信随时可能新建消息分片和公众号分片；没有密钥的分片查不到，要提醒用户。

use std::path::Path;

/// 聊天消息分片 `message_N.db`
pub const MESSAGE_SHARD: &str = "message_";
/// 公众号分片 `biz_message_N.db`
pub const BIZ_SHARD: &str = "biz_message_";

/// 有分片没密钥、或密钥已失效（打开时被跳过）时的提醒；`prefix` 是分片文件名的开头
pub fn missing_keys_warning(
    db_dir: &Path,
    known: &[String],
    stale: &[String],
    prefix: &str,
) -> Option<String> {
    let unknown = discover_unknown_shards(db_dir, known, prefix);
    let stale: Vec<&str> =
        stale.iter().map(String::as_str).filter(|k| is_shard_key(k, prefix)).collect();
    let mut parts = Vec::new();
    if !unknown.is_empty() {
        parts.push(format!("{} 没有密钥", unknown.join("、")));
    }
    if !stale.is_empty() {
        parts.push(format!("{} 的密钥已失效，已跳过", stale.join("、")));
    }
    (!parts.is_empty()).then(|| {
        format!(
            "{}，结果可能不完整；请运行 {}",
            parts.join("；"),
            crate::config::RECOMMENDED_KEY_EXTRACT_HINT
        )
    })
}

/// 扫描 `<db_dir>/message/` 下真实存在的 `message_*.db`，diff 出 daemon 当前没有 key
/// 的未知分片。
///
/// 契约：
/// - 返回值一律是 `/` 分隔的 rel_key（如 `message/message_3.db`），与 `all_keys.json` 对齐
/// - 结果按字典序排序，方便测试和 CLI 稳定显示
/// - 排除 `_fts*` / `_resource*`，因为它们是索引/附件库，不属于消息分片真相
pub fn discover_unknown_shards(db_dir: &Path, known: &[String], prefix: &str) -> Vec<String> {
    let known_set: std::collections::HashSet<String> =
        known.iter().map(|k| k.replace('\\', "/")).collect();

    let msg_dir = db_dir.join("message");
    let entries = match std::fs::read_dir(&msg_dir) {
        Ok(it) => it,
        Err(_) => return Vec::new(),
    };

    let mut unknown: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !is_shard(name_str, prefix) {
            continue;
        }
        let rel = format!("message/{}", name_str);
        if !known_set.contains(&rel) {
            unknown.push(rel);
        }
    }
    unknown.sort();
    unknown
}

/// 密钥里的 `message/<文件名>`（Windows 上可能是反斜杠）是不是这一类分片
pub fn is_shard_key(rel_key: &str, prefix: &str) -> bool {
    rel_key
        .replace('\\', "/")
        .strip_prefix("message/")
        .is_some_and(|name| is_shard(name, prefix))
}

fn is_shard(file_name: &str, prefix: &str) -> bool {
    file_name
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(".db"))
        .is_some_and(|stem| !stem.is_empty() && stem.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_message_shard_accepts_normal_shards() {
        assert!(is_shard("message_0.db", MESSAGE_SHARD));
        assert!(is_shard("message_12.db", MESSAGE_SHARD));
    }

    #[test]
    fn is_message_shard_rejects_fts_and_resource() {
        assert!(!is_shard("message_0_fts.db", MESSAGE_SHARD));
        assert!(!is_shard("message_fts.db", MESSAGE_SHARD));
        assert!(!is_shard("message_0_resource.db", MESSAGE_SHARD));
        assert!(!is_shard("message_resource.db", MESSAGE_SHARD));
    }

    #[test]
    fn is_message_shard_rejects_non_digits() {
        assert!(!is_shard("message_a.db", MESSAGE_SHARD));
        assert!(!is_shard("message_.db", MESSAGE_SHARD));
        assert!(!is_shard("session.db", MESSAGE_SHARD));
        assert!(!is_shard("message_0.db.bak", MESSAGE_SHARD));
    }

    #[test]
    fn shard_key_filter_matches_only_its_kind() {
        assert!(is_shard_key("message/message_0.db", MESSAGE_SHARD));
        assert!(is_shard_key("message\\message_12.db", MESSAGE_SHARD));
        assert!(!is_shard_key("message/biz_message_0.db", MESSAGE_SHARD));
        assert!(!is_shard_key("message/message_0.db-wal", MESSAGE_SHARD));
        assert!(!is_shard_key("message/message_0_fts.db", MESSAGE_SHARD));
        assert!(!is_shard_key("message/message_0_resource.db", MESSAGE_SHARD));
        assert!(!is_shard_key("message_0.db", MESSAGE_SHARD));
        assert!(is_shard_key("message/biz_message_0.db", BIZ_SHARD));
        assert!(is_shard_key("message\\biz_message_3.db", BIZ_SHARD));
        assert!(!is_shard_key("message/message_0.db", BIZ_SHARD));
        assert!(!is_shard_key("message/biz_message_0_fts.db", BIZ_SHARD));
    }

    #[test]
    fn discover_unknown_shards_finds_disk_only_shards() {
        let dir = crate::test_dir::TempDir::new("meta");
        let msg_dir = dir.join("message");
        std::fs::create_dir_all(&msg_dir).unwrap();
        for f in [
            "message_0.db",
            "message_1.db",
            "message_2.db",
            "message_0_fts.db",
            "biz_message_0.db",
            "biz_message_1.db",
        ] {
            std::fs::write(msg_dir.join(f), b"").unwrap();
        }
        let known = vec![
            "message/message_0.db".to_string(),
            "message/message_1.db".to_string(),
        ];
        let unknown = discover_unknown_shards(&dir, &known, MESSAGE_SHARD);
        assert_eq!(unknown, vec!["message/message_2.db".to_string()]);
        let known_biz = vec!["message/biz_message_0.db".to_string()];
        let unknown_biz = discover_unknown_shards(&dir, &known_biz, BIZ_SHARD);
        assert_eq!(unknown_biz, vec!["message/biz_message_1.db".to_string()]);
    }

    #[test]
    fn discover_unknown_shards_normalizes_backslash_in_known_keys() {
        let dir = crate::test_dir::TempDir::new("meta");
        let msg_dir = dir.join("message");
        std::fs::create_dir_all(&msg_dir).unwrap();
        std::fs::write(msg_dir.join("message_0.db"), b"").unwrap();

        let known = vec!["message\\message_0.db".to_string()];
        assert!(discover_unknown_shards(&dir, &known, MESSAGE_SHARD).is_empty());
    }

    #[test]
    fn discover_unknown_shards_returns_empty_when_message_dir_missing() {
        let dir = crate::test_dir::TempDir::new("meta");
        assert!(discover_unknown_shards(&dir, &[], MESSAGE_SHARD).is_empty());
    }

    #[test]
    fn warning_lists_stale_shards_of_this_kind() {
        let dir = std::path::Path::new("/nonexistent");
        let stale = ["message/message_1.db".to_string(), "message/biz_message_0.db".to_string()];
        let w = missing_keys_warning(dir, &[], &stale, MESSAGE_SHARD).unwrap();
        assert!(w.contains("message/message_1.db 的密钥已失效") && !w.contains("biz"));
        assert!(missing_keys_warning(dir, &[], &[], MESSAGE_SHARD).is_none());
    }
}
