//! `wx doctor` — 环境 / 密钥 / 分片健康检查（多数项无需 daemon）

use anyhow::Result;
use serde_json::json;
#[cfg(target_os = "macos")]
use std::path::Path;
#[cfg(not(any(windows, target_os = "linux")))]
use std::process::Command;

use crate::config;
use crate::scanner::{self, KeyEntry};

#[derive(Debug)]
struct Check {
    name: String,
    ok: bool,
    detail: String,
    fix: Option<String>,
}

/// 有检查没通过时以 1 退出，脚本可以直接判断。
pub fn cmd_doctor(json: bool) -> Result<()> {
    let checks = run_checks();
    let all_ok = checks.iter().all(|c| c.ok);
    if json {
        let arr: Vec<_> = checks
            .iter()
            .map(|c| {
                json!({
                    "name": c.name,
                    "ok": c.ok,
                    "detail": c.detail,
                    "fix": c.fix,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&json!({ "checks": arr }))?);
    } else {
        for c in &checks {
            let icon = if c.ok { "✓" } else { "✗" };
            println!("{}  {:<28} {}", icon, c.name, c.detail);
        }
        let fixes: Vec<_> = checks
            .iter()
            .filter(|c| !c.ok)
            .filter_map(|c| c.fix.as_ref())
            .collect();
        if !fixes.is_empty() {
            println!("\n--- 修复建议 ---");
            for f in fixes {
                println!("{f}");
            }
        }
        if all_ok {
            println!("\n全部检查通过。");
        } else {
            println!(
                "\n存在未通过项。补密钥：{}{}",
                config::RECOMMENDED_KEY_EXTRACT,
                if cfg!(target_os = "macos") {
                    "\n（本机 GUI Terminal + 等待时打开相关聊天；SIP 无需关闭）"
                } else {
                    ""
                }
            );
        }
    }
    if !all_ok {
        std::process::exit(1);
    }
    Ok(())
}

fn run_checks() -> Vec<Check> {
    let mut out = Vec::new();

    // WeChat process
    let wechat_pid = find_wechat_pid();
    out.push(Check {
        name: "WeChat 进程".into(),
        // 只有提取密钥（init）和 Windows 第一次导出图片需要微信开着，平时不算失败
        ok: true,
        detail: wechat_pid
            .map(|p| format!("PID {p}"))
            .unwrap_or_else(|| "未运行（查询不受影响；wx init 和第一次导出图片时需要）".into()),
        fix: Some(
            "请先登录并保持微信运行；如果微信已经打开，说明当前环境（如沙箱）看不到它，\
             请在普通终端里运行"
                .into(),
        ),
    });

    // SIP — 非致命；状态仅供参考
    #[cfg(target_os = "macos")]
    {
        let sip = Command::new("csrutil").arg("status").output().ok();
        let text = sip
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        let detail = if text.is_empty() {
            "未知（取钥不依赖关闭 SIP；请用本机 Terminal + sudo）".into()
        } else {
            format!(
                "{} — 取钥看 task_for_pid/TCC，不依赖关 SIP",
                text.trim()
            )
        };
        out.push(Check {
            name: "SIP".into(),
            ok: true,
            detail,
            fix: None,
        });
    }

    // codesign
    #[cfg(target_os = "macos")]
    {
        let sig = Command::new("codesign")
            .args(["-dvv", "/Applications/WeChat.app"])
            .output()
            .ok();
        let err = sig
            .as_ref()
            .map(|o| String::from_utf8_lossy(&o.stderr).to_string())
            .unwrap_or_default();
        let kind = if err.contains("adhoc") || err.contains("Signature=adhoc") {
            "ad-hoc"
        } else if err.contains("runtime") || err.contains("0x10000") {
            "Hardened Runtime"
        } else if err.is_empty() {
            "未安装/无法读取"
        } else {
            "其他"
        };
        out.push(Check {
            name: "WeChat 签名".into(),
            ok: Path::new("/Applications/WeChat.app").exists(),
            detail: kind.into(),
            fix: Some("官网包可为 ad-hoc；官方 Developer ID 包请 sudo 内存扫描".into()),
        });
    }

    // lldb
    #[cfg(target_os = "macos")]
    {
        let has_lldb = Command::new("which")
            .arg("lldb")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        out.push(Check {
            name: "lldb".into(),
            ok: has_lldb,
            detail: if has_lldb {
                "可用".into()
            } else {
                "未找到".into()
            },
            fix: Some("xcode-select --install".into()),
        });
    }

    // config
    let cfg = config::load_config().ok();
    out.push(Check {
        name: "config.json".into(),
        ok: cfg.is_some(),
        detail: cfg
            .as_ref()
            .map(|c| c.db_dir.display().to_string())
            .unwrap_or_else(|| "未找到，请先 wx init".into()),
        fix: Some("wx init".into()),
    });

    // keys + missing shards
    if let Some(ref c) = cfg {
        let keys = config::load_keys(&c.keys_file).unwrap_or_default();
        let n_keys = keys.len();
        let known: Vec<_> = keys
            .iter()
            .map(|(db, key)| KeyEntry {
                db_name: db.clone(),
                enc_key: key.clone(),
            })
            .collect();
        out.push(Check {
            name: "数据库密钥".into(),
            ok: n_keys > 0,
            detail: format!("{n_keys} 个密钥"),
            fix: Some(config::RECOMMENDED_KEY_EXTRACT.into()),
        });

        let missing = scanner::list_missing_encrypted_dbs(&c.db_dir, &known);
        let critical: Vec<_> = missing
            .iter()
            .filter(|m| scanner::is_critical_missing_db(&m.rel))
            .cloned()
            .collect();
        let optional: Vec<_> = missing
            .iter()
            .filter(|m| !scanner::is_critical_missing_db(&m.rel))
            .cloned()
            .collect();

        if critical.is_empty() {
            out.push(Check {
                name: "关键分片密钥".into(),
                ok: n_keys > 0,
                detail: if n_keys > 0 {
                    "聊天 / session / contact 齐全".into()
                } else {
                    "无密钥".into()
                },
                fix: None,
            });
        } else {
            let preview = format_missing_preview(&critical, 6);
            let total_mb: f64 = critical.iter().map(|m| m.size as f64).sum::<f64>()
                / (1024.0 * 1024.0);
            out.push(Check {
                name: "关键分片密钥".into(),
                ok: false,
                detail: format!(
                    "{} 个缺失（约 {:.0}MB）：{}",
                    critical.len(),
                    total_mb,
                    preview
                ),
                fix: Some(format!(
                    "{}\n\
                     等待期间在微信中打开对应聊天（触发冷分片加载）：\n\
                     {}",
                    config::RECOMMENDED_KEY_EXTRACT,
                    critical
                        .iter()
                        .take(8)
                        .map(|m| format!("  · {} ({})", m.rel, scanner::format_db_size(m.size)))
                        .collect::<Vec<_>>()
                        .join("\n")
                )),
            });
        }

        if !optional.is_empty() {
            let preview = format_missing_preview(&optional, 4);
            out.push(Check {
                name: "旁路库密钥".into(),
                ok: true, // 不阻断日常查询
                detail: format!(
                    "{} 个可选缺失（如 migrate/*）：{}",
                    optional.len(),
                    preview
                ),
                fix: Some(format!(
                    "一般可忽略；若需要再 {}",
                    config::RECOMMENDED_KEY_EXTRACT
                )),
            });
        }

        // SQLCipher online probe
        if let Some(session_key) = keys.get("session/session.db") {
            let session_path = c.db_dir.join("session/session.db");
            let online =
                crate::crypto::sqlcipher::open_encrypted_readonly(&session_path, session_key);
            out.push(Check {
                name: "SQLCipher 在线打开".into(),
                ok: online.is_ok(),
                detail: if online.is_ok() {
                    "session.db OK".into()
                } else {
                    format!("{:#}", online.err().unwrap())
                },
                fix: Some(format!(
                    "确认密钥与微信版本匹配；{}",
                    config::RECOMMENDED_KEY_EXTRACT
                )),
            });
        }

        // FTS key
        let fts = keys.get("message/message_fts.db");
        out.push(Check {
            name: "message_fts 密钥".into(),
            // 没有也能搜，只是慢一些
            ok: true,
            detail: if fts.is_some() {
                "已配置（search 可走 FTS）".into()
            } else {
                "缺失（search 将回退全库扫描）".into()
            },
            fix: Some(config::RECOMMENDED_KEY_EXTRACT.into()),
        });
    }

    out.push(Check {
        name: "daemon".into(),
        ok: true, // 没运行也正常
        detail: if super::transport::is_alive() {
            "运行中".into()
        } else {
            "未运行（首次查询会自动启动）".into()
        },
        fix: None,
    });

    out
}

fn format_missing_preview(items: &[scanner::MissingDb], max: usize) -> String {
    let parts: Vec<String> = items
        .iter()
        .take(max)
        .map(|m| format!("{} ({})", m.rel, scanner::format_db_size(m.size)))
        .collect();
    if items.len() > max {
        format!("{} …+{}", parts.join(", "), items.len() - max)
    } else {
        parts.join(", ")
    }
}

#[cfg(windows)]
fn find_wechat_pid() -> Option<u32> {
    crate::scanner::windows::find_wechat_pids().first().copied()
}

#[cfg(target_os = "linux")]
fn find_wechat_pid() -> Option<u32> {
    // 进程名是 wechat 或 weixin，和 wx init 用同一个查找
    crate::scanner::linux::find_wechat_pid()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn find_wechat_pid() -> Option<u32> {
    let out = Command::new("pgrep").args(["-x", "WeChat"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .parse()
        .ok()
}

