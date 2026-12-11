pub mod biz_articles;
mod read;
pub mod contacts;
pub mod daemon_cmd;
pub mod doctor;
pub mod extract;
pub mod favorites;
pub mod history;
pub(crate) mod init;
#[cfg(windows)]
mod manage_install;
pub mod members;
pub mod new_messages;
pub mod output;
pub mod search;
pub mod sessions;
pub mod sns;
pub mod transport;
pub mod watch;

use anyhow::Result;
use clap::{Parser, Subcommand};

const MSG_TYPE_HELP: &str = "消息类型过滤 [text|image|voice|video|card|sticker|location|link|file|appmsg|call|system|revoke|数字code]";

/// wx — 微信本地数据 CLI
#[derive(Parser)]
#[command(name = "wx", version = env!("CARGO_PKG_VERSION"), about = "wx — 微信本地数据 CLI")]
pub struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 下载并安装最新版（需要登录 gh）
    #[cfg(windows)]
    Update,
    /// 卸载 wx，并删除本机的配置、密钥和日志
    #[cfg(windows)]
    Uninstall {
        /// 不询问，直接卸载
        #[arg(long)]
        yes: bool,
    },
    /// 初始化：检测数据目录并扫描加密密钥
    Init {
        /// 强制重新扫描（与已有有效密钥合并，不会因部分失败而清空）
        #[arg(long)]
        force: bool,
        /// macOS: LLDB hook 等待秒数（0=禁用）。内存扫描配不齐冷分片时，
        /// 在等待期间打开微信会话可捕获 per-DB AES key。
        #[arg(long)]
        hook_seconds: Option<u64>,
    },
    /// 列出最近会话
    Sessions {
        /// 会话数量
        #[arg(short = 'n', long, default_value = "20")]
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
        /// 好友或群的名字；不写就是所有聊天
        chat: Option<String>,
        /// 消息数量
        #[arg(short = 'n', long, default_value = "50")]
        limit: usize,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        /// 翻页：只看比这个时间更旧的消息（Unix 秒或日期；没显示完时会提示怎么加）
        #[arg(long)]
        older_than: Option<String>,
        #[arg(long = "type", value_name = "TYPE", help = MSG_TYPE_HELP, value_parser = history::parse_msg_type_required)]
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
        #[arg(short = 'n', long, default_value = "20")]
        limit: usize,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        #[arg(long = "type", value_name = "TYPE", help = MSG_TYPE_HELP, value_parser = history::parse_msg_type_required)]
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
        #[arg(short = 'n', long, default_value = "50")]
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
        #[arg(short = 'n', long, default_value = "50")]
        limit: usize,
        /// 类型过滤 [text|image|video|article|file|chat|note]
        #[arg(long = "type", value_name = "TYPE",
              value_parser = ["text", "image", "video", "article", "file", "chat", "note"])]
        fav_type: Option<String>,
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
        #[arg(short = 'n', long, default_value = "50")]
        limit: usize,
        /// 限定公众号（名称模糊匹配）
        #[arg(long)]
        account: Option<String>,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
        /// 只看有未读的公众号，每个公众号取最新 1 篇
        #[arg(long)]
        unread: bool,
        /// 输出完整数据（JSON）
        #[arg(long)]
        json: bool,
    },
    /// 读公众号文章的正文（用本机浏览器打开网页）
    Read {
        /// 文章链接；不写就是关注的公众号今天发的文章
        url: Option<String>,
        /// 最多读几篇
        #[arg(short = 'n', long, default_value = "10")]
        limit: usize,
        /// 存成 Markdown 文件，放进这个文件夹（存过的跳过）
        #[arg(short, long)]
        output: Option<std::path::PathBuf>,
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
        #[arg(short = 'n', long, default_value = "20")]
        limit: usize,
        /// 起始时间 YYYY-MM-DD
        #[arg(long)]
        since: Option<String>,
        /// 结束时间 YYYY-MM-DD
        #[arg(long)]
        until: Option<String>,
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
    /// 管理 wx-daemon
    Daemon {
        #[command(subcommand)]
        cmd: DaemonCommands,
    },
    /// 环境 / 密钥 / 分片健康检查
    Doctor {
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 一直运行，有新消息就马上输出（每条一行，适合接通知程序）
    Watch {
        /// 检查间隔（毫秒）
        #[arg(long, default_value = "1500")]
        interval: u64,
        /// 每行输出一个 JSON
        #[arg(long)]
        json: bool,
    },
}



#[derive(Subcommand)]
pub enum DaemonCommands {
    /// 查看 daemon 运行状态
    Status,
    /// 停止 daemon
    Stop,
    /// 查看 daemon 日志
    Logs {
        /// 显示最近 N 行
        #[arg(short = 'n', long, default_value = "50")]
        lines: usize,
    },
}

pub fn run() {
    let cli = Cli::parse();
    if let Err(e) = dispatch(cli) {
        eprintln!("错误: {}", e);
        std::process::exit(1);
    }
}

/// new-messages -n 0 什么都不显示，却会把消息都记成已读
fn at_least_one(value: &str) -> Result<usize, String> {
    match value.parse() {
        Ok(0) => Err("至少是 1".into()),
        Ok(n) => Ok(n),
        Err(e) => Err(format!("{e}")),
    }
}

fn dispatch(cli: Cli) -> Result<()> {
    match cli.command {
        #[cfg(windows)]
        Commands::Update => manage_install::update(),
        #[cfg(windows)]
        Commands::Uninstall { yes } => manage_install::uninstall(yes),
        Commands::Init {
            force,
            hook_seconds,
        } => init::cmd_init(force, hook_seconds),
        Commands::Sessions { limit, unread, filter, json } => {
            sessions::cmd_sessions(limit, unread, filter, json)
        }
        Commands::History {
            chat,
            limit,
            since,
            until,
            older_than,
            msg_type,
            output,
            json,
        } => history::cmd_history(
            chat,
            limit,
            since,
            until,
            older_than,
            msg_type,
            output,
            json,
        ),
        Commands::Search {
            keyword,
            chats,
            limit,
            since,
            until,
            msg_type,
            json,
        } => search::cmd_search(
            keyword,
            chats,
            limit,
            since,
            until,
            msg_type,
            json,
        ),
        Commands::Contacts { query, limit, json } => contacts::cmd_contacts(query, limit, json),
        Commands::Members { chat, json } => members::cmd_members(chat, json),
        Commands::NewMessages { limit, json } => new_messages::cmd_new_messages(
            limit,
            json,
        ),
        Commands::Favorites {
            limit,
            fav_type,
            query,
            json,
        } => favorites::cmd_favorites(limit, fav_type, query, json),
        Commands::BizArticles {
            limit,
            account,
            since,
            until,
            unread,
            json,
        } => biz_articles::cmd_biz_articles(limit, account, since, until, unread, json),
        Commands::Read { url, limit, output } => read::cmd_read(url, limit, output),
        Commands::Sns {
            keyword,
            user,
            notifications,
            limit,
            since,
            until,
            json,
        } => sns::cmd_sns(keyword, user, notifications, limit, since, until, json),
        Commands::Extract {
            attachment_id,
            output,
            overwrite,
            json,
        } => extract::cmd_extract(attachment_id, output, overwrite, json),
        Commands::Daemon { cmd } => daemon_cmd::cmd_daemon(cmd),
        Commands::Doctor { json } => doctor::cmd_doctor(json),
        Commands::Watch { interval, json } => watch::cmd_watch(interval, json),
    }
}

#[cfg(test)]
mod clap_msg_type_wiring_tests {
    use super::Cli;
    use clap::Parser;

    /// Real CLI parse path (not just parse_msg_type helper): clap value_parser must accept
    /// agent type_id round-trips and numeric codes.
    #[test]
    fn history_accepts_appmsg_card_revoke_and_digit_type() {
        for ty in ["appmsg", "card", "revoke", "49", "link", "text"] {
            let cli = Cli::try_parse_from(["wx", "history", "someone", "--type", ty])
                .unwrap_or_else(|e| panic!("--type {ty} must parse: {e}"));
            match cli.command {
                super::Commands::History { msg_type, .. } => {
                    assert_eq!(msg_type, super::history::parse_msg_type(ty));
                }
                _ => panic!("expected History for --type {ty}"),
            }
        }
    }

    #[test]
    fn history_needs_no_options() {
        let cli = Cli::try_parse_from(["wx", "history"]).unwrap();
        let super::Commands::History { chat, since, until, older_than, .. } = cli.command else {
            panic!("expected History");
        };
        assert_eq!([chat, since, until, older_than], [const { None }; 4]);
    }

    #[test]
    fn new_messages_rejects_zero() {
        let Err(err) = Cli::try_parse_from(["wx", "new-messages", "-n", "0"]) else {
            panic!("-n 0 应该报错");
        };
        assert!(err.to_string().contains("至少是 1"), "{err}");
        assert!(Cli::try_parse_from(["wx", "new-messages", "-n", "1"]).is_ok());
    }

    #[test]
    fn search_accepts_appmsg() {
        let s = Cli::try_parse_from(["wx", "search", "kw", "--type", "appmsg"])
            .expect("search --type appmsg");
        match s.command {
            super::Commands::Search { msg_type, .. } => {
                assert_eq!(msg_type, Some(49));
            }
            _ => panic!("expected Search"),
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
