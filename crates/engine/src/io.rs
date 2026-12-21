// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! File format dispatch by extension. Format crates plug in here.

use lantern_word_doc::Document;

use crate::{CmdError, ErrorCode};

#[cfg(not(target_arch = "wasm32"))]
mod safe_save;

/// The filename extension for a header-tagged native document.
pub const NATIVE_EXT: &str = "lword";
/// The compound suffix historically used for bare document JSON.
pub const LEGACY_NATIVE_SUFFIX: &str = "wcraft.json";
const NATIVE_HEADER: &[u8] = b"LANTERN-WORD/1\n";
const NATIVE_HEADER_PREFIX: &[u8] = b"LANTERN-WORD/";
const NATIVE_VERSION: u64 = 1;
const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

const DEFAULT_OPEN_BYTES: u64 = 512 << 20;
const MAX_OPEN_BYTES: u64 = 2 << 30;
const LARGE_DOCUMENT: &str = "The document exceeds the 512 MiB open limit.";
const DOCUMENT_TOO_LARGE: &str = "The document exceeds the 2 GiB open limit.";

/// Whether the document can be retried with explicit permission to open a large file.
pub fn needs_large_open_permission(error: &str) -> bool {
    error == LARGE_DOCUMENT
}

pub(crate) fn open_limit(allow_large: bool) -> u64 {
    if allow_large { MAX_OPEN_BYTES } else { DEFAULT_OPEN_BYTES }
}

pub(crate) fn check_open_size(size: u64, allow_large: bool) -> Result<(), String> {
    if size > MAX_OPEN_BYTES {
        return Err(DOCUMENT_TOO_LARGE.into());
    }
    if size > open_limit(allow_large) {
        return Err(LARGE_DOCUMENT.into());
    }
    Ok(())
}

/// Formats Lantern Word opens.
pub const OPEN_EXTS: &[&str] = &[
    NATIVE_EXT,
    "docx",
    "docm",
    "dotx",
    "dotm",
    "doc",
    "dot",
    "txt",
    "md",
    "markdown",
    "html",
    "htm",
    "mht",
    "mhtml",
    "rtf",
    "odt",
    "ott",
    "fodt",
    "tex",
    "latex",
    "ltx",
    "xml",
    LEGACY_NATIVE_SUFFIX,
    "json",
];
/// Formats Lantern Word saves (Save As).
pub const SAVE_EXTS: &[&str] =
    &[NATIVE_EXT, "docx", "docm", "dotx", "dotm", "pdf", "txt", "md", "html", "epub", "rtf", "odt", "ott", "fodt", "tex", "png", "xml"];

/// Legacy extensions accepted for explicit saves and omitted from the Save As picker.
pub const LEGACY_SAVE_EXTS: &[&str] = &["json"];

/// Magic number for ZIP package signatures (used by .docx/.docm/.dotx/.dotm).
const ZIP_SIG: &[u8] = b"PK\x03\x04";
/// Magic number for OLE compound document signatures (used by .doc/.dot).
const OLE_SIG: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// The extension of a file name or path, lower-case; empty when the file name has none (a dot
/// in a folder name doesn't count).
fn ext_of(name: &str) -> String {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    file.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default()
}

/// Is `ext` one of Word's package formats (.docx/.docm/.dotx/.dotm), which save without loss?
pub fn is_word_package(ext: &str) -> bool {
    lantern_word_docx::Flavor::from_ext(ext).is_some()
}

/// How a copy in another format is written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportOptions {
    pub pdf_a: Option<lantern_word_pdf::PdfAProfile>,
    /// An accessible PDF/UA-1 copy (`pdfUA: true` on the save and export commands); a .pdf only.
    pub pdf_ua: bool,
    /// Print Markup: PDFs show tracked changes marked up and, with `comments`, each page scaled
    /// down beside a markup area with the comments in balloons (page images get the area too);
    /// HTML, Markdown and text copies end with the comments.
    pub markup: bool,
    /// With `markup`, show the comments (Track Changes Options › Comments).
    pub comments: bool,
    /// An `.xml` copy is a Word 2003 XML Document (WordprocessingML 2003) instead of a Word XML
    /// Document (Flat OPC): `format: "wordml2003"` on the save commands.
    pub word2003: bool,
    /// How digits look in PDFs and page images (the Numeral setting, `System` resolved).
    pub numeral: lantern_word_layout::NumeralMode,
    /// How tracked changes are marked in PDFs and page images (Track Changes Options): the
    /// insertion and deletion marks and colours the screen shows (#5232).
    pub revisions: lantern_word_layout::display::MarkupOptions,
    /// A PDF or page image is written only if nothing in it is silently missing (a character no
    /// face can draw, a picture that is missing or can't be decoded); else the save fails with
    /// `strict: …` (#6005). Ignored for other formats.
    pub strict: bool,
}

/// A document password: wiped from memory when dropped, never printed (`Debug` shows `***`).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Password(zeroize::Zeroizing<String>);

impl Password {
    pub fn new(s: &str) -> Password {
        Password(zeroize::Zeroizing::new(s.to_string()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// The text, for a password box to edit in place.
    pub fn as_mut_string(&mut self) -> &mut String {
        &mut self.0
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(***)")
    }
}

/// Does this open error mean the file is password-protected and no password was given?
pub fn needs_password(err: &str) -> bool {
    err.contains(lantern_word_docx::PASSWORD_REQUIRED)
}

/// Does this open error mean the password given was wrong?
pub fn wrong_password(err: &str) -> bool {
    err.contains(lantern_word_docx::WRONG_PASSWORD)
}

/// Is the file at `path` empty, zero bytes long? File Explorer's New › Microsoft Word Document
/// makes one, and `file.open` opens it as a new blank document (#1384). False for a file that
/// can't be read: opening it says why.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_empty_file(path: &std::path::Path) -> bool {
    crate::file_access::check_read(&path.to_string_lossy()).is_ok() && std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == 0)
}

/// [`is_empty_file`]: on the web files come through the browser, never by path.
#[cfg(target_arch = "wasm32")]
pub fn is_empty_file(_path: &std::path::Path) -> bool {
    false
}

/// The canonical form of `path` (symbolic links and `.`/`..` resolved), for telling whether two
/// spellings name one file; `None` when it can't be resolved or is outside the readable roots.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn canonical(path: &std::path::Path) -> Option<std::path::PathBuf> {
    crate::file_access::check_read(&path.to_string_lossy()).ok()?;
    std::fs::canonicalize(path).ok()
}

/// [`canonical`]: on the web files come through the browser, never by path.
#[cfg(target_arch = "wasm32")]
pub(crate) fn canonical(_path: &std::path::Path) -> Option<std::path::PathBuf> {
    None
}

/// Can files with this extension be saved with a password (Word's packages, ODT)?
pub fn can_encrypt(name: &str) -> bool {
    let ext = ext_of(name);
    is_word_package(&ext) || ext == "odt" || ext == "ott"
}

/// Open a password-protected ODT package (ODF 1.3 Part 2 §3.4). The errors for a missing or
/// wrong password are the `.docx` reader's texts, so [`needs_password`] and [`wrong_password`]
/// recognise them.
fn open_encrypted_odt(bytes: &[u8], password: Option<&str>, page: &lantern_word_doc::SectionProps) -> Result<Document, CmdError> {
    let pw = password.ok_or_else(|| CmdError::Failed(format!("ODT: {}", lantern_word_docx::PASSWORD_REQUIRED)))?;
    let plain = lantern_word_formats::odt::decrypt(bytes, pw).map_err(|e| {
        CmdError::Failed(match e {
            lantern_word_formats::odt::CryptError::WrongPassword => format!("ODT: {}", lantern_word_docx::WRONG_PASSWORD),
            other => other.to_string(),
        })
    })?;
    match crate::io_ext::open("odt", &plain, page) {
        Some(r) => r.map_err(CmdError::Failed),
        None => Err(ErrorCode::OdtReaderUnavailable.into()),
    }
}

/// Finish a document just read from a file: never leave it empty, and bring its unlocked
/// `DATE`/`TIME` fields up to now the way Word does on open (see
/// [`crate::cmd::references::refresh_date_fields`]).
fn opened(doc: &mut Document) {
    doc.ensure_nonempty();
    crate::cmd::references::refresh_date_fields(doc);
}

