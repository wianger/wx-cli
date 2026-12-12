//! 把 `AttachmentId` 翻译成本地 `.dat` 路径。
//!
//! 流程：
//!   1. `chat` username → `ChatName2Id.rowid`（资源库）
//!   2. `(chat_id, local_id)` + `ORDER BY message_create_time DESC LIMIT 1` →
//!      `MessageResourceInfo.packed_info`
//!   3. 从 `packed_info` (protobuf) 提取 32 字节 ASCII hex MD5
//!   4. 在 `<wxchat_base>/msg/attach/<md5(chat)>/<YYYY-MM>/Img/<md5>[_t|_h].dat`
//!      下找对应文件，按 full > _h > _t 优先级选一个
//!
//! `<wxchat_base>` 是 `db_dir` 的父目录 `<root>\xwechat_files\<wxid>`
//! （root 从 `%APPDATA%\Tencent\xwechat\config\*.ini` 读）。

use anyhow::{Context, Result};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

use super::AttachmentId;

/// 用 `(chat, local_id)` 查 message_resource.db 拿 file md5。
/// 只查数据库里记的 md5，不去找本地 .dat：文件可能根本不在本地。
///
/// `conn` 是 `message_resource.db` 的连接。
pub fn lookup_md5(
    conn: &Connection,
    chat: &str,
    local_id: i64,
    create_time: i64,
    msg_local_type_lo32: i64,
) -> Result<Option<String>> {
    // 1) ChatName2Id: user_name -> rowid
    let chat_id: Option<i64> = conn
        .query_row(
            "SELECT rowid FROM ChatName2Id WHERE user_name = ?1",
            [chat],
            |row| row.get(0),
        )
        .ok();
    let Some(chat_id) = chat_id else {
        return Ok(None);
    };

    // 2) MessageResourceInfo:
    //    同 chat 内 local_id 会复用，必须连 create_time 一起匹配，否则会拿到别的消息的图
    //    message_local_type 高 32 bit 是版本/会话 flag，低 32 bit 才是真实类型
    let packed: Option<Vec<u8>> = conn
        .query_row(
            "SELECT packed_info FROM MessageResourceInfo
             WHERE chat_id = ?1
               AND message_local_id = ?2
               AND (message_local_type = ?3 OR message_local_type % 4294967296 = ?3)
               AND message_create_time = ?4
             ORDER BY rowid DESC
             LIMIT 1",
            rusqlite::params![chat_id, local_id, msg_local_type_lo32, create_time],
            |row| row.get(0),
        )
        .ok();

    let Some(blob) = packed else {
        return Ok(None);
    };
    Ok(extract_md5_from_packed_info(&blob))
}

/// 从 `MessageResourceInfo.packed_info` (protobuf) 提取 32 字节 ASCII hex md5。
///
/// 主路径：搜 4 字节 marker `12 22 0a 20`（field=2 LEN, length=34, sub field=1 LEN, length=32），
/// 紧跟 32 字节 ASCII hex。
pub fn extract_md5_from_packed_info(blob: &[u8]) -> Option<String> {
    const MARKER: &[u8; 4] = &[0x12, 0x22, 0x0A, 0x20];
    let start = find_subslice(blob, MARKER)? + MARKER.len();
    let hex = blob.get(start..start + 32)?;
    hex.iter().all(u8::is_ascii_hexdigit).then(|| String::from_utf8_lossy(hex).to_ascii_lowercase())
}

/// 简单的子串扫描（避免拉 memchr/memmem 依赖；blob 通常 < 1KB）
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|w| w == needle)
}

/// 在 `<attach_root>/<md5(chat)>/<YYYY-MM>/Img/<md5>[_t|_h].dat` 下找文件。
///
/// 优先级：full > `_h`（HD thumbnail）> `_t`（thumbnail）。返回最优的一个；
/// 找不到返回 None。
///
/// `attach_root` = `<wxchat_base>/msg/attach`。
/// 按 `create_time` 找当月和前后各一个月的 `<YYYY-MM>` 子目录：
/// 微信按收到时间归档，有时和消息时间差 1 个月。
pub fn find_dat_file(
    attach_root: &Path,
    chat: &str,
    file_md5: &str,
    create_time: i64,
) -> Option<PathBuf> {
    let chat_dir = attach_root.join(format!("{:x}", md5::compute(chat.as_bytes())));
    three_month_candidates(create_time)
        .iter()
        .find_map(|ym| pick_best_in_img_dir(&chat_dir.join(ym).join("Img"), file_md5))
}

fn pick_best_in_img_dir(img_dir: &Path, file_md5: &str) -> Option<PathBuf> {
    if !img_dir.is_dir() {
        return None;
    }
    let full = img_dir.join(format!("{}.dat", file_md5));
    if full.is_file() {
        return Some(full);
    }
    let hd = img_dir.join(format!("{}_h.dat", file_md5));
    if hd.is_file() {
        return Some(hd);
    }
    let thumb = img_dir.join(format!("{}_t.dat", file_md5));
    if thumb.is_file() {
        return Some(thumb);
    }
    None
}

/// 消息所在的月份和前后各一个月（按日历月算，`YYYY-MM`）
fn three_month_candidates(unix_ts: i64) -> Vec<String> {
    use jiff::ToSpan;
    let Ok(time) = jiff::Timestamp::from_second(unix_ts) else {
        return Vec::new();
    };
    let month = time.to_zoned_datetime(jiff::tz::TimeZone::system()).date().first_of_month();
    [-1, 0, 1]
        .into_iter()
        .filter_map(|n| month.checked_add(n.months()).ok())
        .map(|date| date.strftime("%Y-%m").to_string())
        .collect()
}

