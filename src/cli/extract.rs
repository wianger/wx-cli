use anyhow::Result;

use crate::ipc::Request;
use super::output::{print_value, resolve};
use super::transport;

/// `wx extract` — 把聊天里的图片或语音导出成文件
pub fn cmd_extract(
    attachment_id: String,
    output: String,
    overwrite: bool,
    json: bool,
) -> Result<()> {
    // daemon 的当前目录和这里不同，相对路径要先换成绝对路径
    let output = std::path::absolute(output)?.to_string_lossy().into_owned();
    let req = Request::Extract {
        attachment_id,
        output,
        overwrite,
    };
    let resp = transport::send(req)?;
    print_value(&resp.data, &resolve(json))
}
