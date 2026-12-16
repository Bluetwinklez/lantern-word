use lantern_word_doc::{Paragraph, para_block};
use lantern_zip::{Archive, Limits};
use roxmltree::Document as Xml;

use super::*;

fn read(zip: &mut Archive<'_>, path: &str) -> String {
    String::from_utf8(zip.read(path, 1 << 20).unwrap().unwrap()).unwrap()
}

#[test]
fn packages_well_formed_chapters_with_a_complete_manifest_and_spine() {
    let mut doc = Document::new();
    doc.core.title = "Fish & Chips".into();
    doc.core.creator = "A. <Writer>".into();
    doc.core.modified = "2026-12-16T12:30:00+03:00".into();
    doc.body = vec![
        para_block(Paragraph::with_text("First & foremost", Default::default()).styled("Heading1")),
        para_block(Paragraph::with_text("  Text\nwith a break.", Default::default())),
        para_block(Paragraph::with_text("Second", Default::default()).styled("Heading1")),
        para_block(Paragraph::with_text("The end.", Default::default())),
    ];
    let bytes = export(&doc).unwrap();
    assert_eq!(&bytes[..4], b"PK\x03\x04");
    assert_eq!(&bytes[8..10], &[0, 0], "the first entry is stored");
    assert_eq!(&bytes[26..30], &[8, 0, 0, 0], "the mimetype local header has no extra data");
    assert_eq!(&bytes[30..38], b"mimetype");
    assert_eq!(&bytes[38..38 + MIMETYPE.len()], MIMETYPE);

    let mut zip = Archive::open(&bytes, Limits { max_entries: 32, max_total_bytes: 1 << 20 }).unwrap();
    let container = read(&mut zip, "META-INF/container.xml");
    let container = Xml::parse(&container).unwrap();
    let rootfile = container.descendants().find(|n| n.has_tag_name(("urn:oasis:names:tc:opendocument:xmlns:container", "rootfile"))).unwrap();
    assert_eq!(rootfile.attribute("full-path"), Some("OEBPS/content.opf"));
    let opf = read(&mut zip, "OEBPS/content.opf");
    let opf = Xml::parse(&opf).unwrap();
    assert_eq!(opf.root_element().attribute("version"), Some("3.0"));
    for (name, value) in [("title", "Fish & Chips"), ("creator", "A. <Writer>")] {
        assert!(opf.descendants().any(|n| n.has_tag_name(("http://purl.org/dc/elements/1.1/", name)) && n.text() == Some(value)));
    }
    assert!(opf.descendants().any(|n| n.attribute("property") == Some("dcterms:modified") && n.text() == Some("2026-12-16T09:30:00Z")));
    let manifest: BTreeMap<_, _> = opf
        .descendants()
        .filter(|n| n.has_tag_name(("http://www.idpf.org/2007/opf", "item")))
        .map(|n| (n.attribute("id").unwrap(), n.attribute("href").unwrap()))
        .collect();
    let spine: Vec<_> = opf
        .descendants()
        .filter(|n| n.has_tag_name(("http://www.idpf.org/2007/opf", "itemref")))
        .map(|n| manifest[n.attribute("idref").unwrap()])
        .collect();
    assert_eq!(spine, ["chapter-1.xhtml", "chapter-2.xhtml"]);
    for path in manifest.values() {
        let part = read(&mut zip, &format!("OEBPS/{path}"));
        if path.ends_with(".xhtml") {
            let xml = Xml::parse(&part).unwrap();
            assert!(xml.root_element().has_tag_name(("http://www.w3.org/1999/xhtml", "html")));
        }
    }
    let nav = read(&mut zip, "OEBPS/nav.xhtml");
    let nav = Xml::parse(&nav).unwrap();
    let links: Vec<_> = nav.descendants().filter_map(|n| n.attribute("href").zip(n.text())).collect();
    assert_eq!(links, [("chapter-1.xhtml", "First & foremost"), ("chapter-2.xhtml", "Second")]);
    let first = read(&mut zip, "OEBPS/chapter-1.xhtml");
    assert!(first.contains("<br/>"));
    assert!(first.contains("&#160;"));
    assert!(!first.contains("The end."));
    assert!(read(&mut zip, "OEBPS/chapter-2.xhtml").contains("The end."));
}

#[test]
fn section_breaks_split_books_without_headings() {
    let mut first = Paragraph::with_text("First section", Default::default());
    first.section = Some(Box::default());
    let mut doc = Document::from_text("Next section");
    doc.body.insert(0, para_block(first));
    let chapters = chapters(&doc).unwrap();
    assert_eq!(chapters.len(), 2);
    assert!(chapters[0].html.contains("First section"));
    assert!(chapters[1].html.contains("Next section"));
}

#[test]
fn image_payloads_are_deduplicated_and_bookmarks_link_across_chapters() {
    use lantern_image_codecs::{ChannelLayout, EncodeOptions, Format, Image};

    let pixel = Image::from_u8(1, 1, ChannelLayout::Rgba, vec![0, 80, 160, 255]).unwrap();
    let png = lantern_flow::base64_encode(&lantern_image_codecs::encode(&pixel, Format::Png, &EncodeOptions::default()).unwrap());
    let doc = html::import(&format!(
        r##"<h1>First</h1><p><a href="#second">Jump</a><img alt="Dot" src="data:image/png;base64,{png}"></p>
<h1>Second</h1><p><a id="second"></a>Destination<img alt="Dot" src="data:image/png;base64,{png}"></p>"##,
    ))
    .unwrap();
    let bytes = export(&doc).unwrap();
    let mut zip = Archive::open(&bytes, Limits { max_entries: 32, max_total_bytes: 1 << 20 }).unwrap();
    let paths: Vec<_> = zip.names().filter(|name| name.starts_with("OEBPS/images/")).map(|name| name.into_owned()).collect();
    assert_eq!(paths.len(), 1);
    let relative = paths[0].strip_prefix("OEBPS/").unwrap();
    let first = read(&mut zip, "OEBPS/chapter-1.xhtml");
    let second = read(&mut zip, "OEBPS/chapter-2.xhtml");
    for chapter in [&first, &second] {
        let xml = Xml::parse(chapter).unwrap();
        assert!(xml.descendants().any(|n| n.attribute("src") == Some(relative) && n.attribute("alt") == Some("Dot")));
    }
    assert!(first.contains("href=\"chapter-2.xhtml#bookmark-1\""), "{first}");
    assert!(second.contains("id=\"bookmark-1\""), "{second}");
    assert!(read(&mut zip, "OEBPS/content.opf").contains(relative));
}
