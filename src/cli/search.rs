use super::history::{parse_time, parse_time_end};
use super::output;
use super::transport;
use crate::ipc::Request;
use anyhow::Result;

pub fn cmd_search(
    keyword: String,
    chats: Vec<String>,
    limit: usize,
    since: Option<String>,
    until: Option<String>,
    msg_type: Option<i64>,
    json: bool,
) -> Result<()> {
    let since_ts = since.as_deref().map(parse_time).transpose()?;
    let until_ts = until.as_deref().map(parse_time_end).transpose()?;
    let chats_opt = if chats.is_empty() { None } else { Some(chats) };

    let req = Request::Search {
        keyword,
        chats: chats_opt,
        limit,
        since: since_ts,
        until: until_ts,
        msg_type,
    };

    let resp = transport::send(req)?;
    output::print(&resp.data, json)
}