/// Parse a document from bytes, using its signature and the extension in `name`.
pub fn open_bytes(name: &str, bytes: &[u8]) -> Result<Document, String> {
    open_bytes_with(name, bytes, None).map(|(doc, _)| doc)
}

/// Open a Word 97-2003 binary file, decrypting it with `password` when it is password-protected
/// (XOR, RC4, RC4 CryptoAPI). The errors for a missing or wrong password are the same texts the
/// `.docx` reader gives, so [`needs_password`] and [`wrong_password`] recognise them.
fn open_binary_doc(bytes: &[u8], password: Option<&str>) -> Result<(Document, bool), String> {
    use lantern_word_docbin::DocbinError;
    let encrypted = lantern_word_docbin::is_encrypted(bytes);
    match lantern_word_docbin::read_with_password(bytes, password) {
        Ok(doc) => Ok((doc, encrypted)),
        Err(DocbinError::PasswordRequired) => Err(lantern_word_docx::PASSWORD_REQUIRED.to_string()),
        Err(DocbinError::WrongPassword) => Err(lantern_word_docx::WRONG_PASSWORD.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// [`open_bytes`] for a file that may be password-protected: a Word document encrypted with a
/// password ([MS-OFFCRYPTO] agile or Standard encryption, under any Word extension, or the
/// Word 97-2003 schemes) is decrypted with
/// `password` first. Also says
/// whether the file was encrypted. Without the password needed the error satisfies
/// [`needs_password`]; with a wrong one, [`wrong_password`].
pub fn open_bytes_with(name: &str, bytes: &[u8], password: Option<&str>) -> Result<(Document, bool), String> {
    open_bytes_in(name, bytes, password, &lantern_word_geom::Region::default())
}

/// The page a file that gives no page size (plain text, Markdown, HTML) opens on: `region`'s
/// paper, as a new blank document (#838, #1381), with the default margins.
pub fn region_page(region: &lantern_word_geom::Region) -> lantern_word_doc::SectionProps {
    let (_, w, h) = region.paper();
    lantern_word_doc::SectionProps { page_w: w, page_h: h, ..Default::default() }
}

/// [`open_bytes_with`] in `region`: a file that gives no page size opens on the region's paper
/// (see [`region_page`]); a document with its own page size keeps it.
pub fn open_bytes_in(name: &str, bytes: &[u8], password: Option<&str>, region: &lantern_word_geom::Region) -> Result<(Document, bool), String> {
    let (doc, encrypted) = read_open_bytes(name, bytes, password, region, false).map_err(|e| e.to_string())?;
    register_embedded_fonts(decode_embedded_fonts(&doc));
    Ok((doc, encrypted))
}

pub(crate) fn read_open_bytes(
    name: &str, bytes: &[u8], password: Option<&str>, region: &lantern_word_geom::Region, allow_large: bool,
) -> Result<(Document, bool), CmdError> {
    check_open_size(bytes.len() as u64, allow_large).map_err(CmdError::Failed)?;
    read_bytes(name, bytes, password, &region_page(region))
}

/// Decode embedded faces while the file is being read. Register them only if the open commits.
pub(crate) fn decode_embedded_fonts(doc: &Document) -> Vec<(Vec<u8>, String)> {
    lantern_word_docx::embedded_fonts(doc)
        .into_iter()
        .filter_map(|f| lantern_word_fonts::decode_font_file(&f.data).ok().map(|data| (data, f.name)))
        .collect()
}

pub(crate) fn register_embedded_fonts(files: Vec<(Vec<u8>, String)>) {
    if !files.is_empty() {
        lantern_word_fonts::FontDb::global().add_document_fonts(files);
    }
}

/// Take the fonts a closed document embedded out of the font database again, so a long session
/// that opens many documents does not keep every embedded face. A family another open document
/// embeds as well stays; installed and bundled fonts of the same name are never touched.
pub(crate) fn release_embedded_fonts(closed: &Document, still_open: &[&Document]) {
    let names = |doc: &Document| -> Vec<String> { lantern_word_docx::embedded_fonts(doc).into_iter().map(|f| f.name).collect() };
    let closed_names = names(closed);
    if closed_names.is_empty() {
        return;
    }
    let kept: Vec<String> = still_open.iter().flat_map(|d| names(*d)).collect();
    let gone: Vec<&str> =
        closed_names.iter().map(String::as_str).filter(|n| !kept.iter().any(|k| k.eq_ignore_ascii_case(n))).collect();
    if !gone.is_empty() {
        lantern_word_fonts::FontDb::global().release_document_fonts(&gone);
    }
}

enum NativeHeader<'a> {
    Current(&'a [u8]),
    NewerVersion(Option<u64>),
    Unsupported,
}

fn parse_native_header(bytes: &[u8]) -> Option<NativeHeader<'_>> {
    let s = bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes);
    let rest = s.strip_prefix(NATIVE_HEADER_PREFIX)?;
    let head = &rest[..rest.len().min(64)];
    let nl = head.iter().position(|&b| b == b'\n')?;
    let line = head[..nl].strip_suffix(b"\r").unwrap_or(&head[..nl]);
    if line.is_empty() || !line.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let payload = &rest[nl + 1..];
    match std::str::from_utf8(line).ok().and_then(|v| v.parse::<u64>().ok()) {
        Some(NATIVE_VERSION) => Some(NativeHeader::Current(payload)),
        Some(v) if v > NATIVE_VERSION => Some(NativeHeader::NewerVersion(Some(v))),
        None => Some(NativeHeader::NewerVersion(None)),
        Some(_) => Some(NativeHeader::Unsupported),
    }
}

fn read_bytes(name: &str, bytes: &[u8], password: Option<&str>, page: &lantern_word_doc::SectionProps) -> Result<(Document, bool), CmdError> {
    let ext = ext_of(name);
    if let Some(header) = parse_native_header(bytes) {
        return match header {
            NativeHeader::Current(payload) => read_native_json(name, payload).map(|doc| (doc, false)).map_err(CmdError::Failed),
            NativeHeader::NewerVersion(Some(ver)) => {
                Err(ErrorCode::NewerNativeVersion { name: name.into(), version: ver }.into())
            }
            NativeHeader::NewerVersion(None) => Err(ErrorCode::NewerNativeDocument(name.into()).into()),
            NativeHeader::Unsupported => Err(ErrorCode::UnsupportedNativeHeader(name.into()).into()),
        };
    }
    if ext == NATIVE_EXT {
        let trimmed = after_bom(bytes);
        if trimmed.starts_with(b"{") && !trimmed.starts_with(b"{\\rtf") {
            return read_native_json(name, bytes).map(|doc| (doc, false)).map_err(CmdError::Failed);
        }
        if bytes.starts_with(ZIP_SIG) {
            return open_by_content(name, &ext, bytes, password, page);
        }
        return Err(ErrorCode::UnsupportedNativeHeader(name.into()).into());
    }
    if matches!(ext.as_str(), "docx" | "docm" | "dotx" | "dotm" | "doc" | "dot") && lantern_word_docx::is_encrypted(bytes) {
        let mut doc = read_docx(bytes, password).map_err(|e| CmdError::Failed(e.to_string()))?;
        opened(&mut doc);
        return Ok((doc, true));
    }
    if (ext == "odt" || ext == "ott") && lantern_word_formats::odt::is_encrypted(bytes) {
        let mut doc = open_encrypted_odt(bytes, password, page)?;
        opened(&mut doc);
        return Ok((doc, true));
    }
    if ext.is_empty() || signature_contradicts(&ext, bytes) {
        return open_by_content(name, &ext, bytes, password, page);
    }
    let mut doc = match ext.as_str() {
        "doc" | "dot" => {
            let (mut doc, encrypted) = open_binary_doc(bytes, password).map_err(CmdError::Failed)?;
            opened(&mut doc);
            return Ok((doc, encrypted));
        }
        // Plain text goes through the formats importer: BOMs, unmarked UTF-16, Windows-1252.
        "txt" | "text" => lantern_word_formats::txt::import_on(bytes, page),
        "json" => return read_native_json(name, bytes).map(|doc| (doc, false)).map_err(CmdError::Failed),
        other => match crate::io_ext::open(other, bytes, page) {
            Some(r) => r.map_err(|e| match damaged_package_detail(other, &e) {
                Some(detail) => CmdError::Failed(format!("{name}: {detail}")),
                None => CmdError::Failed(e),
            })?,
            None => return open_by_content(name, other, bytes, password, page),
        },
    };
    opened(&mut doc);
    Ok((doc, false))
}

fn read_native_json(name: &str, bytes: &[u8]) -> Result<Document, String> {
    let bytes = bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes);
    let mut doc = serde_json::from_slice::<Document>(bytes).map_err(|e| format!("{name}: {e}"))?;
    doc.normalize_runs();
    repair_tables(&mut doc);
    doc.repair_references();
    opened(&mut doc);
    Ok(doc)
}

