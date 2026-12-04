/// 输出格式
pub enum Fmt {
    Yaml,
    Json,
}

/// 默认 YAML，--json 时输出 JSON
pub fn resolve(json: bool) -> Fmt {
    if json {
        Fmt::Json
    } else {
        Fmt::Yaml
    }
}

pub fn render(value: &serde_json::Value, fmt: &Fmt) -> anyhow::Result<String> {
    Ok(match fmt {
        Fmt::Json => serde_json::to_string_pretty(value)? + "\n",
        Fmt::Yaml => serde_yaml::to_string(value)?,
    })
}

pub fn print_value(value: &serde_json::Value, fmt: &Fmt) -> anyhow::Result<()> {
    print!("{}", render(value, fmt)?);
    Ok(())
}

pub fn print_response(data: &serde_json::Value, json: bool) -> anyhow::Result<()> {
    print_value(data, &resolve(json))
}

pub fn emit_warnings(data: &serde_json::Value) {
    if let Some(warning) = data["warning"].as_str() {
        eprintln!("[wx] 警告：{}", warning);
    }
}
