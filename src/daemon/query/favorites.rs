//! 收藏

use super::*;

pub(crate) fn extract_favorite_url(content: &str) -> Option<String> {
    let url = extract_xml_text(content, "link").map(display_text)?;
    if url.is_empty() || !(url.starts_with("http://") || url.starts_with("https://")) {
        return None;
    }
    Some(url)
}

/// 查询收藏内容（favorite/favorite.db 的 fav_db_item 表）
pub async fn q_favorites(
    db: &Db,
    limit: usize,
    fav_type: Option<i64>,
    query: Option<String>,
) -> Result<Value> {
    let conn = db.open_required("favorite/favorite.db").await?;

    let rows: Vec<Value> = tokio::task::spawn_blocking(move || {

        let mut clauses: Vec<&'static str> = Vec::new();
        let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

        if let Some(t) = fav_type {
            clauses.push("type = ?");
            params.push(Box::new(t));
        }
        let like_str: Option<String> =
            query.as_deref().map(|q| format!("%{}%", search::escape_like_pattern(q)));
        if let Some(ref s) = like_str {
            clauses.push("content LIKE ? ESCAPE '\\'");
            params.push(Box::new(s.clone()));
        }

        let where_clause = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        // 有关键词时 SQL 只粗筛（XML 的标签名也会命中），够数在下面数
        let sql = format!(
            "SELECT local_id, type, update_time, content, fromusr, realchatname
             FROM fav_db_item {} ORDER BY update_time DESC",
            where_clause
        );
        let query_lower = query.as_deref().map(str::to_lowercase);

        let params_ref: Vec<&dyn rusqlite::types::ToSql> =
            params.iter().map(|p| p.as_ref()).collect();
        let mut stmt = conn.prepare(&sql)?;
        let rows: Vec<Value> = stmt
            .query_map(params_ref.as_slice(), |row| {
                Ok((
                    row.get::<_, i64>(0).unwrap_or(0),
                    row.get::<_, i64>(1).unwrap_or(0),
                    row.get::<_, i64>(2).unwrap_or(0),
                    row.get::<_, String>(3).unwrap_or_default(),
                    row.get::<_, String>(4).unwrap_or_default(),
                    row.get::<_, String>(5).unwrap_or_default(),
                ))
            })?
            .filter_map(|r| r.ok())
            .filter_map(|(local_id, ftype, ts, content, fromusr, chatname)| {
                let type_str = match ftype {
                    1 => "文本",
                    2 => "图片",
                    5 => "文章",
                    3 => "语音",
                    4 => "视频",
                    8 => "文件",
                    14 => "聊天记录",
                    18 => "笔记",
                    19 => "小程序",
                    _ => "其他",
                };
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
                // WeChat 部分版本的 update_time 为毫秒，10位以上判定为毫秒后转秒
                let ts_secs = if ts > 9_999_999_999 { ts / 1000 } else { ts };
                let mut item = json!({
                    "id": local_id,
                    "type": type_str,
                    "type_num": ftype,
                    "time": fmt_time(ts_secs, "%Y-%m-%d %H:%M"),
                    "timestamp": ts_secs,
                    "preview": preview,
                    "from": fromusr,
                    "chat": chatname,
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

        Ok::<_, anyhow::Error>(rows)
    })
    .await??;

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
