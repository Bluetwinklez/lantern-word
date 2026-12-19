// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Lantern Word DOCX reader and writer (ECMA-376 / ISO/IEC 29500 WordprocessingML).
//!
//! Delegates file-format parsing and serialization to `lantern-docx`, adapting
//! between the shared `lantern-wordmodel` and Lantern Word's application document model.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod fit;
mod model_bridge;
mod open_guard;

pub use lantern_docx::{
    DEFAULT_SPIN_COUNT, DocxError, EmbeddedFont, Flavor, MAX_PASSWORD_CHARS, MAX_SOURCES, MAX_XML_FILE, PASSWORD_REQUIRED, PasswordCheck,
    WRONG_PASSWORD, XmlKind, check_password, check_protection_password, encrypt, encrypt_standard_for_tests, encrypt_with_spin_count, package_title,
    protection_hash, sniff_xml,
};

pub fn decrypt(bytes: &[u8], password: Option<&str>) -> Result<Vec<u8>, DocxError> {
    lantern_word_doc::cfb_guard::check(bytes).map_err(DocxError::Xml)?;
    lantern_docx::decrypt(bytes, password)
}

pub fn is_encrypted(bytes: &[u8]) -> bool {
    lantern_word_doc::cfb_guard::check(bytes).is_ok() && lantern_docx::is_encrypted(bytes)
}

pub use model_bridge::{from_shared_model, to_shared_model};

/// An alternative format chunk's content, as a [`ChunkImporter`] gets it.
pub struct AltChunk<'a> {
    pub content_type: &'a str,
    pub part: &'a str,
    pub bytes: &'a [u8],
}

/// Turns a chunk into a document; `None` leaves the chunk out.
pub type ChunkImporter<'a> = &'a dyn Fn(&AltChunk) -> Option<lantern_word_doc::Document>;

/// How [`read_with`] reads a package.
#[derive(Clone, Copy, Default)]
pub struct ReadOptions<'a> {
    pub password: Option<&'a str>,
    pub chunks: Option<ChunkImporter<'a>>,
}

/// Read a package into Lantern Word's document model.
pub fn read(bytes: &[u8]) -> Result<lantern_word_doc::Document, DocxError> {
    read_with(bytes, &Default::default())
}

/// Read a package with a password.
pub fn read_with_password(bytes: &[u8], password: Option<&str>) -> Result<lantern_word_doc::Document, DocxError> {
    read_with(bytes, &ReadOptions { password, ..Default::default() })
}

/// Read a package with options.
pub fn read_with(bytes: &[u8], opts: &ReadOptions) -> Result<lantern_word_doc::Document, DocxError> {
    let bridge_importer = |shared_chunk: &lantern_docx::AltChunk| -> Option<lantern_wordmodel::Document> {
        let importer = opts.chunks?;
        let chunk = AltChunk { content_type: shared_chunk.content_type, part: shared_chunk.part, bytes: shared_chunk.bytes };
        let doc = importer(&chunk)?;
        match to_shared_model(&doc) {
            Ok(shared) => Some(shared),
            Err(e) => {
                log::warn!("docx: dropping alt chunk {}: {e}", chunk.part);
                None
            }
        }
    };

    let decrypted;
    let encrypted = if bytes.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1") {
        lantern_word_doc::cfb_guard::check(bytes).map_err(DocxError::Xml)?;
        lantern_docx::is_encrypted(bytes)
    } else {
        false
    };
    let bytes = if encrypted {
        decrypted = lantern_docx::decrypt(bytes, opts.password)?;
        decrypted.as_slice()
    } else {
        bytes
    };
    // A valid ZIP has an end record even if it doesn't start with a local file header.
    if bytes.len() >= 22 {
        use lantern_word_doc::zip_guard::DocumentZipError;
        lantern_word_doc::zip_guard::check_document(bytes, open_guard::MAX_XML_BYTES as u64, open_guard::check_part).map_err(|error| match error {
            DocumentZipError::Limit(message) => DocxError::Limit(message.into()),
            DocumentZipError::Invalid(message) => DocxError::Xml(message),
        })?;
    }
    let shared_opts =
        lantern_docx::ReadOptions { password: opts.password, chunks: opts.chunks.as_ref().map(|_| &bridge_importer as lantern_docx::ChunkImporter) };

    let shared = lantern_docx::read_with(bytes, &shared_opts)?;
    from_shared_model(shared)
}

