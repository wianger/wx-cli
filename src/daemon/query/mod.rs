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
pub use favorites::q_favorites;
pub use groups::q_members;
pub use history::q_history;
pub use names::{fresh_names, load_names, q_contacts, Names};
pub use search::q_search;
pub use sessions::q_sessions;
pub use sns::{q_sns_feed, q_sns_notifications};

pub(super) use groups::load_group_nickname_maps;
pub(super) use message::{load_id2u, read_message, ChatContext};
pub(super) use names::{chat_type_of, session_timestamps};

use appmsg::*;
use groups::*;
use history::*;
use message::*;
use names::*;
use search::*;
use sessions::*;
use xml::*;

use anyhow::{Context, Result};
use chrono::{Local, TimeZone};
use regex::Regex;
use roxmltree::{Document, Node};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use crate::attachment::{normalize_wxid, AttachmentId};
use super::db::Db;
