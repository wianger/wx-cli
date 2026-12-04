use super::output::{emit_warnings, print_response};
use super::transport;
use crate::ipc::Request;
use anyhow::Result;

pub fn cmd_sessions(limit: usize, json: bool) -> Result<()> {
    let resp = transport::send(Request::Sessions {
        limit,
    })?;
    emit_warnings(&resp.data);
    print_response(&resp.data, json)
}
