//! 从微信进程内存里找数据库密钥，用数据库文件验证。
//!
//! 用到的 Windows API：CreateToolhelp32Snapshot / Process32Next 列出 Weixin.exe，
//! OpenProcess 打开（要管理员权限），VirtualQueryEx 列内存区域，ReadProcessMemory 读内容。

use anyhow::{bail, Result};
use std::path::Path;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32First, Process32Next, PROCESSENTRY32, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Memory::{
    VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY,
    PAGE_GUARD, PAGE_NOCACHE, PAGE_READWRITE, PAGE_WRITECOMBINE, PAGE_WRITECOPY,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ};

/// 扫描到的一条密钥记录
#[derive(Clone)]
pub struct KeyEntry {
    /// 相对路径，如 "message/message_0.db"
    pub db_name: String,
    /// 32字节 AES 密钥（hex）
    pub enc_key: String,
}

/// 读取 DB 文件前 16 字节作为 salt（hex），如果是明文 SQLite 则返回 None
pub fn read_db_salt(path: &Path) -> Option<String> {
    let mut buf = [0u8; 16];
    let mut f = std::fs::File::open(path).ok()?;
    use std::io::Read;
    f.read_exact(&mut buf).ok()?;
    // 明文 SQLite：头部是 "SQLite format 3"
    if &buf[..15] == b"SQLite format 3" {
        return None;
    }
    Some(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// 遍历 db_dir，收集所有 .db 文件的 salt -> 相对路径 映射
pub fn collect_db_salts(db_dir: &Path) -> Vec<(String, String)> {
    let mut result = Vec::new();
    collect_recursive(db_dir, db_dir, &mut result);
    result
}

/// 将内存中的候选 key 映射到实际数据库文件。
///
/// 旧版 WCDB 会把 `raw key + file salt` 连续保存在内存字符串里，因此 salt
/// 相同的候选优先尝试；最终仍以数据库第一页的 HMAC/解密结果为准。新版构建即使
/// 不再保留 key/salt 邻接关系，也能从其余候选中找到对应 key。
pub(crate) fn match_raw_keys(
    db_dir: &Path,
    raw_keys: &[(String, String)],
    db_salts: &[(String, String)],
) -> Vec<KeyEntry> {
    let mut entries = Vec::new();
    for (db_salt, db_name) in db_salts {
        let db_path = db_dir.join(db_name);
        let mut seen_keys = std::collections::HashSet::new();
        // salt 相同的候选先试，再试其余的
        let salt_matched = raw_keys.iter().filter(|(_, salt)| salt == db_salt);
        for (key_hex, _) in salt_matched.chain(raw_keys) {
            if !seen_keys.insert(key_hex.as_str()) {
                continue;
            }
            // 能用这个密钥打开、读得出表结构，就是对的
            if crate::sqlcipher::open_encrypted_readonly(&db_path, key_hex).is_ok() {
                entries.push(KeyEntry { db_name: db_name.clone(), enc_key: key_hex.clone() });
                break;
            }
        }
    }
    entries
}

/// 合并两批 KeyEntry：同名 DB 以 `primary` 优先，缺失的用 `fallback` 补齐。
pub fn merge_key_entries(primary: &[KeyEntry], fallback: &[KeyEntry]) -> Vec<KeyEntry> {
    let mut map = std::collections::BTreeMap::new();
    for e in fallback {
        map.insert(e.db_name.clone(), e.clone());
    }
    for e in primary {
        map.insert(e.db_name.clone(), e.clone());
    }
    map.into_values().collect()
}

/// 磁盘上存在但尚未拿到密钥的加密 DB（含文件大小，按严重度排序）。
pub struct MissingDb {
    /// 相对 `db_dir` 的路径（正斜杠）
    pub rel: String,
    /// 文件字节数；无法 stat 时为 0
    pub size: u64,
}

/// 列出缺失密钥的加密 DB，附大小；**聊天分片优先**，其次按 size 降序。
pub fn list_missing_encrypted_dbs(db_dir: &Path, known: &[KeyEntry]) -> Vec<MissingDb> {
    let known_names: std::collections::HashSet<&str> =
        known.iter().map(|e| e.db_name.as_str()).collect();
    let mut out: Vec<MissingDb> = collect_db_salts(db_dir)
        .into_iter()
        .map(|(_, name)| name)
        .filter(|name| !known_names.contains(name.as_str()))
        .map(|rel| {
            let size = std::fs::metadata(db_dir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR)))
                .map(|m| m.len())
                .unwrap_or(0);
            MissingDb { rel, size }
        })
        .collect();
    out.sort_by(|a, b| {
        missing_db_rank(&a.rel)
            .cmp(&missing_db_rank(&b.rel))
            .then_with(|| b.size.cmp(&a.size))
            .then_with(|| a.rel.cmp(&b.rel))
    });
    out
}

