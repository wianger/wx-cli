//! 联系人：读取、按名字找人

use super::*;

/// 判定会话类型。返回值固定为 `group` / `official_account` / `folded` / `private` 之一。
///
/// 判据次序：
/// 1. `@chatroom` / 折叠入口特殊 username
/// 2. `contact.verify_flag` 非 0 —— 覆盖所有被微信官方打了认证标的账号，
///    包括 username 为 `wxid_*` 但实为公众号的情况（如"人物"），
///    以及品牌服务号 `cmb4008205555`、系统号 `qqsafe` / `mphelper` 等
/// 3. username 前缀兜底（`gh_*` / `biz_*` / `@*` 等）—— 在 contact 表未加载或没记录时
///    仍能给出正确结果
pub fn chat_type_of(username: &str, names: &Names) -> &'static str {
    if username.contains("@chatroom") {
        return "group";
    }
    if username == "brandsessionholder" || username == "@placeholder_foldgroup" {
        return "folded";
    }
    if names.is_verified(username) {
        return "official_account";
    }
    if username.starts_with("gh_") || username.starts_with("biz_") {
        return "official_account";
    }
    // `@` 开头的剩余 username（如 `@opencustomerservicemsg`）是微信内部系统账号，
    // 通常不落在 contact 表里，verify_flag 兜不住，按前缀兜底。
    if username.starts_with('@') {
        return "official_account";
    }
    "private"
}

/// 联系人名称缓存
#[derive(Clone, Default)]
pub struct Names {
    /// 本机登录账号的 username，读不到时为空
    pub me: String,
    /// username -> display_name
    pub map: HashMap<String, String>,
    /// 设了备注的人原来的微信名（username -> nick_name），按微信名也能找到人
    pub nicknames: HashMap<String, String>,
    /// md5(username) -> username（用于从 Msg_<md5> 表名反推联系人）
    pub md5_to_uname: HashMap<String, String>,
    /// 消息 DB 的相对路径列表（message/message_N.db）
    pub msg_db_keys: Vec<String>,
    /// 公众号推送 DB 的相对路径列表（message/biz_message_N.db）
    pub biz_msg_db_keys: Vec<String>,
    /// username -> contact.verify_flag（0=真人，非 0 通常为公众号/服务号/认证账号）
    pub verify_flags: HashMap<String, i64>,
    /// 通讯录里的好友和关注的公众号；联系人表的其余部分多是同群的陌生人
    pub friends: HashSet<String>,
    /// 读取时 contact.db 的 mtime，变了就要重新读
    pub contact_stamp: (u64, u64),
}

impl Names {
    pub fn display(&self, username: &str) -> String {
        self.map
            .get(username)
            .cloned()
            .unwrap_or_else(|| username.to_string())
    }

    /// 是否被微信官方标了认证/服务号 flag。未在 contact 表中的 username 返回 false。
    pub fn is_verified(&self, username: &str) -> bool {
        self.verify_flags.get(username).copied().unwrap_or(0) != 0
    }
}

/// 加载联系人缓存（从 contact/contact.db）
pub(crate) const SESSION_DB: &str = "session/session.db";

pub(crate) const CONTACT_DB: &str = "contact/contact.db";

/// 自己的显示名
pub(crate) const ME: &str = "我";

pub async fn load_names(db: &Db) -> Result<Names> {
    let contact_stamp = db.source_stamp(CONTACT_DB);
    let mut map = HashMap::new();
    let mut verify_flags: HashMap<String, i64> = HashMap::new();
    let mut friends = HashSet::new();
    let mut nicknames = HashMap::new();
    if let Some(conn) = db.open(CONTACT_DB).await? {
        let rows: Vec<(String, String, String, i64, i64)> =
            tokio::task::spawn_blocking(move || {
                let mut stmt = conn.prepare(
                    "SELECT username, nick_name, remark, verify_flag, flag FROM contact",
                )?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1).unwrap_or_default(),
                            row.get::<_, String>(2).unwrap_or_default(),
                            row.get::<_, i64>(3).unwrap_or(0),
                            row.get::<_, i64>(4).unwrap_or(0),
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, anyhow::Error>(rows)
            })
            .await??;

        for (uname, nick, remark, vf, flag) in rows {
            let display = if !remark.is_empty() {
                if !nick.is_empty() && nick != remark {
                    nicknames.insert(uname.clone(), nick);
                }
                remark
            } else if !nick.is_empty() {
                nick
            } else {
                uname.clone()
            };
            if flag & 1 != 0 {
                friends.insert(uname.clone());
            }
            verify_flags.insert(uname.clone(), vf);
            map.insert(uname, display);
        }
    }

    for (uname, display) in [
        ("brandsessionholder", "订阅号消息"),
        ("brandservicesessionholder", "服务号"),
        ("@placeholder_foldgroup", "折叠的群聊"),
    ] {
        map.insert(uname.into(), display.into());
    }
    // 账号目录名是自己的 wxid 加后缀
    let me = db.db_dir().parent().and_then(|dir| dir.file_name());
    let me = me.map(|dir| normalize_wxid(&dir.to_string_lossy())).unwrap_or_default();
    // 自己显示微信名；通讯录里没有自己时才显示「我」
    if !me.is_empty() && map.get(&me).is_none_or(|name| name == &me) {
        map.insert(me.clone(), ME.into());
    }

    let md5_to_uname: HashMap<String, String> = map
        .keys()
        .map(|u| (format!("{:x}", md5::compute(u.as_bytes())), u.clone()))
        .collect();

    Ok(Names {
        me,
        map,
        nicknames,
        md5_to_uname,
        msg_db_keys: Vec::new(),
        biz_msg_db_keys: Vec::new(),
        verify_flags,
        friends,
        contact_stamp,
    })
}

