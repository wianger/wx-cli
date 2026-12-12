//! 收藏

use super::*;

pub(crate) fn extract_favorite_url(content: &str) -> Option<String> {
    let url = extract_xml_text(content, "link").map(display_text)?;
    if url.is_empty() || !(url.starts_with("http://") || url.starts_with("https://")) {
        return None;
    }
    Some(url)
}

/// 收藏类型：微信里的编号 -> 英文名（`--type` 也用这些名字）
pub const FAV_TYPES: [(i64, &str); 9] = [
    (1, "text"),
    (2, "image"),
    (3, "voice"),
    (4, "video"),
    (5, "article"),
    (8, "file"),
    (14, "chat"),
    (18, "note"),
    (19, "miniprogram"),
];

/// 查询收藏内容（favorite/favorite.db 的 fav_db_item 表）
pub fn q_favorites(
    db: &Db,
    names: &Names,
    limit: usize,
    fav_type: Option<i64>,
    query: Option<String>,
) -> Result<Value> {
    let conn = db.open_required("favorite/favorite.db")?;

    let rows: Vec<Value> = {
        let mut filter = Filter::default();
        filter.and("type = ?", fav_type);
        let like = query.as_deref().map(|q| format!("%{}%", search::escape_like_pattern(q)));
        filter.and("content LIKE ? ESCAPE '\\'", like);
        // 有关键词时 SQL 只粗筛（XML 的标签名也会命中），够数在下面数
        let sql = format!(
            "SELECT local_id, type, update_time, content, fromusr, realchatname
             FROM fav_db_item {} ORDER BY update_time DESC",
            filter.sql()
        );
        let query_lower = query.as_deref().map(str::to_lowercase);

        let mut stmt = conn.prepare(&sql)?;
        let rows: Vec<Value> = stmt
            .query_map(filter.params(&[]).as_slice(), |row| {
                Ok((
                    row.get::<_, i64>(0).unwrap_or(0),
                    row.get::<_, i64>(1).unwrap_or(0),
                    row.get::<_, i64>(2).unwrap_or(0),
                    row.get::<_, String>(3).unwrap_or_default(),
                    row.get::<_, String>(4).unwrap_or_default(),
                    row.get::<_, String>(5).unwrap_or_default(),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(|(local_id, ftype, ts, content, fromusr, chatname)| {
                let type_name = FAV_TYPES
                    .iter()
                    .find(|(code, _)| *code == ftype)
                    .map_or(format!("type_{ftype}"), |(_, name)| name.to_string());
                let texts: Vec<String> = ["desc", "pagetitle", "title", "datatitle", "datadesc"]
                    .iter()
                    .filter_map(|tag| extract_xml_text(&content, tag).map(display_text))
                    .filter(|text| !text.is_empty())
                    .collect();
                // 只比对显示出来的文字，XML 的标签和参数不算
                if let (Some(q), Some(q_lower)) = (query.as_deref(), query_lower.as_deref()) {
                    if !texts.iter().any(|text| search::contains_search_text(text, q, q_lower)) {
                        return None;
                    }
                }
                let preview = texts.first().map(|text| collapse_text(text, 100)).unwrap_or_default();
                let mut item = json!({
                    "id": local_id,
                    "type": type_name,
                    "time": fmt_time(ts, "%Y-%m-%d %H:%M"),
                    "timestamp": ts,
                    "preview": preview,
                    "from": names.display(&fromusr),
                    "chat": names.display(&chatname),
                });
                if ftype == 5 {
                    if let Some(url) = extract_favorite_url(&content) {
                        item["url"] = Value::String(url);
                    }
                }
                Some(item)
            })
            .take(limit + 1) // 多取一条，看还有没有
            .collect();

        rows
    };

    let truncated = rows.len() > limit;
    let rows = &rows[..rows.len().min(limit)];
    Ok(json!({
        "count": rows.len(),
        "items": rows,
        "truncated": truncated,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_favorite_url_reads_link_tag() {
        let xml = concat!(
            "<favitem>",
            "<type>5</type>",
            "<link><![CDATA[https://mp.weixin.qq.com/s?__biz=foo&mid=1]]></link>",
            "</favitem>"
        );
        assert_eq!(
            extract_favorite_url(xml).as_deref(),
            Some("https://mp.weixin.qq.com/s?__biz=foo&mid=1")
        );
    }

    #[test]
    fn extract_favorite_url_ignores_non_http_values() {
        let xml = concat!(
            "<favitem>",
            "<type>5</type>",
            "<link>weixin://favorites/item/1</link>",
            "</favitem>"
        );
        assert_eq!(extract_favorite_url(xml), None);
    }
}
