//! 图片 `.dat` 文件解码。

pub mod v2;
pub mod wxgf;

/// 解码后的图片
#[derive(Debug)]
pub struct DecodedImage {
    pub data: Vec<u8>,
    /// 推断出的图片扩展名（不带点），由 magic 决定。例如 "jpg" / "png" / "gif" / "webp" /
    /// "tif" / "bmp" / "hevc"（wxgf 容器）/ "bin"（未识别）
    pub format: &'static str,
}

/// 从解密后的字节流头部探测图片格式扩展名。
///
/// 与上游 `decode_image.py::detect_image_format` 一致；新增 wxgf (HEVC 裸流) 的探测，
/// 因为 V2 解码后产物可能直接是 wxgf 容器。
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
