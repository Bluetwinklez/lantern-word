// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! LaTeX (`.tex`) import and export via `lantern-latex`.

use lantern_word_doc::{Document, SectionProps};

pub use lantern_latex::{escape_text, latex_to_linear, linear_to_latex};

use crate::{from_shared, to_shared};

pub fn import(bytes: &[u8]) -> Result<Document, String> {
    from_shared(lantern_latex::import(bytes))
}

pub fn import_on(bytes: &[u8], page: &SectionProps) -> Result<Document, String> {
    let mut d = import(bytes)?;
    d.last_section = page.clone();
    Ok(d)
}

pub fn parse(text: &str) -> lantern_flow::Flow {
    lantern_latex::parse(text)
}

pub fn export(doc: &Document) -> Result<String, String> {
    Ok(lantern_latex::export(&to_shared(doc)?))
}
