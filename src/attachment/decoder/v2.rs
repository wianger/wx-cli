//! V2 .dat 解码：`AES-128-ECB(PKCS7) + raw + XOR` 三段拼接。
//!
//! 文件结构（来自上游 `decode_image.py::v2_decrypt_file`）：
//!   `[6B magic] [4B aes_size LE] [4B xor_size LE] [1B padding]`
//!   `[aligned_aes_size bytes AES-ECB ciphertext]`
//!   `[len - aligned_aes_size - xor_size bytes raw_data (不加密)]`
//!   `[xor_size bytes XOR (单字节 key)]`
//!
//! `aligned_aes_size`：把 `aes_size` 向上对齐到 16 的倍数；当 `aes_size` 本身是
//! 16 的倍数时，PKCS7 还会再加一整块 padding，所以再 +16。等价于
//! `aes_size + (16 - aes_size % 16)`。

use anyhow::{anyhow, bail, Result};

use super::{detect_image_format, DecodedImage};
use crate::attachment::image_key::ImageKeyMaterial;

/// `\x07\x08V2\x08\x07`
pub const V2_MAGIC: [u8; 6] = [0x07, 0x08, b'V', b'2', 0x08, 0x07];

const HEADER_SIZE: usize = 15;

pub fn decode(file_bytes: &[u8], key: &ImageKeyMaterial) -> Result<DecodedImage> {
    if file_bytes.len() < HEADER_SIZE {
        bail!("V2 .dat: 文件过短（{} < {} 字节）", file_bytes.len(), HEADER_SIZE);
    }
    if !file_bytes.starts_with(&V2_MAGIC) {
        bail!("不支持的图片格式（不是 V2 .dat）");
    }

    let aes_size = u32::from_le_bytes(file_bytes[6..10].try_into().unwrap()) as usize;
    let xor_size = u32::from_le_bytes(file_bytes[10..14].try_into().unwrap()) as usize;

    // PKCS7 对齐：aes_size 不是 16 的倍数 → 向上对齐；是 16 的倍数 → 再加一整块
    let aligned_aes_size = aes_size + (16 - (aes_size % 16));

    let aes_end = HEADER_SIZE.checked_add(aligned_aes_size).ok_or_else(|| anyhow!("aes 段长度溢出"))?;
    if aes_end > file_bytes.len() {
        bail!(
            "V2 .dat: 头部宣称 aes_size={} (aligned={}) 超过文件长度 {}",
            aes_size,
            aligned_aes_size,
            file_bytes.len()
        );
    }
    let raw_end = file_bytes.len().checked_sub(xor_size).ok_or_else(|| {
        anyhow!("V2 .dat: 头部宣称 xor_size={} 超过文件长度 {}", xor_size, file_bytes.len())
    })?;
    if aes_end > raw_end {
        bail!(
            "V2 .dat: aes_end={} > raw_end={}（aes/xor 段重叠）",
            aes_end,
            raw_end
        );
    }

    // === AES-128-ECB 解密 + PKCS7 unpad ===
    let aes_data = &file_bytes[HEADER_SIZE..aes_end];
    let dec_aes = aes_ecb_decrypt_pkcs7(&key.aes_key, aes_data)?;

    // === Raw 段（未加密） ===
    let raw_data = &file_bytes[aes_end..raw_end];

    // === XOR 段 ===
    let xor_data: Vec<u8> = file_bytes[raw_end..].iter().map(|b| b ^ key.xor_key).collect();

    let mut out = Vec::with_capacity(dec_aes.len() + raw_data.len() + xor_data.len());
    out.extend_from_slice(&dec_aes);
    out.extend_from_slice(raw_data);
    out.extend_from_slice(&xor_data);

    let format = detect_image_format(&out);
    if format == "bin" {
        bail!("V2 .dat: AES 解密成功但产物 magic 不识别（key 可能错）");
    }
    Ok(DecodedImage { data: out, format })
}

/// AES-128-ECB 解密 + PKCS7 unpad。失败时返回 `Err`，不返回半结果。
///
/// 不引第三方 ECB 包；ECB 本身就是 block-by-block，手工跑就行。
/// PKCS7 padding 由本函数最后一段做 strict 校验：长度 1..=16，且尾部全是同值字节。
fn aes_ecb_decrypt_pkcs7(key: &[u8; 16], cipher: &[u8]) -> Result<Vec<u8>> {
    use aes::cipher::{generic_array::GenericArray, BlockDecrypt, KeyInit};
    if cipher.is_empty() || cipher.len() % 16 != 0 {
        bail!("AES 输入长度 {} 不是 16 的倍数", cipher.len());
    }
    let aes = aes::Aes128::new(key.into());
    let mut out = Vec::with_capacity(cipher.len());
    for chunk in cipher.chunks_exact(16) {
        let mut block = GenericArray::clone_from_slice(chunk);
        aes.decrypt_block(&mut block);
        out.extend_from_slice(&block);
    }
    let pad = *out.last().ok_or_else(|| anyhow!("AES PKCS7: 空输出"))? as usize;
    if pad == 0 || pad > 16 || pad > out.len() {
        bail!("AES PKCS7: 非法 padding 长度 {}", pad);
    }
    let tail = &out[out.len() - pad..];
    if !tail.iter().all(|&b| b as usize == pad) {
        bail!("AES PKCS7: padding 字节不一致");
    }
    out.truncate(out.len() - pad);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: ImageKeyMaterial = ImageKeyMaterial {
        aes_key: *b"0123456789abcdef",
        xor_key: 0x88,
    };

    #[test]
    fn decodes_aes_raw_and_xor_parts() {
        use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
        let head = b"\xFF\xD8\xFFhead";
        let mut block = [9u8; 16]; // PKCS7：补 9 个字节
        block[..7].copy_from_slice(head);
        let mut block = GenericArray::from(block);
        aes::Aes128::new(&KEY.aes_key.into()).encrypt_block(&mut block);

        let mut file = V2_MAGIC.to_vec();
        file.extend(7u32.to_le_bytes());
        file.extend(4u32.to_le_bytes());
        file.push(0);
        file.extend(block);
        file.extend(b"raw");
        file.extend(b"tail".map(|b| b ^ KEY.xor_key));

        let image = decode(&file, &KEY).unwrap();
        assert_eq!(image.data, b"\xFF\xD8\xFFheadrawtail");
        assert_eq!(image.format, "jpg");
    }

    #[test]
    fn rejects_other_files() {
        assert!(decode(&[0u8; 4], &KEY).is_err());
        assert!(decode(&[0u8; 64], &KEY).is_err());
    }
}
