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
    fn new(tag: &str) -> Self {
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

    fn shards(&self, user: &str, since: i64) -> usize {
        let r = find_msg_shards(&self.db, &self.names, user, Some(since), None);
        r.unwrap().len()
    }

    /// 跑一次 new-messages，返回消息内容，并像 CLI 一样保存进度。
    fn check(&self, progress: &mut Option<Progress>, limit: usize) -> Vec<String> {
        let v = new_messages(&self.db, &self.names, progress.take(), limit).unwrap();
        *progress = Some(serde_json::from_value(v["progress"].clone()).unwrap());
        let msgs = v["messages"].as_array().unwrap();
        msgs.iter().map(|m| m["content"].as_str().unwrap().to_string()).collect()
    }
}

/// 同一分片里先查过 A，B 之后的新消息仍必须能按 since 找到；新建的会话表也一样。
#[test]
fn shard_found_after_another_chat_was_queried() {
    let f = Fixture::new("shards");
    f.add("a", 100, "");
    f.add("b", 100, "");
    assert_eq!(f.shards("a", 50), 1);
    assert_eq!(f.shards("b", 150), 0);
    assert_eq!(f.shards("c", 50), 0);

    f.add("b", 200, "");
    f.add("c", 200, "");
    assert_eq!(f.shards("a", 150), 0);
    assert_eq!(f.shards("b", 150), 1);
    assert_eq!(f.shards("c", 150), 1);
}

/// 微信退出后 WAL 会被删掉，这时也要能读。
#[test]
fn readable_after_wechat_exits() {
    let mut f = Fixture::new("closed");
    f.add("a", 100, "hi");
    for conn in [&mut f.msg, &mut f.session] {
        *conn = Connection::open_in_memory().unwrap();
    }
    assert!(!f.db.source_path("message/message_0.db-wal").exists());
    assert_eq!(f.shards("a", 50), 1);
}

/// 晚到的消息（同一秒、甚至更早的时间）也要返回；陈年旧消息不算。
#[test]
fn late_messages_are_not_missed() {
    let f = Fixture::new("late");
    let t = jiff::Timestamp::now().as_second();
    f.add("a", t, "a1");
    let mut progress = None;
    assert_eq!(f.check(&mut progress, 200), ["a1"]);
    f.add("a", t, "same second");
    f.add("a", t - 30, "late");
    f.add("a", t - 90 * 86400, "synced from phone");
    f.add("b", t - 60, "new chat");
    let got = f.check(&mut progress, 200);
    assert_eq!(got, ["new chat", "late", "same second"]);
    assert!(f.check(&mut progress, 200).is_empty());
}

/// 超出 limit 的消息要在后面几次补上，不重不漏。
#[test]
fn truncated_messages_are_returned_later() {
    let f = Fixture::new("limit");
    let t = jiff::Timestamp::now().as_second() - 1000;
    for (i, (user, s)) in [("a", 0), ("a", 0), ("a", 0), ("b", 1), ("c", 2)].into_iter().enumerate() {
        f.add(user, t + s, &format!("m{i}"));
    }
    let (mut progress, mut got) = (None, Vec::new());
    for _ in 0..3 {
        got.extend(f.check(&mut progress, 2));
    }
    assert_eq!(got, ["m0", "m1", "m2", "m3", "m4"]);
    assert!(f.check(&mut progress, 2).is_empty());
}

/// 截断时遇到迟到的消息（编号大、时间早）也不能重复给。
#[test]
fn truncation_with_late_message_does_not_repeat() {
    let f = Fixture::new("late-limit");
    let t = jiff::Timestamp::now().as_second() - 1000;
    f.add("a", t, "a1");
    let mut progress = None;
    assert_eq!(f.check(&mut progress, 10), ["a1"]);
    f.add("a", t + 100, "newer");
    f.add("a", t + 50, "late");
    // 只要 1 条时，时间最早的 late 编号更大，newer 也要一起给，下次不再重复
    assert_eq!(f.check(&mut progress, 1), ["late", "newer"]);
    assert!(f.check(&mut progress, 10).is_empty());
}

/// 一个聊天一次没取完、取到的又被迟到消息全部带出来时，没取到的下次还要给。
#[test]
fn unfetched_messages_after_late_ones_are_not_lost() {
    let f = Fixture::new("late-cut");
    let t = jiff::Timestamp::now().as_second() - 1000;
    f.add("a", t, "a1");
    let mut progress = None;
    assert_eq!(f.check(&mut progress, 10), ["a1"]);
    f.add("a", t + 100, "newer");
    f.add("a", t + 50, "late");
    f.add("a", t + 200, "newest");
    assert_eq!(f.check(&mut progress, 1), ["late", "newer"]);
    assert_eq!(f.check(&mut progress, 1), ["newest"]);
    assert!(f.check(&mut progress, 10).is_empty());
}

