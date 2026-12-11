pub mod db;
pub mod files;
pub mod meta;
pub mod new_messages;
pub mod query;
pub mod server;

use anyhow::Result;
use std::collections::HashMap;
use std::sync::Arc;

use crate::config;

/// 密钥里属于某一类分片（`meta::MESSAGE_SHARD` / `meta::BIZ_SHARD`）的数据库
fn collect_db_keys(all_keys: &HashMap<String, String>, prefix: &str) -> Vec<String> {
    let mut keys: Vec<String> = all_keys
        .keys()
        .filter(|k| meta::is_shard_key(k, prefix))
        .cloned()
        .collect();
    keys.sort();
    keys
}

/// daemon 入口
///
/// 当 WX_DAEMON_MODE 环境变量设置时，main() 调用此函数
pub fn run() {
    let rt = tokio::runtime::Runtime::new().expect("无法创建 tokio runtime");
    if let Err(e) = rt.block_on(async_run()) {
        eprintln!("[daemon] 启动失败: {}", e);
        std::process::exit(1);
    }
}

async fn async_run() -> Result<()> {
    server::EXE_STAMP.get_or_init(crate::cli::transport::exe_stamp);
    // 确保工作目录存在
    let cli_dir = config::cli_dir();
    tokio::fs::create_dir_all(&cli_dir).await?;
    // 不占住启动时所在的目录（Windows 上会让它删不掉、改不了名）
    std::env::set_current_dir(&cli_dir)?;

    let pid = std::process::id();

    // 几个 wx 命令同时发现 daemon 没运行时会各启动一个，只留拿到锁的那个。
    // 锁一直拿到进程退出；要在注册信号处理之前拿，没拿到锁的退出时不能删别人的 socket。
    let Some(_lock) = lock_daemon(&cli_dir)? else {
        eprintln!("[daemon] 已有 daemon 在运行，PID {} 退出", pid);
        return Ok(());
    };

    // 注册 SIGTERM / SIGINT 处理
    setup_signal_handler().await;

    eprintln!("[daemon] wx-daemon 启动 (PID {})", pid);

    // 加载配置
    let cfg = config::load_config()?;
    eprintln!("[daemon] DB_DIR: {}", cfg.db_dir.display());

    // 加载密钥
    let all_keys = config::load_keys(&cfg.keys_file)?;
    eprintln!("[daemon] 密钥数量: {}", all_keys.len());

    // 打开数据库目录
    let db = Arc::new(db::Db::new(cfg.db_dir.clone(), all_keys.clone()));

    // 收集消息 DB 列表
    let msg_db_keys = collect_db_keys(&all_keys, meta::MESSAGE_SHARD);
    let biz_msg_db_keys = collect_db_keys(&all_keys, meta::BIZ_SHARD);

    // 预热：加载联系人 + 解密 session.db
    eprintln!("[daemon] 预热...");
    let names_raw = query::load_names(&*db).await.unwrap_or_else(|e| {
        eprintln!("[daemon] 加载联系人失败: {}", e);
        query::Names::default()
    });
    let mut names = names_raw;
    names.msg_db_keys = msg_db_keys;
    names.biz_msg_db_keys = biz_msg_db_keys;

    eprintln!("[daemon] 预热完成，联系人 {} 个", names.map.len());

    // 包一层内部 Arc：IPC 请求取 guard 后只做 Arc::clone（O(1)），
    // 避免每次请求都全量 clone 几千个联系人的 HashMap。
    // 用 tokio::sync::RwLock 允许 guard 跨 await（当前不跨，为未来 reload 留余地）。
    let names_arc = Arc::new(tokio::sync::RwLock::new(Arc::new(names)));

    // 启动 IPC server（阻塞）
    let serve_result = server::serve(Arc::clone(&db), Arc::clone(&names_arc)).await;
    cleanup_ipc_files();
    serve_result?;

    Ok(())
}

/// 拿 daemon 锁。别的 daemon 拿着锁、已经能连上，就返回 None；
/// 还连不上时可能是旧的正在退出（重启），等一会儿再试，最多 3 秒。
/// 不能一直等着接班：`wx daemon stop` 之后不该又冒出一个 daemon。
fn lock_daemon(cli_dir: &std::path::Path) -> Result<Option<std::fs::File>> {
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cli_dir.join("daemon.lock"))?;
    for _ in 0..30 {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) if crate::cli::transport::is_alive() => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(100))
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    Ok(None)
}

/// 设置信号处理（Unix: SIGTERM/SIGINT）
async fn setup_signal_handler() {
    #[cfg(unix)]
    tokio::spawn(async move {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("无法监听 SIGTERM");
        let mut int = signal(SignalKind::interrupt()).expect("无法监听 SIGINT");
        tokio::select! {
            _ = term.recv() => {},
            _ = int.recv() => {},
        }
        cleanup_and_exit();
    });
}

fn cleanup_and_exit() -> ! {
    cleanup_ipc_files();
    std::process::exit(0);
}

fn cleanup_ipc_files() {
    let _ = std::fs::remove_file(config::sock_path());
}
