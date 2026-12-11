//! 用加密的测试数据库验证查询：不漏消息、不重复

use super::super::new_messages::{new_messages, Progress};
use super::*;

const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const MSG: &str = "message/message_0.db";

/// 模拟运行中的微信：写连接一直开着，新数据只进 WAL。
struct Fixture {
    msg: Connection,
    session: Connection,
    contact: Connection,
    db: Db,
    names: Names,
    // 最后删：连接要先关掉，Windows 上才删得掉文件
    root: crate::test_dir::TempDir,
}

impl Fixture {
    async fn new(tag: &str) -> Self {
        let root = crate::test_dir::TempDir::new(tag);
        let open = |rel: &str| {
            let path = root.join("db").join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let conn = Connection::open(path).unwrap();
            conn.execute_batch(&format!(
                "PRAGMA key = \"x'{KEY}'\"; PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;"
            ))
            .unwrap();
            conn
        };
        let (msg, session) = (open(MSG), open(SESSION_DB));
        let contact = open(CONTACT_DB);
        session
            .execute_batch(
                "CREATE TABLE SessionTable(username TEXT PRIMARY KEY, last_timestamp INTEGER)",
            )
            .unwrap();
        let keys = [MSG, SESSION_DB, CONTACT_DB].map(|k| (k.to_string(), KEY.to_string()));
        let db = Db::new(root.join("db"), HashMap::from(keys));
        let names = Names {
            map: HashMap::from([("a".to_string(), "a".to_string())]),
            msg_db_keys: vec![MSG.to_string()],
            ..Default::default()
        };
        Self { msg, session, contact, db, names, root }
    }

    fn add(&self, user: &str, ts: i64, text: &str) {
        let t = format!("Msg_{:x}", md5::compute(user.as_bytes()));
        self.msg
            .execute_batch(&format!(
                "CREATE TABLE IF NOT EXISTS [{t}](local_id INTEGER PRIMARY KEY AUTOINCREMENT,
                    local_type INTEGER, sort_seq INTEGER, create_time INTEGER, real_sender_id INTEGER,
                    message_content TEXT, WCDB_CT_message_content INTEGER);
                 INSERT INTO [{t}](local_type, sort_seq, create_time, real_sender_id,
                    message_content, WCDB_CT_message_content) VALUES (1, {ts}000, {ts}, 0, '{text}', 0);"
            ))
            .unwrap();
        self.session
            .execute_batch(&format!(
                "INSERT OR REPLACE INTO SessionTable VALUES ('{user}', {ts})"
            ))
            .unwrap();
    }

    async fn shards(&self, user: &str, since: i64) -> usize {
        let r = find_msg_shards(&self.db, &self.names, user, Some(since), None).await;
        r.unwrap().len()
    }

    /// 跑一次 new-messages，返回消息内容，并像 CLI 一样保存进度。
    async fn check(&self, progress: &mut Option<Progress>, limit: usize) -> Vec<String> {
        let v = new_messages(&self.db, &self.names, progress.take(), limit)
            .await
            .unwrap();
        *progress = Some(serde_json::from_value(v["progress"].clone()).unwrap());
        let msgs = v["messages"].as_array().unwrap();
        msgs.iter().map(|m| m["content"].as_str().unwrap().to_string()).collect()
    }
}

/// 同一分片里先查过 A，B 之后的新消息仍必须能按 since 找到；新建的会话表也一样。
#[tokio::test]
async fn shard_found_after_another_chat_was_queried() {
    let f = Fixture::new("shards").await;
    f.add("a", 100, "");
    f.add("b", 100, "");
    assert_eq!(f.shards("a", 50).await, 1);
    assert_eq!(f.shards("b", 150).await, 0);
    assert_eq!(f.shards("c", 50).await, 0);

    f.add("b", 200, "");
    f.add("c", 200, "");
    assert_eq!(f.shards("a", 150).await, 0);
    assert_eq!(f.shards("b", 150).await, 1);
    assert_eq!(f.shards("c", 150).await, 1);
}

/// 微信退出后 WAL 会被删掉，这时也要能读。
#[tokio::test]
async fn readable_after_wechat_exits() {
    let mut f = Fixture::new("closed").await;
    f.add("a", 100, "hi");
    for conn in [&mut f.msg, &mut f.session] {
        *conn = Connection::open_in_memory().unwrap();
    }
    assert!(!f.db.source_path("message/message_0.db-wal").exists());
    assert_eq!(f.shards("a", 50).await, 1);
}

