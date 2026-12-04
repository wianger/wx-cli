use super::output;
use super::transport;
use crate::ipc::Request;
use anyhow::Result;
use std::collections::HashMap;

fn state_file() -> std::path::PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join(".wx-cli")
        .join("last_check.json")
}

/// 上次检查到每个会话的什么时间：{ "sessions": { "username": timestamp } }
fn load_state() -> Option<HashMap<String, i64>> {
    let data = std::fs::read_to_string(state_file()).ok()?;
    let mut value: serde_json::Value = serde_json::from_str(&data).ok()?;
    serde_json::from_value(value["sessions"].take()).ok()
}

fn save_state(new_state: &HashMap<String, i64>) -> Result<()> {
    let path = state_file();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        &path,
        serde_json::to_string(&serde_json::json!({ "sessions": new_state }))?,
    )?;
    Ok(())
}

pub fn cmd_new_messages(limit: usize, json: bool) -> Result<()> {
    let state = load_state();
    let mut data = transport::send(Request::NewMessages { state, limit })?.data;
    if let Some(progress) = data.as_object_mut().and_then(|data| data.remove("new_state")) {
        // 先显示再记进度：中途出错的话，下次还会显示
        output::print(&data, json)?;
        save_state(&serde_json::from_value(progress)?)?;
    }
    Ok(())
}
