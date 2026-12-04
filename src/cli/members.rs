use anyhow::Result;
use crate::ipc::Request;
use super::transport;
use super::output;

pub fn cmd_members(chat: String, json: bool) -> Result<()> {
    let resp = transport::send(Request::Members { chat })?;
    output::print(&resp.data, json)
}
