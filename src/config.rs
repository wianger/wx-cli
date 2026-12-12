use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use windows_sys::Win32::UI::Shell::{FOLDERID_Documents, FOLDERID_Profile};

/// 缺密钥或密钥失效时让用户做的事
pub const RECOMMENDED_KEY_EXTRACT_HINT: &str = "wx init（先登录微信，并打开相关聊天）";

const NOT_INITIALIZED: &str = "还没有初始化：请先登录微信，用管理员身份打开 PowerShell 运行 wx init";

#[derive(Debug, Clone)]
pub struct Config {
    pub db_dir: PathBuf,
    pub keys_file: PathBuf,
}

/// 读取 ~/.wx-cli/config.json；密钥在同一目录的 all_keys.json
pub fn load_config() -> Result<Config> {
    let config_path = config_path();
    anyhow::ensure!(config_path.exists(), NOT_INITIALIZED);
    let content = std::fs::read_to_string(&config_path)
        .with_context(|| format!("读取 config.json 失败: {}", config_path.display()))?;
    let raw: serde_json::Value =
        serde_json::from_str(&content).with_context(|| "config.json 格式错误")?;
    let db_dir = raw
        .get("db_dir")
        .and_then(|v| v.as_str())
        .map(PathBuf::from)
        .context(NOT_INITIALIZED)?;
    Ok(Config {
        db_dir,
        keys_file: keys_path(),
    })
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

/// 递归查找 db_storage 目录下所有 .db 文件的最新 mtime
fn latest_db_mtime(dir: &Path) -> Option<std::time::SystemTime> {
    let mut latest = None;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let mtime = if path.is_dir() {
                latest_db_mtime(&path).unwrap_or(std::time::SystemTime::UNIX_EPOCH)
            } else if path.extension().and_then(|s| s.to_str()) == Some("db") {
                entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
            } else {
                continue;
            };
            latest = Some(latest.map_or(mtime, |cur| if mtime > cur { mtime } else { cur }));
        }
    }
    latest
}

/// 自动检测微信 db_storage 目录：数据根目录记在 `%APPDATA%\Tencent\xwechat\config\*.ini`，
/// 多个账号时选数据库最近有改动的那个
pub fn auto_detect_db_dir() -> Option<PathBuf> {
    let appdata = std::env::var("APPDATA").ok()?;
    let config_dir = PathBuf::from(&appdata).join("Tencent/xwechat/config");
    if !config_dir.exists() {
        return None;
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&config_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().map(|e| e == "ini").unwrap_or(false) {
                if let Ok(content) = std::fs::read_to_string(&path) {
                    let Some(data_root) = resolve_windows_data_root(content.trim()) else {
                        continue;
                    };
                    if data_root.is_dir() {
                        let pattern = data_root.join("xwechat_files");
                        if let Ok(entries2) = std::fs::read_dir(&pattern) {
                            for entry2 in entries2.flatten() {
                                let storage = entry2.path().join("db_storage");
                                if storage.is_dir() {
                                    candidates.push(storage);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    candidates.sort_by_key(|p| latest_db_mtime(p).unwrap_or(std::time::SystemTime::UNIX_EPOCH));
    candidates.into_iter().next_back()
}

/// Resolve the data-root path that Weixin writes to its `*.ini` file under
/// `%APPDATA%\Tencent\xwechat\config\`.
///
/// Observed forms in the wild:
///   - A plain absolute path, e.g. `D:\WeChatFiles`.
///   - The literal token `MyDocument:` (sometimes with a trailing slash),
///     which is not a real filesystem path. Empirically this denotes
///     "the current user's Documents folder"; users who relocated
///     Documents to e.g. `D:\Documents` saw auto-detect fail silently
///     because `PathBuf::from("MyDocument:").is_dir()` is false.
///
/// We accept either form. For the `MyDocument:` token we resolve via
/// `SHGetKnownFolderPath(FOLDERID_Documents)`, which respects the standard
/// shell-folder redirect at
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders\Personal`.
fn resolve_windows_data_root(content: &str) -> Option<PathBuf> {
    let trimmed = content.trim();
    // Strip an optional trailing slash so `MyDocument:\` and `MyDocument:/` also match.
    let stripped = trimmed
        .strip_suffix(['\\', '/'])
        .unwrap_or(trimmed);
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
