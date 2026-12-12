//! 聊天里收到的文件和视频在本地的位置：
//! - 文件：`xwechat_files/<wxid>/msg/file/<年-月>/<文件名>`
//! - 视频：`xwechat_files/<wxid>/msg/video/<年-月>/<md5>.mp4`，md5 记在 message_resource.db

use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 把文件消息里的 `file: {name, size}` 换成本地路径；本地没有时是 null。
pub fn locate(messages: &mut [Value], file_dir: &Path) {
    let mut index = None;
    for msg in messages {
        let Some(name) = msg["file"]["name"].as_str() else {
            continue;
        };
        let size = msg["file"]["size"].as_u64().unwrap_or(0);
        let index = index.get_or_insert_with(|| list_files(file_dir));
        // 先找收到的那个月，再找别的月份（转发、重新下载的会放在别处）
        let month = msg["time"].as_str().unwrap_or("").get(..7).unwrap_or("");
        let found = index.get(&size).and_then(|paths| {
            let mut same: Vec<_> = paths.iter().filter(|path| is_copy_of(path, name)).collect();
            same.sort_by_key(|path| !path.parent().is_some_and(|dir| dir.ends_with(month)));
            same.first().map(|path| path.display().to_string())
        });
        msg["file"] = json!(found);
    }
}

/// 把视频消息里的 `file: {video, chat}` 换成本地 mp4 的路径；没下载（只有缩略图）时是 null。
/// `resource` 打开 message_resource.db，有视频消息时才调用。
pub fn locate_videos(
    messages: &mut [Value],
    video_dir: &Path,
    resource: impl FnOnce() -> Option<Connection>,
) {
    let mut resource = Some(resource);
    let mut conn = None;
    for msg in messages {
        let (Some(local_id), Some(chat)) = (msg["file"]["video"].as_i64(), msg["file"]["chat"].as_str())
        else {
            continue;
        };
        let conn = conn.get_or_insert_with(|| resource.take().and_then(|open| open()));
        let time = msg["timestamp"].as_i64().unwrap_or(0);
        let path = conn
            .as_ref()
            .and_then(|conn| crate::attachment::lookup_md5_blocking(conn, chat, local_id, time, 43).ok()?)
            .map(|md5| video_dir.join(crate::data::query::fmt_time(time, "%Y-%m")).join(format!("{md5}.mp4")))
            .filter(|path| path.is_file());
        msg["file"] = json!(path.map(|path| path.display().to_string()));
    }
}

/// 大小 -> 文件
fn list_files(file_dir: &Path) -> HashMap<u64, Vec<PathBuf>> {
    let mut index: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    let months = std::fs::read_dir(file_dir).into_iter().flatten().flatten();
    let files = months.flat_map(|month| std::fs::read_dir(month.path()).into_iter().flatten());
    for file in files.flatten() {
        if let Ok(meta) = file.metadata() {
            index.entry(meta.len()).or_default().push(file.path());
        }
    }
    index
}

/// 重名时微信会存成「报告(1).pdf」。
fn is_copy_of(path: &Path, name: &str) -> bool {
    let Some(file) = path.file_name().and_then(|f| f.to_str()) else {
        return false;
    };
    let (stem, ext) = match name.rfind('.') {
        Some(dot) => name.split_at(dot),
        None => (name, ""),
    };
    file == name
        || file
            .strip_prefix(stem)
            .and_then(|rest| rest.strip_suffix(ext))
            .and_then(|rest| rest.strip_prefix('(')?.strip_suffix(')'))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_right_copy() {
        let dir = crate::test_dir::TempDir::new("files");
        for (path, size) in [
            ("2026-01/报告.pdf", 5),
            ("2026-02/报告.pdf", 5),
            ("2026-02/报告(1).pdf", 7),
            ("2026-02/报告(终稿).pdf", 9),
        ] {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0; size]).unwrap();
        }
        let msg = |time: &str, size| json!({ "time": time, "file": { "name": "报告.pdf", "size": size } });
        let mut messages = [
            msg("2026-02-03 10:00", 5),
            msg("2026-02-03 10:00", 7),
            msg("2026-03-01 10:00", 7), // 在别的月份
            msg("2026-02-03 10:00", 9), // 名字不同
            json!({ "content": "x" }),
        ];
        locate(&mut messages, &dir);
        let path = |p: &str| json!(dir.join("2026-02").join(p).display().to_string());
        assert_eq!(messages[0]["file"], path("报告.pdf"));
        assert_eq!(messages[1]["file"], path("报告(1).pdf"));
        assert_eq!(messages[2]["file"], path("报告(1).pdf"));
        assert_eq!(messages[3]["file"], Value::Null);
        assert!(messages[4].get("file").is_none());
    }

    #[test]
    fn finds_downloaded_videos() {
        let dir = crate::test_dir::TempDir::new("videos");
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE ChatName2Id(user_name TEXT);
             INSERT INTO ChatName2Id(rowid, user_name) VALUES (1, 'a');
             CREATE TABLE MessageResourceInfo(chat_id, message_local_id, message_local_type,
                 message_create_time, packed_info);",
        )
        .unwrap();
        let t = 1_767_225_600; // 2026-01-01 UTC，各时区都在 2025-12 或 2026-01
        for (local_id, md5) in [(1, "1".repeat(32)), (2, "2".repeat(32))] {
            let blob = [&[0x12, 0x22, 0x0A, 0x20][..], md5.as_bytes()].concat();
            conn.execute(
                "INSERT INTO MessageResourceInfo VALUES (1, ?1, 43, ?2, ?3)",
                rusqlite::params![local_id, t, blob],
            )
            .unwrap();
        }
        let month = crate::data::query::fmt_time(t, "%Y-%m");
        let mp4 = dir.join(&month).join(format!("{}.mp4", "1".repeat(32)));
        std::fs::create_dir_all(mp4.parent().unwrap()).unwrap();
        std::fs::write(&mp4, b"x").unwrap();
        let video = |id| json!({ "timestamp": t, "file": { "video": id, "chat": "a" } });
        let mut messages = [video(1), video(2), video(3), json!({ "content": "x" })];
        locate_videos(&mut messages, &dir, || Some(conn));
        assert_eq!(messages[0]["file"], json!(mp4.display().to_string()));
        assert_eq!((&messages[1]["file"], &messages[2]["file"]), (&Value::Null, &Value::Null));
        assert!(messages[3].get("file").is_none());
    }
}