/// Brings every table of a document read from native JSON within what the layout and the editing
/// commands assume: at most [`lantern_word_doc::table::MAX_ROWS`] rows and `MAX_COLS` cells in a
/// row, finite non-negative grid widths, and a grid at least as wide as the widest row's cells
/// (a file can say anything; B3-WORD-09).
fn repair_tables(doc: &mut Document) {
    let glossary = doc.glossary.iter_mut().map(|e| &mut e.blocks);
    let stories = std::iter::once(&mut doc.body).chain(doc.parts.values_mut().map(|p| &mut p.blocks)).chain(glossary);
    for blocks in stories {
        repair_table_blocks(blocks, 0);
    }
}

fn repair_table_blocks(blocks: &mut lantern_word_doc::Blocks, depth: usize) {
    use lantern_word_doc::Block;
    use lantern_word_doc::table::{MAX_COLS, MAX_ROWS};
    // Deeper than any reader or editor builds: left alone (the readers refuse such files anyway).
    if depth > 64 {
        return;
    }
    for b in blocks.iter_mut() {
        let Block::Table(_) = &**b else { continue };
        let Block::Table(t) = std::sync::Arc::make_mut(b) else { continue };
        t.rows.truncate(MAX_ROWS);
        for r in &mut t.rows {
            r.cells.truncate(MAX_COLS);
            for c in &mut r.cells {
                repair_table_blocks(&mut c.blocks, depth + 1);
            }
        }
        t.grid.truncate(MAX_COLS);
        for w in &mut t.grid {
            if !w.is_finite() || *w < 0.0 {
                *w = 72.0;
            }
        }
        let need = t
            .rows
            .iter()
            .map(|r| r.first_grid() + r.cells.iter().map(lantern_word_doc::Cell::span).sum::<usize>() + r.grid_after())
            .max()
            .unwrap_or(0)
            .min(MAX_COLS);
        while t.grid.len() < need {
            t.grid.push(72.0);
        }
    }
}

/// Read a Word package (decrypted with `password` if it is encrypted), bringing in its
/// alternative format chunks (`w:altChunk`) as Word does when it opens one: see [`import_chunk`].
pub(crate) fn read_docx(bytes: &[u8], password: Option<&str>) -> Result<Document, lantern_word_docx::DocxError> {
    lantern_word_docx::read_with(bytes, &lantern_word_docx::ReadOptions { password, chunks: Some(&import_chunk) })
}

/// An alternative format chunk in a format the docx reader leaves to the format importers, as a
/// document: an MHT web archive, HTML, RTF or plain text, told by its content type, its part's
/// extension or what it holds. Its pictures fit the text width, as when the file is opened.
fn import_chunk(c: &lantern_word_docx::AltChunk) -> Option<Document> {
    use lantern_word_formats::{html, mht, rtf, txt};
    let full = c.content_type.to_ascii_lowercase();
    let ct = full.split(';').next().unwrap_or("").trim();
    let charset = full.split(';').skip(1).find_map(|p| p.trim().strip_prefix("charset=")).map(|v| v.trim_matches('"'));
    let ext = ext_of(c.part);
    let b = c.bytes;
    let mut doc = if matches!(ct, "message/rfc822" | "application/x-mimearchive")
        || ct.starts_with("multipart/")
        || matches!(ext.as_str(), "mht" | "mhtml")
        || mht::is_mht(b)
    {
        mht::import(b).map_err(|e| log::warn!("altChunk {}: the MHT cannot be read: {e}", c.part)).ok()?
    } else if ct.contains("rtf") || ext == "rtf" || b.starts_with(b"{\\rtf") {
        rtf::import(b).map_err(|e| log::warn!("altChunk {}: the RTF cannot be read: {e}", c.part)).ok()?
    } else if ct.contains("html") || matches!(ext.as_str(), "html" | "htm" | "xhtml") {
        html::import_page(&html::decode_as(b, charset), &|_| None)
            .map_err(|e| log::warn!("altChunk {}: the HTML cannot be read: {e}", c.part))
            .ok()?
    } else if ct == "text/plain" || ext == "txt" {
        txt::import(b)
    } else {
        log::warn!("altChunk {}: its type ({ct}) is not one Lantern Word reads", c.part);
        return None;
    };
    // shortcut: pictures fit the chunk's default page, not the section it lands in; fit them there if wide pictures in chunks overflow narrow sections.
    fit_pictures(&mut doc);
    Some(doc)
}

/// The narrowest text width of the document's sections, points: what a picture must fit.
pub(crate) fn text_width(doc: &Document) -> f32 {
    doc.sections().iter().map(|(_, sp)| sp.text_width()).fold(f32::INFINITY, f32::min).clamp(36.0, 4000.0)
}

/// Shrink inline pictures wider than `max_w` to it, keeping their proportions. Layout keeps a
/// picture's size (as Word does), so formats whose pictures come at their pixel size (HTML,
/// Markdown, ODT, RTF) are fitted when they are read, as Insert › Pictures does.
pub(crate) fn fit_block_pictures(b: &mut lantern_word_doc::Block, max_w: f32) {
    crate::cmd::paste::each_para(b, 0, &mut |p| {
        let mut changed = false;
        for o in &mut p.objects {
            if let lantern_word_doc::InlineObject::Image { w, h, float, .. } = o
                && float.wrap == lantern_word_doc::para::Wrap::Inline
                && w.is_finite()
                && *w > max_w
            {
                let k = max_w / *w;
                *w = max_w;
                *h = (*h * k).max(1.0);
                changed = true;
            }
        }
        if changed {
            p.touch();
        }
    });
}

/// [`fit_block_pictures`] for a whole document read from a file, against its own text width.
pub(crate) fn fit_pictures(doc: &mut Document) {
    let max_w = text_width(doc);
    for b in &mut doc.body {
        fit_block_pictures(std::sync::Arc::make_mut(b), max_w);
    }
}

/// Does the file hold a different document format than its Word or RTF extension says? An RTF
/// file saved as `.doc` (as accounting systems and report generators often save their
/// documents), a `.docx` package renamed `.doc`, a Word 97-2003 file renamed `.docx`, a Word XML
/// Document (2003 or Flat OPC) or a web page (HTML or MHT) saved as `.doc` (#2853): Word opens
/// each by what it holds, so they go through [`open_by_content`] instead of failing.
fn signature_contradicts(ext: &str, bytes: &[u8]) -> bool {
    let expected = match ext {
        "docx" | "docm" | "dotx" | "dotm" => "zip",
        "doc" | "dot" => "ole",
        "rtf" => "rtf",
        _ => return false,
    };
    let held = if bytes.starts_with(ZIP_SIG) {
        "zip"
    } else if bytes.starts_with(OLE_SIG) {
        "ole"
    } else if bytes.starts_with(b"{\\rtf") {
        "rtf"
    } else if is_word_xml(bytes) {
        "xml"
    } else if looks_like_web_page(bytes) {
        "html"
    } else if lantern_word_formats::mht::is_mht(bytes) {
        "mht"
    } else {
        return false;
    };
    held != expected
}

/// The bytes after a UTF-8 byte-order mark and leading white space.
fn after_bom(bytes: &[u8]) -> &[u8] {
    let b = bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes);
    let start = b.iter().position(|c| !c.is_ascii_whitespace()).unwrap_or(b.len());
    b.get(start..).unwrap_or_default()
}

/// Is this a Word XML Document: Word 2003 XML (`w:wordDocument`) or Flat OPC (`pkg:package`)?
/// Only text that starts with markup is parsed (UTF-16 has its byte-order mark).
fn is_word_xml(bytes: &[u8]) -> bool {
    let utf16 = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
    (utf16 || after_bom(bytes).starts_with(b"<")) && !matches!(lantern_word_docx::sniff_xml(bytes), lantern_word_docx::XmlKind::Other)
}

