//! 从 XML 里取文字

use super::*;

#[cfg(test)]
mod unescape_tests {
    use super::{fmt_content, unescape_html};

    #[test]
    fn symbols_are_shown_as_is() {
        assert_eq!(unescape_html("A &amp; B &#x4F60;&#22909; &quot;x&quot;"), "A & B 你好 \"x\"");
        assert_eq!(unescape_html("&amp;quot; R&D; a && b；&"), "&quot; R&D; a && b；&");

        let xml = "<msg><appmsg><title>A &amp; B</title><type>57</type><refermsg><type>1</type>\
                   <displayname>C&amp;D</displayname><content>1 &lt; 2</content></refermsg></appmsg></msg>";
        assert_eq!(fmt_content(49, xml, false, ""), "[引用] A & B\n  ↳ C&D: 1 < 2");
        let xml = "<msg><appmsg><title><![CDATA[A &amp; B]]></title><type>5</type></appmsg></msg>";
        assert_eq!(fmt_content(49, xml, false, ""), "[链接] A & B");
    }
}

pub(crate) fn extract_xml_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{}>", tag);
    let close = format!("</{}>", tag);
    let start = xml.find(&open)?;
    let content_start = start + open.len();
    let end = xml[content_start..].find(&close)?;
    Some(xml[content_start..content_start + end].trim().to_string())
}

pub(crate) fn strip_xml_cdata(s: &str) -> &str {
    s.strip_prefix("<![CDATA[")
        .and_then(|inner| inner.strip_suffix("]]>"))
        .unwrap_or(s)
}

pub(crate) fn extract_xml_attr(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let open = format!("<{}", tag);
    let start = xml.find(&open)?;
    let tag_end = start + xml[start..].find('>')?;
    let attr_pat = format!(r#"{}=""#, attr);
    let attr_start = start + xml[start..tag_end].find(&attr_pat)? + attr_pat.len();
    let attr_end = attr_start + xml[attr_start..tag_end].find('"')?;
    let value = xml[attr_start..attr_end].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

pub(crate) fn unescape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        let decoded = rest.find(';').filter(|end| *end <= 10).and_then(|end| {
            let c = match &rest[1..end] {
                "lt" => '<',
                "gt" => '>',
                "amp" => '&',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                name => {
                    let num = name.strip_prefix('#')?;
                    let code = match num.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => num.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, end + 1))
        });
        let (c, len) = decoded.unwrap_or(('&', 1));
        out.push(c);
        rest = &rest[len..];
    }
    out + rest
}

/// XML 里取出的文字换成给人看的样子：去掉 CDATA 外壳，还原转义符号。
pub(crate) fn display_text(s: String) -> String {
    unescape_html(strip_xml_cdata(&s))
}

pub(crate) fn xml_child<'a, 'input>(node: Node<'a, 'input>, tag: &str) -> Option<Node<'a, 'input>> {
    node.children()
        .find(|child| child.is_element() && child.has_tag_name(tag))
}

pub(crate) fn xml_text<'a, 'input>(node: Option<Node<'a, 'input>>) -> Option<String> {
    node.and_then(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn xml_attr<'a, 'input>(node: Option<Node<'a, 'input>>, attr: &str) -> Option<String> {
    node.and_then(|n| n.attribute(attr))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}
