//! 微信自己的 `wxgf` 图片：HEVC 画面外面包了一层文件头，看图软件打不开。
//! 用 ffmpeg 转成 jpg。

use anyhow::{bail, Context, Result};
use std::io::Write;
use std::process::{Command, Stdio};

pub fn to_jpg(wxgf: &[u8]) -> Result<Vec<u8>> {
    let hevc = largest_stream(wxgf)
        .context("wxgf 里没有找到画面数据")?
        .to_vec();
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-f", "hevc", "-i", "-", "-frames:v", "1"])
        .args(["-q:v", "2", "-c:v", "mjpeg", "-f", "image2pipe", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW：daemon 没有控制台，不加会弹窗
    }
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
                if best.map_or(true, |b| b.len() < len) {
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