/// 查询联系人
///
/// 只返回真实联系人（`chat_type_of == "private"`）。`names.map` 是从 `contact` 表
/// 全量加载的，里面同时包含群（`@chatroom`）、公众号（`gh_*` / `biz_*` / verify_flag != 0）、
/// 折叠入口（`brandsessionholder` / `@placeholder_foldgroup`）以及微信内部 `@xxx` 系统账号。
/// 这些都不应该出现在 `wx contacts` 输出里，统一走 `chat_type_of` 这条同样的真相判定。
pub async fn q_contacts(names: &Names, query: Option<&str>, limit: usize) -> Result<Value> {
    let mut contacts: Vec<Value> = names
        .map
        .iter()
        .filter(|(u, _)| names.friends.contains(*u) && chat_type_of(u, names) == "private")
        .map(|(u, d)| json!({ "username": u, "display": d }))
        .collect();

    if let Some(q) = query {
        let low = q.to_lowercase();
        contacts.retain(|c| {
            let username = c["username"].as_str().unwrap_or_default();
            [c["display"].as_str(), Some(username), names.nicknames.get(username).map(String::as_str)]
                .into_iter()
                .flatten()
                .any(|s| s.to_lowercase().contains(&low))
        });
    }

    // 重名的再按 username 排，保证每次顺序一样
    contacts.sort_by(|a, b| {
        let key = |c: &'_ Value| (c["display"].to_string(), c["username"].to_string());
        key(a).cmp(&key(b))
    });

    let total = contacts.len();
    contacts.truncate(limit);
    Ok(json!({ "contacts": contacts, "total": total, "truncated": total > limit }))
}

/// 当前的联系人；contact.db 有变化（新好友、改备注）时先重新读取。
pub async fn fresh_names(
    db: &Db,
    names: &tokio::sync::RwLock<Arc<Names>>,
) -> Arc<Names> {
    let current = Arc::clone(&*names.read().await);
    if current.contact_stamp == db.source_stamp(CONTACT_DB) {
        return current;
    }
    match load_names(db).await {
        Ok(mut new) => {
            let mut guard = names.write().await;
            new.msg_db_keys = guard.msg_db_keys.clone();
            new.biz_msg_db_keys = guard.biz_msg_db_keys.clone();
            *guard = Arc::new(new);
            Arc::clone(&*guard)
        }
        Err(e) => {
            eprintln!("[daemon] 重新加载联系人失败，沿用旧的: {:#}", e);
            current
        }
    }
}

/// 把用户输入的聊天名（或 username）换成 username；找不到、对得上多个时报错。
pub(crate) async fn resolve_username(db: &Db, names: &Names, chat: &str) -> Result<String> {
    if names.map.contains_key(chat) || chat.contains("@chatroom") || chat.starts_with("wxid_") {
        return Ok(chat.to_string());
    }
    let sessions = session_timestamps(db).await.unwrap_or_default();
    pick_username(chat, names, &sessions.into_iter().collect())
}

