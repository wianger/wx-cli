use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::UI::Shell::{FOLDERID_Documents, FOLDERID_Profile};

/// 缺密钥或密钥失效时让用户做的事
pub const RECOMMENDED_KEY_EXTRACT_HINT: &str = "wx init（要先登录微信、打开相关聊天，并在管理员身份的 PowerShell 里运行）";

const NOT_INITIALIZED: &str = "还没有初始化：请先登录微信，用管理员身份打开 PowerShell 运行 wx init";

/// config.json 里的微信数据目录（`.../db_storage`）
pub fn load_db_dir() -> Result<PathBuf> {
    let config_path = config_path();
    anyhow::ensure!(config_path.exists(), NOT_INITIALIZED);
    let content = std::fs::read_to_string(&config_path)
        .with_context(|| format!("读取 config.json 失败: {}", config_path.display()))?;
    let raw: serde_json::Value =
        serde_json::from_str(&content).with_context(|| "config.json 格式错误")?;
    raw.get("db_dir").and_then(|v| v.as_str()).map(PathBuf::from).context(NOT_INITIALIZED)
}

pub fn config_path() -> PathBuf {
    cli_dir().join("config.json")
}

pub fn keys_path() -> PathBuf {
    cli_dir().join("all_keys.json")
}

pub fn cli_dir() -> PathBuf {
    known_folder(&FOLDERID_Profile).unwrap_or_default().join(".wx-cli")
}

/// 读取 all_keys.json：数据库相对路径 -> 密钥（hex）
pub fn load_keys(path: &Path) -> Result<HashMap<String, String>> {
    #[derive(Deserialize)]
    struct Entry {
        enc_key: String,
    }
    anyhow::ensure!(path.exists(), NOT_INITIALIZED);
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("读取密钥文件失败: {}", path.display()))?;
    let entries: HashMap<String, Entry> = serde_json::from_str(&content)
        .with_context(|| format!("密钥文件格式错误: {}", path.display()))?;
    Ok(entries.into_iter().map(|(db, e)| (db, e.enc_key)).collect())
}

/// 递归查找目录下所有 .db 文件的最新 mtime
fn latest_db_mtime(dir: &Path) -> Option<SystemTime> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                Some(latest_db_mtime(&path).unwrap_or(UNIX_EPOCH))
            } else if path.extension().and_then(|s| s.to_str()) == Some("db") {
                Some(entry.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH))
            } else {
                None
            }
        })
        .max()
}

/// 自动检测微信 db_storage 目录：数据根目录记在 `%APPDATA%\Tencent\xwechat\config\*.ini`，
/// 多个账号时选数据库最近有改动的那个
pub fn auto_detect_db_dir() -> Option<PathBuf> {
    let config_dir = PathBuf::from(std::env::var("APPDATA").ok()?).join("Tencent/xwechat/config");
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(&config_dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "ini"))
        .filter_map(|path| resolve_windows_data_root(std::fs::read_to_string(&path).ok()?.trim()))
        .filter(|root| root.is_dir())
        .filter_map(|root| std::fs::read_dir(root.join("xwechat_files")).ok())
        .flat_map(|entries| entries.flatten().map(|entry| entry.path().join("db_storage")))
        .filter(|storage| storage.is_dir())
        .collect();
    // 稳定排序，mtime 相同时取遍历顺序里靠后的
    candidates.sort_by_key(|p| latest_db_mtime(p).unwrap_or(UNIX_EPOCH));
    candidates.pop()
}

/// ini 里的数据根目录：一般是绝对路径；`MyDocument:`（可带结尾斜杠）表示“文档”目录，
/// 按系统里的实际位置取（用户可能把文档挪到了别的盘）
fn resolve_windows_data_root(content: &str) -> Option<PathBuf> {
    let trimmed = content.trim();
    let stripped = trimmed.strip_suffix(['\\', '/']).unwrap_or(trimmed);
    if stripped.eq_ignore_ascii_case("MyDocument:") {
        return known_folder(&FOLDERID_Documents);
    }
    Some(PathBuf::from(trimmed))
}

/// 用户目录、文档目录等（会跟着用户在系统里改过的位置走）
fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};

    // SAFETY: 成功时返回以 0 结尾的宽字符串，由调用方用 CoTaskMemFree 释放
    unsafe {
        let mut pwstr = std::ptr::null_mut();
        let ok = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT as _, std::ptr::null_mut(), &mut pwstr) >= 0;
        if pwstr.is_null() {
            return None;
        }
        let len = (0..).take_while(|&i| *pwstr.add(i) != 0).count();
        let path = PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(pwstr, len)));
        CoTaskMemFree(pwstr.cast());
        (ok && !path.as_os_str().is_empty()).then_some(path)
    }
}

#[cfg(test)]
mod tests {
    use super::{known_folder, resolve_windows_data_root, FOLDERID_Documents};
    use std::path::PathBuf;

    #[test]
    fn resolve_windows_data_root_passes_through_absolute_path() {
        let p = resolve_windows_data_root("D:\\WeChatFiles").unwrap();
        assert_eq!(p, PathBuf::from("D:\\WeChatFiles"));
    }

    #[test]
    fn resolve_windows_data_root_recognises_mydocument_keyword() {
        // Should match the keyword exactly (case-insensitive, with or without trailing slash)
        // and resolve to a non-empty Documents path via SHGetKnownFolderPath.
        let docs = known_folder(&FOLDERID_Documents).expect("Documents known folder must resolve");
        for keyword in ["MyDocument:", "mydocument:", "MyDocument:\\", "MyDocument:/"] {
            let resolved = resolve_windows_data_root(keyword)
                .unwrap_or_else(|| panic!("keyword {keyword:?} should resolve"));
            assert_eq!(resolved, docs, "keyword {keyword:?}");
        }
    }
}
