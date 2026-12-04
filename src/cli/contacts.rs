use anyhow::Result;
use crate::ipc::Request;
use super::transport;
use super::output;

pub fn cmd_contacts(query: Option<String>, limit: usize, json: bool) -> Result<()> {
    let resp = transport::send(Request::Contacts { query, limit })?;
    output::print(&resp.data, json)
}