/// Does the file start like a web page (`<!DOCTYPE html …>` or `<html …>`, after an XML
/// declaration and comments)? Word's Save as Web Page and many report generators write HTML
/// under a `.doc` name, and Word opens it as a web page.
fn looks_like_web_page(bytes: &[u8]) -> bool {
    let head = lantern_word_formats::txt::decode(bytes.get(..bytes.len().min(4096)).unwrap_or(bytes)).to_ascii_lowercase();
    let mut t = head.trim_start_matches(['\u{FEFF}', ' ', '\t', '\r', '\n']);
    for _ in 0..64 {
        let skip = if t.starts_with("<!--") {
            t.find("-->").map(|i| i + 3)
        } else if t.starts_with("<?") {
            t.find("?>").map(|i| i + 2)
        } else {
            break;
        };
        let Some(rest) = skip.and_then(|i| t.get(i..)) else { return false };
        t = rest.trim_start();
    }
    // The tag name ends there: `<htmlish>` is some other XML, not a web page.
    let tag = |name: &str| {
        t.strip_prefix(name).is_some_and(|rest| rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/'))
    };
    tag("<!doctype html") || tag("<html")
}

/// A short, plain reason for a zip-level failure while opening a `.docx`-family file (an empty,
/// truncated or non-zip file): the reader's own text names zip internals, not the file (L12).
/// `None` for any other error, which is shown as it is.
fn damaged_package_detail(ext: &str, err: &str) -> Option<String> {
    if !matches!(ext, "docx" | "docm" | "dotx" | "dotm") {
        return None;
    }
    let lower = err.to_ascii_lowercase();
    (lower.contains("zip") || lower.contains("eocd") || lower.contains("archive"))
        .then(|| format!("the file is damaged or not a .{ext} document"))
}

/// A file whose extension names no format Lantern Word knows (`.m3u`, `.log`, `.ini`, none…),
/// opened by what it holds, as Word does: a Word document or RTF file by its signature, a Word
/// XML Document by its root element, a web page under a Word or RTF name as one
/// (#2853), any other text through the plain-text import with encoding detection (#569).
/// Anything else is refused with a clear error rather than shown as garbage.
fn open_by_content(
    name: &str,
    ext: &str,
    bytes: &[u8],
    password: Option<&str>,
    page: &lantern_word_doc::SectionProps,
) -> Result<(Document, bool), CmdError> {
    let (mut doc, encrypted) = if bytes.starts_with(OLE_SIG) && lantern_word_docx::is_encrypted(bytes) {
        (read_docx(bytes, password).map_err(|e| CmdError::Failed(e.to_string()))?, true)
    } else if bytes.starts_with(ZIP_SIG) {
        let doc = read_docx(bytes, None).map_err(|e| {
            let e = e.to_string();
            let detail = if ext == "epub" {
                "EPUB books can be saved but not opened".to_string()
            } else {
                damaged_package_detail(ext, &e).unwrap_or(e)
            };
            ErrorCode::CannotOpenDocument { name: name.into(), detail }
        })?;
        (doc, false)
    } else if bytes.starts_with(OLE_SIG) {
        open_binary_doc(bytes, password).map_err(|e| {
            if needs_password(&e) || wrong_password(&e) {
                CmdError::Failed(e)
            } else {
                ErrorCode::CannotOpenDocument { name: name.into(), detail: e }.into()
            }
        })?
    } else if bytes.starts_with(b"{\\rtf") {
        (lantern_word_formats::rtf::import(bytes).map_err(CmdError::Failed)?, false)
    } else if is_word_xml(bytes) {
        (lantern_word_docx::read_xml(bytes).map_err(|e| CmdError::Failed(format!("{name}: {e}")))?, false)
    } else if matches!(ext, "doc" | "dot" | "docx" | "docm" | "dotx" | "dotm" | "rtf") && looks_like_web_page(bytes) {
        let opened = crate::io_ext::open("html", bytes, page).ok_or_else(|| ErrorCode::WebPageReaderUnavailable(name.into()))?;
        (opened.map_err(CmdError::Failed)?, false)
    } else if matches!(ext, "doc" | "dot" | "docx" | "docm" | "dotx" | "dotm" | "rtf") && lantern_word_formats::mht::is_mht(bytes) {
        let opened = crate::io_ext::open("mht", bytes, page).ok_or_else(|| ErrorCode::WebArchiveReaderUnavailable(name.into()))?;
        (opened.map_err(CmdError::Failed)?, false)
    } else if lantern_word_formats::txt::is_text(bytes) {
        (lantern_word_formats::txt::import_on(bytes, page), false)
    } else if ext.is_empty() {
        return Err(ErrorCode::UnrecognizedDocument(name.into()).into());
    } else {
        return Err(ErrorCode::UnsupportedOpenFormat { name: name.into(), extension: ext.into() }.into());
    };
    opened(&mut doc);
    Ok((doc, encrypted))
}

/// Serialise a document; `name` gives the format by extension.
pub fn save_bytes(name: &str, doc: &Document) -> Result<Vec<u8>, String> {
    save_bytes_opts(name, doc, &ExportOptions::default())
}

/// [`save_bytes`] with export options (Print Markup).
pub fn save_bytes_opts(name: &str, doc: &Document, opts: &ExportOptions) -> Result<Vec<u8>, String> {
    encode_bytes(name, doc, opts).map_err(|e| e.to_string())
}

fn encode_bytes(name: &str, doc: &Document, opts: &ExportOptions) -> Result<Vec<u8>, CmdError> {
    let ext = ext_of(name);
    if opts.pdf_a.is_some() && ext != "pdf" {
        return Err(ErrorCode::PdfARequiresPdf.into());
    }
    if opts.pdf_ua && ext != "pdf" {
        return Err(ErrorCode::PdfUaRequiresPdf.into());
    }
    match ext.as_str() {
        // List paragraphs get their label and a tab, as in Word's plain-text save.
        "txt" | "text" => {
            let bytes = lantern_word_formats::txt::export(doc);
            Ok(if opts.markup && opts.comments { lantern_word_formats::comments::append("txt", doc, bytes) } else { bytes })
        }
        NATIVE_EXT | "json" => {
            // Keep bare JSON for existing files and callers that explicitly request .json.
            let mut bytes = if ext == NATIVE_EXT { NATIVE_HEADER.to_vec() } else { Vec::new() };
            serde_json::to_writer(&mut bytes, doc).map_err(|e| CmdError::Failed(e.to_string()))?;
            Ok(bytes)
        }
        other => match crate::io_ext::save(other, doc, opts) {
            Some(r) => r.map_err(CmdError::Failed),
            None => Err(ErrorCode::UnsupportedSaveFormat { name: name.into(), extension: other.into() }.into()),
        },
    }
}

/// [`save_bytes`], encrypted with `password` when there is one and the format is a Word package
/// or OpenDocument text file (.odt, .ott); other formats are copies and are written as they are.
pub fn save_bytes_with(name: &str, doc: &Document, password: Option<&str>, opts: &ExportOptions) -> Result<Vec<u8>, String> {
    encode_save(name, doc, password, opts).map_err(|e| e.to_string())
}

/// Encode a save for callers that need the engine's error code.
pub fn encode_save(name: &str, doc: &Document, password: Option<&str>, opts: &ExportOptions) -> Result<Vec<u8>, CmdError> {
    if opts.pdf_a.is_some() && password.is_some() {
        return Err(ErrorCode::PdfACannotEncrypt.into());
    }
    let bytes = encode_bytes(name, doc, opts)?;
    match password {
        Some(pw) if matches!(ext_of(name).as_str(), "odt" | "ott") => lantern_word_formats::odt::encrypt(&bytes, pw).map_err(|e| CmdError::Failed(e.to_string())),
        Some(pw) if can_encrypt(name) => lantern_word_docx::encrypt(&bytes, pw).map_err(|e| CmdError::Failed(e.to_string())),
        _ => Ok(bytes),
    }
}

pub fn open_path(path: &std::path::Path) -> Result<Document, String> {
    open_path_with(path, None).map(|(doc, _)| doc)
}

/// [`open_path`] for a file that may be password-protected (see [`open_bytes_with`]).
#[cfg(not(target_arch = "wasm32"))]
pub fn open_path_with(path: &std::path::Path, password: Option<&str>) -> Result<(Document, bool), String> {
    open_path_in(path, password, &lantern_word_geom::Region::default())
}

/// [`open_path_with`] in `region` (see [`open_bytes_in`]).
#[cfg(not(target_arch = "wasm32"))]
pub fn open_path_in(path: &std::path::Path, password: Option<&str>, region: &lantern_word_geom::Region) -> Result<(Document, bool), String> {
    let (doc, encrypted) = read_open_path(path, password, region, false).map_err(|e| e.to_string())?;
    if !is_html_path(&path.to_string_lossy()) {
        register_embedded_fonts(decode_embedded_fonts(&doc));
    }
    Ok((doc, encrypted))
}

pub(crate) fn is_html_path(name: &str) -> bool {
    matches!(ext_of(name).as_str(), "html" | "htm" | "xhtml")
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_open_path(
    path: &std::path::Path, password: Option<&str>, region: &lantern_word_geom::Region, allow_large: bool,
) -> Result<(Document, bool), CmdError> {
    let bytes = read_document_with_limit(path, allow_large).map_err(CmdError::Failed)?;
    let name = path.to_string_lossy();
    if is_html_path(&name) {
        // Pictures referenced by a relative path load from beside the HTML file.
        let images = LocalImages::new(path.parent().unwrap_or(std::path::Path::new("")));
        let html = lantern_word_formats::html::decode(&bytes);
        let mut doc = lantern_word_formats::html::import_on(&html, &|src| images.load(src), &region_page(region)).map_err(CmdError::Failed)?;
        fit_pictures(&mut doc);
        opened(&mut doc);
        return Ok((doc, false));
    }
    read_open_bytes(&name, &bytes, password, region, allow_large)
}

/// The bytes of the document at `path`, read as `file.open` reads a path: inside the automation
/// read root, and only a regular file of at most 512 MiB. Public for the app, which opens a file
/// whose name isn't valid Unicode through `file.open`'s `data` (#1440).
#[cfg(not(target_arch = "wasm32"))]
pub fn read_document(path: &std::path::Path) -> Result<Vec<u8>, String> {
    read_document_with_limit(path, false)
}

#[cfg(not(target_arch = "wasm32"))]
fn read_document_with_limit(path: &std::path::Path, allow_large: bool) -> Result<Vec<u8>, String> {
    crate::file_access::check_read(&path.to_string_lossy())?;
    let (file, meta) = open_regular_file(path)?;
    check_open_size(meta.len(), allow_large)?;
    read_document_stream(file, open_limit(allow_large), allow_large).map_err(|error| {
        if needs_large_open_permission(&error) || error == DOCUMENT_TOO_LARGE {
            error
        } else {
            format!("{}: {error}", path.display())
        }
    })
}

/// Importers still need contiguous bytes. Read in bounded chunks and check growth before
/// reserving space, so crossing the limit never triggers another buffer allocation.
#[cfg(not(target_arch = "wasm32"))]
fn read_document_stream(mut file: impl std::io::Read, limit: u64, allow_large: bool) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut chunk = [0; 64 << 10];
    loop {
        let wanted = (limit - out.len() as u64 + 1).min(chunk.len() as u64) as usize;
        let n = match file.read(&mut chunk[..wanted]) {
            Ok(0) => return Ok(out),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        };
        let total = out.len() + n;
        if total as u64 > limit {
            return Err(if allow_large { DOCUMENT_TOO_LARGE.into() } else { LARGE_DOCUMENT.into() });
        }
        if total > out.capacity() {
            let capacity = total.max(out.capacity().saturating_mul(2)).min(limit as usize);
            out.try_reserve_exact(capacity - out.len()).map_err(|e| e.to_string())?;
        }
        out.extend_from_slice(&chunk[..n]);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod open_limits_tests {
    use super::*;

    #[test]
    fn document_open_cap_requires_an_explicit_override() {
        assert!(check_open_size(512 << 20, false).is_ok());
        let error = check_open_size((512 << 20) + 1, false).unwrap_err();
        assert!(needs_large_open_permission(&error));
        assert!(check_open_size((512 << 20) + 1, true).is_ok());
        let error = check_open_size((2 << 30) + 1, true).unwrap_err();
        assert!(!needs_large_open_permission(&error));
    }

    #[test]
    fn the_document_stream_reads_at_most_one_byte_past_its_limit() {
        let mut input = std::io::Cursor::new([b'x'; 128]);
        let error = read_document_stream(&mut input, 64, false).unwrap_err();
        assert!(needs_large_open_permission(&error));
        assert_eq!(input.position(), 65);
        assert_eq!(read_document_stream(&[b'x'; 64][..], 64, false).unwrap().len(), 64);
    }
}

/// The pictures an HTML file names by a path relative to its folder.
///
/// Only regular files inside the folder (after resolving `..` and symlinks) are read. The folder is
/// the HTML file's own, which `open_path_with` has already checked against the automation read root. URLs
/// (`http:`, `file:`…) and absolute paths are not followed. Each file is read at most once and
/// at most `max_file` bytes of it; every reference, cached or not, counts against a budget for
/// the whole document, so one large picture can't be multiplied by referencing it many times.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct LocalImages {
    /// The folder, canonical; `None` when it can't be resolved (nothing loads then).
    dir: Option<std::path::PathBuf>,
    max_file: u64,
    /// Bytes the document may still load.
    left: std::cell::Cell<u64>,
    cache: std::cell::RefCell<Vec<(std::path::PathBuf, std::sync::Arc<Vec<u8>>)>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl LocalImages {
    /// Largest picture file read.
    const MAX_FILE: u64 = 256 << 20;
    /// Picture bytes one document may load, counting every reference.
    const BUDGET: u64 = 1 << 30;
    /// Files whose bytes are kept for further references.
    const CACHE: usize = 64;

    pub(crate) fn new(dir: &std::path::Path) -> LocalImages {
        LocalImages::with_limits(dir, LocalImages::MAX_FILE, LocalImages::BUDGET)
    }

    pub(crate) fn with_limits(dir: &std::path::Path, max_file: u64, budget: u64) -> LocalImages {
        let dir = if dir.as_os_str().is_empty() { std::path::Path::new(".") } else { dir };
        LocalImages { dir: std::fs::canonicalize(dir).ok(), max_file, left: std::cell::Cell::new(budget), cache: Default::default() }
    }

    /// Bytes of the file `src` names, or `None` when it isn't a regular file inside the folder,
    /// is too large, or the budget is spent.
    pub(crate) fn load(&self, src: &str) -> Option<std::sync::Arc<Vec<u8>>> {
        let path = self.resolve(src)?;
        let cached = self.cache.borrow().iter().find(|(p, _)| *p == path).map(|(_, d)| d.clone());
        if let Some(data) = cached {
            self.charge(data.len())?;
            return Some(data);
        }
        let limit = self.max_file.min(self.left.get());
        let bytes = read_regular_file(&path, limit)?;
        // What was read is spent even when it's over the limit.
        self.charge(bytes.len())?;
        if bytes.len() as u64 > limit {
            return None;
        }
        let data = std::sync::Arc::new(bytes);
        let mut cache = self.cache.borrow_mut();
        if cache.len() < LocalImages::CACHE {
            cache.push((path, data.clone()));
        }
        Some(data)
    }

    /// Take `n` bytes from the budget; `None` (and the budget emptied) when there aren't enough.
    fn charge(&self, n: usize) -> Option<()> {
        let left = self.left.get().checked_sub(n as u64);
        self.left.set(left.unwrap_or(0));
        left.map(|_| ())
    }

    /// The canonical path `src` names, if it's inside the folder and may be read.
    fn resolve(&self, src: &str) -> Option<std::path::PathBuf> {
        let src = src.split(['#', '?']).next().unwrap_or("");
        if src.is_empty() || src.starts_with("//") || src.split_once(':').is_some_and(|(scheme, _)| !scheme.contains('/')) {
            return None;
        }
        let rel = String::from_utf8(lantern_word_formats::model::percent_decode(src)).ok()?;
        let rel = std::path::Path::new(&rel);
        if rel.components().any(|c| matches!(c, std::path::Component::Prefix(_) | std::path::Component::RootDir)) {
            return None;
        }
        let dir = self.dir.as_ref()?;
        // Canonical paths have `..` and symlinks resolved, so this keeps both inside the folder.
        let path = std::fs::canonicalize(dir.join(rel)).ok()?;
        // The folder is the one the HTML path names, which may be a link from outside the
        // automation read root; the picture itself must be inside it (#3736).
        crate::file_access::check_read(&path.to_string_lossy()).ok()?;
        path.starts_with(dir).then_some(path)
    }
}

/// Up to `limit + 1` bytes of the regular file at `path` (more than `limit` means too large), or
/// `None` for anything else. A named pipe blocks when opened and a device reports a length of 0
/// and may never end, so the path is checked before opening, the opened handle is checked again,
/// and the read is bounded whatever length the file reports. Public for the app (a copied picture
/// file, Paste Special).
#[cfg(not(target_arch = "wasm32"))]
pub fn read_regular_file(path: &std::path::Path, limit: u64) -> Option<Vec<u8>> {
    let (file, meta) = open_regular_file(path).ok()?;
    read_bounded(file, &meta, limit).ok()
}

#[cfg(target_arch = "wasm32")]
pub fn read_regular_file(_path: &std::path::Path, _limit: u64) -> Option<Vec<u8>> {
    None
}

/// The bytes of the regular file at `path` when it holds at most `limit` of them; `None` for
/// anything else. A file whose opened handle reports more than `limit` bytes is refused before
/// anything is read; the read stays bounded for a file that grows after the check. Public for the
/// app (a copied picture file, Paste Special).
#[cfg(not(target_arch = "wasm32"))]
pub fn read_regular_file_within(path: &std::path::Path, limit: u64) -> Option<Vec<u8>> {
    let (file, meta) = open_regular_file(path).ok()?;
    if meta.len() > limit {
        return None;
    }
    read_bounded(file, &meta, limit).ok().filter(|b| b.len() as u64 <= limit)
}

#[cfg(target_arch = "wasm32")]
pub fn read_regular_file_within(_path: &std::path::Path, _limit: u64) -> Option<Vec<u8>> {
    None
}

/// The regular file at `path`, opened once, with the opened handle's metadata. The path is
/// checked before opening (a named pipe blocks in `open` until a writer appears) and the handle
/// after (the path may have been swapped in between); anything but a regular file is "not a file".
#[cfg(not(target_arch = "wasm32"))]
fn open_regular_file(path: &std::path::Path) -> Result<(std::fs::File, std::fs::Metadata), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: not a file", path.display()));
    }
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    // A path swapped for a named pipe since the check above would block `open`; non-blocking
    // opens it at once (no effect on a regular file) and the handle check below refuses it.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, libc::O_NONBLOCK);
    let file = open.open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let meta = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: not a file", path.display()));
    }
    Ok((file, meta))
}

