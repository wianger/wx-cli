use super::{output, transport};
use crate::config;
use crate::daemon::new_messages::Progress;
use crate::ipc::Request;
use anyhow::Result;

pub fn cmd_new_messages(limit: usize, json: bool) -> Result<()> {
    let file = config::cli_dir().join("last_check.json");
    let progress: Option<Progress> = std::fs::read(&file)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok());
    let mut data = transport::send(Request::NewMessages { progress, limit })?.data;
    let progress = data.as_object_mut().and_then(|data| data.remove("progress"));
    // 先显示再记进度：中途出错的话，下次还会显示
    output::print(&data, json)?;
    if let Some(progress) = progress {
        std::fs::write(&file, progress.to_string())?;
    }
    Ok(())
}
