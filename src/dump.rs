use crate::wikitext::{normalize_title, parse_redirect};
use anyhow::{bail, Context, Result};
use flate2::read::GzDecoder;
use quick_xml::events::Event;
use quick_xml::reader::Reader;
use quick_xml::XmlVersion;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct DumpPage {
    pub title: String,
    pub namespace: i32,
    pub redirect_to: Option<String>,
    pub revision_id: String,
    pub timestamp: String,
    pub text: String,
}

pub struct DumpStats {
    pub pages: usize,
    #[allow(dead_code)]
    pub site_name: String,
    pub latest_timestamp: String,
}

/// Stream-parse a MediaWiki current-pages dump (plain XML or gzip).
pub fn parse_dump<R: Read, F>(reader: R, mut on_page: F) -> Result<DumpStats>
where
    F: FnMut(DumpPage) -> Result<()>,
{
    let buf_reader = BufReader::with_capacity(1024 * 1024, reader);
    let mut xml = Reader::from_reader(buf_reader);
    xml.config_mut().trim_text(false);

    let mut buf = Vec::with_capacity(64 * 1024);
    let mut in_page = false;
    let mut in_revision = false;
    let mut in_text = false;
    let mut in_title = false;
    let mut in_ns = false;
    let mut in_ts = false;
    let mut in_revid = false;
    let mut in_sitename = false;

    let mut title = String::new();
    let mut ns = String::new();
    let mut timestamp = String::new();
    let mut revision_id = String::new();
    let mut text = String::new();
    let mut redirect_attr: Option<String> = None;
    let mut site_name = String::new();
    let mut pages = 0usize;
    let mut latest = String::new();
    let mut text_buf = String::new();

    loop {
        buf.clear();
        match xml.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let qname = e.name();
                let name = local_name(qname.as_ref());
                match name {
                    "page" => {
                        in_page = true;
                        title.clear();
                        ns.clear();
                        timestamp.clear();
                        revision_id.clear();
                        text.clear();
                        text_buf.clear();
                        redirect_attr = None;
                    }
                    "revision" if in_page => in_revision = true,
                    "title" if in_page && !in_revision => in_title = true,
                    "ns" if in_page && !in_revision => in_ns = true,
                    "timestamp" if in_revision => in_ts = true,
                    "id" if in_revision && revision_id.is_empty() => in_revid = true,
                    "text" if in_revision => {
                        in_text = true;
                        text_buf.clear();
                    }
                    "redirect" if in_page => {
                        redirect_attr = attr_title(&e);
                    }
                    "sitename" => in_sitename = true,
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let qname = e.name();
                if local_name(qname.as_ref()) == "redirect" && in_page {
                    redirect_attr = attr_title(&e);
                }
            }
            Ok(Event::End(e)) => {
                let qname = e.name();
                let name = local_name(qname.as_ref());
                match name {
                    "page" => {
                        if in_page {
                            let namespace: i32 = ns.parse().unwrap_or(-1);
                            let mut redirect_to = redirect_attr
                                .as_ref()
                                .map(|t| normalize_title(t))
                                .filter(|t| !t.is_empty());
                            if redirect_to.is_none() {
                                redirect_to = parse_redirect(&text);
                            }
                            let page = DumpPage {
                                title: title.clone(),
                                namespace,
                                redirect_to,
                                revision_id: revision_id.clone(),
                                timestamp: timestamp.clone(),
                                text: text.clone(),
                            };
                            if !timestamp.is_empty() && timestamp > latest {
                                latest = timestamp.clone();
                            }
                            on_page(page)?;
                            pages += 1;
                        }
                        in_page = false;
                        in_revision = false;
                    }
                    "revision" => in_revision = false,
                    "title" => in_title = false,
                    "ns" => in_ns = false,
                    "timestamp" => in_ts = false,
                    "id" => in_revid = false,
                    "text" => {
                        in_text = false;
                        text = std::mem::take(&mut text_buf);
                    }
                    "sitename" => in_sitename = false,
                    _ => {}
                }
            }
            Ok(Event::Text(e)) => {
                if let Some(dest) = active_buf(
                    in_title,
                    in_ns,
                    in_ts,
                    in_revid,
                    in_text,
                    in_sitename,
                    &mut title,
                    &mut ns,
                    &mut timestamp,
                    &mut revision_id,
                    &mut text_buf,
                    &mut site_name,
                ) {
                    dest.push_str(&e.xml_content(XmlVersion::Implicit1_0));
                }
            }
            // quick-xml 0.43 emits entity refs as separate events. Ignoring them
            // mangled wiki text (`&amp;mdash;` → `mdash;`, `&lt;math&gt;` → `math…/math`).
            Ok(Event::GeneralRef(e)) => {
                if let Some(dest) = active_buf(
                    in_title,
                    in_ns,
                    in_ts,
                    in_revid,
                    in_text,
                    in_sitename,
                    &mut title,
                    &mut ns,
                    &mut timestamp,
                    &mut revision_id,
                    &mut text_buf,
                    &mut site_name,
                ) {
                    dest.push_str(&resolve_general_ref(&e));
                }
            }
            Ok(Event::CData(e)) => {
                if in_text {
                    text_buf.push_str(&e.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e).context("parsing wiki XML dump"),
            _ => {}
        }
    }

    if !site_name.is_empty() && site_name != "NetHackWiki" {
        bail!("Expected a NetHackWiki dump, got site name '{site_name}'");
    }

    Ok(DumpStats {
        pages,
        site_name,
        latest_timestamp: latest,
    })
}

fn attr_title(e: &quick_xml::events::BytesStart<'_>) -> Option<String> {
    for attr in e.attributes().flatten() {
        let key = attr.key;
        if local_name(key.as_ref()) == "title" {
            if let Ok(v) = attr.normalized_value(XmlVersion::Implicit1_0) {
                return Some(v.into_owned());
            }
        }
    }
    None
}

pub fn open_dump_reader(path: &Path) -> Result<Box<dyn Read>> {
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut peek = BufReader::new(file);
    let mut header = [0u8; 2];
    let available = peek.fill_buf()?;
    if available.len() >= 2 {
        header.copy_from_slice(&available[..2]);
    }
    if header == [0x1f, 0x8b] {
        Ok(Box::new(GzDecoder::new(peek)))
    } else {
        Ok(Box::new(peek))
    }
}

fn local_name(name: &str) -> &str {
    name.rsplit('}').next().unwrap_or(name)
}

fn active_buf<'a>(
    in_title: bool,
    in_ns: bool,
    in_ts: bool,
    in_revid: bool,
    in_text: bool,
    in_sitename: bool,
    title: &'a mut String,
    ns: &'a mut String,
    timestamp: &'a mut String,
    revision_id: &'a mut String,
    text_buf: &'a mut String,
    site_name: &'a mut String,
) -> Option<&'a mut String> {
    if in_title {
        Some(title)
    } else if in_ns {
        Some(ns)
    } else if in_ts {
        Some(timestamp)
    } else if in_revid {
        Some(revision_id)
    } else if in_text {
        Some(text_buf)
    } else if in_sitename {
        Some(site_name)
    } else {
        None
    }
}

