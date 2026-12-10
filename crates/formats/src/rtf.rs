// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Rich Text Format (`.rtf`) import and export via `lantern-rtf`.

use lantern_word_doc::Document;

use crate::{from_shared, to_shared};

pub fn import(bytes: &[u8]) -> Result<Document, String> {
    let shared = lantern_rtf::doc::import(bytes)?;
    from_shared(shared)
}

pub fn parse(bytes: &[u8]) -> Result<crate::model::Flow, String> {
    let shared = lantern_rtf::doc::import(bytes)?;
    Ok(lantern_flow::from_doc(&shared))
}

pub fn export(doc: &Document) -> Result<String, String> {
    Ok(lantern_rtf::doc::export(&to_shared(doc)?))
}