/// `message/message_<N>.db` 聊天历史分片（影响 history/sessions 完整性）。
fn is_chat_message_shard(rel: &str) -> bool {
    crate::data::meta::is_shard_key(rel, crate::data::meta::MESSAGE_SHARD)
}

/// 缺了会影响日常查询的库（聊天分片和核心库）；`migrate/*` 这类缺了不要紧。
pub fn is_critical_missing_db(rel: &str) -> bool {
    if is_chat_message_shard(rel) {
        return true;
    }
    matches!(
        rel,
        "session/session.db"
            | "contact/contact.db"
            | "message/media_0.db"
    ) || rel.starts_with("message/biz_message_")
}

/// 排序键：数字越小越优先展示 / 处理。
pub fn missing_db_rank(rel: &str) -> u8 {
    if is_chat_message_shard(rel) {
        0
    } else if rel.starts_with("message/") || rel.starts_with("session/") || rel.starts_with("contact/") {
        1
    } else if rel.starts_with("migrate/") {
        9
    } else {
        5
    }
}

/// 页面可读可写（去掉 GUARD/NOCACHE/WRITECOMBINE 修饰后看基本属性）。
/// 只看 PAGE_READWRITE 会漏掉 WRITECOPY、EXECUTE_READWRITE 这些同样放着密钥的堆页。
fn is_writable_readable_page(protect: u32) -> bool {
    let base = protect & !(PAGE_GUARD | PAGE_NOCACHE | PAGE_WRITECOMBINE);
    matches!(base, PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
}

/// `x'<64hex_key><32hex_salt>'` 模式的最大字节长度（含前后引号）。
pub(crate) const MAX_PATTERN_BYTES: usize = 99; // x' + 96 hex + '
const HEX_PATTERN_LEN: usize = 96; // 64(key) + 32(salt)

/// 微信 4.x 在内存里存的 `x'<64hex_key><32hex_salt>'`（99 字节）用这个 32 字节
/// 循环掩码异或过；明文形式在真实数据里从没出现过，所以只认异或过的。
const WCDB_CIPHER_XOR_MASK: [u8; 32] = [
    0xd2, 0xc7, 0x44, 0x24, 0x58, 0x02, 0x00, 0x00,
    0x00, 0x48, 0x89, 0x44, 0x24, 0x50, 0x48, 0x8b,
    0x45, 0x00, 0x48, 0x84, 0x4c, 0x24, 0x48, 0x48,
    0x89, 0x44, 0x25, 0x40, 0x48, 0x58, 0x4c, 0x24,
];
const XOR_PREFIX_0: u8 = b'x' ^ WCDB_CIPHER_XOR_MASK[0];
const XOR_PREFIX_1: u8 = b'\'' ^ WCDB_CIPHER_XOR_MASK[1];
const XOR_SUFFIX: u8 = b'\'' ^ WCDB_CIPHER_XOR_MASK[(MAX_PATTERN_BYTES - 1) % 32];

fn decode_xhex_pattern(window: &[u8]) -> Option<(String, String)> {
    debug_assert_eq!(window.len(), MAX_PATTERN_BYTES);
    let mut lower_hex = [0u8; HEX_PATTERN_LEN];
    for (j, out) in lower_hex.iter_mut().enumerate() {
        let ch = window[2 + j] ^ WCDB_CIPHER_XOR_MASK[(2 + j) % 32];
        if !ch.is_ascii_hexdigit() {
            return None;
        }
        *out = ch.to_ascii_lowercase();
    }

    let key_hex = String::from_utf8_lossy(&lower_hex[..64]).into_owned();
    let salt_hex = String::from_utf8_lossy(&lower_hex[64..96]).into_owned();
    Some((key_hex, salt_hex))
}

fn push_unique_key_pattern(results: &mut Vec<(String, String)>, (key_hex, salt_hex): (String, String)) {
    if !results.iter().any(|(k, s)| k == &key_hex && s == &salt_hex) {
        results.push((key_hex, salt_hex));
    }
}

/// 在缓冲区中搜索异或过的 `x'<key><salt>'`，结果是 (key_hex, salt_hex)。
pub(crate) fn scan_key_patterns(buf: &[u8], results: &mut Vec<(String, String)>) {
    let total = MAX_PATTERN_BYTES;
    if buf.len() < total {
        return;
    }

    let mut i = 0;
    while i + total <= buf.len() {
        let end = i + total;
        let matched = if buf[i] == XOR_PREFIX_0 && buf[i + 1] == XOR_PREFIX_1 && buf[end - 1] == XOR_SUFFIX {
            decode_xhex_pattern(&buf[i..end])
        } else {
            None
        };

        if let Some(pair) = matched {
            push_unique_key_pattern(results, pair);
            i += total;
        } else {
            i += 1;
        }
    }
}

fn collect_recursive(base: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_recursive(base, &path, out);
        } else if path.extension().map(|e| e == "db").unwrap_or(false) {
            if let Some(salt) = read_db_salt(&path) {
                if let Ok(rel) = path.strip_prefix(base) {
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    out.push((salt, rel_str));
                }
            }
        }
    }
}

