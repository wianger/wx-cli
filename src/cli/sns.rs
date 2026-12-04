use super::history::{parse_time, parse_time_end};
use super::output::{emit_warnings, print_response};
use super::transport;
use crate::ipc::Request;
use anyhow::Result;

pub fn cmd_sns(
    keyword: Option<String>,
    user: Option<String>,
    notifications: bool,
    limit: usize,
    since: Option<String>,
    until: Option<String>,
    json: bool,
) -> Result<()> {
    let resp = transport::send(Request::Sns {
        keyword,
        user,
        notifications,
        limit,
        since: since.as_deref().map(parse_time).transpose()?,
        until: until.as_deref().map(parse_time_end).transpose()?,
    })?;
    emit_warnings(&resp.data);
    print_response(&resp.data, json)
}
