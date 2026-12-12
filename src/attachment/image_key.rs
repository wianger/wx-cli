//! 图片（V2 .dat）的 AES 密钥：扫 `Weixin.exe` 进程内存，用图片文件头验证。

use anyhow::{bail, Context, Result};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Memory::PAGE_GUARD;

use crate::attachment::decoder::{detect_image_format, v2::V2_MAGIC};
use crate::config;
use crate::scanner::windows::{scan_readable_memory, scan_wechat_processes};

const MAX_REGION_SIZE: usize = 50 * 1024 * 1024;

/// 解 V2 图片要的两份材料：16 字节 ASCII AES key 和 XOR key
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageKeyMaterial {
    pub aes_key: [u8; 16],
    pub xor_key: u8,
}

/// 取账号的图片密钥。`account_dir` 是 `xwechat_files/<wxid>`。
///
/// 存过而且还能解开图片的密钥直接用；否则扫 `Weixin.exe` 内存里 16 或 32 个字母数字的串，
/// 用图片文件头的 AES 块验证，找到后存起来。
pub fn get_key(account_dir: &Path) -> Result<ImageKeyMaterial> {
    let wxid = account_dir.file_name().unwrap_or_default().to_string_lossy();
    let wxid = wxid.as_ref();
    let attach_dir = account_dir.join("msg").join("attach");
    let attach_dir = attach_dir.as_path();
    let templates = find_v2_template_ciphertexts(attach_dir, 3, 64);
    if templates.is_empty() {
        bail!("在 {} 下找不到 V2 模板文件", attach_dir.display());
    }
    // 内存里只有微信最近显示过图片时才找得到，所以找到一次就存起来
    if let Some(saved) = saved_key(wxid).filter(|key| verify_aes_key(&key.aes_key, &templates)) {
        return Ok(saved);
    }
    let xor_key = derive_xor_key_from_v2_dat(attach_dir, 10, 3).unwrap_or(0x88);

    let aes_key = scan_wechat_processes(|process| scan_memory_for_key(process, &templates))?
        .context(
            "微信内存里现在没有图片密钥。请确认电脑微信已登录，在微信里点开一张图片看大图，\
             再运行 wx extract（找到一次后会保存，以后不用）",
        )?;

    let key = ImageKeyMaterial { aes_key, xor_key };
    if let Err(error) = save_key(wxid, key) {
        eprintln!("[wx] 图片密钥没能保存，下次还要先打开一张图片：{error:#}");
    }
    Ok(key)
}

/// 找到的图片密钥存在 ~/.wx-cli/image_keys.json，和数据库密钥放在一起
fn keys_path() -> PathBuf {
    config::cli_dir().join("image_keys.json")
}

fn saved_key(wxid: &str) -> Option<ImageKeyMaterial> {
    let all: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(keys_path()).ok()?).ok()?;
    let entry = &all[wxid];
    let aes_key: [u8; 16] = entry["aes_key"].as_str()?.as_bytes().try_into().ok()?;
    let xor_key = u8::try_from(entry["xor_key"].as_u64()?).ok()?;
    Some(ImageKeyMaterial { aes_key, xor_key })
}

fn save_key(wxid: &str, key: ImageKeyMaterial) -> Result<()> {
    let path = keys_path();
    let mut all: serde_json::Map<String, serde_json::Value> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    // 候选串都是字母数字，原样存成字符串
    let aes_key = String::from_utf8_lossy(&key.aes_key).into_owned();
    all.insert(wxid.to_string(), serde_json::json!({ "aes_key": aes_key, "xor_key": key.xor_key }));
    std::fs::create_dir_all(config::cli_dir())?;
    std::fs::write(&path, serde_json::to_string_pretty(&all)?)?;
    Ok(())
}

fn scan_memory_for_key(process: HANDLE, templates: &[[u8; 16]]) -> Option<[u8; 16]> {
    let mut seen = HashSet::<[u8; 16]>::new();
    // 候选串最长 32 字节；跳过保护页和过大的区域
    let accept = |protect: u32, size: usize| protect & PAGE_GUARD == 0 && size <= MAX_REGION_SIZE;
    scan_readable_memory(process, 31, accept, |buf| scan_candidate_buffer(buf, templates, &mut seen))
}

fn scan_candidate_buffer(
    buf: &[u8],
    templates: &[[u8; 16]],
    seen: &mut HashSet<[u8; 16]>,
) -> Option<[u8; 16]> {
    for candidate in ascii_alnum_candidates(buf, 32) {
        let mut key = [0u8; 16];
        key.copy_from_slice(&candidate[..16]);
        if seen.insert(key) && verify_aes_key(&key, templates) {
            return Some(key);
        }
    }
    for candidate in ascii_alnum_candidates(buf, 16) {
        let mut key = [0u8; 16];
        key.copy_from_slice(candidate);
        if seen.insert(key) && verify_aes_key(&key, templates) {
            return Some(key);
        }
    }
    None
}

