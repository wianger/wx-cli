use anyhow::Result;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::db::Db;
use super::query::Names;
use crate::ipc::{Request, Response};

/// 启动时的 exe_stamp：之后 wx 被替换了，命令行据此认出 daemon 是旧程序
pub static EXE_STAMP: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// 启动 IPC server（Unix socket / Windows named pipe）
pub async fn serve(db: Arc<Db>, names: Arc<tokio::sync::RwLock<Arc<Names>>>) -> Result<()> {
    #[cfg(unix)]
    serve_unix(db, names).await?;
    #[cfg(windows)]
    serve_windows(db, names).await?;
    Ok(())
}

#[cfg(unix)]
async fn serve_unix(db: Arc<Db>, names: Arc<tokio::sync::RwLock<Arc<Names>>>) -> Result<()> {
    use tokio::net::UnixListener;
    let sock_path = crate::config::sock_path();

    // 删除旧 socket 文件
    if sock_path.exists() {
        let _ = tokio::fs::remove_file(&sock_path).await;
    }

    let listener = UnixListener::bind(&sock_path)?;
    // 设置权限 0600
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;
    }

    eprintln!("[server] 监听 {}", sock_path.display());

    loop {
        let (stream, _) = listener.accept().await?;
        let db2 = Arc::clone(&db);
        let names2 = Arc::clone(&names);

        tokio::spawn(async move {
            if let Err(e) = handle_connection_unix(stream, db2, names2).await {
                eprintln!("[server] 连接处理错误: {}", e);
            }
        });
    }
}

#[cfg(unix)]
async fn handle_connection_unix(
    stream: tokio::net::UnixStream,
    db: Arc<Db>,
    names: Arc<tokio::sync::RwLock<Arc<Names>>>,
) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    let line = match lines.next_line().await? {
        Some(l) => l,
        None => return Ok(()),
    };

    // 解析请求
    let req: Request = match serde_json::from_str(&line) {
        Ok(r) => r,
        Err(e) => {
            let resp = Response::err(format!("JSON 解析错误: {}", e));
            writer.write_all(resp.to_json_line()?.as_bytes()).await?;
            return Ok(());
        }
    };

    let shutdown = matches!(req, Request::Shutdown);
    let resp = dispatch(req, &db, &names).await;
    let written = writer.write_all(resp.to_json_line()?.as_bytes()).await;
    if shutdown {
        super::cleanup_and_exit();
    }
    written?;
    Ok(())
}

#[cfg(windows)]
async fn serve_windows(
    db: Arc<Db>,
    names: Arc<tokio::sync::RwLock<Arc<Names>>>,
) -> Result<()> {
    use interprocess::local_socket::{tokio::prelude::*, GenericNamespaced, ListenerOptions};

    // interprocess 的 GenericNamespaced 在 Windows 上会自动拼接 `\\.\pipe\` 前缀，
    // 这里必须传相对名；client 端用 `\\.\pipe\wx-cli-daemon` 直接打开可以对上
    let name = "wx-cli-daemon".to_ns_name::<GenericNamespaced>()?;
    let opts = ListenerOptions::new().name(name);
    let listener = opts.create_tokio()?;

    eprintln!("[server] 监听 \\\\.\\pipe\\wx-cli-daemon");

    loop {
        let conn = listener.accept().await?;
        let db2 = Arc::clone(&db);
        let names2 = Arc::clone(&names);

        tokio::spawn(async move {
            if let Err(e) = handle_connection_windows(conn, db2, names2).await {
                eprintln!("[server] 连接处理错误: {}", e);
            }
        });
    }
}

#[cfg(windows)]
async fn handle_connection_windows(
    conn: interprocess::local_socket::tokio::Stream,
    db: Arc<Db>,
    names: Arc<tokio::sync::RwLock<Arc<Names>>>,
) -> Result<()> {
    let (reader, mut writer) = tokio::io::split(conn);
    let mut lines = BufReader::new(reader).lines();

    let line = match lines.next_line().await? {
        Some(l) => l,
        None => return Ok(()),
    };

    let req: Request = match serde_json::from_str(&line) {
        Ok(r) => r,
        Err(e) => {
            let resp = Response::err(format!("JSON 解析错误: {}", e));
            writer.write_all(resp.to_json_line()?.as_bytes()).await?;
            return Ok(());
        }
    };

    let shutdown = matches!(req, Request::Shutdown);
    let resp = dispatch(req, &db, &names).await;
    let written = writer.write_all(resp.to_json_line()?.as_bytes()).await;
    if shutdown {
        super::cleanup_and_exit();
    }
    written?;
    Ok(())
}

