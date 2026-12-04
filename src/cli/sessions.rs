use super::output::{emit_warnings, print_response};
use super::transport;
use crate::ipc::Request;
use anyhow::Result;

pub fn cmd_sessions(limit: usize, unread: bool, filter: Vec<String>, json: bool) -> Result<()> {
    let resp = transport::send(Request::Sessions { limit, unread, filter })?;
    emit_warnings(&resp.data);
    print_response(&resp.data, json)
}