/// 账号目录名（`wxid_abc_1a2b`）去掉后缀
pub fn normalize_wxid(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    if let Some(stripped) = raw.strip_prefix("wxid_") {
        let head = stripped.split('_').next().unwrap_or(stripped);
        return format!("wxid_{}", head);
    }
    if let Some((base, suffix)) = raw.rsplit_once('_') {
        if suffix.len() == 4 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return base.to_string();
        }
    }
    raw.to_string()
}

/// 附件目录里 V2 图片的第一个 AES 块（不同的最多 `max_templates` 个），用来验证候选密钥
fn find_v2_template_ciphertexts(attach_dir: &Path, max_templates: usize, max_files: usize) -> Vec<[u8; 16]> {
    let mut out = collect_templates_with_suffix(attach_dir, "_t.dat", max_templates, max_files);
    if out.is_empty() {
        out = collect_templates_with_suffix(attach_dir, ".dat", max_templates, max_files);
    }
    out
}

/// V2 图片末尾一字节和 0xD9（JPEG 结尾）异或出 XOR key，取 `sample` 个文件里最多的那个
fn derive_xor_key_from_v2_dat(attach_dir: &Path, sample: usize, min_samples: usize) -> Option<u8> {
    let mut votes = Vec::new();
    visit_files(attach_dir, &mut |path| {
        if path.extension().is_some_and(|ext| ext == "dat")
            && read_head(path, 0x20).is_some_and(|head| head.starts_with(&V2_MAGIC))
        {
            if let Some(last) = read_last(path) {
                votes.push(last ^ 0xD9);
            }
        }
        votes.len() >= sample
    });
    if votes.len() < min_samples {
        return None;
    }
    let mut counts = [0usize; 256];
    for vote in votes {
        counts[vote as usize] += 1;
    }
    (0..=255u8).max_by_key(|&key| counts[key as usize])
}

/// 文件开头 `n` 个字节；文件读不了或不够长时 None
fn read_head(path: &Path, n: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut buf = vec![0; n];
    fs::File::open(path).ok()?.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// 文件最后一个字节
fn read_last(path: &Path) -> Option<u8> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path).ok()?;
    file.seek(SeekFrom::End(-1)).ok()?;
    let mut byte = [0];
    file.read_exact(&mut byte).ok()?;
    Some(byte[0])
}

fn verify_aes_key(aes_key: &[u8; 16], templates: &[[u8; 16]]) -> bool {
    !templates.is_empty()
        && templates
            .iter()
            .all(|template| decrypt_template_block(aes_key, template).is_some())
}

/// 前后都不是字母数字、正好 `len` 个字母数字的串（16 或 32）
fn ascii_alnum_candidates<'a>(buf: &'a [u8], len: usize) -> Vec<&'a [u8]> {
    if !matches!(len, 16 | 32) {
        return Vec::new();
    }
    buf.split(|b| !b.is_ascii_alphanumeric())
        .filter(|run| run.len() == len)
        .collect()
}

fn collect_templates_with_suffix(
    dir: &Path,
    suffix: &str,
    max_templates: usize,
    max_files: usize,
) -> Vec<[u8; 16]> {
    let mut out = Vec::new();
    let mut examined = 0usize;
    visit_files(dir, &mut |path| {
        if !path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.ends_with(suffix)) {
            return false;
        }
        examined += 1;
        if let Some(head) = read_head(path, 0x1F).filter(|head| head.starts_with(&V2_MAGIC)) {
            let template: [u8; 16] = head[0x0F..0x1F].try_into().unwrap();
            if !out.contains(&template) {
                out.push(template);
            }
        }
        out.len() >= max_templates || (examined >= max_files && !out.is_empty())
    });
    out
}

/// 按文件名顺序遍历目录树，`f` 返回 true 就停；读不了的目录跳过（微信可能正在写）
fn visit_files(dir: &Path, f: &mut impl FnMut(&Path) -> bool) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    paths.into_iter().any(|path| if path.is_dir() { visit_files(&path, f) } else { f(&path) })
}

fn decrypt_template_block(aes_key: &[u8; 16], ciphertext: &[u8; 16]) -> Option<&'static str> {
    use aes::cipher::{BlockCipherDecrypt, KeyInit};

    let cipher = aes::Aes128::new(aes_key.into());
    let mut block = aes::Block::from(*ciphertext);
    cipher.decrypt_block(&mut block);
    let block: [u8; 16] = block.into();
    let format = detect_image_format(&block);
    (format != "bin").then_some(format)
}

#[cfg(test)]
mod tests {
    use super::{ascii_alnum_candidates, normalize_wxid};

    #[test]
    fn regex_candidates_respect_boundaries() {
        let buf = b"xx 0123456789ABCDef yy";
        let hits = ascii_alnum_candidates(buf, 16);
        assert_eq!(hits, vec![&buf[3..19]]);
    }

    #[test]
    fn regex_candidates_ignore_embedded_runs() {
        let buf = b"x0123456789ABCDefz";
        assert!(ascii_alnum_candidates(buf, 16).is_empty());
    }

    #[test]
    fn wxid_normalization_matches_expected_forms() {
        assert_eq!(normalize_wxid("wxid_abc_def"), "wxid_abc");
        assert_eq!(normalize_wxid("your_wxid_a1b2"), "your_wxid");
    }
}
