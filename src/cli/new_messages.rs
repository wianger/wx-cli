use super::output;
use crate::config;
use crate::data::{self, meta::MESSAGE_SHARD, new_messages::{self as nm, Progress}};
use anyhow::Result;

pub fn cmd_new_messages(limit: usize, json: bool) -> Result<()> {
    let file = config::cli_dir().join("last_check.json");
    let progress: Option<Progress> = std::fs::read(&file)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok());
    let mut data = data::run(Some(MESSAGE_SHARD), |db, names| nm::new_messages(db, names, progress, limit))?;
    let progress = data.as_object_mut().and_then(|data| data.remove("progress"));
    // 先显示再记进度：中途出错的话，下次还会显示
    output::print(&data, json)?;
    if let Some(progress) = progress {
        std::fs::write(&file, progress.to_string())?;
    }
    Ok(())
}