async fn dispatch(req: Request, db: &Db, names: &tokio::sync::RwLock<Arc<Names>>) -> Response {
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

    // 共享 Arc，后续 await 期间不持有锁，多个 IPC 请求可以并行
    let names_arc = query::fresh_names(db, names).await;

    // 缺哪一类分片的密钥会让这次的结果不完整
    let shards = match &req {
        Sessions { .. } | History { .. } | Search { .. } | NewMessages { .. } => Some(meta::MESSAGE_SHARD),
        BizArticles { .. } => Some(meta::BIZ_SHARD),
        _ => None,
    };

    let mut resp = match req {
        Ping | Shutdown => unreachable!("上面已经回复"),
        Sessions {
            limit,
            unread,
            filter,
        } => match query::q_sessions(db, &names_arc, limit, unread, &filter).await {
            Ok(v) => Response::ok(v),
            Err(e) => Response::err(format!("{e:#}")),
        },
        History {
            chat,
            limit,
            since,
            until,
            older_than,
            msg_type,
        } => {
            match query::q_history(
                db,
                &names_arc,
                chat.as_deref(),
                limit,
                since,
                until,
                older_than,
                msg_type,
            )
            .await
            {
                Ok(v) => Response::ok(v),
                Err(e) => Response::err(format!("{e:#}")),
            }
        }
        Search {
            keyword,
            chats,
            limit,
            since,
            until,
            msg_type,
        } => {
            match query::q_search(
                db,
                &names_arc,
                &keyword,
                chats,
                limit,
                since,
                until,
                msg_type,
            )
            .await
            {
                Ok(v) => Response::ok(v),
                Err(e) => Response::err(format!("{e:#}")),
            }
        }
        Contacts { query, limit } => {
            match query::q_contacts(&names_arc, query.as_deref(), limit).await {
                Ok(v) => Response::ok(v),
                Err(e) => Response::err(format!("{e:#}")),
            }
        }
        Members { chat } => match query::q_members(db, &names_arc, &chat).await {
            Ok(v) => Response::ok(v),
            Err(e) => Response::err(format!("{e:#}")),
        },
        NewMessages { progress, limit } => {
            match super::new_messages::new_messages(db, &names_arc, progress, limit).await {
                Ok(v) => Response::ok(v),
                Err(e) => Response::err(format!("{e:#}")),
            }
        }
        Favorites {
            limit,
            fav_type,
            query,
        } => match query::q_favorites(db, limit, fav_type, query).await {
            Ok(v) => Response::ok(v),
            Err(e) => Response::err(format!("{e:#}")),
        },
        BizArticles {
            limit,
            account,
            since,
            until,
            unread,
        } => {
            match query::q_biz_articles(db, &names_arc, limit, account, since, until, unread).await
            {
                Ok(v) => Response::ok(v),
                Err(e) => Response::err(format!("{e:#}")),
            }
        }
        Sns {
            keyword,
            user,
            notifications,
            limit,
            since,
            until,
        } => {
            let result = if notifications {
                query::q_sns_notifications(db, &names_arc, limit, since, until).await
            } else {
                let (keyword, user) = (keyword.as_deref(), user.as_deref());
                query::q_sns_feed(db, &names_arc, keyword, limit, since, until, user).await
            };
            match result {
                Ok(v) => Response::ok(v),
                Err(e) => Response::err(format!("{e:#}")),
            }
        }
        Extract {
            attachment_id,
            output,
            overwrite,
        } => match crate::attachment::extract(db, &attachment_id, &output, overwrite).await {
            Ok(v) => Response::ok(v),
            Err(e) => Response::err(format!("{e:#}")),
        },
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
        meta::missing_keys_warning(db.db_dir(), known, prefix)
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
