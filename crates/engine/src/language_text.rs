// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Offline provider interfaces for the Dictate and Translate panes.

use crate::{Selection, Session};
use lantern_word_doc::StoryRef;

/// Returns a prepared transcript. Implementations must return promptly and do no network I/O.
pub trait DictationProvider {
    fn transcript(&self) -> Option<String>;
}

/// Looks up translated text locally. Implementations must return promptly and do no network I/O.
pub trait TranslationProvider {
    fn translate(&self, source: &str, target_language: &str) -> Option<String>;
}

/// The application can always work with text supplied explicitly by the user.
pub struct SuppliedText<'a>(pub &'a str);

impl DictationProvider for SuppliedText<'_> {
    fn transcript(&self) -> Option<String> {
        Some(self.0.to_owned())
    }
}

impl TranslationProvider for SuppliedText<'_> {
    fn translate(&self, _: &str, _: &str) -> Option<String> {
        Some(self.0.to_owned())
    }
}

/// One preview and the document state it refers to. The preview never edits the session.
pub struct Preview {
    pub text: String,
    target: Target,
}

#[derive(Clone)]
pub struct Target {
    document: u64,
    revision: u64,
    selection: Selection,
    mode: Mode,
    column_selection: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Dictation,
    Selection,
    Document,
}

impl Target {
    pub fn capture(session: &Session, mode: Mode) -> Self {
        let column_selection = session.column.as_ref().is_some_and(|block| block.sel == session.sel);
        Self { document: session.document_id(), revision: session.rev(), selection: session.sel.clone(), mode, column_selection }
    }

    pub fn is_current(&self, session: &Session) -> bool {
        self.document == session.document_id() && self.revision == session.rev() && (self.mode == Mode::Document || self.selection == session.sel)
    }

    pub fn source(&self, session: &Session) -> String {
        if !self.is_current(session) {
            return String::new();
        }
        match self.mode {
            Mode::Dictation => String::new(),
            Mode::Selection => session.selected_text(),
            Mode::Document => session.doc.plain_text(StoryRef::Body),
        }
    }

    pub fn dictation(self, provider: &dyn DictationProvider) -> Option<Preview> {
        self.preview(provider.transcript()?)
    }

    pub fn translation(self, provider: &dyn TranslationProvider, source: &str, language: &str) -> Option<Preview> {
        self.preview(provider.translate(source, language)?)
    }

    fn preview(self, text: String) -> Option<Preview> {
        let valid = !text.trim().is_empty() && !text.contains(['\0', lantern_word_doc::para::OBJ]);
        valid.then_some(Preview { text, target: self })
    }
}

impl Preview {
    /// Replace only a plain selection within one paragraph, or insert at a caret.
    /// Rich ranges (including inline objects and column selections) can be previewed and copied.
    pub fn can_apply(&self, session: &Session) -> bool {
        if !session.prefs.text_tools_enabled
            || !self.target.is_current(session)
            || self.target.column_selection
            || session.math.is_some()
            || session.column.as_ref().is_some_and(|block| block.sel == session.sel)
            || session.why_disabled("edit.pasteText").is_some()
        {
            return false;
        }
        match self.target.mode {
            Mode::Dictation => session.sel.is_collapsed(),
            Mode::Selection => {
                let (start, end) = session.sel.ordered();
                start.story == end.story
                    && start.path == end.path
                    && session
                        .doc
                        .para_at(&start)
                        .and_then(|para| para.text.get(start.off..end.off))
                        .is_some_and(|text| !text.is_empty() && !text.contains(lantern_word_doc::para::OBJ))
            }
            Mode::Document => false,
        }
    }

    pub fn paste_params(&self, session: &Session) -> Option<serde_json::Value> {
        self.can_apply(session).then(|| serde_json::json!({"text": self.text}))
    }
}

#[cfg(test)]
mod tests {
    use super::{DictationProvider, Mode, SuppliedText, Target, TranslationProvider};
    use crate::{Selection, Session};
    use lantern_word_doc::{Document, Pos, StoryRef};
    use serde_json::json;

    struct Mock;

    impl DictationProvider for Mock {
        fn transcript(&self) -> Option<String> {
            Some("each ".into())
        }
    }

    impl TranslationProvider for Mock {
        fn translate(&self, source: &str, target_language: &str) -> Option<String> {
            (source == "world" && target_language == "fr").then(|| "monde".into())
        }
    }

    #[test]
    fn translation_replaces_the_original_selection_in_one_undo_step() {
        let mut s = Session::new(Document::from_text("Hello world!"));
        s.sel = Selection { anchor: Pos::body(0, 11), focus: Pos::body(0, 6) };
        let target = Target::capture(&s, Mode::Selection);
        let source = target.source(&s);
        let preview = target.translation(&Mock, &source, "fr").unwrap();
        assert_eq!(s.doc.plain_text(StoryRef::Body), "Hello world!");
        assert!(preview.paste_params(&s).is_none());
        s.run("file.options", &json!({"textToolsEnabled": true, "typingReplacesSelection": false})).unwrap();
        let params = preview.paste_params(&s).unwrap();
        s.run("edit.pasteText", &params).unwrap();
        assert_eq!(s.doc.plain_text(StoryRef::Body), "Hello monde!");
        assert!(preview.paste_params(&s).is_none());
        s.run("edit.undo", &json!({})).unwrap();
        assert_eq!(s.doc.plain_text(StoryRef::Body), "Hello world!");
    }

    #[test]
    fn dictation_inserts_at_the_captured_caret_and_rejects_a_stale_target() {
        let mut s = Session::new(Document::from_text("Hello world!"));
        s.prefs.text_tools_enabled = true;
        s.sel = Selection::caret(Pos::body(0, 6));
        let target = Target::capture(&s, Mode::Dictation);
        let preview = target.dictation(&Mock).unwrap();
        s.sel = Selection::caret(Pos::body(0, 0));
        assert!(preview.paste_params(&s).is_none());
        s.sel = Selection::caret(Pos::body(0, 6));
        let params = preview.paste_params(&s).unwrap();
        s.run("edit.pasteText", &params).unwrap();
        assert_eq!(s.doc.plain_text(StoryRef::Body), "Hello each world!");
    }

    #[test]
    fn document_preview_cannot_replace_the_body() {
        let mut s = Session::new(Document::from_text("One\nTwo"));
        s.prefs.text_tools_enabled = true;
        let target = Target::capture(&s, Mode::Document);
        assert_eq!(target.source(&s), "One\nTwo");
        let preview = target.translation(&SuppliedText("Un\nDeux"), "One\nTwo", "fr").unwrap();
        assert_eq!(preview.text, "Un\nDeux");
        assert!(preview.paste_params(&s).is_none());
    }
}