/// Up to `limit + 1` bytes of `file` (more than `limit` means too large), however long it says it is.
#[cfg(not(target_arch = "wasm32"))]
fn read_bounded(file: std::fs::File, meta: &std::fs::Metadata, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::with_capacity(usize::try_from(meta.len().min(limit)).unwrap_or(0));
    file.take(limit.saturating_add(1)).read_to_end(&mut out)?;
    Ok(out)
}

/// Largest ancillary file [`read_file`] reads whole.
pub const MAX_READ_FILE: u64 = 2 << 30;

/// The bytes of the file at `path`, for commands that take a path (pictures, mail-merge data).
/// Every such read goes through here so the automation read root applies ([`crate::file_access`]).
/// Only a regular file is read, and at most [`MAX_READ_FILE`] bytes of it: a named pipe blocks
/// when opened and a device like `/dev/zero` never reaches end of file.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_file(path: &str) -> Result<Vec<u8>, String> {
    read_file_capped(path, MAX_READ_FILE, "file")
}

#[cfg(target_arch = "wasm32")]
pub fn read_file(path: &str) -> Result<Vec<u8>, String> {
    Err(format!("{path}: files are opened through the browser on the web"))
}

/// [`read_file`] for a file that must be a regular file of at most `max` bytes, checked before
/// anything is read (a font named by the user, which could be any size). The file is opened once
/// and the read stops past `max`, so a file swapped or grown after the check is refused too (#3666).
#[cfg(not(target_arch = "wasm32"))]
pub fn read_file_capped(path: &str, max: u64, what: &str) -> Result<Vec<u8>, String> {
    crate::file_access::check_read(path)?;
    let too_large = || format!("{path}: the {what} is larger than {} MB", max >> 20);
    let (file, meta) = open_regular_file(std::path::Path::new(path))?;
    if meta.len() > max {
        return Err(too_large());
    }
    let bytes = read_bounded(file, &meta, max).map_err(|e| format!("{path}: {e}"))?;
    if bytes.len() as u64 > max {
        return Err(too_large());
    }
    Ok(bytes)
}