/// 晚到的消息（同一秒、甚至更早的时间）也要返回；陈年旧消息不算。
#[tokio::test]
async fn late_messages_are_not_missed() {
    let f = Fixture::new("late").await;
    let t = jiff::Timestamp::now().as_second();
    f.add("a", t, "a1");
    let mut progress = None;
    assert_eq!(f.check(&mut progress, 200).await, ["a1"]);
    f.add("a", t, "same second");
    f.add("a", t - 30, "late");
    f.add("a", t - 90 * 86400, "synced from phone");
    f.add("b", t - 60, "new chat");
    let got = f.check(&mut progress, 200).await;
    assert_eq!(got, ["new chat", "late", "same second"]);
    assert!(f.check(&mut progress, 200).await.is_empty());
}

/// 超出 limit 的消息要在后面几次补上，不重不漏。
#[tokio::test]
async fn truncated_messages_are_returned_later() {
    let f = Fixture::new("limit").await;
    let t = jiff::Timestamp::now().as_second() - 1000;
    for (i, (user, s)) in [("a", 0), ("a", 0), ("a", 0), ("b", 1), ("c", 2)].into_iter().enumerate() {
        f.add(user, t + s, &format!("m{i}"));
    }
    let (mut progress, mut got) = (None, Vec::new());
    for _ in 0..3 {
        got.extend(f.check(&mut progress, 2).await);
    }
    assert_eq!(got, ["m0", "m1", "m2", "m3", "m4"]);
    assert!(f.check(&mut progress, 2).await.is_empty());
}

/// 按游标往前翻页要不重不漏，同一秒的消息保持原来的顺序。
#[tokio::test]
async fn history_pages_cover_every_message_once() {
    let f = Fixture::new("pages").await;
    let seconds = [1, 2, 2, 2, 3, 4, 4, 5];
    let all: Vec<String> = (0..seconds.len()).map(|i| format!("m{i}")).collect();
    for (text, s) in all.iter().zip(seconds) {
        f.add("a", 1_700_000_000 + s, text);
    }
    let page = |older_than: Option<i64>| {
        let f = &f;
        async move {
            let v = q_history(
                &f.db, &f.names, Some("a"), 2, None, older_than.map(|t| t - 1), None,
            )
            .await;
            v.unwrap()["messages"].as_array().unwrap().clone()
        }
    };
    let texts = |m: &[Value]| -> Vec<String> {
        m.iter().map(|m| m["content"].as_str().unwrap().to_string()).collect()
    };

    let (mut older, mut cursor) = (Vec::new(), None);
    loop {
        let msgs = page(cursor).await;
        let Some(first) = msgs.first() else { break };
        cursor = first["timestamp"].as_i64();
        older.splice(0..0, texts(&msgs));
    }
    assert_eq!(older, all);
}

/// 较长的正文是 zstd 压缩存放的，按类型搜索时也要找得到。
#[tokio::test]
async fn typed_search_finds_compressed_text() {
    let f = Fixture::new("search").await;
    f.add("a", 100, "plain KEYword");
    f.add("a", 101, "other");
    for (ts, text) in [(102, "long keyword"), (103, "nothing")] {
        f.add("a", ts, "");
        let data = zstd::encode_all(text.as_bytes(), 0).unwrap();
        f.msg
            .execute(
                &format!(
                    "UPDATE [Msg_{:x}] SET message_content = ?, WCDB_CT_message_content = 4
                     WHERE create_time = {ts}",
                    md5::compute("a")
                ),
                [data],
            )
            .unwrap();
    }
    let v = q_search(
        &f.db, &f.names, "keyword", Some(vec!["a".into()]), 10, None, None, Some(1),
    )
    .await
    .unwrap();
    let texts: Vec<_> = v["results"].as_array().unwrap().iter().map(|m| &m["content"]).collect();
    assert_eq!(texts, ["long keyword", "plain KEYword"]);
}

