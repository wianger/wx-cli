//! 图片 `.dat` 文件解码，以及把微信的 wxgf 转成 jpg。

use anyhow::{anyhow, bail, Context, Result};
use std::io::Write;
use std::process::{Command, Stdio};

use super::image_key::ImageKeyMaterial;

/// `\x07\x08V2\x08\x07`
pub const V2_MAGIC: [u8; 6] = [0x07, 0x08, b'V', b'2', 0x08, 0x07];

const HEADER_SIZE: usize = 15;

/// 从解密后的字节流头部探测图片格式扩展名。
///
/// 除了常见图片格式，还认微信自己的 wxgf（HEVC 裸流）：V2 解码后可能直接是它。
pub fn detect_image_format(bytes: &[u8]) -> &'static str {
    if bytes.len() >= 4 && &bytes[..4] == b"wxgf" {
        return "hevc";
    }
    if bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF] {
        return "jpg";
    }
    if bytes.len() >= 4 && bytes[..4] == [0x89, 0x50, 0x4E, 0x47] {
        return "png";
    }
    if bytes.len() >= 3 && &bytes[..3] == b"GIF" {
        return "gif";
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "webp";
    }
    if bytes.len() >= 4 && bytes[..4] == [0x49, 0x49, 0x2A, 0x00] {
        return "tif";
    }
    if bytes.len() >= 2 && &bytes[..2] == b"BM" {
        return "bmp";
    }
    "bin"
}

/// V2 .dat 解码：`AES-128-ECB(PKCS7) + raw + XOR` 三段拼接。返回数据和
/// `detect_image_format` 给出的扩展名（认不出来时报错）。
///
/// 文件结构：
///   `[6B magic] [4B aes_size LE] [4B xor_size LE] [1B padding]`
///   `[aligned_aes_size bytes AES-ECB ciphertext]`
///   `[len - aligned_aes_size - xor_size bytes raw_data (不加密)]`
///   `[xor_size bytes XOR (单字节 key)]`
///
/// `aligned_aes_size`：把 `aes_size` 向上对齐到 16 的倍数；当 `aes_size` 本身是
/// 16 的倍数时，PKCS7 还会再加一整块 padding，所以再 +16。等价于
/// `aes_size + (16 - aes_size % 16)`。
pub fn decode_v2(file_bytes: &[u8], key: &ImageKeyMaterial) -> Result<(Vec<u8>, &'static str)> {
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
        bail!("V2 .dat: aes_end={} > raw_end={}（aes/xor 段重叠）", aes_end, raw_end);
    }

    // AES 段解密，raw 段原样，XOR 段逐字节异或
    let mut out = aes_ecb_decrypt_pkcs7(&key.aes_key, &file_bytes[HEADER_SIZE..aes_end])?;
    out.extend_from_slice(&file_bytes[aes_end..raw_end]);
    out.extend(file_bytes[raw_end..].iter().map(|b| b ^ key.xor_key));

    let format = detect_image_format(&out);
    if format == "bin" {
        bail!("V2 .dat: AES 解密成功但产物 magic 不识别（key 可能错）");
    }
    Ok((out, format))
}