/// 找到图片消息对应的本地 .dat 文件。`base` 是账号目录 `xwechat_files/<wxid>`。
pub fn find_image(conn: &Connection, base: &Path, id: &AttachmentId) -> Result<PathBuf> {
    let md5 = lookup_md5(conn, &id.chat, id.local_id, id.create_time, 3)?
        .context("微信的资源库里没有这张图")?;
    let attach_root = base.join("msg").join("attach");
    find_dat_file(&attach_root, &id.chat, &md5, id.create_time)
        .context("本地没有这张图，可能还没在微信里点开过，或已被清理")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_md5_from_packed_info_finds_hex() {
        let blob = |parts: &[&[u8]]| parts.concat();
        let marker: &[u8] = &[0x12, 0x22, 0x0A, 0x20];
        let cases = [
            // 有 12 22 0a 20 标记
            (blob(&[&[0xAA, 0xBB, 0xCC], marker, b"deadbeefcafebabe1234567890abcdef", &[0xFF, 0xFF]]), Some("deadbeefcafebabe1234567890abcdef")),
            // 没有标记
            (blob(&[&[0xFF, 0x00], b"00112233445566778899aabbccddeeff", &[0x01]]), None),
            // 文件的 md5 都是小写，统一转小写才对得上
            (blob(&[marker, b"DEADBEEFCAFEBABE1234567890ABCDEF"]), Some("deadbeefcafebabe1234567890abcdef")),
            (vec![0; 16], None),
        ];
        for (blob, want) in cases {
            assert_eq!(extract_md5_from_packed_info(&blob).as_deref(), want);
        }
    }

    #[test]
    fn lookup_md5_requires_exact_create_time() {
        let dir = crate::test_dir::TempDir::new("attach");
        let db_path = dir.join("message_resource.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE ChatName2Id (user_name TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ChatName2Id (rowid, user_name) VALUES (1, 'room@chatroom')",
            [],
        )
        .unwrap();
        conn.execute(
            "CREATE TABLE MessageResourceInfo (
                chat_id INTEGER,
                message_local_id INTEGER,
                message_local_type INTEGER,
                message_create_time INTEGER,
                packed_info BLOB
            )",
            [],
        )
        .unwrap();

        let old_blob = {
            let mut blob = vec![0x12, 0x22, 0x0A, 0x20];
            blob.extend_from_slice(b"11111111111111111111111111111111");
            blob
        };
        let new_blob = {
            let mut blob = vec![0x12, 0x22, 0x0A, 0x20];
            blob.extend_from_slice(b"22222222222222222222222222222222");
            blob
        };

        conn.execute(
            "INSERT INTO MessageResourceInfo
             (chat_id, message_local_id, message_local_type, message_create_time, packed_info)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![1i64, 7i64, 3i64, 1000i64, old_blob],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO MessageResourceInfo
             (chat_id, message_local_id, message_local_type, message_create_time, packed_info)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![1i64, 7i64, 3i64, 2000i64, new_blob],
        )
        .unwrap();

        let old = lookup_md5(&conn, "room@chatroom", 7, 1000, 3)
            .unwrap()
            .unwrap();
        let new = lookup_md5(&conn, "room@chatroom", 7, 2000, 3)
            .unwrap()
            .unwrap();
        let other = lookup_md5(&conn, "room@chatroom", 7, 1500, 3).unwrap();
        assert!(other.is_none());
        assert_eq!(old, "11111111111111111111111111111111");
        assert_eq!(new, "22222222222222222222222222222222");
    }

    #[test]
    fn three_month_candidates_includes_prev_curr_next() {
        let months = |y, m, d| {
            let ts = jiff::civil::date(y, m, d).at(12, 0, 0, 0);
            three_month_candidates(ts.to_zoned_datetime(jiff::tz::TimeZone::system()).unwrap().timestamp().as_second())
        };
        assert_eq!(months(2025, 8, 15), ["2025-07", "2025-08", "2025-09"]);
        // 月初、月末不能跳过 2 月；跨年也要对
        assert_eq!(months(2026, 3, 1), ["2026-02", "2026-03", "2026-04"]);
        assert_eq!(months(2026, 1, 31), ["2025-12", "2026-01", "2026-02"]);
        assert_eq!(months(2025, 12, 31), ["2025-11", "2025-12", "2026-01"]);
    }

    #[test]
    fn pick_best_prefers_full_then_h_then_t() {
        let tmp = crate::test_dir::TempDir::new("attach");
        let img = tmp.join("Img");
        std::fs::create_dir_all(&img).unwrap();
        let md5 = "abcd1234";
        std::fs::write(img.join(format!("{}_t.dat", md5)), b"thumb").unwrap();
        std::fs::write(img.join(format!("{}_h.dat", md5)), b"hd").unwrap();
        // 只有 _t / _h 时取 _h
        assert_eq!(
            pick_best_in_img_dir(&img, md5).unwrap().file_name().unwrap(),
            format!("{}_h.dat", md5).as_str()
        );
        // 加 full 后取 full
        std::fs::write(img.join(format!("{}.dat", md5)), b"full").unwrap();
        assert_eq!(
            pick_best_in_img_dir(&img, md5).unwrap().file_name().unwrap(),
            format!("{}.dat", md5).as_str()
        );
    }
}
