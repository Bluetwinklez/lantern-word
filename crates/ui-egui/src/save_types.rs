// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! The file types Save As offers, in the order the dialog lists them.

use lantern::host::FileFilter;
use lantern_word_engine::io::NATIVE_EXT;

/// The extensions Save As offers: every format the engine saves, with the suggested name's own
/// format first. A picker makes a filter's first extension the dialog's default, which the
/// panels append to a file name typed without one; with no filter at all the name came back bare
/// and the save failed, since the format is chosen by extension (#689).
fn save_exts(name: &str) -> Vec<String> {
    let suggested = std::path::Path::new(name)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .map(str::to_ascii_lowercase)
        // A .markdown file is under Markdown's one entry in the list.
        .map(|e| if e == "markdown" { "md".to_string() } else { e })
        .filter(|e| lantern_word_engine::io::SAVE_EXTS.contains(&e.as_str()))
        .unwrap_or_else(|| NATIVE_EXT.to_string());
    let mut exts: Vec<String> = Vec::with_capacity(lantern_word_engine::io::SAVE_EXTS.len());
    exts.push(suggested.clone());
    exts.extend(lantern_word_engine::io::SAVE_EXTS.iter().filter(|e| **e != suggested).map(|e| (*e).to_string()));
    exts
}

/// The "Save as type" list (#1399): one named entry per format, the suggested one first (see
/// [`save_exts`] for why the order matters). Markdown's entry also takes `.markdown`.
pub fn save_filters(name: &str) -> Vec<FileFilter> {
    save_exts(name)
        .into_iter()
        .map(|e| {
            let label = format_label(&e);
            if e == "md" { FileFilter::new(label, &["md", "markdown"]) } else { FileFilter::new(label, &[e.as_str()]) }
        })
        .collect()
}

/// The picker label includes the extension so translators can place the suffix.
fn format_label(ext: &str) -> String {
    let label = match ext {
        NATIVE_EXT => tl!("Lantern Word document (*.lword)"),
        "docx" => tl!("Office Open XML Document (*.docx)"),
        "docm" => tl!("Office Open XML Macro-Enabled Document (*.docm)"),
        "dotx" => tl!("Office Open XML Template (*.dotx)"),
        "dotm" => tl!("Office Open XML Macro-Enabled Template (*.dotm)"),
        "pdf" => tl!("PDF (*.pdf)"),
        "txt" => tl!("Plain Text (*.txt)"),
        "md" => tl!("Markdown (*.md)"),
        "html" => tl!("Web Page (*.html)"),
        "epub" => tl!("EPUB (*.epub)"),
        "rtf" => tl!("Rich Text Format (*.rtf)"),
        "odt" => tl!("OpenDocument Text (*.odt)"),
        "ott" => tl!("OpenDocument Text Template (*.ott)"),
        "fodt" => tl!("Flat OpenDocument Text (*.fodt)"),
        "tex" => tl!("LaTeX (*.tex)"),
        "png" => tl!("PNG Image (*.png)"),
        "xml" => tl!("XML (*.xml)"),
        other => return format!("{} (*.{other})", other.to_ascii_uppercase()),
    };
    label.to_string()
}

#[cfg(test)]
mod tests {
    use super::{format_label, save_filters};

    #[test]
    fn every_save_type_has_a_catalog_key() {
        use crate::i18n::{Lang, apply_language, current};

        let catalog = include_str!("../locales/en/lantern-word.tsv");
        let keys: Vec<_> = catalog
            .lines()
            .filter_map(|row| {
                let (context, rest) = row.split_once('\t')?;
                let (source, translation) = rest.split_once('\t')?;
                (context.is_empty() && !translation.is_empty()).then_some(source)
            })
            .collect();
        let labels = || {
            lantern_word_engine::io::SAVE_EXTS
                .iter()
                .map(|ext| format_label(ext))
                .chain(crate::print_page::export_formats_list().into_iter().map(|(label, _)| label.to_string()))
                .collect::<Vec<_>>()
        };
        let previous = current();
        apply_language(Lang::EN);
        let english = labels();
        apply_language(Lang::PSEUDO);
        let pseudo = labels();
        apply_language(previous);

        for (key, shown) in english.iter().zip(&pseudo) {
            assert!(keys.contains(&key.as_str()), "missing save type key: {key}");
            assert_ne!(shown, key, "save type bypasses translation: {key}");
        }
    }

    /// #1399, #689: the type list has one entry per format, the suggested name's own format first
    /// (a name typed without an extension then gets it), every savable extension exactly once.
    #[test]
    fn save_dialog_lists_one_named_type_per_format() {
        let filters = save_filters("report.odt");
        assert_eq!(filters.len(), lantern_word_engine::io::SAVE_EXTS.len());
        assert_eq!(filters[0].extensions, vec!["odt".to_string()], "the suggested format is first");
        let all: Vec<&String> = filters.iter().flat_map(|f| &f.extensions).collect();
        for e in lantern_word_engine::io::SAVE_EXTS {
            assert_eq!(all.iter().filter(|x| x.as_str() == *e).count(), 1, "{e}");
        }
        // A .markdown name is Markdown's own entry, first, and nothing lists the extension twice.
        let markdown = save_filters("notes.markdown");
        assert_eq!(markdown[0].extensions.first().map(String::as_str), Some("md"));
        assert!(markdown[0].extensions.iter().any(|e| e == "markdown"));
        let every: Vec<&String> = markdown.iter().flat_map(|f| &f.extensions).collect();
        assert_eq!(every.iter().filter(|x| x.as_str() == "markdown").count(), 1);
        // Unknown and legacy native names suggest the Lantern extension.
        for name in ["no extension", "mystery.rtf2", "old.wcraft.json", "old.json"] {
            assert_eq!(save_filters(name)[0].extensions, vec!["lword".to_string()]);
        }
    }
}
