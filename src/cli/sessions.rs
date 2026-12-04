use super::output;
use super::transport;
use crate::ipc::Request;
use anyhow::Result;

pub fn cmd_sessions(limit: usize, unread: bool, filter: Vec<String>, json: bool) -> Result<()> {
    let resp = transport::send(Request::Sessions { limit, unread, filter })?;
    output::print(&resp.data, json)
}
