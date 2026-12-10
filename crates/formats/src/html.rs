// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! HTML import and export via `lantern-html`.

use lantern_word_doc::{Document, SectionProps};

pub use lantern_html::doc::{ImageLoader, PAGE_FONT, css_len_pt, decode, decode_as, decode_entity, esc, export_flow, parse, parse_with, unescape};

use crate::{from_shared, shared_section, to_shared};

pub fn import(html: &str) -> Result<Document, String> {
    from_shared(lantern_html::doc::import(html))
}

pub fn import_page(html: &str, images: ImageLoader<'_>) -> Result<Document, String> {
    from_shared(lantern_html::doc::import_page(html, images))
}

pub fn import_with(html: &str, images: ImageLoader<'_>) -> Result<Document, String> {
    from_shared(lantern_html::doc::import_with(html, images))
}

pub fn import_on(html: &str, images: ImageLoader<'_>, page: &SectionProps) -> Result<Document, String> {
    from_shared(lantern_html::doc::import_on(html, images, &shared_section(page)?))
}

pub fn export(doc: &Document) -> Result<String, String> {
    Ok(lantern_html::doc::export(&to_shared(doc)?))
}

pub fn export_fragment(doc: &Document) -> Result<String, String> {
    Ok(lantern_html::doc::export_fragment(&to_shared(doc)?))
}