/// The first `max` bytes of the file at `path` (fewer when it is shorter), inside the automation
/// read root when there is one: enough to tell a file's format by its start. Only a regular file
/// is opened: a named pipe would block the open until a writer appeared (#3666).
#[cfg(not(target_arch = "wasm32"))]
pub fn read_file_head(path: &str, max: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;
    crate::file_access::check_read(path)?;
    let (file, _) = open_regular_file(std::path::Path::new(path))?;
    let mut head = Vec::new();
    file.take(max).read_to_end(&mut head).map_err(|e| format!("{path}: {e}"))?;
    Ok(head)
}

/// Web fallback for [`read_file_capped`] and [`read_file_head`], returning an error explaining
/// that files are opened through the browser on the web.
pub fn wasm_read_file_fallback(path: &str) -> Result<Vec<u8>, String> {
    Err(format!("{path}: files are opened through the browser on the web"))
}

/// Web fallback for [`read_file_capped`].
#[cfg(target_arch = "wasm32")]
pub fn read_file_capped(path: &str, _max: u64, _what: &str) -> Result<Vec<u8>, String> {
    wasm_read_file_fallback(path)
}

/// Web fallback for [`read_file_head`].
#[cfg(target_arch = "wasm32")]
pub fn read_file_head(path: &str, _max: u64) -> Result<Vec<u8>, String> {
    wasm_read_file_fallback(path)
}

/// Classification of file validation errors for configuration settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileCheckError {
    /// Automation access violation or I/O error.
    Access(String),
    /// The target path is a directory instead of a regular file.
    IsDirectory(String),
    /// The target path is a symbolic link instead of a regular file.
    IsSymlink(String),
    /// The path does not exist or is not a regular file.
    NotFound(String),
    /// The file exceeds the permitted size limit.
    TooLarge(String),
}

impl std::fmt::Display for FileCheckError {
    /// Format the file check error message.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Access(s) | Self::IsDirectory(s) | Self::IsSymlink(s) | Self::NotFound(s) | Self::TooLarge(s) => f.write_str(s),
        }
    }
}

/// Check that `path` is an accessible regular file within `max` bytes.
///
/// Ensures the path is within automation read and write roots, exists, is not a symbolic link,
/// is not a directory, is a regular writable file, and does not exceed `max` bytes.
#[cfg(not(target_arch = "wasm32"))]
pub fn check_regular_file_setting(path: &std::path::Path, max: u64, key: &str) -> Result<(), FileCheckError> {
    crate::file_access::check_read(&path.to_string_lossy()).map_err(FileCheckError::Access)?;
    crate::file_access::check_write(&path.to_string_lossy()).map_err(FileCheckError::Access)?;
    let sym_meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) => return Err(FileCheckError::Access(format!("{}: {e}", path.display()))),
    };
    if sym_meta.file_type().is_symlink() {
        return Err(FileCheckError::IsSymlink(format!("`{key}`: {} is a symbolic link, not a regular file", path.display())));
    }
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => return Err(FileCheckError::Access(format!("{}: {e}", path.display()))),
    };
    if meta.is_dir() {
        return Err(FileCheckError::IsDirectory(format!("`{key}`: {} is a folder, not a file", path.display())));
    }
    if !meta.is_file() {
        return Err(FileCheckError::NotFound(format!("no file at {}", path.display())));
    }
    if meta.len() > max {
        return Err(FileCheckError::TooLarge(format!("{} is larger than the custom dictionary limit", path.display())));
    }
    if meta.permissions().readonly() {
        return Err(FileCheckError::Access(format!("{}: file is read-only", path.display())));
    }
    let mut open = std::fs::OpenOptions::new();
    open.write(true);
    // A named pipe swapped in after the metadata check would block `open`; non-blocking fails it at once.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, libc::O_NONBLOCK);
    open.open(path).map_err(|e| FileCheckError::Access(format!("{}: {e}", path.display())))?;
    Ok(())
}