/// 没保存到通讯录的群不在联系人表里，不指定聊天按类型搜时也要认出是哪个群。
#[tokio::test]
async fn typed_search_names_unsaved_group() {
    let f = Fixture::new("unsaved-group").await;
    let group = "123@chatroom";
    f.add(group, 100, "wxid_x:\nhello keyword");
    f.msg
        .execute_batch(&format!(
            "CREATE TABLE Name2Id(user_name TEXT); INSERT INTO Name2Id VALUES ('{group}');"
        ))
        .unwrap();
    let v = q_search(&f.db, &f.names, "keyword", None, 10, None, None, Some(1)).await.unwrap();
    let hit = &v["results"][0];
    assert_eq!((&hit["username"], &hit["is_group"], &hit["content"]), (&json!(group), &json!(true), &json!("hello keyword")));
}

/// 启动后新加的好友、改过的备注，不重启也要认得。
#[tokio::test]
async fn contacts_are_reloaded_after_change() {
    let f = Fixture::new("contacts").await;
    let names = tokio::sync::RwLock::new(std::sync::Arc::new(f.names.clone()));
    f.contact
        .execute_batch(
            "CREATE TABLE contact(username, nick_name, remark, verify_flag, flag);
             INSERT INTO contact VALUES ('wxid_1', '小明', '', 0, 1);",
        )
        .unwrap();
    assert_eq!(fresh_names(&f.db, &names).await.display("wxid_1"), "小明");
    f.contact
        .execute_batch(
            "UPDATE contact SET remark = '明哥';
             INSERT INTO contact VALUES ('wxid_2', '小红', '', 0, 1);",
        )
        .unwrap();
    let now = fresh_names(&f.db, &names).await;
    assert_eq!((now.display("wxid_1"), now.display("wxid_2")), ("明哥".into(), "小红".into()));
    assert_eq!(now.msg_db_keys, [MSG]);
    // 通讯录里没有自己时显示「我」，有就显示微信名
    let own = f.root.file_name().unwrap().to_str().unwrap();
    assert_eq!(now.display(own), "我");
    // 没有变化时不重新读
    let again = fresh_names(&f.db, &names).await;
    assert!(std::sync::Arc::ptr_eq(&now, &again));
    f.contact
        .execute_batch(&format!("INSERT INTO contact VALUES ('{own}', '老王', '', 0, 0);"))
        .unwrap();
    assert_eq!(fresh_names(&f.db, &names).await.display(own), "老王");
}

/// 聊天很多、单个群消息也很多时都不能漏；没显示完要说明。
#[tokio::test]
async fn history_without_name_covers_all_chats() {
    let f = Fixture::new("timeline").await;
    let t = 1_700_000_000;
    for i in 0..60 {
        f.add(&format!("chat{i}"), t + i, "x");
    }
    for i in 0..100 {
        f.add("busy", t + 100 + i, "y");
    }
    let run = |limit, older_than: Option<i64>| q_history(&f.db, &f.names, None, limit, Some(t), older_than.map(|t| t - 1), None);
    let all = run(500, None).await.unwrap();
    assert_eq!((&all["count"], &all["has_more"]), (&json!(160), &json!(false)));
    let page = run(100, None).await.unwrap();
    assert_eq!((&page["count"], &page["has_more"]), (&json!(100), &json!(true)));
    let rest = run(100, page["messages"][0]["timestamp"].as_i64()).await.unwrap();
    assert_eq!((&rest["count"], &rest["has_more"]), (&json!(60), &json!(false)));
}

/// 只有一个聊天有消息、而且超过一页时，也要说还有更多。
#[tokio::test]
async fn history_without_name_says_one_chat_has_more() {
    let f = Fixture::new("one-busy-chat").await;
    let t = 1_700_000_000;
    for i in 0..120 {
        f.add("busy", t + i, "y");
    }
    let page = q_history(&f.db, &f.names, None, 50, Some(t), None, None).await.unwrap();
    assert_eq!((&page["count"], &page["has_more"]), (&json!(50), &json!(true)));
    assert_eq!(page["next"], json!(format!("--older-than {}", t + 70)));
}

/// `wx watch` 启动时用 limit=0 建基线：旧消息不显示，之后的新消息要显示。
#[tokio::test]
async fn zero_limit_first_run_only_sets_baseline() {
    let f = Fixture::new("baseline").await;
    let t = jiff::Timestamp::now().as_second() - 1000;
    f.add("a", t, "a1");
    let mut state = None;
    assert!(f.check(&mut state, 0).await.is_empty());
    f.add("a", t + 5, "a2");
    assert_eq!(f.check(&mut state, 10).await, ["a2"]);
}
