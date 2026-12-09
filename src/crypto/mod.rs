pub mod sqlcipher;

use hmac::{Hmac, KeyInit, Mac};
use pbkdf2::pbkdf2_hmac;
use sha2::Sha512;
use std::io::Read;
use std::path::Path;

type HmacSha512 = Hmac<Sha512>;

pub const PAGE_SZ: usize = 4096;
pub const SALT_SZ: usize = 16;
pub const RESERVE_SZ: usize = 80; // IV(16) + HMAC(64)
pub const IV_SZ: usize = 16;
pub const HMAC_SZ: usize = 64;

/// 用数据库第一页的 SQLCipher 4 HMAC-SHA512 验证 32-byte raw key。
///
/// HMAC 对不上的密钥，SQLCipher 打开时也会拒绝，所以不再试解密。
pub fn validate_raw_key_for_db(db_path: &Path, enc_key: &[u8; 32]) -> bool {
    let mut page = [0u8; PAGE_SZ];
    let Ok(mut file) = std::fs::File::open(db_path) else {
        return false;
    };
    if file.read_exact(&mut page).is_err() {
        return false;
    }
    verify_hmac_page1(&page, enc_key)
}

/// SQLCipher 4 第 1 页 HMAC-SHA512 校验。
pub fn verify_hmac_page1(page: &[u8], enc_key: &[u8; 32]) -> bool {
    if page.len() < PAGE_SZ {
        return false;
    }
    let salt = &page[..SALT_SZ];
    let mut mac_salt = [0u8; SALT_SZ];
    for (i, b) in salt.iter().enumerate() {
        mac_salt[i] = b ^ 0x3a;
    }
    let mut mac_key = [0u8; 32];
    pbkdf2_hmac::<Sha512>(enc_key, &mac_salt, 2, &mut mac_key);

    let content_end = PAGE_SZ - RESERVE_SZ;
    let content = &page[SALT_SZ..content_end];
    let iv = &page[content_end..content_end + IV_SZ];
    let stored = &page[content_end + IV_SZ..content_end + IV_SZ + HMAC_SZ];

    let Ok(mut mac) = HmacSha512::new_from_slice(&mac_key) else {
        return false;
    };
    mac.update(content);
    mac.update(iv);
    mac.update(&1u32.to_le_bytes());
    mac.verify_slice(stored).is_ok()
}
