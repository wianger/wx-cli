//! 查询微信数据库。各文件共用这里的引入。

mod appmsg;
mod biz;
mod favorites;
mod groups;
mod history;
mod message;
mod names;
mod search;
mod sessions;
mod sns;
mod xml;
#[cfg(test)]
mod tests;

pub use biz::q_biz_articles;
pub use favorites::{q_favorites, FAV_TYPES};
pub use groups::q_members;
pub use history::q_history;
pub use names::{load_names, q_contacts, Names};
pub use search::q_search;
pub use sessions::q_sessions;
pub use sns::{q_sns_feed, q_sns_notifications};

pub(crate) use appmsg::{collapse_text, format_byte_size};
pub(crate) use message::{fmt_time, MSG_TYPES};
pub(super) use groups::load_group_nickname_maps;
pub(super) use message::{load_id2u, read_message, ChatContext};
pub(super) use names::{chat_type_of, session_timestamps};

use appmsg::*;
use groups::*;
use history::*;
use message::*;
use names::*;
use sessions::*;
use xml::*;

use anyhow::{Context, Result};
use roxmltree::{Document, Node};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use crate::attachment::{normalize_wxid, AttachmentId};
use super::db::Db;

/// 拼查询条件：几个可选条件用 AND 连起来，参数按顺序跟着
#[derive(Default)]
pub(super) struct Filter {
    clauses: Vec<String>,
    params: Vec<Box<dyn rusqlite::ToSql>>,
}

impl Filter {
    /// 加一个条件；`value` 为 None 时不加
    pub fn and(&mut self, clause: &str, value: Option<impl rusqlite::ToSql + 'static>) {
        if let Some(value) = value {
            self.clauses.push(clause.to_string());
            self.params.push(Box::new(value));
        }
    }

    /// 加一个不带参数的条件
    pub fn and_sql(&mut self, clause: &str) {
        self.clauses.push(clause.to_string());
    }

    /// 消息类型：带子类型（如文件、链接）的精确匹配；只有低 32 位时按大类匹配
    pub fn msg_type(&mut self, msg_type: i64) {
        let clause = if msg_type >> 32 != 0 { "local_type = ?" } else { "(local_type & 4294967295) = ?" };
        self.and(clause, Some(msg_type));
    }

    /// `WHERE ...`，没有条件时是空串
    pub fn sql(&self) -> String {
        if self.clauses.is_empty() { String::new() } else { format!("WHERE {}", self.clauses.join(" AND ")) }
    }

    /// 条件的参数，后面再跟上 `extra`（如 LIMIT）
    pub fn params<'a>(&'a self, extra: &'a [i64]) -> Vec<&'a dyn rusqlite::ToSql> {
        let extra = extra.iter().map(|v| v as &dyn rusqlite::ToSql);
        self.params.iter().map(|p| p.as_ref()).chain(extra).collect()
    }
}

/// 单测用：内存里一张消息表 Msg_test（一条消息）和 Name2Id（rowid 42 是 wxid_alice）
#[cfg(test)]
pub(super) mod test_db {
    use rusqlite::{Connection, ToSql};

    /// 引用消息（appmsg 子类型 57）和它整理后的显示
    pub const QUOTE_TYPE: i64 = (57 << 32) | 49;
    pub const QUOTE_XML: &str = r#"<msg><appmsg><title>我也没有用ai啊</title><type>57</type><content /><refermsg><displayname>不再熬夜</displayname><content>昨天用 claude 爬小红书数据来着</content></refermsg></appmsg></msg>"#;
    pub const QUOTE_SHOWN: &str = "[引用] 我也没有用ai啊\n  \u{21b3} 不再熬夜: 昨天用 claude 爬小红书数据来着";

    pub fn one_message(local_type: i64, sender_id: i64, content: impl ToSql, ct: i64) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE Name2Id(user_name TEXT);
             INSERT INTO Name2Id(rowid, user_name) VALUES (42, 'wxid_alice');
             CREATE TABLE Msg_test(local_id INTEGER, local_type INTEGER, create_time INTEGER,
                real_sender_id INTEGER, message_content BLOB, WCDB_CT_message_content INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO Msg_test VALUES (1, ?1, 1775146911, ?2, ?3, ?4)",
            rusqlite::params![local_type, sender_id, content, ct],
        )
        .unwrap();
        conn
    }
}