/// Web fallback for [`check_regular_file_setting`].
#[cfg(target_arch = "wasm32")]
pub fn check_regular_file_setting(path: &std::path::Path, _max: u64, _key: &str) -> Result<(), FileCheckError> {
    Err(FileCheckError::Access(format!("{}: files are opened through the browser on the web", path.display())))
}

/// An entry of [`list_dir`]: a file or folder (links followed).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub path: std::path::PathBuf,
    pub dir: bool,
    /// The file's size in bytes (0 for a folder).
    pub len: u64,
    /// When it last changed, in seconds since the Unix epoch, if the system says.
    pub modified: Option<u64>,
}

/// The files and folders in the folder at `path`, inside the automation read root (entries
/// leading outside it, and ones that can't be read, are left out); at most `max` entries are
/// looked at, and `true` says the listing was cut short there.
#[cfg(not(target_arch = "wasm32"))]
pub fn list_dir(path: &std::path::Path, max: usize) -> Result<(Vec<DirEntry>, bool), String> {
    crate::file_access::check_read(&path.to_string_lossy())?;
    let read = std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    for (seen, entry) in read.enumerate() {
        if seen >= max {
            return Ok((out, true));
        }
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if crate::file_access::check_read(&path.to_string_lossy()).is_err() {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if !meta.is_dir() && !meta.is_file() {
            continue;
        }
        let modified = meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
        let name = entry.file_name().to_string_lossy().into_owned();
        out.push(DirEntry { name, path, dir: meta.is_dir(), len: if meta.is_file() { meta.len() } else { 0 }, modified });
    }
    Ok((out, false))
}

/// The title in the core properties of the Word package at `path` (a file of at most `max_file`
/// bytes; at most `max_part` bytes of the part are read), inside the automation read root.
#[cfg(not(target_arch = "wasm32"))]
pub fn package_title(path: &std::path::Path, max_file: u64, max_part: u64) -> Option<String> {
    crate::file_access::check_read(&path.to_string_lossy()).ok()?;
    let (file, meta) = open_regular_file(path).ok()?;
    if meta.len() > max_file {
        return None;
    }
    lantern_word_docx::package_title(std::io::BufReader::new(file), max_part)
}

/// How a file looks on disk without reading it: its size and last-modified time. Another
/// program's write changes one or both, so a document compares the stamp it took when it read or
/// saved the file with the file's stamp now before AutoSave writes over it (#7069). A writer
/// that keeps both (same size, and the modified time set back) goes unseen: the check reads no
/// content, so AutoSave costs no read of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
}

/// The [`FileStamp`] of the file at `path`, `None` when there is none (or it can't be looked at).
#[cfg(not(target_arch = "wasm32"))]
pub fn file_stamp(path: &std::path::Path) -> Option<FileStamp> {
    std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file).map(|meta| FileStamp::of(&meta))
}

impl FileStamp {
    #[cfg(not(target_arch = "wasm32"))]
    fn of(meta: &std::fs::Metadata) -> FileStamp {
        FileStamp { len: meta.len(), modified: meta.modified().ok() }
    }
}

/// Why a save that may write only over an unchanged file ([`save_path_checked`]) wrote nothing.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct ChangedOnDisk(String);

#[cfg(not(target_arch = "wasm32"))]
impl std::fmt::Display for ChangedOnDisk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} was changed or removed by another program after it was opened or saved here", self.0)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl std::error::Error for ChangedOnDisk {}

/// Write `bytes` to `path` as [`save_path_with`] does, and return the written file's stamp. With
/// `unchanged`, only while the file at `path` still has that stamp, checked when the new bytes
/// are ready and before every replacement attempt (AutoSave, #7069).
#[cfg(not(target_arch = "wasm32"))]
fn write_checked(path: &std::path::Path, bytes: &[u8], unchanged: Option<FileStamp>) -> Result<FileStamp, CmdError> {
    let name = || path.file_name().map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy()).to_string();
    let check = || match unchanged {
        Some(stamp) if file_stamp(path) != Some(stamp) => Err(std::io::Error::other(ChangedOnDisk(name()))),
        _ => Ok(()),
    };
    match safe_save::write_checked(path, bytes, check) {
        Ok(meta) => Ok(FileStamp::of(&meta)),
        Err(e) => match e.get_ref().and_then(|inner| inner.downcast_ref::<ChangedOnDisk>()) {
            Some(changed) => Err(ErrorCode::ChangedOnDisk(changed.0.clone()).into()),
            None => Err(CmdError::Failed(format!("{}: {e}", path.display()))),
        },
    }
}

/// A save's sibling file, synchronized on the job thread before the session makes it current.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct StagedSave {
    path: std::path::PathBuf,
    unchanged: FileStamp,
    replacement: safe_save::PreparedReplacement,
}

#[cfg(not(target_arch = "wasm32"))]
impl StagedSave {
    pub(crate) fn new(
        path: std::path::PathBuf, unchanged: FileStamp, generate: impl FnOnce() -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        crate::file_access::check_write(&path.to_string_lossy())?;
        check_save_stamp(&path, unchanged).map_err(|e| e.to_string())?;
        let bytes = generate()?;
        crate::file_access::check_write(&path.to_string_lossy())?;
        let replacement = safe_save::PreparedReplacement::new(&path, &bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self { path, unchanged, replacement })
    }

    /// An explicit save publishes its snapshot on the worker. It uses the same sibling-file
    /// preparation, with the regular writer's create-new fallback for picker-authorized paths.
    pub(crate) fn write_manual(
        path: &std::path::Path, unchanged: Option<FileStamp>, generate: impl FnOnce() -> Result<Vec<u8>, CmdError>,
    ) -> Result<FileStamp, CmdError> {
        crate::file_access::check_write(&path.to_string_lossy()).map_err(CmdError::Failed)?;
        if let Some(stamp) = unchanged {
            check_save_stamp(path, stamp)?;
        }
        let bytes = generate()?;
        crate::file_access::check_write(&path.to_string_lossy()).map_err(CmdError::Failed)?;
        write_checked(path, &bytes, unchanged)
    }

    pub(crate) fn commit(self) -> Result<FileStamp, String> {
        crate::file_access::check_write(&self.path.to_string_lossy())?;
        let meta = self
            .replacement
            .commit(|| check_save_stamp(&self.path, self.unchanged).map_err(std::io::Error::other))
            .map_err(|e| {
                if let Some(check) = e.get_ref().and_then(|inner| inner.downcast_ref::<CmdError>()) {
                    check.to_string()
                } else {
                    format!("{}: {e}", self.path.display())
                }
            })?;
        Ok(FileStamp::of(&meta))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn check_save_stamp(path: &std::path::Path, unchanged: FileStamp) -> Result<(), CmdError> {
    if file_stamp(path) == Some(unchanged) {
        return Ok(());
    }
    let name = path.file_name().map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy());
    Err(ErrorCode::ChangedOnDisk(name.into_owned()).into())
}

#[cfg(target_arch = "wasm32")]
pub fn file_stamp(_path: &std::path::Path) -> Option<FileStamp> {
    None
}

/// Rename without replacing another file, respecting both automation access roots.
#[cfg(not(target_arch = "wasm32"))]
pub fn rename_file(source: &std::path::Path, destination: &std::path::Path) -> Result<(), String> {
    crate::file_access::check_read(&source.to_string_lossy())?;
    crate::file_access::check_write(&source.to_string_lossy())?;
    crate::file_access::check_write(&destination.to_string_lossy())?;
    // Creating a sibling hard link refuses collisions atomically and keeps the original bytes.
    if let Err(e) = std::fs::hard_link(source, destination) {
        if e.kind() == std::io::ErrorKind::AlreadyExists && only_case_differs(source, destination) {
            return std::fs::rename(source, destination).map_err(|e| format!("Could not rename document: {e}"));
        }
        return Err(format!("Could not rename document: {e}"));
    }
    if let Err(e) = std::fs::remove_file(source) {
        let _ = std::fs::remove_file(destination);
        return Err(format!("Could not rename document: {e}"));
    }
    Ok(())
}

/// Whether `destination` names `source` in the same directory spelled with different case, and
/// the directory holds no entry spelled exactly as `destination`.
#[cfg(not(target_arch = "wasm32"))]
fn only_case_differs(source: &std::path::Path, destination: &std::path::Path) -> bool {
    let (Some(dir), Some(from), Some(to)) = (source.parent(), source.file_name(), destination.file_name()) else {
        return false;
    };
    if destination.parent() != Some(dir) || from == to || from.to_string_lossy().to_lowercase() != to.to_string_lossy().to_lowercase() {
        return false;
    }
    let dir = if dir.as_os_str().is_empty() { std::path::Path::new(".") } else { dir };
    std::fs::read_dir(dir).is_ok_and(|entries| entries.filter_map(Result::ok).all(|entry| entry.file_name() != to))
}

/// The app's own file at `path` (the Normal template): `Ok(None)` when there is none, an error
/// for anything but a regular file of at most `limit` bytes. Not for paths a command was given:
/// those go through [`read_file`] and the automation read root.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_app_file(path: &std::path::Path, limit: u64) -> Result<Option<Vec<u8>>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
        Ok(_) => {}
    }
    read_regular_file_within(path, limit).map(Some).ok_or_else(|| format!("{}: not a readable file of at most {limit} bytes", path.display()))
}