/// AES-128-ECB 解密 + PKCS7 unpad。失败时返回 `Err`，不返回半结果。
///
/// 不引第三方 ECB 包；ECB 本身就是 block-by-block，手工跑就行。
/// PKCS7 padding 由本函数最后一段做 strict 校验：长度 1..=16，且尾部全是同值字节。
fn aes_ecb_decrypt_pkcs7(key: &[u8; 16], cipher: &[u8]) -> Result<Vec<u8>> {
    use aes::cipher::{BlockCipherDecrypt, KeyInit};
    if cipher.is_empty() || !cipher.len().is_multiple_of(16) {
        bail!("AES 输入长度 {} 不是 16 的倍数", cipher.len());
    }
    let aes = aes::Aes128::new(key.into());
    let mut out = Vec::with_capacity(cipher.len());
    for chunk in cipher.as_chunks::<16>().0 {
        let mut block = aes::Block::from(*chunk);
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

/// 微信自己的 `wxgf` 图片：HEVC 画面外面包了一层文件头，看图软件打不开。
/// 用 ffmpeg 转成 jpg。
pub fn wxgf_to_jpg(wxgf: &[u8]) -> Result<Vec<u8>> {
    let hevc = largest_stream(wxgf)
        .context("wxgf 里没有找到画面数据")?
        .to_vec();
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-f", "hevc", "-i", "-", "-frames:v", "1"])
        .args(["-q:v", "2", "-c:v", "mjpeg", "-f", "image2pipe", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // CREATE_NO_WINDOW：wx 被没有控制台的程序调用时，ffmpeg 不弹出控制台窗口
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x08000000);
    let mut child = cmd.spawn().context("运行 ffmpeg 失败（没有安装？）")?;
    let mut stdin = child.stdin.take().context("ffmpeg 没有 stdin")?;
    // 边写边读，避免两边的管道都写满后互相等待；ffmpeg 读够一帧就退出，写失败不要紧
    let writer = std::thread::spawn(move || stdin.write_all(&hevc));
    let out = child.wait_with_output()?;
    let _ = writer.join();
    if !out.status.success() || out.stdout.is_empty() {
        bail!("ffmpeg 转换失败: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

/// 每段 HEVC 数据以 `00 00 00 01` 开头，前面 4 字节（大端）是长度。
/// 带透明通道的图有两段，画面是较大的那段。
fn largest_stream(data: &[u8]) -> Option<&[u8]> {
    let mut best: Option<&[u8]> = None;
    let mut pos = 4;
    while pos + 4 <= data.len() {
        if data[pos..pos + 4] == [0, 0, 0, 1] {
            let len = u32::from_be_bytes(data[pos - 4..pos].try_into().ok()?) as usize;
            if len > 0 && len <= data.len() - pos {
                let stream = &data[pos..pos + len];
                if best.is_none_or(|b| b.len() < len) {
                    best = Some(stream);
                }
                pos += len;
                continue;
            }
        }
        pos += 1;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: ImageKeyMaterial = ImageKeyMaterial {
        aes_key: *b"0123456789abcdef",
        xor_key: 0x88,
    };

    #[test]
    fn detect_basic_formats() {
        assert_eq!(detect_image_format(&[0xFF, 0xD8, 0xFF, 0xE0]), "jpg");
        assert_eq!(detect_image_format(&[0x89, 0x50, 0x4E, 0x47]), "png");
        assert_eq!(detect_image_format(b"GIF89a"), "gif");
        assert_eq!(detect_image_format(b"BM\0\0\0\0\0\0\0\0\0\0\0\0"), "bmp");
        let mut webp = b"RIFF\0\0\0\0WEBP".to_vec();
        webp.extend_from_slice(&[0; 4]);
        assert_eq!(detect_image_format(&webp), "webp");
        assert_eq!(detect_image_format(&[0x49, 0x49, 0x2A, 0x00]), "tif");
        assert_eq!(detect_image_format(b"wxgfXXXX"), "hevc");
        assert_eq!(detect_image_format(&[0, 0, 0, 0]), "bin");
    }

    /// 拼一个 V2 .dat：头部写明文长度，aes 段按 PKCS7 补齐后加密，xor 段逐字节异或
    fn v2_file(aes_plain: &[u8], raw: &[u8], xor_plain: &[u8]) -> Vec<u8> {
        use aes::cipher::{BlockCipherEncrypt, KeyInit};
        let aes = aes::Aes128::new(&KEY.aes_key.into());
        let pad = 16 - aes_plain.len() % 16;
        let mut padded = aes_plain.to_vec();
        padded.extend(std::iter::repeat_n(pad as u8, pad));

        let mut file = V2_MAGIC.to_vec();
        file.extend((aes_plain.len() as u32).to_le_bytes());
        file.extend((xor_plain.len() as u32).to_le_bytes());
        file.push(0);
        for chunk in padded.chunks(16) {
            let mut block = aes::Block::from(<[u8; 16]>::try_from(chunk).unwrap());
            aes.encrypt_block(&mut block);
            file.extend(block);
        }
        file.extend(raw);
        file.extend(xor_plain.iter().map(|b| b ^ KEY.xor_key));
        file
    }

    #[test]
    fn decodes_aes_raw_and_xor_parts() {
        let (data, format) = decode_v2(&v2_file(b"\xFF\xD8\xFFhead", b"raw", b"tail"), &KEY).unwrap();
        assert_eq!(data, b"\xFF\xD8\xFFheadrawtail");
        assert_eq!(format, "jpg");
    }

    /// aes_size 正好是 16 的倍数时 PKCS7 多补一整块，要跳过这块再接 raw 段
    #[test]
    fn aes_size_multiple_of_16_has_extra_padding_block() {
        let head = b"\xFF\xD8\xFF0123456789abc";
        assert_eq!(head.len(), 16);
        let file = v2_file(head, b"raw", b"");
        assert_eq!(file.len(), HEADER_SIZE + 32 + 3);
        let (data, format) = decode_v2(&file, &KEY).unwrap();
        assert_eq!((data, format), ([&head[..], b"raw"].concat(), "jpg"));
    }

    /// 头部写的长度和文件对不上时报错，不越界读
    #[test]
    fn rejects_sizes_beyond_file() {
        let file = v2_file(b"\xFF\xD8\xFFhead", b"raw", b"tail"); // 15 + 16 + 3 + 4 = 38 字节
        let error = |aes_size: u32, xor_size: u32| {
            let mut file = file.clone();
            file[6..10].copy_from_slice(&aes_size.to_le_bytes());
            file[10..14].copy_from_slice(&xor_size.to_le_bytes());
            decode_v2(&file, &KEY).unwrap_err().to_string()
        };
        assert!(error(32, 4).contains("aes_size=32"));
        assert!(error(7, 100).contains("xor_size=100"));
        assert!(error(7, 10).contains("重叠"));
    }

    #[test]
    fn rejects_other_files() {
        assert!(decode_v2(&[0u8; 4], &KEY).is_err());
        assert!(decode_v2(&[0u8; 64], &KEY).is_err());
    }

    #[test]
    fn picks_the_largest_stream() {
        let mut data = b"wxgf\x13\x00\x02".to_vec();
        for body in [&b"\0\0\0\x01mask"[..], b"\0\0\0\x01picture", b"\0\0\0\x01x"] {
            data.extend((body.len() as u32).to_be_bytes());
            data.extend(body);
        }
        assert_eq!(largest_stream(&data).unwrap(), b"\0\0\0\x01picture");
        assert!(largest_stream(b"wxgf nothing here").is_none());
    }
}
