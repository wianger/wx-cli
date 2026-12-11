//! 读公众号文章的正文
//!
//! 微信本地只有标题和链接，正文要打开网页。用电脑上的浏览器打开，不登录微信；
//! 用户在前台窗口完成验证后，从同一页面读取正文。

mod browser;

use super::{history::parse_time, transport};
use crate::ipc::Request;
use anyhow::{Context, Result, bail, ensure};
use dom_query::Document;
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SITE: &str = "https://mp.weixin.qq.com/";

struct Article {
    title: String,
    account: String,
    time: String,
    url: String,
}

pub fn cmd_read(url: Option<String>, limit: usize, output: Option<PathBuf>) -> Result<()> {
    let _browser_lock = browser::lock_profile()?;
    if let Some(dir) = &output {
        fs::create_dir_all(dir)?;
    }
    if let Some(url) = url {
        return read(&url, None, output.as_deref());
    }

    let mut articles = todays_articles()?;
    if let Some(dir) = &output {
        articles.retain(|article| !dir.join(article.file_name()).exists());
    }
    eprintln!("今天有 {} 篇没读，这次读 {} 篇", articles.len(), limit.min(articles.len()));
    let mut failed = 0;
    for (i, article) in articles.iter().take(limit).enumerate() {
        if i > 0 {
            std::thread::sleep(Duration::from_secs(5));
        }
        // 一篇打不开（比如已被删除）就跳过，免得后面的文章永远读不到；
        // 验证没完成时后面的文章也会要求验证，直接停下
        if let Err(error) = read(&article.url, Some(article), output.as_deref()) {
            if error.is::<VerifyFailed>() {
                return Err(error);
            }
            eprintln!("跳过《{}》：{error:#}", article.title);
            failed += 1;
        }
    }
    ensure!(failed == 0, "有 {failed} 篇没读成，见上面的提示");
    Ok(())
}

#[derive(Debug)]
struct VerifyFailed;

impl std::fmt::Display for VerifyFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("微信验证没有完成")
    }
}

/// 关注的公众号今天发的文章
fn todays_articles() -> Result<Vec<Article>> {
    let today = jiff::ZonedDateTime::now().strftime("%Y-%m-%d").to_string();
    let data = transport::send(Request::BizArticles {
        limit: 500,
        account: None,
        since: Some(parse_time(&today)?),
        until: None,
        unread: false,
    })?
    .data;
    let get = |row: &Value, key: &str| row[key].as_str().unwrap_or("").to_string();
    let rows = data["articles"].as_array().context("没有读到文章列表")?;
    Ok(rows
        .iter()
        .map(|row| Article {
            title: get(row, "title"),
            account: get(row, "account"),
            time: get(row, "time"),
            url: get(row, "url"),
        })
        .collect())
}

impl Article {
    fn from_page(url: &str, page: &Document) -> Self {
        let text = |selector: &str| page.select(selector).text().trim().to_string();
        Self {
            title: text("#activity-name"),
            account: text("#js_name"),
            time: text("#publish_time"),
            url: url.to_string(),
        }
    }

    fn file_name(&self) -> String {
        let name: String = format!("{} - {}", self.account, self.title)
            .chars()
            .map(|c| if c.is_control() || r#"\/:*?"<>|#^[]"#.contains(c) { ' ' } else { c })
            .take(100)
            .collect();
        name.split_whitespace().collect::<Vec<_>>().join(" ") + ".md"
    }
}

fn read(url: &str, article: Option<&Article>, output: Option<&Path>) -> Result<()> {
    let (page, window) = open(url)?;
    finish_article(url, article, output, &page, window)
}

fn finish_article(
    url: &str,
    article: Option<&Article>,
    output: Option<&Path>,
    page: &Document,
    window: Option<browser::VerificationWindow>,
) -> Result<()> {
    let discovered;
    let article = match article {
        Some(article) => article,
        None => {
            discovered = Article::from_page(url, page);
            &discovered
        }
    };
    if window.as_ref().is_some_and(|window| window.unsure) {
        let shown = Article::from_page(url, page).title;
        let squeeze = |title: &str| title.split_whitespace().collect::<String>();
        ensure!(
            article.title.is_empty() || squeeze(&shown) == squeeze(&article.title),
            "验证窗口里打开的是另一篇文章（{}），没有保存。请重新运行 wx read",
            shown
        );
    }
    let written = show(article, page, output)?;
    if let (true, Some(window)) = (written, window) {
        if let Err(error) = window.close() {
            eprintln!("文章已读取，自动关窗失败：{error:#}");
        }
    }
    Ok(())
}

fn show(article: &Article, page: &Document, output: Option<&Path>) -> Result<bool> {
    let Some(text) = markdown(page) else {
        eprintln!("没有文字正文，跳过：{}", article.title);
        return Ok(false);
    };
    let Article { title, account, time, url } = article;
    let Some(dir) = output else {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "# {title}\n{account} {time}\n{url}\n\n{text}\n")?;
        stdout.flush()?;
        return Ok(true);
    };
    let path = dir.join(article.file_name());
    let day = time.get(..10).unwrap_or(time);
    // JSON 字符串也是合法的 YAML，标题里有引号也不会出错
    let front = format!(
        "---\ntitle: {}\nurl: {}\nauthor: {}\npublished: {}\n---",
        json!(title),
        json!(url),
        json!(account),
        json!(day)
    );
    // 先在同一目录写完临时文件，避免失败后留下会被下次读取跳过的残缺文件。
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let draft = dir.join(format!(".wx-read-{}-{stamp}.tmp", std::process::id()));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&draft)?;
    let written = writeln!(file, "{front}\n\n{text}");
    drop(file);
    if let Err(error) = written.and_then(|()| fs::rename(&draft, &path)) {
        let _ = fs::remove_file(&draft);
        return Err(error).with_context(|| format!("无法保存文章到 {}", path.display()));
    }
    let _ = writeln!(io::stdout().lock(), "已保存到 {}", path.display());
    Ok(true)
}

