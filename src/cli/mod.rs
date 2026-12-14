mod history;
mod init;
mod output;

use crate::data::{self, meta::{BIZ_SHARD, MESSAGE_SHARD}, new_messages::{self as nm, Progress}, query as q};
use anyhow::Result;
use clap::{Parser, Subcommand};

/// wx — 微信本地数据 CLI
#[derive(Parser)]
// 同一个参数写两次时以后一个为准：翻页时直接在原命令后面加提示里的 --until
#[command(name = "wx", version = env!("CARGO_PKG_VERSION"), about = "wx — 微信本地数据 CLI", args_override_self = true)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 初始化：检测数据目录并扫描加密密钥；再运行一次会补上新的，仍有效的旧密钥保留
    Init,
    /// 列出最近会话
    Sessions {
        /// 会话数量
        #[arg(short = 'n', long, default_value = "20", value_parser = at_least_one)]
        limit: usize,
        /// 只看有未读消息的
        #[arg(long)]
        unread: bool,
        /// 只看这些类型，逗号分隔，如 --filter private,group
        #[arg(long, value_name = "TYPES", value_delimiter = ',',
              value_parser = ["private", "group", "official_account", "folded"])]
        filter: Vec<String>,
        /// 输出完整数据（JSON）
        #[arg(long)]
        json: bool,
    },
    /// 查看聊天记录
    History {
        /// 好友或群的名字；不写就是会话列表里的所有聊天（从会话列表删掉的聊天要写名字查）
        chat: Option<String>,
        /// 消息数量
        #[arg(short = 'n', long, default_value = "50", value_parser = at_least_one)]
        limit: usize,
        /// 起始时间：YYYY-MM-DD、YYYY-MM-DD HH:MM 或 Unix 秒
        #[arg(long, value_parser = history::parse_time)]
        since: Option<i64>,
        /// 结束时间（含）：写法同 --since，只写日期算到当天结束；翻页时按提示加
        #[arg(long, value_parser = history::parse_time_end)]
        until: Option<i64>,
        #[arg(long = "type", value_name = "TYPE", help = format!("消息类型：{}，或数字编号", history::msg_type_names()), value_parser = history::parse_msg_type)]
        msg_type: Option<i64>,
        /// 存成文件，不显示在屏幕上
        #[arg(short = 'o', long)]
        output: Option<std::path::PathBuf>,
        /// 输出完整数据（JSON）
        #[arg(long)]
        json: bool,
    },
    /// 搜索消息
    Search {
        /// 搜索关键词
        keyword: String,
        /// 限定聊天（可多次指定）
        #[arg(long = "in", value_name = "CHAT")]
        chats: Vec<String>,
        /// 结果数量
        #[arg(short = 'n', long, default_value = "20", value_parser = at_least_one)]
        limit: usize,
        /// 起始时间：YYYY-MM-DD、YYYY-MM-DD HH:MM 或 Unix 秒
        #[arg(long, value_parser = history::parse_time)]
        since: Option<i64>,
        /// 结束时间（含）：写法同 --since，只写日期算到当天结束
        #[arg(long, value_parser = history::parse_time_end)]
        until: Option<i64>,
        #[arg(long = "type", value_name = "TYPE", help = format!("消息类型：{}，或数字编号", history::msg_type_names()), value_parser = history::parse_msg_type)]
        msg_type: Option<i64>,
        /// 输出完整数据（JSON）
        #[arg(long)]
        json: bool,
    },
    /// 查看联系人
    Contacts {
        /// 按名字过滤
        #[arg(short = 'q', long)]
        query: Option<String>,
        /// 显示数量
        #[arg(short = 'n', long, default_value = "50", value_parser = at_least_one)]
        limit: usize,
        /// 输出完整数据（JSON）
        #[arg(long)]
        json: bool,
    },
    /// 查看群成员
    Members {
        /// 群聊名称（支持模糊匹配）
        chat: String,
        /// 输出完整数据（JSON）
        #[arg(long)]
        json: bool,
    },
    /// 获取自上次检查以来的新消息
    NewMessages {
        /// 显示数量上限（没显示的下次接着显示）
        #[arg(short = 'n', long, default_value = "200", value_parser = at_least_one)]
        limit: usize,
        /// 输出完整数据（JSON）
        #[arg(long)]
        json: bool,
    },
    /// 查看微信收藏内容
    Favorites {
        /// 显示数量
        #[arg(short = 'n', long, default_value = "50", value_parser = at_least_one)]
        limit: usize,
        /// 类型过滤 [text|image|voice|video|article|file|chat|note|miniprogram]
        #[arg(long = "type", value_name = "TYPE", value_parser = parse_fav_type)]
        fav_type: Option<i64>,
        /// 内容关键词搜索
        #[arg(short = 'q', long)]
        query: Option<String>,
        /// 输出完整数据（JSON）
        #[arg(long)]
        json: bool,
    },
    /// 查询公众号文章推送（本地缓存）
    BizArticles {
        /// 显示数量
        #[arg(short = 'n', long, default_value = "50", value_parser = at_least_one)]
        limit: usize,
        /// 限定公众号（名称模糊匹配）
        #[arg(long)]
        account: Option<String>,
        /// 起始时间：YYYY-MM-DD、YYYY-MM-DD HH:MM 或 Unix 秒
        #[arg(long, value_parser = history::parse_time)]
        since: Option<i64>,
        /// 结束时间（含）：写法同 --since，只写日期算到当天结束
        #[arg(long, value_parser = history::parse_time_end)]
        until: Option<i64>,
        /// 只看有未读的公众号，每个公众号取最新 1 篇
        #[arg(long)]
        unread: bool,
        /// 输出完整数据（JSON）
        #[arg(long)]
        json: bool,
    },
    /// 看朋友圈，或搜索朋友圈
    Sns {
        /// 正文里的关键词；不写就是最近的朋友圈
        keyword: Option<String>,
        /// 只看某个人的
        #[arg(long)]
        user: Option<String>,
        /// 看别人给你的点赞和评论
        #[arg(long, conflicts_with_all = ["keyword", "user"])]
        notifications: bool,
        /// 显示数量
        #[arg(short = 'n', long, default_value = "20", value_parser = at_least_one)]
        limit: usize,
        /// 起始时间：YYYY-MM-DD、YYYY-MM-DD HH:MM 或 Unix 秒
        #[arg(long, value_parser = history::parse_time)]
        since: Option<i64>,
        /// 结束时间（含）：写法同 --since，只写日期算到当天结束
        #[arg(long, value_parser = history::parse_time_end)]
        until: Option<i64>,
        /// 输出完整数据（JSON）
        #[arg(long)]
        json: bool,
    },
    /// 导出聊天里的图片或语音（语音存成 wav）
    Extract {
        /// 聊天记录里图片或语音的 attachment_id
        attachment_id: String,
        /// 输出文件，如 a.jpg、a.wav
        #[arg(short = 'o', long)]
        output: String,
        /// 目标已存在时覆盖
        #[arg(long)]
        overwrite: bool,
        /// 输出完整数据（JSON）
        #[arg(long)]
        json: bool,
    },
}

