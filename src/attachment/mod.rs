//! 把聊天里的图片和语音导出成普通文件
//!
//! 图片：message_resource.db 查 md5 → msg/attach 下的 .dat → 解码；wxgf 格式再转成 jpg
//! 语音：message/media_N.db 里的 SILK 数据 → wav

mod attachment_id;
mod decoder;
mod image_key;
mod resolver;
mod silk;

pub use attachment_id::{AttachmentId, AttachmentKind};
pub use image_key::normalize_wxid;
pub(crate) use resolver::lookup_md5;

use crate::data::db::Db;
use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// 导出后的内容
struct Exported {
    data: Vec<u8>,
    format: &'static str,
    note: Option<String>,
}

/// 把编号对应的图片或语音写到 `output`。
pub fn extract(db: &Db, id: &str, output: &str, overwrite: bool) -> Result<Value> {
    let id: AttachmentId = id.parse()?;
    let output = PathBuf::from(output);
    if output.exists() && !overwrite {
        bail!("目标已存在：{}（加 --overwrite 覆盖）", output.display());
    }
    let exported = match id.kind {
        AttachmentKind::Image => {
            let conn = db.open_required("message/message_resource.db")?;
            let base = db.db_dir().parent().context("数据目录不对")?.to_path_buf();
            image(&conn, &base, &id)?
        }
        AttachmentKind::Voice => {
            // 某个语音库打不开（密钥失效）时先查其他库，都没有再报它的错
            let (mut conns, mut failed) = (Vec::new(), None);
            for rel_key in db.rel_keys().filter(|key| key.starts_with("message/media_")) {
                match db.open(rel_key) {
                    Ok(conn) => conns.extend(conn),
                    Err(e) => failed = failed.or(Some(e)),
                }
            }
            match (voice(&conns, &id), failed) {
                (Err(_), Some(e)) => return Err(e),
                (result, _) => result?,
            }
        }
    };
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&output, &exported.data)
        .with_context(|| format!("写入失败：{}", output.display()))?;

    let mut report = json!({
        "output": output.display().to_string(),
        "output_size": exported.data.len(),
        "format": exported.format,
    });
    let mut notes: Vec<String> = exported.note.into_iter().collect();
    let ext = output.extension().map(|ext| ext.to_string_lossy().to_lowercase());
    let same = |ext: &str| ext == exported.format || (ext == "jpeg" && exported.format == "jpg");
    // hevc 是没转成功的原文件，上面的说明已经说了打不开，不用再提改扩展名
    if exported.format != "hevc" && ext.as_deref().is_some_and(|ext| !same(ext)) {
        notes.push(format!("文件实际是 {} 格式，和扩展名不一致，打不开时改成 .{}", exported.format, exported.format));
    }
    if !notes.is_empty() {
        report["note"] = json!(notes.join("；"));
    }
    Ok(report)
}

/// `base` 是账号目录 `xwechat_files/<wxid>`。
fn image(conn: &Connection, base: &Path, id: &AttachmentId) -> Result<Exported> {
    let path = resolver::find_image(conn, base, id)?;
    let dat = std::fs::read(&path).with_context(|| format!("读取失败：{}", path.display()))?;
    let key = image_key::get_key(base).context("提取图片密钥失败")?;
    let image = decoder::v2::decode(&dat, &key)?;
    let thumbnail = path.file_name().is_some_and(|name| name.to_string_lossy().ends_with("_t.dat"));
    let note = thumbnail.then(|| {
        "原图不在本机，导出的是缩略图。在微信里点开这张图看一次原图，再导出就是原图。".to_string()
    });
    if image.format != "hevc" {
        return Ok(Exported { data: image.data, format: image.format, note });
    }
    Ok(match decoder::wxgf::to_jpg(&image.data) {
        Ok(data) => Exported { data, format: "jpg", note },
        Err(e) => Exported {
            data: image.data,
            format: "hevc",
            note: Some(format!(
                "这张图是微信的 wxgf 格式，没能转成 jpg，导出的是原文件，看图软件打不开。{:#}",
                e
            )),
        },
    })
}

fn voice(conns: &[Connection], id: &AttachmentId) -> Result<Exported> {
    for conn in conns {
        let silk: Option<Vec<u8>> = conn
            .query_row(
                "SELECT voice_data FROM VoiceInfo
                 WHERE chat_name_id = (SELECT rowid FROM Name2Id WHERE user_name = ?1)
                   AND local_id = ?2 AND create_time = ?3",
                rusqlite::params![id.chat, id.local_id, id.create_time],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(silk) = silk {
            return Ok(Exported { data: silk::to_wav(&silk)?, format: "wav", note: None });
        }
    }
    bail!("本地没有这条语音")
}