fn markdown(page: &Document) -> Option<String> {
    ["#js_content", "#js_image_content"].into_iter().find_map(|selector| {
        let content = page.select(selector);
        content.select("script, style").remove();
        // 图片滚动到才加载，真实地址在 data-src
        for img in content.select("img[data-src]").iter() {
            img.set_attr("src", &img.attr_or("data-src", ""));
        }
        let text = content.nodes().first()?.md(None);
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    })
}

fn open(url: &str) -> Result<(Document, Option<browser::VerificationWindow>)> {
    let url = url.replacen("http://", "https://", 1);
    ensure!(url.starts_with(SITE), "只能读公众号文章，链接要以 {} 开头", SITE);
    let (page, html) = fetch(&url)?;
    match kind(&page, &html) {
        Page::Article => Ok((page, None)),
        Page::Other => {
            let title = page.select("title").text();
            bail!("打开的不是文章页面（网页标题：{}），文章可能已被删除", title.trim());
        }
        Page::Verify => {
            let mut window = browser::VerificationWindow::open(&url).context(VerifyFailed)?;
            eprintln!(
                "微信要求验证。请在打开的浏览器窗口里完成验证。正文出现后会自动读取并关窗（最多等 10 分钟）。"
            );
            let html = window.article_html(&url, Duration::from_secs(600)).context(VerifyFailed)?;
            Ok((Document::from(html.as_str()), Some(window)))
        }
    }
}

fn fetch(url: &str) -> Result<(Document, String)> {
    let output = browser::command()
        .args(["--headless", "--disable-gpu", "--virtual-time-budget=8000", "--dump-dom", url])
        .output()
        .context("没有找到浏览器（Windows 用 Edge，macOS 和 Linux 用 Chrome）")?;
    let html = String::from_utf8_lossy(&output.stdout);
    ensure!(!html.trim().is_empty(), "浏览器没有返回网页。如果验证窗口还开着，请关掉再试");
    Ok((Document::from(html.as_ref()), html.into_owned()))
}

#[derive(Debug, PartialEq)]
enum Page {
    Article,
    /// 微信要求先验证（环境异常、访问太频繁时的验证码）
    Verify,
    Other,
}

fn kind(page: &Document, html: &str) -> Page {
    if page.select("#js_content, #activity-name").exists() {
        Page::Article
    } else if ["环境异常", "tcaptcha", "尝试太多"].iter().any(|mark| html.contains(mark)) {
        Page::Verify
    } else if page.select("#js_image_content, .rich_media").exists() {
        Page::Article // 只有图片的文章
    } else {
        Page::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn article_becomes_markdown() {
        let page = Document::from(
            r#"<h1>页面标题</h1><div id="js_content"><script>x()</script><p>第一段</p>
            <p><img data-src="https://a/b.png" src="data:,"></p><p><strong>重点</strong></p></div>"#,
        );
        let text = markdown(&page).unwrap();
        assert!(text.starts_with("第一段"), "{text}");
        assert!(text.contains("(https://a/b.png)") && text.contains("**重点**"), "{text}");
        assert!(markdown(&Document::from("<p>没有正文</p>")).is_none());
        let image_only = Document::from(r#"<div id="js_content"></div><div id="js_image_content"><img data-src="https://a/b.png"></div>"#);
        assert!(markdown(&image_only).unwrap().contains("(https://a/b.png)"));
    }

    /// 验证码页不能当成没有正文的文章
    #[test]
    fn verification_page_is_not_an_article() {
        let check = |html: &str| kind(&Document::from(html), html);
        let captcha = r#"<title>微信公众平台</title><p>尝试太多了</p>
            <iframe id="tcaptcha_iframe_dy"></iframe>"#;
        assert_eq!(check(captcha), Page::Verify);
        assert_eq!(check("<p>当前环境异常，完成验证后即可继续访问</p>"), Page::Verify);
        assert_eq!(check(r#"<h1 id="activity-name">标题</h1><div id="js_content"><p>正文</p></div>"#), Page::Article);
        let images_only = r#"<div class="rich_media"><div id="js_image_content"><img src="a"></div></div>"#;
        assert_eq!(check(images_only), Page::Article);
        assert_eq!(check("<title>该内容已被发布者删除</title>"), Page::Other);
    }

    #[test]
    fn file_name_is_safe() {
        let article = Article {
            title: "a/b: \"c\"?\n[d]".into(),
            account: "号".into(),
            time: String::new(),
            url: String::new(),
        };
        assert_eq!(article.file_name(), "号 - a b c d.md");
    }

    #[test]
    fn verify_failure_stops_batch() {
        let error = Err::<(), _>(anyhow::anyhow!("等待正文出现超时")).context(VerifyFailed).unwrap_err();
        assert!(error.is::<VerifyFailed>());
        assert!(!anyhow::anyhow!("文章可能已被删除").is::<VerifyFailed>());
    }
}