/// 只在好友、群聊和聊天列表 `sessions` 里找：完全同名的优先，没有再找名字里包含它的。
/// 名字指备注，设了备注的人也认微信名。
/// （联系人表里还有上万个同群的陌生人，要查他们得用 username。）
pub(crate) fn pick_username(chat: &str, names: &Names, sessions: &HashMap<String, i64>) -> Result<String> {
    let low = chat.to_lowercase();
    let (mut exact, mut partial) = (Vec::new(), Vec::new());
    for (uname, display) in &names.map {
        let known = names.friends.contains(uname)
            || uname.contains("@chatroom")
            || sessions.contains_key(uname);
        if !known {
            continue;
        }
        let candidates: Vec<String> = [Some(display), names.nicknames.get(uname)]
            .into_iter()
            .flatten()
            .map(|name| name.to_lowercase())
            .collect();
        if candidates.iter().any(|name| *name == low) {
            exact.push(uname);
        } else if candidates.iter().any(|name| name.contains(&low)) {
            partial.push(uname);
        }
    }
    let mut found = if exact.is_empty() { partial } else { exact };

    match found.as_slice() {
        [] => anyhow::bail!("找不到联系人: {}", chat),
        [one] => Ok(one.to_string()),
        _ => {
            found.sort_by_key(|u| (std::cmp::Reverse(sessions.get(*u)), u.as_str()));
            let mut msg = format!("“{}”对得上 {} 个，请改用完整名字或 username：", chat, found.len());
            for uname in found.iter().take(10) {
                let last = match sessions.get(*uname) {
                    Some(ts) => format!("最近消息 {}", fmt_time(*ts, "%Y-%m-%d")),
                    None => "没有聊天".into(),
                };
                msg += &format!("\n  {}  {}  {}", names.display(uname), uname, last);
            }
            if found.len() > 10 {
                msg += "\n  …";
            }
            anyhow::bail!(msg)
        }
    }
}

#[cfg(test)]
mod pick_username_tests {
    use super::*;

    #[test]
    fn prefers_friends_and_chats_and_refuses_to_guess() {
        let map = [
            ("zw1", "张伟"), ("zw2", "张伟"), ("zw3", "张伟（财务）"),
            ("li1", "李雷"), ("li2", "李雷"), ("hmm", "韩梅梅"), ("h2", "韩梅梅"),
            ("f1", "读书会"), ("f2", "读书会筹备"), ("s1", "陌生人甲"),
        ];
        let names = Names {
            map: map.map(|(u, d)| (u.to_string(), d.to_string())).into(),
            friends: ["hmm", "li2"].map(String::from).into(),
            ..Default::default()
        };
        let sessions = ["zw1", "zw3", "li1", "f2"].map(|u| (u.to_string(), 1)).into();
        let pick = |chat| pick_username(chat, &names, &sessions).map_err(|e| e.to_string());

        assert_eq!(pick("张伟").unwrap(), "zw1"); // 同名的 zw2 是陌生人
        assert_eq!(pick("韩梅梅").unwrap(), "hmm"); // 好友，没有聊天
        assert_eq!(pick("财务").unwrap(), "zw3");
        assert_eq!(pick("读书会").unwrap(), "f2"); // 同名的 f1 是陌生人
        assert!(pick("陌生").unwrap_err().contains("找不到"));
        let err = pick("李雷").unwrap_err();
        assert!(err.contains("li1") && err.contains("li2"), "{err}");
        assert!(pick("张").unwrap_err().contains("2 个"));
        assert!(pick("王五").unwrap_err().contains("找不到"));
    }

    #[test]
    fn finds_by_nickname_when_remark_is_set() {
        let names = Names {
            map: [("w1", "王老师"), ("w2", "小王")].map(|(u, d)| (u.to_string(), d.to_string())).into(),
            nicknames: [("w1", "Wang")].map(|(u, n)| (u.to_string(), n.to_string())).into(),
            friends: ["w1", "w2"].map(String::from).into(),
            ..Default::default()
        };
        let pick = |chat| pick_username(chat, &names, &HashMap::new()).map_err(|e| e.to_string());
        assert_eq!(pick("wang").unwrap(), "w1");
        assert_eq!(pick("王老师").unwrap(), "w1");
        assert!(pick("王").unwrap_err().contains("2 个"));
    }
}

/// 会话列表里每个会话的 (username, last_timestamp)。
pub(crate) async fn session_timestamps(db: &Db) -> Result<Vec<(String, i64)>> {
    let conn = db.open_required(SESSION_DB).await?;

    tokio::task::spawn_blocking(move || {
        let mut stmt = conn.prepare(
            "SELECT username, last_timestamp FROM SessionTable WHERE last_timestamp > 0",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1).unwrap_or(0)))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok::<_, anyhow::Error>(rows)
    })
    .await?
}