/// Read a Word XML file (`.xml`).
pub fn read_xml(bytes: &[u8]) -> Result<lantern_word_doc::Document, DocxError> {
    open_guard::check_xml(bytes).map_err(|message| DocxError::Limit(message.into()))?;
    let shared = lantern_docx::read_xml(bytes)?;
    from_shared_model(shared)
}

/// Write a document as `.docx`.
pub fn write(doc: &lantern_word_doc::Document) -> Result<Vec<u8>, DocxError> {
    let shared = to_shared_model(doc)?;
    lantern_docx::write(&shared)
}

/// Write a document with a specific package flavor.
pub fn write_as(doc: &lantern_word_doc::Document, flavor: Flavor) -> Result<Vec<u8>, DocxError> {
    let shared = to_shared_model(doc)?;
    lantern_docx::write_as(&shared, flavor)
}

/// Write a document as a Flat OPC XML file.
pub fn write_flat(doc: &lantern_word_doc::Document) -> Result<Vec<u8>, DocxError> {
    let shared = to_shared_model(doc)?;
    lantern_docx::write_flat(&shared)
}

/// Write a document as Word 2003 XML.
pub fn write_wordml2003(doc: &lantern_word_doc::Document) -> Result<Vec<u8>, DocxError> {
    let shared = to_shared_model(doc)?;
    lantern_docx::write_wordml2003(&shared)
}

/// Draw a chart.
pub fn chart_items(spec: &lantern_word_doc::chart::ChartSpec, theme: &[lantern_word_doc::Rgb], w: f32, h: f32) -> Vec<lantern_word_doc::graphic::GraphicItem> {
    let (Ok(shared_spec), Ok(shared_theme)) = (
        model_bridge::convert_ref::<_, lantern_wordmodel::chart::ChartSpec>(spec),
        model_bridge::convert_ref::<_, Vec<lantern_wordmodel::props::Rgb>>(theme),
    ) else {
        return Vec::new();
    };
    let shared_items = lantern_docx::chart_items(&shared_spec, &shared_theme, w, h);
    model_bridge::convert(shared_items).unwrap_or_else(|e| {
        log::warn!("docx: chart items could not be converted: {e}");
        Vec::new()
    })
}

/// Write a chart part.
pub fn chart_xml(spec: &lantern_word_doc::chart::ChartSpec) -> Vec<u8> {
    let Ok(shared_spec) = model_bridge::convert_ref(spec) else {
        return Vec::new();
    };
    lantern_docx::chart_xml(&shared_spec).into_bytes()
}

/// Draw SmartArt.
pub fn smart_art_items(
    spec: &lantern_word_doc::smart_art::SmartArtSpec,
    theme: &[lantern_word_doc::Rgb],
    w: f32,
    h: f32,
) -> Vec<lantern_word_doc::graphic::GraphicItem> {
    let (Ok(shared_spec), Ok(shared_theme)) = (
        model_bridge::convert_ref::<_, lantern_wordmodel::smart_art::SmartArtSpec>(spec),
        model_bridge::convert_ref::<_, Vec<lantern_wordmodel::props::Rgb>>(theme),
    ) else {
        return Vec::new();
    };
    let shared_items = lantern_docx::smart_art_items(&shared_spec, &shared_theme, w, h);
    model_bridge::convert(shared_items).unwrap_or_else(|e| {
        log::warn!("docx: smart art items could not be converted: {e}");
        Vec::new()
    })
}

/// Read bibliography sources from a `b:Sources` file.
pub fn read_sources(bytes: &[u8]) -> Result<Sources, DocxError> {
    let shared = lantern_docx::read_sources(bytes)?;
    Ok(Sources { sources: model_bridge::convert(shared.sources).map_err(|e| DocxError::Xml(e.to_string()))?, style: shared.style })
}

/// The font files embedded in the document's font table.
pub fn embedded_fonts(doc: &lantern_word_doc::Document) -> Vec<EmbeddedFont> {
    let mut shared = lantern_wordmodel::Document::new();
    shared.passthrough = doc.passthrough.clone();
    lantern_docx::embedded_fonts(&shared)
}

/// A `b:Sources` document read into the document model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sources {
    pub sources: Vec<lantern_word_doc::Source>,
    pub style: Option<String>,
}