/// Replace the app's own file at `path` with `bytes`, making its folder first; the old file is
/// replaced only once the new bytes are fully written.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write_app_file(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    safe_save::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Delete the app's own file at `path`; a missing one is not an error.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn remove_app_file(path: &std::path::Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
        _ => Ok(()),
    }
}

/// Write `bytes` to the file at `path`, inside the automation write root when there is one.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_file(path: &str, bytes: &[u8]) -> Result<(), String> {
    crate::file_access::check_write(path)?;
    // Like a document save: the old file is replaced only once the new bytes are fully written.
    safe_save::write(std::path::Path::new(path), bytes).map_err(|e| format!("{path}: {e}"))
}

#[cfg(target_arch = "wasm32")]
pub fn write_file(path: &str, _bytes: &[u8]) -> Result<(), String> {
    Err(format!("{path}: files are saved through the browser on the web"))
}

#[cfg(target_arch = "wasm32")]
pub fn open_path_with(path: &std::path::Path, _password: Option<&str>) -> Result<(Document, bool), String> {
    Err(format!("{}: files are opened through the browser on the web", path.display()))
}

#[cfg(target_arch = "wasm32")]
pub fn open_path_in(path: &std::path::Path, password: Option<&str>, _region: &lantern_word_geom::Region) -> Result<(Document, bool), String> {
    open_path_with(path, password)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn read_open_path(
    path: &std::path::Path, password: Option<&str>, region: &lantern_word_geom::Region, _allow_large: bool,
) -> Result<(Document, bool), CmdError> {
    open_path_in(path, password, region).map_err(CmdError::Failed)
}

pub fn save_path(path: &std::path::Path, doc: &Document) -> Result<(), String> {
    save_path_with(path, doc, None, &ExportOptions::default())
}

/// [`save_path`], encrypted with `password` as [`save_bytes_with`] does.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_path_with(path: &std::path::Path, doc: &Document, password: Option<&str>, opts: &ExportOptions) -> Result<(), String> {
    save_path_checked(path, doc, password, opts, None).map(|_| ())
}

/// [`save_path_with`], returning the written file's stamp; with `unchanged`, writing only over a
/// file that still has that stamp (see [`write_checked`]).
#[cfg(not(target_arch = "wasm32"))]
pub fn save_path_checked(
    path: &std::path::Path,
    doc: &Document,
    password: Option<&str>,
    opts: &ExportOptions,
    unchanged: Option<FileStamp>,
) -> Result<FileStamp, String> {
    save_path_coded(path, doc, password, opts, unchanged).map_err(|e| e.to_string())
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn save_path_coded(
    path: &std::path::Path, doc: &Document, password: Option<&str>, opts: &ExportOptions, unchanged: Option<FileStamp>,
) -> Result<FileStamp, CmdError> {
    save_generated_path(path, unchanged, || encode_save(&path.to_string_lossy(), doc, password, opts))
}

/// Write a PDF and report the non-metric substitutions used in that output.
pub(crate) fn save_pdf_with_font_notices(
    path: &std::path::Path,
    doc: &Document,
    opts: &ExportOptions,
    unchanged: Option<FileStamp>,
) -> Result<(FileStamp, Vec<(&'static str, String)>), CmdError> {
    let mut notices = Vec::new();
    let stamp = save_generated_path(path, unchanged, || pdf_bytes_with_font_notices(doc, opts, &mut notices).map_err(CmdError::Failed))?;
    Ok((stamp, notices))
}

pub(crate) fn pdf_bytes_with_font_notices(
    doc: &Document, opts: &ExportOptions, notices: &mut Vec<(&'static str, String)>,
) -> Result<Vec<u8>, String> {
    crate::io_ext::export_pdf(doc, opts, |layout| *notices = crate::cmd::font::output_metric_font_notices(&layout.pages))
}

#[cfg(not(target_arch = "wasm32"))]
fn save_generated_path(
    path: &std::path::Path,
    unchanged: Option<FileStamp>,
    generate: impl FnOnce() -> Result<Vec<u8>, CmdError>,
) -> Result<FileStamp, CmdError> {
    crate::file_access::check_write(&path.to_string_lossy()).map_err(CmdError::Failed)?;
    let bytes = generate()?;
    write_checked(path, &bytes, unchanged)
}

#[cfg(target_arch = "wasm32")]
fn save_generated_path(
    path: &std::path::Path,
    _unchanged: Option<FileStamp>,
    _generate: impl FnOnce() -> Result<Vec<u8>, CmdError>,
) -> Result<FileStamp, CmdError> {
    Err(CmdError::Failed(format!("{}: files are saved through the browser on the web", path.display())))
}

/// Saves a document to `path` with optional password and export options on web targets.
#[cfg(target_arch = "wasm32")]
pub fn save_path_with(path: &std::path::Path, _doc: &Document, _password: Option<&str>, _opts: &ExportOptions) -> Result<(), String> {
    Err(format!("{}: files are saved through the browser on the web", path.display()))
}

/// Write `text` to `path` as it is (a Markdown file's own text), as safely as [`save_path_with`].
#[cfg(not(target_arch = "wasm32"))]
pub fn save_text_path(path: &std::path::Path, text: &str) -> Result<(), String> {
    save_text_path_checked(path, text, None).map(|_| ())
}

/// [`save_text_path`], returning the written file's stamp; with `unchanged`, writing only over a
/// file that still has that stamp (see [`write_checked`]).
#[cfg(not(target_arch = "wasm32"))]
pub fn save_text_path_checked(path: &std::path::Path, text: &str, unchanged: Option<FileStamp>) -> Result<FileStamp, String> {
    crate::file_access::check_write(&path.to_string_lossy())?;
    write_checked(path, text.as_bytes(), unchanged).map_err(|e| e.to_string())
}

/// Write `text` to `path` as it is (a Markdown file's own text), as safely as [`save_path_with`].
#[cfg(target_arch = "wasm32")]
pub fn save_text_path(path: &std::path::Path, _text: &str) -> Result<(), String> {
    Err(format!("{}: files are saved through the browser on the web", path.display()))
}

#[cfg(target_arch = "wasm32")]
pub fn save_text_path_checked(path: &std::path::Path, _text: &str, _unchanged: Option<FileStamp>) -> Result<FileStamp, String> {
    Err(format!("{}: files are saved through the browser on the web", path.display()))
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn save_path_coded(
    path: &std::path::Path, doc: &Document, password: Option<&str>, opts: &ExportOptions, unchanged: Option<FileStamp>,
) -> Result<FileStamp, CmdError> {
    save_path_checked(path, doc, password, opts, unchanged).map_err(CmdError::Failed)
}

#[cfg(target_arch = "wasm32")]
pub fn save_path_checked(
    path: &std::path::Path,
    _doc: &Document,
    _password: Option<&str>,
    _opts: &ExportOptions,
    _unchanged: Option<FileStamp>,
) -> Result<FileStamp, String> {
    Err(format!("{}: files are saved through the browser on the web", path.display()))
}

/// Decode text bytes: UTF-8 (with or without BOM), UTF-16 LE/BE (BOM or sniffed), else the
/// legacy encoding they look like — GBK, Big5, Shift_JIS, Windows-1252… (see
/// [`lantern_word_formats::txt::decode`]).
pub fn decode_text(b: &[u8]) -> String {
    lantern_word_formats::txt::decode(b)
}