pub fn run() {
    let cli = Cli::parse();
    if let Err(e) = dispatch(cli) {
        eprintln!("错误: {:#}", e);
        std::process::exit(1);
    }
}

/// -n 至少是 1：-n 0 没有用途，new-messages 还会把消息都记成已读
fn at_least_one(value: &str) -> Result<usize, String> {
    match value.parse() {
        Ok(0) => Err("至少是 1".into()),
        Ok(n) => Ok(n),
        Err(_) => Err("要写正整数".into()),
    }
}

/// 收藏类型名 -> 微信里的编号
fn parse_fav_type(value: &str) -> Result<i64, String> {
    let types = crate::data::query::FAV_TYPES;
    types.iter().find(|(_, name)| *name == value).map(|(code, _)| *code).ok_or_else(|| {
        let names: Vec<_> = types.iter().map(|(_, name)| *name).collect();
        format!("可选 {}", names.join(" / "))
    })
}

fn dispatch(cli: Cli) -> Result<()> {
    let data = match cli.command {
        Commands::Init => return init::cmd_init(),
        Commands::NewMessages { limit, json } => {
            let file = crate::config::cli_dir().join("last_check.json");
            let progress: Option<Progress> =
                std::fs::read(&file).ok().and_then(|data| serde_json::from_slice(&data).ok());
            let mut data = data::run(Some(MESSAGE_SHARD), |db, names| nm::new_messages(db, names, progress, limit))?;
            let progress = data.as_object_mut().and_then(|data| data.remove("progress"));
            // 先显示再记进度：中途出错的话，下次还会显示
            output::print(&data, json)?;
            if let Some(progress) = progress {
                std::fs::write(&file, progress.to_string())?;
            }
            return Ok(());
        }
        Commands::History { chat, limit, since, until, msg_type, output, json } => {
            let data = data::run(Some(MESSAGE_SHARD), |db, names| {
                q::q_history(db, names, chat.as_deref(), limit, since, until, msg_type)
            })?;
            return match output {
                Some(path) => output::save(&data, json, &path),
                None => output::print(&data, json),
            };
        }
        Commands::Sessions { limit, unread, filter, json } => {
            (data::run(None, |db, names| q::q_sessions(db, names, limit, unread, &filter))?, json)
        }
        Commands::Search { keyword, chats, limit, since, until, msg_type, json } => {
            let chats = (!chats.is_empty()).then_some(chats);
            let data = data::run(Some(MESSAGE_SHARD), |db, names| {
                q::q_search(db, names, &keyword, chats, limit, since, until, msg_type)
            })?;
            (data, json)
        }
        Commands::Contacts { query, limit, json } => {
            (data::run(None, |_, names| q::q_contacts(names, query.as_deref(), limit))?, json)
        }
        Commands::Members { chat, json } => (data::run(None, |db, names| q::q_members(db, names, &chat))?, json),
        Commands::Favorites { limit, fav_type, query, json } => {
            (data::run(None, |db, names| q::q_favorites(db, names, limit, fav_type, query))?, json)
        }
        Commands::BizArticles { limit, account, since, until, unread, json } => {
            let data = data::run(Some(BIZ_SHARD), |db, names| {
                q::q_biz_articles(db, names, limit, account, since, until, unread)
            })?;
            (data, json)
        }
        Commands::Sns { keyword, user, notifications, limit, since, until, json } => {
            let data = data::run(None, |db, names| {
                if notifications {
                    q::q_sns_notifications(db, names, limit, since, until)
                } else {
                    q::q_sns_feed(db, names, keyword.as_deref(), limit, since, until, user.as_deref())
                }
            })?;
            (data, json)
        }
        Commands::Extract { attachment_id, output, overwrite, json } => {
            // 结果里显示完整路径；导出附件用不到联系人，不读
            let output = std::path::absolute(output)?.to_string_lossy().into_owned();
            (crate::attachment::extract(&data::open()?, &attachment_id, &output, overwrite)?, json)
        }
    };
    output::print(&data.0, data.1)
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::Parser;

    #[test]
    fn history_needs_no_options() {
        let cli = Cli::try_parse_from(["wx", "history"]).unwrap();
        let super::Commands::History { chat, since, until, .. } = cli.command else {
            panic!("expected History");
        };
        assert_eq!(chat, None);
        assert_eq!([since, until], [None; 2]);
    }

    #[test]
    fn dates_become_timestamps_when_parsing() {
        let cli = Cli::try_parse_from(["wx", "search", "k", "--since", "2026-01-02", "--until", "2026-01-02"]).unwrap();
        let super::Commands::Search { since: Some(since), until: Some(until), .. } = cli.command else {
            panic!("expected Search with dates");
        };
        assert_eq!(until - since, 86_399);
        let cli = Cli::try_parse_from(["wx", "search", "k", "--since", "2026-01-02 10:30", "--until", "2026-01-02 10:30"]).unwrap();
        let super::Commands::Search { since: Some(since), until: Some(until), .. } = cli.command else {
            panic!("expected Search with times");
        };
        assert_eq!(until - since, 59);
        // 翻页时把提示里的 --until 加在原命令后面，后一个为准
        let cli = Cli::try_parse_from(["wx", "history", "--until", "2026-01-02", "--until", "1700000000"]).unwrap();
        let super::Commands::History { until, .. } = cli.command else { panic!("expected History") };
        assert_eq!(until, Some(1_700_000_000));
        let cli = Cli::try_parse_from(["wx", "history", "--since", "1700000000"]).unwrap();
        let super::Commands::History { since, .. } = cli.command else { panic!("expected History") };
        assert_eq!(since, Some(1_700_000_000));
        let Err(err) = Cli::try_parse_from(["wx", "history", "--since", "20260415"]) else {
            panic!("8-digit date should fail");
        };
        assert!(err.to_string().contains("2026-04-15"), "{err}");
        let Err(err) = Cli::try_parse_from(["wx", "favorites", "--type", "music"]) else {
            panic!("unknown favorite type should fail");
        };
        assert!(err.to_string().contains("可选 text"), "{err}");
    }

    #[test]
    fn every_limit_rejects_zero() {
        let Err(err) = Cli::try_parse_from(["wx", "new-messages", "-n", "0"]) else {
            panic!("-n 0 应该报错");
        };
        assert!(err.to_string().contains("至少是 1"), "{err}");
        assert!(Cli::try_parse_from(["wx", "new-messages", "-n", "1"]).is_ok());
        for cmd in ["sessions", "history", "search", "contacts", "favorites", "biz-articles", "sns"] {
            let mut args = vec!["wx", cmd, "-n", "0"];
            if cmd == "search" {
                args.insert(2, "kw");
            }
            assert!(Cli::try_parse_from(args).is_err(), "{cmd} -n 0 应该报错");
        }
    }

    #[test]
    fn clap_rejects_unknown_type_before_dispatch() {
        let err = match Cli::try_parse_from(["wx", "history", "x", "--type", "nope"]) {
            Ok(_) => panic!("unknown --type must fail at clap parse"),
            Err(e) => e,
        };
        assert_eq!(err.kind(), clap::error::ErrorKind::ValueValidation, "{err}");
        assert!(err.to_string().contains("nope"), "{err}");
    }
}
