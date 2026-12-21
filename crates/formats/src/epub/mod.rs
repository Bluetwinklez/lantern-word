//! Reflowable EPUB 3 books, using the HTML exporter's body content.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

use lantern_word_doc::{Block, Document};
use lantern_word_geom::picture;
use lantern_zip::{Compression, Writer};
use sha2::{Digest, Sha256};

use crate::html;

const MIMETYPE: &[u8] = b"application/epub+zip";
const CONTAINER: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;
const CSS: &str = "body{line-height:1.4}img{max-width:100%;height:auto}table{border-collapse:collapse;max-width:100%}pre{white-space:pre-wrap}";

struct Chapter {
    heading: Option<String>,
    html: String,
}

struct Image {
    mime: &'static str,
    bytes: Vec<u8>,
}

fn chapter_path(index: usize) -> String {
    format!("chapter-{}.xhtml", index + 1)
}

fn chapters(doc: &Document) -> Result<Vec<Chapter>, String> {
    let is_heading = |block: &Block| block.as_para().is_some_and(|p| doc.styles.resolve_para(&p.props).outline_level == Some(0));
    let use_headings = doc.body.iter().any(|block| is_heading(block));
    let mut starts = vec![0];
    for (index, block) in doc.body.iter().enumerate().skip(1) {
        let split = if use_headings { is_heading(block) } else { doc.body[index - 1].as_para().is_some_and(|p| p.section.is_some()) };
        if split {
            starts.push(index);
        }
    }
    starts.push(doc.body.len());
    let mut chapter_doc = doc.clone();
    starts
        .windows(2)
        .map(|range| {
            let start = range[0];
            let blocks = &doc.body[start..range[1]];
            let heading = blocks.first().filter(|b| is_heading(b)).and_then(|b| b.as_para()).map(|p| p.plain_text());
            let heading = heading.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            chapter_doc.body.clear();
            chapter_doc.body.extend_from_slice(blocks);
            let html = html::export_fragment(&chapter_doc)?;
            Ok(Chapter { heading, html })
        })
        .collect()
}

fn xml_chars(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|&c| matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}'))
}

fn escape(text: &str) -> String {
    html::esc(&xml_chars(text).collect::<String>())
}

fn xhtml(title: &str, lang: &str, body: &str) -> String {
    let title = escape(title);
    let lang = escape(lang);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" lang="{lang}" xml:lang="{lang}">
<head><title>{title}</title><link rel="stylesheet" href="book.css"/></head>
<body>{body}</body></html>"#
    )
}

// The HTML serializer escapes '<', '>' and '"' in data and writes quoted attributes.
// Only its generated tags and its one HTML-specific entity need conversion here.
fn attribute<'a>(tag: &'a str, prefix: &str) -> Option<(&'a str, &'a str)> {
    tag.strip_prefix(prefix)?.split_once('"')
}