/// 隔了好几天才看、一次给不完时，后面几次也要把积压给完。
#[test]
fn backlog_older_than_a_day_is_paged_through() {
    let f = Fixture::new("backlog");
    let now = jiff::Timestamp::now().as_second();
    f.add("a", now, "a1");
    let mut progress = None;
    assert_eq!(f.check(&mut progress, 10), ["a1"]);
    let mut p = serde_json::to_value(progress.take()).unwrap();
    p["checked_at"] = json!(now - 5 * 24 * 3600);
    progress = serde_json::from_value(p).unwrap();
    for i in 0..3 {
        f.add("a", now - 3 * 24 * 3600 + i, &format!("m{i}"));
    }
    let mut got = Vec::new();
    for _ in 0..3 {
        got.extend(f.check(&mut progress, 1));
    }
    assert_eq!(got, ["m0", "m1", "m2"]);
    assert!(f.check(&mut progress, 1).is_empty());
}

/// 分片暂时打不开（密钥失效）时进度要保留，修好后不重复给。
#[test]
fn progress_kept_while_shard_cannot_open() {
    let mut f = Fixture::new("stale");
    f.add("a", jiff::Timestamp::now().as_second(), "a1");
    let mut progress = None;
    assert_eq!(f.check(&mut progress, 10), ["a1"]);
    let keys = HashMap::from([MSG, SESSION_DB, CONTACT_DB].map(|k| (k.to_string(), KEY.to_string())));
    let mut wrong = keys.clone();
    wrong.insert(MSG.to_string(), KEY.replace('0', "f"));
    f.db = Db::new(f.root.join("db"), wrong);
    assert!(f.check(&mut progress, 10).is_empty());
    f.db = Db::new(f.root.join("db"), keys);
    assert!(f.check(&mut progress, 10).is_empty());
}

/// 按游标往前翻页要不重不漏，同一秒的消息保持原来的顺序。
#[test]
fn history_pages_cover_every_message_once() {
    let f = Fixture::new("pages");
    let seconds = [1, 2, 2, 2, 3, 4, 4, 5];
    let all: Vec<String> = (0..seconds.len()).map(|i| format!("m{i}")).collect();
    for (text, s) in all.iter().zip(seconds) {
        f.add("a", 1_700_000_000 + s, text);
    }
    let page = |older_than: Option<i64>| {
        let v = q_history(&f.db, &f.names, Some("a"), 2, None, older_than.map(|t| t - 1), None);
        v.unwrap()["messages"].as_array().unwrap().clone()
    };
    let texts = |m: &[Value]| -> Vec<String> {
        m.iter().map(|m| m["content"].as_str().unwrap().to_string()).collect()
    };

    let (mut older, mut cursor) = (Vec::new(), None);
    loop {
        let msgs = page(cursor);
        let Some(first) = msgs.first() else { break };
        cursor = first["timestamp"].as_i64();
        older.splice(0..0, texts(&msgs));
    }
    assert_eq!(older, all);
}

/// 较长的正文是 zstd 压缩存放的，按类型搜索时也要找得到。
#[test]
fn typed_search_finds_compressed_text() {
    let f = Fixture::new("search");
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
    let v = q_search(&f.db, &f.names, "keyword", Some(vec!["a".into()]), 10, None, None, Some(1)).unwrap();
    let texts: Vec<_> = v["results"].as_array().unwrap().iter().map(|m| &m["content"]).collect();
    assert_eq!(texts, ["long keyword", "plain KEYword"]);
}

/// 没保存到通讯录的群不在联系人表里，不指定聊天按类型搜时也要认出是哪个群。
#[test]
fn typed_search_names_unsaved_group() {
    let f = Fixture::new("unsaved-group");
    let group = "123@chatroom";
    f.add(group, 100, "wxid_x:\nhello keyword");
    f.msg
        .execute_batch(&format!(
            "CREATE TABLE Name2Id(user_name TEXT); INSERT INTO Name2Id VALUES ('{group}');"
        ))
        .unwrap();
    let v = q_search(&f.db, &f.names, "keyword", None, 10, None, None, Some(1)).unwrap();
    let hit = &v["results"][0];
    assert_eq!((&hit["username"], &hit["chat_type"], &hit["content"]), (&json!(group), &json!("group"), &json!("hello keyword")));
}

/// 备注优先于微信名；通讯录里没有自己时显示「我」，有就显示微信名。
#[test]
fn contact_names_prefer_remark() {
    let f = Fixture::new("contacts");
    f.contact
        .execute_batch(
            "CREATE TABLE contact(username, nick_name, remark, verify_flag, flag);
             INSERT INTO contact VALUES ('wxid_1', '小明', '明哥', 0, 1);
             INSERT INTO contact VALUES ('wxid_2', '小红', '', 0, 1);",
        )
        .unwrap();
    let names = load_names(&f.db).unwrap();
    assert_eq!((names.display("wxid_1"), names.display("wxid_2")), ("明哥".into(), "小红".into()));
    let own = f.root.file_name().unwrap().to_str().unwrap();
    assert_eq!(names.display(own), "我");
    f.contact
        .execute_batch(&format!("INSERT INTO contact VALUES ('{own}', '老王', '', 0, 0);"))
        .unwrap();
    assert_eq!(load_names(&f.db).unwrap().display(own), "老王");
}

