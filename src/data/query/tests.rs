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

    /// 再建一个加密库（同样只写 WAL）并加上密钥；返回的写连接要一直留着
    fn extra_db(&mut self, rel: &str, sql: &str) -> Connection {
        let path = self.root.join("db").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(&format!(
            "PRAGMA key = \"x'{KEY}'\"; PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0; {sql}"
        ))
        .unwrap();
        let mut keys: HashMap<String, String> =
            self.db.rel_keys().map(|k| (k.clone(), KEY.to_string())).collect();
        keys.insert(rel.to_string(), KEY.to_string());
        self.db = Db::new(self.root.join("db"), keys);
        conn
    }
}

/// 结果列表里每一项的某个字段
fn col(v: &Value, list: &str, field: &str) -> Vec<Value> {
    v[list].as_array().unwrap().iter().map(|x| x[field].clone()).collect()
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

/// 会话按时间新的在前，能按未读和类型筛，-n 截断时说明。
#[test]
fn sessions_listed_and_truncated() {
    let f = Fixture::new("sessions");
    for c in ["unread_count INTEGER", "summary", "last_msg_type INTEGER", "last_msg_sender", "last_sender_display_name"] {
        f.session.execute_batch(&format!("ALTER TABLE SessionTable ADD COLUMN {c}")).unwrap();
    }
    f.session
        .execute_batch(
            "INSERT INTO SessionTable(username, last_timestamp, unread_count, summary, last_msg_type) VALUES
                ('a', 100, 0, 'hi a', 1), ('b', 200, 2, 'hi b', 1), ('g@chatroom', 300, 1, 'hi g', 1),
                ('old', 0, 5, '', 1);",
        )
        .unwrap();
    let run = |limit, unread, types: &[String]| q_sessions(&f.db, &f.names, limit, unread, types).unwrap();
    let all = run(10, false, &[]);
    assert_eq!((col(&all, "sessions", "username"), &all["truncated"]), (vec![json!("g@chatroom"), json!("b"), json!("a")], &json!(false)));
    let g = &all["sessions"][0];
    assert_eq!((&g["chat_type"], &g["unread"], &g["summary"], &g["last_msg_type"]), (&json!("group"), &json!(1), &json!("hi g"), &json!("text")));
    let one = run(1, false, &[]);
    assert_eq!((col(&one, "sessions", "username"), &one["truncated"]), (vec![json!("g@chatroom")], &json!(true)));
    assert_eq!(col(&run(10, true, &[]), "sessions", "username"), [json!("g@chatroom"), json!("b")]);
    assert_eq!(col(&run(10, false, &["private".to_string()]), "sessions", "username"), [json!("b"), json!("a")]);
}

/// 联系人只列好友里的真人，按名字和微信名都能找，-n 截断时说明。
#[test]
fn contacts_only_private_friends() {
    let f = Fixture::new("contacts-list");
    f.contact
        .execute_batch(
            "CREATE TABLE contact(username, nick_name, remark, verify_flag, flag);
             INSERT INTO contact VALUES ('wxid_1', '小明', '明哥', 0, 1), ('wxid_2', '小红', '', 0, 1),
                ('gh_x', '公众号', '', 8, 1), ('1@chatroom', '群', '', 0, 1), ('wxid_3', '陌生人', '', 0, 0);",
        )
        .unwrap();
    let names = load_names(&f.db).unwrap();
    let all = q_contacts(&names, None, 10).unwrap();
    assert_eq!(col(&all, "contacts", "username"), [json!("wxid_2"), json!("wxid_1")]);
    assert_eq!((&all["contacts"][1]["display"], &all["total"], &all["truncated"]), (&json!("明哥"), &json!(2), &json!(false)));
    let found = q_contacts(&names, Some("小明"), 10).unwrap();
    assert_eq!(col(&found, "contacts", "username"), [json!("wxid_1")]);
    let one = q_contacts(&names, None, 1).unwrap();
    assert_eq!((one["contacts"].as_array().unwrap().len(), &one["total"], &one["truncated"]), (1, &json!(2), &json!(true)));
}

/// 按名字本身排序，名字里有引号也一样。
#[test]
fn contacts_sorted_by_plain_name() {
    let f = Fixture::new("contacts-sort");
    f.contact
        .execute_batch(
            r#"CREATE TABLE contact(username, nick_name, remark, verify_flag, flag);
             INSERT INTO contact VALUES ('wxid_1', 'a#b', '', 0, 1), ('wxid_2', 'a"b', '', 0, 1);"#,
        )
        .unwrap();
    let all = q_contacts(&load_names(&f.db).unwrap(), None, 10).unwrap();
    assert_eq!(col(&all, "contacts", "username"), [json!("wxid_2"), json!("wxid_1")]);
}

/// 有成员表时列出全部成员：群主在前，备注优先，找不到联系人的不列。
#[test]
fn members_from_member_table() {
    let f = Fixture::new("members");
    f.contact
        .execute_batch(
            "CREATE TABLE contact(id INTEGER PRIMARY KEY, username, nick_name, remark, verify_flag, flag);
             INSERT INTO contact VALUES (1, 'wxid_1', '小明', '明哥', 0, 1), (2, 'wxid_2', 'Bob', '', 0, 1);
             CREATE TABLE chat_room(id INTEGER PRIMARY KEY, username, owner, ext_buffer BLOB);
             INSERT INTO chat_room VALUES (7, 'g@chatroom', 'wxid_2', NULL);
             CREATE TABLE chatroom_member(room_id, member_id);
             INSERT INTO chatroom_member VALUES (7, 1), (7, 2), (7, 99), (8, 1);",
        )
        .unwrap();
    let names = load_names(&f.db).unwrap();
    let v = q_members(&f.db, &names, "g@chatroom").unwrap();
    assert_eq!((&v["username"], v.get("warning")), (&json!("g@chatroom"), None));
    assert_eq!(col(&v, "members", "username"), [json!("wxid_2"), json!("wxid_1")]);
    assert_eq!(col(&v, "members", "is_owner"), [json!(true), json!(false)]);
    assert_eq!(col(&v, "members", "display"), [json!("Bob"), json!("明哥")]);
}

/// 没有成员表时只列消息里说过话的人：按名字排，不含群自己，没有群主；消息分片缺密钥时提醒放在前面。
#[test]
fn members_fall_back_to_message_senders() {
    let mut f = Fixture::new("members-fallback");
    // chat_room 里没有这个群，也没有 chatroom_member 表
    f.contact
        .execute_batch(
            "CREATE TABLE chat_room(id INTEGER PRIMARY KEY, username, owner, ext_buffer BLOB);
             INSERT INTO chat_room VALUES (7, 'other@chatroom', 'wxid_a', NULL);",
        )
        .unwrap();
    let group = "g@chatroom";
    f.add(group, 100, "x"); // real_sender_id 为 0，不算
    f.msg
        .execute_batch(&format!(
            "CREATE TABLE Name2Id(user_name TEXT);
             INSERT INTO Name2Id(rowid, user_name) VALUES (1, 'wxid_b'), (2, 'wxid_a'), (3, '{group}');
             INSERT INTO [Msg_{:x}](local_type, sort_seq, create_time, real_sender_id, message_content, WCDB_CT_message_content)
             VALUES (1, 101000, 101, 1, 'x', 0), (1, 102000, 102, 2, 'x', 0), (1, 103000, 103, 1, 'x', 0),
                (1, 104000, 104, 3, 'x', 0), (1, 105000, 105, 99, 'x', 0);",
            md5::compute(group)
        ))
        .unwrap();
    f.names.map.extend([("wxid_a".to_string(), "Alice".to_string()), ("wxid_b".to_string(), "Bob".to_string())]);
    let senders_only = "本地没有这个群的成员表，只列出了在本地消息里说过话的人";
    let v = q_members(&f.db, &f.names, group).unwrap();
    assert_eq!(col(&v, "members", "username"), [json!("wxid_a"), json!("wxid_b")]);
    assert_eq!(col(&v, "members", "display"), [json!("Alice"), json!("Bob")]);
    assert_eq!(col(&v, "members", "is_owner"), [json!(false), json!(false)]);
    assert_eq!(v["warning"], json!(senders_only));

    let none = q_members(&f.db, &f.names, "h@chatroom").unwrap();
    assert_eq!(none["members"], json!([]));
    assert_eq!(none["warning"], json!("本地没有这个群的成员表，也没有这个群的消息"));

    std::fs::write(f.db.source_path("message/message_1.db"), b"").unwrap();
    let v = q_members(&f.db, &f.names, group).unwrap();
    let w = v["warning"].as_str().unwrap();
    assert!(w.starts_with("message/message_1.db 没有密钥，结果可能不完整") && w.ends_with(&format!("；{senders_only}")), "{w}");
}

/// 收藏新的在前，能按类型和关键词筛，文章带链接，-n 截断时说明。
#[test]
fn favorites_listed_and_truncated() {
    let mut f = Fixture::new("favorites");
    let _fav = f.extra_db(
        "favorite/favorite.db",
        "CREATE TABLE fav_db_item(local_id, type, update_time, content, fromusr, realchatname);
         INSERT INTO fav_db_item VALUES
            (1, 1, 100, '<favitem><desc>note one</desc></favitem>', 'a', ''),
            (2, 5, 300, '<favitem><pagetitle>Article</pagetitle><link><![CDATA[https://example.com/x?a=1&b=2]]></link></favitem>', 'a', ''),
            (3, 1, 200, '<favitem><desc>keyword here</desc></favitem>', 'a', ''),
            (4, 5, 50, '<favitem><pagetitle>App</pagetitle><link>weixin://favorites/item/1</link></favitem>', 'a', '');",
    );
    let run = |limit, t, q: Option<&str>| q_favorites(&f.db, &f.names, limit, t, q.map(String::from)).unwrap();
    let all = run(10, None, None);
    assert_eq!((col(&all, "items", "id"), &all["truncated"]), (vec![json!(2), json!(3), json!(1), json!(4)], &json!(false)));
    let art = &all["items"][0];
    assert_eq!((&art["type"], &art["preview"], &art["url"], &art["from"]), (&json!("article"), &json!("Article"), &json!("https://example.com/x?a=1&b=2"), &json!("a")));
    // 不是 http(s) 的链接不给 url
    assert!(all["items"][3].get("url").is_none());
    let two = run(2, None, None);
    assert_eq!((col(&two, "items", "id"), &two["truncated"]), (vec![json!(2), json!(3)], &json!(true)));
    assert_eq!(col(&run(10, Some(1), None), "items", "id"), [json!(3), json!(1)]);
    assert_eq!(col(&run(10, None, Some("keyword")), "items", "id"), [json!(3)]);
}

/// 公众号文章：只看关注的号，一条推送里的多篇都展开，按发布时间新的在前，-n 截断时说明。
#[test]
fn biz_articles_listed_and_truncated() {
    let mut f = Fixture::new("biz");
    let biz = "message/biz_message_0.db";
    let (followed, other) = (format!("Msg_{:x}", md5::compute("gh_x")), format!("Msg_{:x}", md5::compute("gh_y")));
    let conn = f.extra_db(biz, &format!(
        "CREATE TABLE [{followed}](local_type INTEGER, create_time INTEGER, WCDB_CT_message_content INTEGER, message_content TEXT);
         CREATE TABLE [{other}](local_type INTEGER, create_time INTEGER, WCDB_CT_message_content INTEGER, message_content TEXT);"
    ));
    f.names.biz_msg_db_keys.push(biz.to_string());
    f.names.friends.insert("gh_x".to_string());
    let push = |table: &str, ts: i64, local_type: i64, titles: &[(&str, i64)]| {
        let items: String = titles
            .iter()
            .map(|(t, pt)| format!("<item><title><![CDATA[{t}]]></title><url><![CDATA[http://x/{t}]]></url><pub_time>{pt}</pub_time></item>"))
            .collect();
        let xml = format!("<msg><appmsg><mmreader><category>{items}</category></mmreader></appmsg></msg>");
        conn.execute(&format!("INSERT INTO [{table}] VALUES (?1, ?2, 0, ?3)"), rusqlite::params![local_type, ts, xml]).unwrap();
    };
    push(&followed, 1000, 49, &[("A1", 1000)]);
    push(&followed, 2000, 49, &[("B1", 2000), ("B2", 1999)]);
    push(&followed, 3000, 1, &[("text", 3000)]);
    push(&other, 4000, 49, &[("unfollowed", 4000)]);

    let run = |limit| q_biz_articles(&f.db, &f.names, limit, None, None, None, false).unwrap();
    let all = run(10);
    assert_eq!((col(&all, "articles", "title"), &all["truncated"]), (vec![json!("B1"), json!("B2"), json!("A1")], &json!(false)));
    let b1 = &all["articles"][0];
    assert_eq!((&b1["account_username"], &b1["url"], &b1["timestamp"], &b1["recv_time"]), (&json!("gh_x"), &json!("http://x/B1"), &json!(2000), &json!(2000)));
    let two = run(2);
    assert_eq!((col(&two, "articles", "title"), &two["truncated"]), (vec![json!("B1"), json!("B2")], &json!(true)));
}

/// 朋友圈通知：空内容是点赞，带上原帖作者和摘要，名字备注优先，-n 截断时说明。
#[test]
fn sns_notifications_listed_and_truncated() {
    let mut f = Fixture::new("sns");
    let _sns = f.extra_db(
        "sns/sns.db",
        "CREATE TABLE SnsMessage_tmp3(create_time, feed_id, from_username, from_nickname, content);
         INSERT INTO SnsMessage_tmp3 VALUES (100, 7, 'a', '', ''), (200, 7, 'wxid_2', 'Bob', 'nice'),
            (300, 8, 'wxid_3', 'Carol', 'hi');
         CREATE TABLE SnsTimeLine(tid, user_name, content);
         INSERT INTO SnsTimeLine VALUES (7, 'a', '<TimelineObject><contentDesc>my post</contentDesc></TimelineObject>');",
    );
    // 联系人用备注，不是联系人才用通知里带的昵称
    f.names.map.insert("wxid_2".into(), "鲍勃备注".into());
    let run = |limit, since| q_sns_notifications(&f.db, &f.names, limit, since, None).unwrap();
    let all = run(10, None);
    assert_eq!((col(&all, "notifications", "type"), &all["truncated"]), (vec![json!("comment"), json!("comment"), json!("like")], &json!(false)));
    assert_eq!(col(&all, "notifications", "from_nickname"), [json!("Carol"), json!("鲍勃备注"), json!("a")]);
    let like = &all["notifications"][2];
    assert_eq!((&like["feed_author"], &like["feed_preview"]), (&json!("a"), &json!("my post")));
    assert_eq!(all["notifications"][0]["feed_preview"], json!(""));
    let two = run(2, None);
    assert_eq!((col(&two, "notifications", "timestamp"), &two["truncated"]), (vec![json!(300), json!(200)], &json!(true)));
    assert_eq!(col(&run(10, Some(150)), "notifications", "timestamp"), [json!(300), json!(200)]);
}

/// 朋友圈按 --user 筛（名字也认，转发帖看 XML 里的作者），按发帖时间新的在前，-n 截断时说明。
#[test]
fn sns_feed_filtered_by_user_and_sorted_by_time() {
    let mut f = Fixture::new("sns-feed");
    let sns = f.extra_db("sns/sns.db", "CREATE TABLE SnsTimeLine(tid INTEGER, user_name TEXT, content TEXT);");
    // tid 的顺序和发帖时间不一致；tid 2 的 user_name 列为空，作者只在 XML 里
    for (tid, column, author, ts, text) in [
        (1, "wxid_b", "wxid_b", 300, "b latest"),
        (2, "", "wxid_b", 200, "b forwarded"),
        (3, "wxid_b", "wxid_b", 100, "b first"),
        (4, "wxid_c", "wxid_c", 400, "c post"),
    ] {
        let xml = format!(
            "<SnsDataItem><TimelineObject><username>{author}</username><createTime>{ts}</createTime>\
             <contentDesc>{text}</contentDesc></TimelineObject></SnsDataItem>"
        );
        sns.execute("INSERT INTO SnsTimeLine VALUES (?1, ?2, ?3)", rusqlite::params![tid, column, xml]).unwrap();
    }
    f.names.map.insert("wxid_b".into(), "鲍勃".into());
    f.names.friends.insert("wxid_b".into());
    let run = |limit, user: Option<&str>| q_sns_feed(&f.db, &f.names, None, limit, None, None, user);
    let bob = run(10, Some("鲍勃")).unwrap();
    assert_eq!((col(&bob, "posts", "content"), &bob["truncated"]), (vec![json!("b latest"), json!("b forwarded"), json!("b first")], &json!(false)));
    assert_eq!(col(&bob, "posts", "author"), vec![json!("鲍勃"); 3]);
    let two = run(2, Some("鲍勃")).unwrap();
    assert_eq!((col(&two, "posts", "tid"), &two["truncated"]), (vec![json!(1), json!(2)], &json!(true)));
    assert_eq!(col(&run(10, None).unwrap(), "posts", "tid"), [json!(4), json!(1), json!(2), json!(3)]);
    assert!(run(10, Some("nobody")).is_err());
}

/// 磁盘上有分片没密钥、又有分片密钥失效时，两件事都要提醒；别的分片类型不受影响。
#[test]
fn missing_and_stale_shards_both_warned() {
    use super::super::meta::{missing_keys_warning, BIZ_SHARD, MESSAGE_SHARD};
    let f = Fixture::new("missing-keys");
    std::fs::write(f.db.source_path("message/message_1.db"), b"").unwrap();
    let stale = ["message/message_2.db".to_string(), "message/biz_message_0.db".to_string()];
    let w = missing_keys_warning(f.db.db_dir(), &f.names.msg_db_keys, &stale, MESSAGE_SHARD).unwrap();
    assert!(w.starts_with("message/message_1.db 没有密钥；message/message_2.db 的密钥已失效，已跳过，结果可能不完整"), "{w}");
    assert!(!w.contains("biz"), "{w}");
    assert!(missing_keys_warning(f.db.db_dir(), &[], &stale[..1], BIZ_SHARD).is_none());
    // 没有 message 目录、也没有失效的分片：不提醒
    assert!(missing_keys_warning(&f.root.join("none"), &[], &[], MESSAGE_SHARD).is_none());
}
