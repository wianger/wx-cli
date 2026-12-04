use anyhow::Result;
use crate::ipc::Request;
use super::transport;
use super::output;

fn parse_fav_type(s: &str) -> Option<i64> {
    match s {
        "text"    => Some(1),
        "image"   => Some(2),
        "article" => Some(5),
        "video"   => Some(4),
        "file"    => Some(8),
        "chat"    => Some(14),
        "note"    => Some(18),
        _         => None,
    }
}

pub fn cmd_favorites(
    limit: usize,
    fav_type: Option<String>,
    query: Option<String>,
    json: bool,
) -> Result<()> {
    let type_val = fav_type.as_deref().and_then(parse_fav_type);
    let resp = transport::send(Request::Favorites { limit, fav_type: type_val, query })?;
    output::print(&resp.data, json)
}