/// 聊天很多、单个群消息也很多时都不能漏；没显示完要说明。
#[test]
fn history_without_name_covers_all_chats() {
    let f = Fixture::new("timeline");
    let t = 1_700_000_000;
    for i in 0..60 {
        f.add(&format!("chat{i}"), t + i, "x");
    }
    for i in 0..100 {
        f.add("busy", t + 100 + i, "y");
    }
    let run = |limit, older_than: Option<i64>| q_history(&f.db, &f.names, None, limit, Some(t), older_than.map(|t| t - 1), None);
    let all = run(500, None).unwrap();
    assert_eq!((all["messages"].as_array().unwrap().len(), all.get("next").is_some()), (160, false));
    let page = run(100, None).unwrap();
    assert_eq!((page["messages"].as_array().unwrap().len(), page.get("next").is_some()), (100, true));
    let rest = run(100, page["messages"][0]["timestamp"].as_i64()).unwrap();
    assert_eq!((rest["messages"].as_array().unwrap().len(), rest.get("next").is_some()), (60, false));
}

/// 只有一个聊天有消息、而且超过一页时，也要说还有更多。
#[test]
fn history_without_name_says_one_chat_has_more() {
    let f = Fixture::new("one-busy-chat");
    let t = 1_700_000_000;
    for i in 0..120 {
        f.add("busy", t + i, "y");
    }
    let page = q_history(&f.db, &f.names, None, 50, Some(t), None, None).unwrap();
    assert_eq!((page["messages"].as_array().unwrap().len(), page.get("next").is_some()), (50, true));
    assert_eq!(page["next"], json!(format!("--until {}", t + 69)));
}

/// 某个消息分片的密钥失效：跳过它、记下来，其他分片照常查；必需的库直接报错。
#[test]
fn stale_shard_key_is_skipped() {
    let mut f = Fixture::new("stale-key");
    let t = 1_700_000_000;
    f.add("a", t, "ok");
    let other = "ff".repeat(32);
    let stale = "message/message_1.db";
    let conn = Connection::open(f.root.join("db").join(stale)).unwrap();
    conn.execute_batch(&format!("PRAGMA key = \"x'{other}'\"; CREATE TABLE t(x);")).unwrap();
    drop(conn);
    let keys = [MSG, stale, SESSION_DB].map(|k| (k.to_string(), KEY.to_string()));
    let mut keys = HashMap::from(keys);
    keys.insert(CONTACT_DB.to_string(), other);
    f.db = Db::new(f.root.join("db"), keys);
    f.names.msg_db_keys.push(stale.to_string());

    let v = q_history(&f.db, &f.names, None, 10, Some(t), None, None).unwrap();
    assert_eq!(v["messages"].as_array().unwrap().len(), 1);
    assert_eq!(f.db.stale_keys(), [stale]);
    let err = f.db.open(CONTACT_DB).unwrap_err();
    assert!(format!("{err:#}").contains("已失效"));
}

/// 默认搜索走 message_fts.db：新的在前，-n 截断时说明，内容换成原消息。
#[test]
fn default_search_uses_fts() {
    let mut f = Fixture::new("fts");
    f.add("a", 100, "first keyword");
    f.add("a", 200, "second keyword");
    f.add("a", 300, "other");
    let fts = "message/message_fts.db";
    let conn = Connection::open(f.root.join("db").join(fts)).unwrap();
    conn.execute_batch(&format!(
        "PRAGMA key = \"x'{KEY}'\";
         CREATE TABLE name2id(username TEXT); INSERT INTO name2id(rowid, username) VALUES (1, 'a');
         CREATE TABLE message_fts_v4_0_content(c0, c1, c2, c3, c4, c5, c6);
         CREATE TABLE message_fts_v4_1_content(c0, c1, c2, c3, c4, c5, c6);
         INSERT INTO message_fts_v4_0_content VALUES ('first keyword', 1, 100000, 1, 1, 0, 100);
         INSERT INTO message_fts_v4_1_content VALUES ('second keyword', 2, 200000, 1, 1, 0, 200);
         INSERT INTO message_fts_v4_0_content VALUES ('other', 3, 300000, 1, 1, 0, 300);"
    ))
    .unwrap();
    drop(conn);
    let keys = [MSG, SESSION_DB, CONTACT_DB, fts].map(|k| (k.to_string(), KEY.to_string()));
    f.db = Db::new(f.root.join("db"), HashMap::from(keys));

    let search = |limit| q_search(&f.db, &f.names, "keyword", None, limit, None, None, None).unwrap();
    let all = search(10);
    let texts: Vec<_> = all["results"].as_array().unwrap().iter().map(|r| r["content"].clone()).collect();
    assert_eq!(texts, [json!("second keyword"), json!("first keyword")]);
    assert_eq!((&all["truncated"], &all["results"][0]["username"]), (&json!(false), &json!("a")));
    let one = search(1);
    assert_eq!((one["results"].as_array().unwrap().len(), &one["truncated"]), (1, &json!(true)));
    assert_eq!(one["results"][0]["timestamp"], json!(200));
}
