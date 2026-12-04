//! 微信随时可能新建消息分片；没有密钥的分片查不到，要提醒用户。

use std::path::Path;

/// 有分片没密钥时的提醒
pub fn missing_keys_warning(db_dir: &Path, known: &[String]) -> Option<String> {
    let unknown = discover_unknown_shards(db_dir, known);
    (!unknown.is_empty()).then(|| {
        format!(
            "{} 没有密钥，结果可能不完整；请运行 {}",
            unknown.join("、"),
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
pub fn discover_unknown_shards(db_dir: &Path, known: &[String]) -> Vec<String> {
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
        if !is_message_shard(name_str) {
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

fn is_message_shard(file_name: &str) -> bool {
    if !file_name.starts_with("message_") || !file_name.ends_with(".db") {
        return false;
    }
    if file_name.contains("_fts") || file_name.contains("_resource") {
        return false;
    }
    let stem = &file_name["message_".len()..file_name.len() - ".db".len()];
    !stem.is_empty() && stem.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_message_shard_accepts_normal_shards() {
        assert!(is_message_shard("message_0.db"));
        assert!(is_message_shard("message_12.db"));
    }

    #[test]
    fn is_message_shard_rejects_fts_and_resource() {
        assert!(!is_message_shard("message_0_fts.db"));
        assert!(!is_message_shard("message_fts.db"));
        assert!(!is_message_shard("message_0_resource.db"));
        assert!(!is_message_shard("message_resource.db"));
    }

    #[test]
    fn is_message_shard_rejects_non_digits() {
        assert!(!is_message_shard("message_a.db"));
        assert!(!is_message_shard("message_.db"));
        assert!(!is_message_shard("session.db"));
        assert!(!is_message_shard("message_0.db.bak"));
    }

    #[test]
    fn discover_unknown_shards_finds_disk_only_shards() {
        let dir = tempdir();
        let msg_dir = dir.join("message");
        std::fs::create_dir_all(&msg_dir).unwrap();
        for f in [
            "message_0.db",
            "message_1.db",
            "message_2.db",
            "message_0_fts.db",
        ] {
            std::fs::write(msg_dir.join(f), b"").unwrap();
        }
        let known = vec![
            "message/message_0.db".to_string(),
            "message/message_1.db".to_string(),
        ];
        let unknown = discover_unknown_shards(&dir, &known);
        assert_eq!(unknown, vec!["message/message_2.db".to_string()]);
    }

    #[test]
    fn discover_unknown_shards_normalizes_backslash_in_known_keys() {
        let dir = tempdir();
        let msg_dir = dir.join("message");
        std::fs::create_dir_all(&msg_dir).unwrap();
        std::fs::write(msg_dir.join("message_0.db"), b"").unwrap();

        let known = vec!["message\\message_0.db".to_string()];
        assert!(discover_unknown_shards(&dir, &known).is_empty());
    }

    #[test]
    fn discover_unknown_shards_returns_empty_when_message_dir_missing() {
        let dir = tempdir();
        assert!(discover_unknown_shards(&dir, &[]).is_empty());
    }

    fn tempdir() -> std::path::PathBuf {
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!("wx-cli-meta-test-{}-{}", pid, nanos));
        std::fs::create_dir_all(&p).unwrap();
        p
    }
}