fn resolve_general_ref(e: &quick_xml::events::BytesRef<'_>) -> String {
    if let Ok(Some(ch)) = e.resolve_char_ref() {
        return ch.to_string();
    }
    match e.as_ref() {
        "lt" => "<".into(),
        "gt" => ">".into(),
        "amp" => "&".into(),
        "apos" => "'".into(),
        "quot" => "\"".into(),
        "nbsp" => " ".into(),
        "mdash" => "—".into(),
        "ndash" => "–".into(),
        "hellip" => "…".into(),
        "times" => "×".into(),
        "minus" => "−".into(),
        "frasl" => "/".into(),
        other => format!("&{other};"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parse_tiny_dump() {
        let xml = r#"<?xml version="1.0"?>
<mediawiki>
  <siteinfo><sitename>NetHackWiki</sitename></siteinfo>
  <page>
    <title>Bag of holding</title>
    <ns>0</ns>
    <revision>
      <id>1</id>
      <timestamp>2024-01-01T00:00:00Z</timestamp>
      <text>A '''bag''' that [[holds]] things.&amp;mdash;also &lt;math&gt;cwgt&lt;/math&gt;</text>
    </revision>
  </page>
  <page>
    <title>BoH</title>
    <ns>0</ns>
    <redirect title="Bag of holding" />
    <revision>
      <id>2</id>
      <timestamp>2024-01-02T00:00:00Z</timestamp>
      <text>#REDIRECT [[Bag of holding]]</text>
    </revision>
  </page>
  <page>
    <title>Template:Foo</title>
    <ns>10</ns>
    <revision>
      <id>3</id>
      <timestamp>2024-01-03T00:00:00Z</timestamp>
      <text>hello {{{1}}}</text>
    </revision>
  </page>
</mediawiki>"#;
        let mut pages = Vec::new();
        let stats = parse_dump(Cursor::new(xml.as_bytes()), |p| {
            pages.push(p);
            Ok(())
        })
        .unwrap();
        assert_eq!(stats.pages, 3);
        assert_eq!(pages[0].title, "Bag of holding");
        // XML `&amp;mdash;` → wikitext `&mdash;` (rendered later);
        // `&lt;math&gt;` → literal `<math>` tags for the wikitext layer.
        assert!(
            pages[0].text.contains("&mdash;") && pages[0].text.contains("<math>cwgt</math>"),
            "entities should expand: {}",
            pages[0].text
        );
        assert_eq!(pages[1].redirect_to.as_deref(), Some("Bag of holding"));
        assert_eq!(pages[2].namespace, 10);
    }
}
