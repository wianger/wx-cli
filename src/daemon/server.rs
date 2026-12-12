use anyhow::Result;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, RwLock};

use super::db::Db;
use super::query::Names;
use crate::ipc::{Request, Response};

/// 启动时的 exe_stamp：之后 wx 被替换了，命令行据此认出 daemon 是旧程序
pub static EXE_STAMP: std::sync::OnceLock<String> = std::sync::OnceLock::new();

type SharedNames = Arc<RwLock<Arc<Names>>>;

/// 启动 IPC server（Unix socket / Windows named pipe），每个连接一个线程
pub fn serve(db: Arc<Db>, names: SharedNames) -> Result<()> {
    #[cfg(unix)]
    let listener = {
        let sock_path = crate::config::sock_path();
        // 已经拿到 daemon 锁，留下的 socket 文件只能是上次没清理掉的
        let _ = std::fs::remove_file(&sock_path);
        let listener = std::os::unix::net::UnixListener::bind(&sock_path)?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;
        eprintln!("[server] 监听 {}", sock_path.display());
        listener
    };
    #[cfg(windows)]
    use interprocess::local_socket::{prelude::*, GenericNamespaced, ListenerOptions};
    #[cfg(windows)]
    let listener = {
        // GenericNamespaced 在 Windows 上会自动拼接 `\\.\pipe\` 前缀
        let name = "wx-cli-daemon".to_ns_name::<GenericNamespaced>()?;
        let listener = ListenerOptions::new().name(name).create_sync()?;
        eprintln!("[server] 监听 \\\\.\\pipe\\wx-cli-daemon");
        listener
    };

    for stream in listener.incoming() {
        let stream = stream?;
        let (db, names) = (Arc::clone(&db), Arc::clone(&names));
        std::thread::spawn(move || {
            if let Err(e) = handle_connection(stream, &db, &names) {
                eprintln!("[server] 连接处理错误: {}", e);
            }
        });
    }
    Ok(())
}

/// 处理一个连接：读一行请求，回一行结果
fn handle_connection(stream: impl Read + Write, db: &Db, names: &RwLock<Arc<Names>>) -> Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(());
    }
    let req: Request = match serde_json::from_str(&line) {
        Ok(r) => r,
        Err(e) => {
            let resp = Response::err(format!("JSON 解析错误: {}", e));
            reader.get_mut().write_all(resp.to_json_line()?.as_bytes())?;
            return Ok(());
        }
    };

    let shutdown = matches!(req, Request::Shutdown);
    let resp = dispatch(req, db, names);
    let written = reader.get_mut().write_all(resp.to_json_line()?.as_bytes());
    if shutdown {
        super::cleanup_and_exit();
    }
    written?;
    Ok(())
}

fn dispatch(req: Request, db: &Db, names: &RwLock<Arc<Names>>) -> Response {
    use super::{meta, query};
    use crate::ipc::Request::*;

    // 不用等联系人重新加载：ping 只有 2 秒，超时会被当成 daemon 卡住而报错
    match req {
        Ping => {
            return Response::ok(serde_json::json!({
                "pong": true,
                "pid": std::process::id(),
                "exe": EXE_STAMP.get().map_or("", String::as_str),
            }))
        }
        Shutdown => return Response::ok(serde_json::json!({ "stopping": true })),
        _ => {}
    }

    // 只在取出 Arc 时持锁，多个请求可以并行
    let names_arc = query::fresh_names(db, names);

    // 缺哪一类分片的密钥会让这次的结果不完整
    let shards = match &req {
        Sessions { .. } | History { .. } | Search { .. } | NewMessages { .. } => Some(meta::MESSAGE_SHARD),
        BizArticles { .. } => Some(meta::BIZ_SHARD),
        _ => None,
    };

    let result = match req {
        Ping | Shutdown => unreachable!("上面已经回复"),
        Sessions { limit, unread, filter } => {
            query::q_sessions(db, &names_arc, limit, unread, &filter)
        }
        History { chat, limit, since, until, msg_type } => {
            let chat = chat.as_deref();
            query::q_history(db, &names_arc, chat, limit, since, until, msg_type)
        }
        Search { keyword, chats, limit, since, until, msg_type } => {
            query::q_search(db, &names_arc, &keyword, chats, limit, since, until, msg_type)
        }
        Contacts { query, limit } => query::q_contacts(&names_arc, query.as_deref(), limit),
        Members { chat } => query::q_members(db, &names_arc, &chat),
        NewMessages { progress, limit } => {
            super::new_messages::new_messages(db, &names_arc, progress, limit)
        }
        Favorites { limit, fav_type, query } => query::q_favorites(db, limit, fav_type, query),
        BizArticles { limit, account, since, until, unread } => {
            query::q_biz_articles(db, &names_arc, limit, account, since, until, unread)
        }
        Sns { keyword, user, notifications, limit, since, until } => {
            if notifications {
                query::q_sns_notifications(db, &names_arc, limit, since, until)
            } else {
                let (keyword, user) = (keyword.as_deref(), user.as_deref());
                query::q_sns_feed(db, &names_arc, keyword, limit, since, until, user)
            }
        }
        Extract { attachment_id, output, overwrite } => {
            crate::attachment::extract(db, &attachment_id, &output, overwrite)
        }
    };
    let mut resp = match result {
        Ok(v) => Response::ok(v),
        Err(e) => Response::err(format!("{e:#}")),
    };

    if let Some(account_dir) = db.db_dir().parent() {
        let file_dir = account_dir.join("msg").join("file");
        for key in ["messages", "results"] {
            if let Some(messages) = resp.data.get_mut(key).and_then(|v| v.as_array_mut()) {
                super::files::locate(messages, &file_dir);
            }
        }
    }
    let missing = shards.and_then(|prefix| {
        let known = if prefix == meta::BIZ_SHARD { &names_arc.biz_msg_db_keys } else { &names_arc.msg_db_keys };
        meta::missing_keys_warning(db.db_dir(), known, &db.stale_keys(), prefix)
    });
    if let Some(missing) = missing {
        if let Some(data) = resp.data.as_object_mut() {
            let warning = data.entry("warning").or_insert_with(|| "".into());
            *warning = format!("{}；{}", missing, warning.as_str().unwrap_or(""))
                .trim_end_matches('；')
                .into();
        }
    }
    resp
}
