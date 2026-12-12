use anyhow::{bail, Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};

use crate::config;
use crate::scanner::{self, KeyEntry};

/// 磁盘上还有哪些加密库没有密钥
fn report_missing(db_dir: &Path, entries: &[KeyEntry]) {
    let missing = scanner::list_missing_encrypted_dbs(db_dir, entries);
    if missing.is_empty() {
        return;
    }
    let critical = missing.iter().filter(|m| scanner::is_critical_missing_db(&m.rel)).count();
    eprintln!(
        "[wx] 警告：仍有 {} 个加密 DB 没有密钥（其中 {} 个影响聊天完整性）：",
        missing.len(),
        critical
    );
    for m in missing.iter().take(12) {
        let tag = if scanner::is_critical_missing_db(&m.rel) { " [关键]" } else { "" };
        eprintln!("  - {} ({}){}", m.rel, scanner::format_db_size(m.size), tag);
    }
    if missing.len() > 12 {
        eprintln!("  … 另有 {} 个", missing.len() - 12);
    }
    if critical > 0 {
        eprintln!(
            "补齐关键分片：先在微信里打开相关聊天、往上翻一翻历史，再运行 wx init"
        );
    }
}

pub fn cmd_init() -> Result<()> {
    let config_path = config::config_path();
    // 已有的 config.json；保存时保留其中别的设置
    let mut cfg: serde_json::Map<String, serde_json::Value> = std::fs::read_to_string(&config_path)
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default();
    let configured = cfg.get("db_dir").and_then(|v| v.as_str()).filter(|dir| !dir.is_empty());

    // Step 1: 解析 db_dir —— 已有有效配置时优先沿用，避免多账号下 auto-detect 切错库。
    let db_dir = resolve_db_dir(configured.map(PathBuf::from))?;
    eprintln!("数据目录: {}", db_dir.display());

    // 读取已有密钥（仍有效的保留，这次没扫到也不会丢）
    let keys_file_path = config::keys_path();
    let existing_entries = load_existing_entries(&keys_file_path, &db_dir).unwrap_or_default();
    if !existing_entries.is_empty() {
        eprintln!(
            "已有 {} 个仍可解密的密钥，将与新扫描结果合并",
            existing_entries.len()
        );
    }

    // Step 2: 扫描密钥
    eprintln!("扫描加密密钥…");
    let scanned = scanner::scan_keys(&db_dir)?;
    // 这次没扫到、但原来仍有效的密钥保留
    let entries = scanner::merge_key_entries(&scanned, &existing_entries);

    if entries.is_empty() {
        bail!(
            "没有任何候选 key 能解密所选数据目录中的数据库，已保留现有配置和 key 文件。\n\
             当前数据目录: {}\n\
             如果本机登录过多个微信账号，请确认该目录属于当前正在运行的账号；\
             退出其他账号并让当前账号产生一条新消息后，再运行 wx init。",
            db_dir.display()
        );
    }

    // 确保父目录存在（如 ~/.wx-cli/），必须在任何写入之前
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建目录失败: {}", parent.display()))?;
    }

    // Step 3: 保存 all_keys.json（合并后的完整集合）
    let mut keys_json = serde_json::Map::new();
    for entry in &entries {
        keys_json.insert(
            entry.db_name.clone(),
            json!({
                "enc_key": entry.enc_key,
            }),
        );
    }
    std::fs::write(&keys_file_path, serde_json::to_string_pretty(&keys_json)?)
        .context("写入 all_keys.json 失败")?;
    println!(
        "成功保存 {} 个数据库密钥（本次新匹配 {}）",
        entries.len(),
        scanned.len()
    );
    println!("密钥已保存: {}", keys_file_path.display());

    report_missing(&db_dir, &entries);

    // Step 4: 保存 config.json
    cfg.insert("db_dir".into(), json!(db_dir.to_string_lossy()));

    std::fs::write(&config_path, serde_json::to_string_pretty(&cfg)?)
        .context("写入 config.json 失败")?;
    println!("配置已保存: {}", config_path.display());
    println!("初始化完成，可以使用 wx sessions / wx history 等命令了");
    Ok(())
}

/// 优先使用 config 里已配置且仍存在的 `db_dir`；否则再 auto-detect。
///
/// 多账号场景下，`auto_detect` 按 mtime 选最新目录可能切到闲置号，
/// 导致已有密钥全部校验失败、用户误以为密钥丢了。
fn resolve_db_dir(configured: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = configured {
        if p.is_dir() {
            // 若磁盘上另有更新的账号目录，仅提示，不擅自切换
            if let Some(detected) = config::auto_detect_db_dir() {
                if detected != p {
                    eprintln!(
                        "[wx] 提示：检测到更新的微信数据目录 {}，\n\
                         当前仍使用已配置的 {}。\n\
                         若要切换账号，请编辑 config.json 的 db_dir 后重新 init。",
                        detected.display(),
                        p.display()
                    );
                }
            }
            return Ok(p);
        }
    }
    eprintln!("检测微信数据目录...");
    config::auto_detect_db_dir()
        .context("未能自动检测到微信数据目录\n请手动编辑 config.json 中的 db_dir 字段")
}

/// 加载已有 all_keys.json，并丢弃无法再解密对应 DB 的条目。
fn load_existing_entries(keys_path: &Path, db_dir: &Path) -> Result<Vec<KeyEntry>> {
    let mut out = Vec::new();
    for (db_name, enc_key) in config::load_keys(keys_path)? {
        let db_path = db_dir.join(&db_name);
        let Some(key) = scanner::decode_key_hex(&enc_key) else {
            continue;
        };
        if db_path.exists() && crate::crypto::validate_raw_key_for_db(&db_path, &key) {
            out.push(KeyEntry { db_name, enc_key });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 重新 init 时：仍能解开的旧密钥保留，解不开或文件已不在的丢掉；新扫到的优先。
    #[test]
    fn keeps_valid_old_keys_and_merges_new_ones() {
        let dir = crate::test_dir::TempDir::new("init");
        let (good, other) = ("11".repeat(32), "22".repeat(32));
        let db_dir = dir.join("db");
        for (rel, key) in [("message/message_0.db", &good), ("session/session.db", &other)] {
            let path = db_dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(&format!("PRAGMA key = \"x'{key}'\"; CREATE TABLE t(x);")).unwrap();
        }
        let keys = dir.join("all_keys.json");
        let entry = |key: &str| json!({ "enc_key": key });
        let old = json!({
            "message/message_0.db": entry(&good),
            "session/session.db": entry(&good),     // 密钥不对
            "contact/contact.db": entry(&good),     // 文件不在
        });
        std::fs::write(&keys, old.to_string()).unwrap();

        let existing = load_existing_entries(&keys, &db_dir).unwrap();
        let names: Vec<_> = existing.iter().map(|e| e.db_name.as_str()).collect();
        assert_eq!(names, ["message/message_0.db"]);

        let scanned = [KeyEntry { db_name: "session/session.db".into(), enc_key: other.clone() }];
        let merged = scanner::merge_key_entries(&scanned, &existing);
        let merged: Vec<_> = merged.iter().map(|e| (e.db_name.as_str(), e.enc_key.as_str())).collect();
        assert_eq!(merged, [("message/message_0.db", good.as_str()), ("session/session.db", other.as_str())]);
    }
}