const CHUNK_SIZE: usize = 2 * 1024 * 1024;

/// 所有 Weixin.exe 进程的 PID（主进程、子进程、多开的账号都叫这个名字）
pub(crate) fn find_wechat_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    // SAFETY: 标准的进程快照遍历
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return pids;
        }
        let mut entry: PROCESSENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32>() as u32;
        let mut next = Process32First(snap, &mut entry);
        while next != 0 {
            let name = std::ffi::CStr::from_ptr(entry.szExeFile.as_ptr().cast()).to_string_lossy();
            if name.eq_ignore_ascii_case("Weixin.exe") {
                pids.push(entry.th32ProcessID);
            }
            next = Process32Next(snap, &mut entry);
        }
        CloseHandle(snap);
    }
    pids
}

/// 依次打开每个微信进程交给 `scan`，直到它返回 Some；一个都打不开时报错。
pub(crate) fn scan_wechat_processes<T>(
    mut scan: impl FnMut(HANDLE) -> Option<T>,
) -> Result<Option<T>> {
    let pids = find_wechat_pids();
    if pids.is_empty() {
        bail!("当前环境未检测到微信进程（Weixin.exe）。如果微信已经打开，说明当前环境（如沙箱）看不到它，请在普通终端里运行");
    }
    let mut opened = false;
    for pid in pids {
        // SAFETY: 只请求读取权限，用完即关闭
        let process = unsafe { OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid) };
        if process.is_null() {
            continue;
        }
        opened = true;
        let found = scan(process);
        unsafe { CloseHandle(process) };
        if found.is_some() {
            return Ok(found);
        }
    }
    if !opened {
        bail!("OpenProcess 失败，请以管理员权限运行");
    }
    Ok(None)
}

pub fn scan_keys(db_dir: &Path) -> Result<Vec<KeyEntry>> {
    let db_salts = collect_db_salts(db_dir);
    eprintln!("找到 {} 个加密数据库", db_salts.len());

    eprintln!("扫描进程内存...");
    let mut raw_keys = Vec::new();
    let mut processes = 0;
    scan_wechat_processes(|process| {
        processes += 1;
        scan_memory(process, &mut raw_keys);
        None::<()>
    })?;
    eprintln!("扫描了 {} 个微信进程，找到 {} 个候选密钥", processes, raw_keys.len());

    let entries = match_raw_keys(db_dir, &raw_keys, &db_salts);
    eprintln!(
        "匹配到 {}/{} 个数据库密钥（来自 {} 个候选 key）",
        entries.len(),
        db_salts.len(),
        raw_keys.len()
    );
    Ok(entries)
}

fn scan_memory(process: HANDLE, results: &mut Vec<(String, String)>) {
    scan_readable_memory(process, MAX_PATTERN_BYTES, |_, _| true, |buf| {
        scan_key_patterns(buf, results);
        None::<()>
    });
}