fn bookmark_targets(chapters: &[Chapter]) -> BTreeMap<&str, (usize, usize)> {
    let mut targets = BTreeMap::new();
    for (chapter, content) in chapters.iter().enumerate() {
        for tag in content.html.split('<').skip(1).filter_map(|part| part.split_once('>').map(|(tag, _)| tag)) {
            if let Some((name, _)) = attribute(tag, "a id=\"") {
                let id = targets.len() + 1;
                targets.entry(name).or_insert((chapter, id));
            }
        }
    }
    targets
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn image_resource(uri: &str, images: &mut BTreeMap<String, Image>) -> Option<String> {
    let mut bytes = lantern_flow::data_uri(uri)?;
    let (ext, mime) = match lantern_flow::sniff_image(&bytes) {
        Some("png") => ("png", "image/png"),
        Some("jpg" | "jpeg") => ("jpg", "image/jpeg"),
        Some("gif") => ("gif", "image/gif"),
        _ => {
            bytes = picture::encode_png(&picture::decode(&bytes, lantern_word_geom::MAX_DECODED_BYTES).ok()?).ok()?;
            ("png", "image/png")
        }
    };
    let hash = hex(&Sha256::digest(&bytes));
    let path = format!("images/{hash}.{ext}");
    images.entry(path.clone()).or_insert(Image { mime, bytes });
    Some(path)
}

fn body_xhtml(chapter: &Chapter, targets: &BTreeMap<&str, (usize, usize)>, images: &mut BTreeMap<String, Image>, index: usize) -> String {
    let mut body = String::new();
    let mut emitted = HashSet::new();
    let mut parts = chapter.html.split('<');
    body.push_str(parts.next().unwrap_or_default());
    for (tag, text) in parts.filter_map(|part| part.split_once('>')) {
        match tag.split_ascii_whitespace().next().unwrap_or_default() {
            "meta" => {}
            "br" | "hr" | "col" => {
                let _ = write!(body, "<{tag}/>");
            }
            "img" => {
                if let Some((uri, rest)) = attribute(tag, "img src=\"")
                    && let Some(path) = image_resource(uri, images)
                {
                    let _ = write!(body, "<img src=\"{path}\"{rest}/>");
                } else if let Some((alt, _)) = attribute(tag, "img alt=\"")
                    .or_else(|| attribute(tag, "img src=\"").and_then(|(_, rest)| attribute(rest, " alt=\"")))
                {
                    body.push_str(alt);
                }
            }
            "a" if attribute(tag, "a id=\"").is_some() => {
                let Some((name, _)) = attribute(tag, "a id=\"") else { continue };
                if let Some(&(home, id)) = targets.get(name)
                    && home == index && emitted.insert(id)
                {
                    let _ = write!(body, "<a id=\"bookmark-{id}\">");
                } else {
                    body.push_str("<a>");
                }
            }
            "a" if attribute(tag, "a href=\"#").is_some() => {
                let Some((name, _)) = attribute(tag, "a href=\"#") else { continue };
                if let Some(&(home, id)) = targets.get(name) {
                    let _ = write!(body, "<a href=\"{}#bookmark-{id}\">", chapter_path(home));
                } else {
                    body.push_str("<a>");
                }
            }
            _ => {
                let _ = write!(body, "<{tag}>");
            }
        }
        body.push_str(text);
    }
    xml_chars(&body).collect::<String>().replace("&nbsp;", "&#160;")
}

/// Write a reflowable EPUB with a chapter list, packaged images and a reading order.
pub fn export(doc: &Document) -> Result<Vec<u8>, String> {
    write_book(doc).map_err(|err| format!("EPUB: {err}"))
}

fn write_book(doc: &Document) -> Result<Vec<u8>, String> {
    let chapters = chapters(doc)?;
    let title = doc.core.title.trim();
    let title = if title.is_empty() { chapters.iter().find_map(|c| c.heading.as_deref()).unwrap_or("EPUB") } else { title };
    let lang = doc.styles.default_chr.lang.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("en");
    let targets = bookmark_targets(&chapters);
    let mut images = BTreeMap::new();
    let mut zip = Writer::new();
    zip.add("mimetype", MIMETYPE, Compression::Stored).map_err(|e| e.to_string())?;
    let mut add = |path: &str, contents: &str| zip.add(path, contents.as_bytes(), Compression::Deflated).map_err(|e| e.to_string());
    add("META-INF/container.xml", CONTAINER)?;
    add("OEBPS/book.css", CSS)?;

    let mut nav = String::from(r#"<nav epub:type="toc"><ol>"#);
    let mut manifest = String::from(
        r#"<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
<item id="css" href="book.css" media-type="text/css"/>"#,
    );
    let mut spine = String::new();
    let mut identifier = Sha256::new();
    for (index, chapter) in chapters.iter().enumerate() {
        let number = (index + 1).to_string();
        let chapter_title = chapter.heading.as_deref().unwrap_or(if index == 0 { title } else { &number });
        let path = chapter_path(index);
        let body = body_xhtml(chapter, &targets, &mut images, index);
        let content = xhtml(chapter_title, lang, &body);
        identifier.update(content.as_bytes());
        add(&format!("OEBPS/{path}"), &content)?;
        let math = if body.contains("<math xmlns=") { r#" properties="mathml""# } else { "" };
        let _ = write!(manifest, r#"<item id="chapter-{index}" href="{path}" media-type="application/xhtml+xml"{math}/>"#);
        let _ = write!(spine, r#"<itemref idref="chapter-{index}"/>"#);
        let _ = write!(nav, r#"<li><a href="{path}">{}</a></li>"#, escape(chapter_title));
    }
    nav.push_str("</ol></nav>");
    add("OEBPS/nav.xhtml", &xhtml(title, lang, &nav))?;
    for (index, (path, image)) in images.iter().enumerate() {
        let _ = write!(manifest, r#"<item id="image-{index}" href="{path}" media-type="{}"/>"#, image.mime);
    }
    let creator = if doc.settings.remove_personal_info { "" } else { doc.core.creator.as_str() };
    let mut metadata = String::new();
    for (tag, value) in [
        ("title", title),
        ("language", lang),
        ("creator", creator),
        ("subject", &doc.core.subject),
        ("description", &doc.core.description),
    ] {
        if !value.trim().is_empty() {
            let _ = write!(metadata, "<dc:{tag}>{}</dc:{tag}>", escape(value));
        }
    }
    identifier.update(metadata.as_bytes());
    let id = hex(&identifier.finalize());
    let modified = [&doc.core.modified, &doc.core.created]
        .into_iter()
        .find_map(|date| chrono::DateTime::parse_from_rfc3339(date).ok())
        .map_or_else(|| "1970-01-01T00:00:00Z".to_string(), |date| date.to_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string());
    let package = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="book-id">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:identifier id="book-id">urn:sha256:{id}</dc:identifier>{metadata}
<meta property="dcterms:modified">{modified}</meta></metadata>
<manifest>{manifest}</manifest><spine>{spine}</spine></package>"#
    );
    add("OEBPS/content.opf", &package)?;
    for (path, image) in images {
        zip.add(&format!("OEBPS/{path}"), &image.bytes, Compression::Stored).map_err(|e| e.to_string())?;
    }
    zip.finish().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