/// 逐块读取进程里已提交、可读写的内存交给 `scan`，它返回 Some 就停。
/// 相邻两块重叠 `overlap` 字节，跨块的目标也找得到；`accept(保护属性, 区域大小)` 再筛一遍区域。
pub(crate) fn scan_readable_memory<T>(
    process: HANDLE,
    overlap: usize,
    accept: impl Fn(u32, usize) -> bool,
    mut scan: impl FnMut(&[u8]) -> Option<T>,
) -> Option<T> {
    let mut addr = 0usize;
    loop {
        // SAFETY: VirtualQueryEx 枚举进程内存区域，结果写进 mbi
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let ret = unsafe {
            VirtualQueryEx(
                process,
                addr as *const _,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if ret == 0 {
            return None;
        }
        let (base, size) = (mbi.BaseAddress as usize, mbi.RegionSize);
        let protect = mbi.Protect;
        if mbi.State == MEM_COMMIT && is_writable_readable_page(protect) && accept(protect, size) {
            let mut offset = 0usize;
            while offset < size {
                let chunk_size = std::cmp::min(CHUNK_SIZE, size - offset);
                let mut buf = vec![0u8; chunk_size];
                let mut bytes_read = 0usize;
                // SAFETY: ReadProcessMemory 读取目标进程内存，写进自己的缓冲区
                let ok = unsafe {
                    ReadProcessMemory(
                        process,
                        (base + offset) as *const _,
                        buf.as_mut_ptr().cast(),
                        chunk_size,
                        &mut bytes_read,
                    ) != 0
                };
                if ok && bytes_read > 0 {
                    buf.truncate(bytes_read);
                    if let Some(found) = scan(&buf) {
                        return Some(found);
                    }
                }
                offset += if chunk_size > overlap { chunk_size - overlap } else { chunk_size };
            }
        }
        addr = base.saturating_add(size);
        if addr == 0 {
            return None; // overflow
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// 明文 SQLite 头：前 16 字节是 "SQLite format 3\0"
    fn plain_sqlite() -> Vec<u8> {
        let mut content = b"SQLite format 3\x00".to_vec();
        content.extend_from_slice(&[0u8; 100]);
        content
    }

    #[test]
    fn read_db_salt_takes_first_16_bytes_of_encrypted_db() {
        let dir = crate::test_dir::TempDir::new("salt");
        let mut header = vec![0xde, 0xad, 0xbe, 0xef];
        header.extend(1u8..=12);
        let cases: [(&str, Vec<u8>, Option<&str>); 4] = [
            ("plain.db", plain_sqlite(), None),
            ("short.db", b"tooshort".to_vec(), None),
            ("enc.db", header, Some("deadbeef0102030405060708090a0b0c")),
            ("exact.db", vec![0xab; 16], Some("abababababababababababababababab")),
        ];
        for (name, content, want) in cases {
            fs::write(dir.join(name), content).unwrap();
            assert_eq!(read_db_salt(&dir.join(name)).as_deref(), want, "{name}");
        }
        assert!(read_db_salt(Path::new("/nonexistent/surely/not/here.db")).is_none());
    }

    #[test]
    fn collect_db_salts_finds_encrypted_db_files_recursively() {
        let dir = crate::test_dir::TempDir::new("collect");
        assert!(collect_db_salts(&dir).is_empty());
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("plain.db"), plain_sqlite()).unwrap();
        fs::write(dir.join("root.db"), [0x11u8; 16]).unwrap();
        fs::write(dir.join("sub").join("nested.db"), [0x22u8; 16]).unwrap();
        for name in ["data.txt", "data.json", "data.sqlite"] {
            fs::write(dir.join(name), [0x33u8; 16]).unwrap();
        }

        let mut salts = collect_db_salts(&dir);
        salts.sort();
        let want = [("11".repeat(16), "root.db"), ("22".repeat(16), "sub/nested.db")];
        let want: Vec<(String, String)> = want.into_iter().map(|(s, n)| (s, n.to_string())).collect();
        assert_eq!(salts, want);
    }

    #[test]
    fn writable_readable_page_accepts_common_rw_bases() {
        assert!(is_writable_readable_page(PAGE_READWRITE));
        assert!(is_writable_readable_page(PAGE_WRITECOPY));
        assert!(is_writable_readable_page(PAGE_EXECUTE_READWRITE));
        assert!(is_writable_readable_page(PAGE_EXECUTE_WRITECOPY));
        // modifier bits must not hide a writable base
        assert!(is_writable_readable_page(PAGE_READWRITE | PAGE_GUARD));
        assert!(is_writable_readable_page(
            PAGE_WRITECOPY | PAGE_NOCACHE | PAGE_WRITECOMBINE
        ));
    }

    #[test]
    fn writable_readable_page_rejects_readonly_and_execute_only() {
        const PAGE_READONLY: u32 = 0x02;
        const PAGE_EXECUTE: u32 = 0x10;
        const PAGE_EXECUTE_READ: u32 = 0x20;
        assert!(!is_writable_readable_page(PAGE_READONLY));
        assert!(!is_writable_readable_page(PAGE_EXECUTE));
        assert!(!is_writable_readable_page(PAGE_EXECUTE_READ));
        assert!(!is_writable_readable_page(0));
    }

    #[test]
    fn critical_missing_vs_optional() {
        assert!(is_critical_missing_db("message/message_1.db"));
        assert!(is_critical_missing_db("session/session.db"));
        // 没有全文索引也能搜，只是慢
        assert!(!is_critical_missing_db("message/message_fts.db"));
        assert!(!is_critical_missing_db("migrate/unspportmsg.db"));
        assert!(!is_critical_missing_db("solitaire/solitaire.db"));
    }

    #[test]
    fn missing_db_rank_orders_chat_first() {
        assert!(missing_db_rank("message/message_2.db") < missing_db_rank("message/media_0.db"));
        assert!(missing_db_rank("message/media_0.db") < missing_db_rank("migrate/x.db"));
    }

    #[test]
    fn list_missing_sorted_by_rank_and_size() {
        let dir = crate::test_dir::TempDir::new("missing-sort");
        let msg = dir.join("message");
        fs::create_dir_all(&msg).unwrap();
        let mig = dir.join("migrate");
        fs::create_dir_all(&mig).unwrap();
        // encrypted headers (non-SQLite magic)
        let big = [0xAAu8; 16];
        let small = [0xBBu8; 16];
        let mid = [0xCCu8; 16];
        fs::write(msg.join("message_1.db"), {
            let mut v = big.to_vec();
            v.extend(vec![1u8; 1000]);
            v
        })
        .unwrap();
        fs::write(msg.join("message_2.db"), {
            let mut v = mid.to_vec();
            v.extend(vec![1u8; 100]);
            v
        })
        .unwrap();
        fs::write(mig.join("unspportmsg.db"), {
            let mut v = small.to_vec();
            v.extend(vec![1u8; 50]);
            v
        })
        .unwrap();

        let known = vec![KeyEntry {
            db_name: "message/message_2.db".into(),
            enc_key: "00".repeat(32),
        }];
        let miss = list_missing_encrypted_dbs(&dir, &known);
        assert_eq!(miss.len(), 2);
        assert_eq!(miss[0].rel, "message/message_1.db");
        assert_eq!(miss[1].rel, "migrate/unspportmsg.db");
    }

    fn xor_encode_pattern(pattern: &[u8]) -> Vec<u8> {
        pattern
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ WCDB_CIPHER_XOR_MASK[i % WCDB_CIPHER_XOR_MASK.len()])
            .collect()
    }

    #[test]
    fn scan_key_patterns_finds_obfuscated_key() {
        let key = "0123456789abcdef".repeat(4);
        let salt = "fedcba9876543210".repeat(2);
        let plain = format!("x'{key}{salt}'");
        let mut buf = vec![0x7au8; 17];
        buf.extend(xor_encode_pattern(plain.as_bytes()));
        buf.extend_from_slice(&[0xffu8; 19]);
        let mut results = Vec::new();
        scan_key_patterns(&buf, &mut results);
        assert_eq!(results, vec![(key, salt)]);
    }

    #[test]
    fn scan_key_patterns_normalizes_uppercase_and_dedups() {
        let key = "a1b2c3d4e5f60718".repeat(4);
        let salt = "89abcdef01234567".repeat(2);
        let upper = format!("x'{}{}'", key.to_ascii_uppercase(), salt.to_ascii_uppercase());
        let mut buf = xor_encode_pattern(upper.as_bytes());
        buf.extend_from_slice(b"sep");
        buf.extend(xor_encode_pattern(format!("x'{key}{salt}'").as_bytes()));
        let mut results = Vec::new();
        scan_key_patterns(&buf, &mut results);
        assert_eq!(results, vec![(key, salt)]);
    }

    #[test]
    fn scan_key_patterns_rejects_invalid_hex_and_suffix() {
        let key = "ab".repeat(32);
        let salt = "cd".repeat(16);
        let valid = format!("x'{key}{salt}'");

        let mut bad_hex = valid.as_bytes().to_vec();
        bad_hex[10] = b'g';
        let mut results = Vec::new();
        scan_key_patterns(&xor_encode_pattern(&bad_hex), &mut results);
        assert!(results.is_empty());

        let mut bad_suffix = valid.into_bytes();
        bad_suffix[MAX_PATTERN_BYTES - 1] = b'"';
        let mut results = Vec::new();
        scan_key_patterns(&xor_encode_pattern(&bad_suffix), &mut results);
        assert!(results.is_empty());
    }
}
