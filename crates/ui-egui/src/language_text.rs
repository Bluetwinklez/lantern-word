// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use lantern::ui::buttons::Button;
use lantern::ui::contract::{Bind, Props as _, Show};
use lantern::ui::display::Text;
use lantern::ui::text::TextField;
use lantern_word_engine::Session;
use lantern_word_engine::language_text::{Mode, Preview, SuppliedText, Target};
use serde_json::Value;

use crate::WordApp;

pub(crate) struct TextPane {
    mode: Mode,
    target: Target,
    source: String,
    supplied: String,
    language: String,
    preview: Option<Preview>,
    empty_result: bool,
    #[cfg(not(target_arch = "wasm32"))]
    endpoint: crate::translation_endpoint::Endpoint,
}

impl TextPane {
    fn new(session: &Session, mode: Mode) -> Self {
        let target = Target::capture(session, mode);
        let source = target.source(session);
        Self {
            mode,
            target,
            source,
            supplied: String::new(),
            language: String::new(),
            preview: None,
            empty_result: false,
            #[cfg(not(target_arch = "wasm32"))]
            endpoint: Default::default(),
        }
    }

    fn input(&mut self, app: &WordApp, ui: &mut egui::Ui) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.mode != Mode::Dictation {
            use crate::translation_endpoint::PreviewUpdate;
            let (network, changed) = self.endpoint.choose(ui);
            if changed {
                self.preview = None;
                self.empty_result = false;
            }
            if network {
                match self.endpoint.show(ui, &self.source) {
                    Some(PreviewUpdate::Clear) => {
                        self.preview = None;
                        self.empty_result = false;
                    }
                    Some(PreviewUpdate::Translated(translated)) => {
                        self.preview = self.target.clone().translation(&SuppliedText(&translated), &self.source, "");
                        self.empty_result = self.preview.is_none();
                    }
                    None => {}
                }
                return;
            }
        }
        let generated = match self.mode {
            Mode::Dictation => app.services.dictation.is_some(),
            _ => app.services.translation.is_some(),
        };
        let label = if self.mode == Mode::Dictation { tl!("Transcript") } else { tl!("Translated text") };
        let (ready, changed) = if generated && self.mode == Mode::Dictation {
            (true, false)
        } else if generated {
            let field = TextField::new(tl!("Target language code"), Bind::bound(&mut self.language)).limit(35).show(ui);
            (!self.language.trim().is_empty(), !field.events.is_empty())
        } else {
            let field = TextField::new(label, Bind::bound(&mut self.supplied)).lines(4).max_lines(8).limit(None).show(ui);
            (!self.supplied.trim().is_empty(), !field.events.is_empty())
        };
        if changed {
            self.preview = None;
            self.empty_result = false;
        }
        if Button::new(tl!("Preview text")).enabled(ready).show(ui).clicked() {
            let manual = SuppliedText(&self.supplied);
            let target = self.target.clone();
            self.preview = match self.mode {
                Mode::Dictation => target.dictation(app.services.dictation.as_deref().unwrap_or(&manual)),
                _ => target.translation(app.services.translation.as_deref().unwrap_or(&manual), &self.source, self.language.trim()),
            };
            self.empty_result = self.preview.is_none();
        }
    }
}

pub(crate) fn open(app: &mut WordApp, request: &Value) {
    let mode = match request.get("tool").and_then(Value::as_str) {
        Some("dictate") => Mode::Dictation,
        Some("translate") if app.session.sel.is_collapsed() => Mode::Document,
        Some("translate") => Mode::Selection,
        _ => return,
    };
    app.language_text = Some(TextPane::new(&app.session, mode));
}

fn translation_source(pane: &mut TextPane, app: &WordApp, ui: &mut egui::Ui) {
    if Button::new(tl!("Use selection")).enabled(!app.session.sel.is_collapsed()).show(ui).clicked() {
        *pane = TextPane::new(&app.session, Mode::Selection);
    }
    if Button::new(tl!("Use document body")).show(ui).clicked() {
        *pane = TextPane::new(&app.session, Mode::Document);
    }
    Text::new(if pane.mode == Mode::Selection { tl!("Selected text") } else { tl!("Document body text") }).show(ui);
    if pane.source.trim().is_empty() {
        Text::new(tl!("There is no text in this range.")).show(ui);
    } else if Button::new(tl!("Copy source text")).show(ui).clicked() {
        ui.ctx().copy_text(pane.source.clone());
    }
}

pub(crate) fn show(app: &mut WordApp, ui: &mut egui::Ui) {
    let Some(mut pane) = app.language_text.take() else { return };
    if !app.session.prefs.text_tools_enabled {
        return;
    }
    if pane.mode == Mode::Dictation {
        Text::new(tl!("Dictate")).show(ui);
        if Button::new(tl!("Use current caret")).enabled(app.session.sel.is_collapsed()).show(ui).clicked() {
            pane = TextPane::new(&app.session, Mode::Dictation);
        }
    } else {
        Text::new(tl!("Translate")).show(ui);
        translation_source(&mut pane, app, ui);
    }
    if !pane.target.is_current(&app.session) {
        Text::new(tl!("The document or selection changed. Choose the text or caret again.")).show(ui);
    } else if pane.mode == Mode::Dictation || !pane.source.trim().is_empty() {
        pane.input(app, ui);
        if apply_preview(&pane, app, ui) {
            return;
        }
    }
    app.language_text = Some(pane);
}

/// Returns true when the preview was applied and the pane can close.
fn apply_preview(pane: &TextPane, app: &mut WordApp, ui: &mut egui::Ui) -> bool {
    if pane.empty_result {
        Text::new(tl!("No usable text was returned.")).show(ui);
    }
    let Some(preview) = &pane.preview else { return false };
    Text::new(tl!("Text preview")).show(ui);
    ui.label(&preview.text);
    if Button::new(tl!("Copy preview text")).show(ui).clicked() {
        ui.ctx().copy_text(preview.text.clone());
    }
    let Some(params) = preview.paste_params(&app.session) else {
        if pane.mode != Mode::Document {
            Text::new(tl!("To apply text here, use an editable caret or a plain selection within one paragraph.")).show(ui);
        }
        return false;
    };
    let action = if pane.mode == Mode::Dictation { tl!("Insert transcript") } else { tl!("Replace selection with translation") };
    if Button::new(action).show(ui).clicked() {
        match app.run("edit.pasteText", params) {
            Ok(_) => return true,
            Err(e) => app.status(tl!(&e).to_string()),
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use lantern_word_doc::Document;
    use lantern_word_engine::Session;
    use serde_json::json;

    use crate::{WordApp, panes};

    #[test]
    fn ribbon_commands_open_setup_until_the_tools_are_enabled() {
        for command in ["tools.dictate", "review.translate"] {
            let mut app = WordApp::new(Session::new(Document::from_text("Hello")), Default::default());
            assert!(!app.session.prefs.text_tools_enabled);
            app.run(command, json!({})).unwrap();
            assert!(app.ui.backstage);
            assert_eq!(app.ui.options_pane, "textTools");
            assert!(!panes::open(&app).contains(&panes::Pane::LanguageText));

            app.run("file.options", json!({"textToolsEnabled": true})).unwrap();
            app.run("ui.backstage", json!({"value": false})).unwrap();
            app.run(command, json!({})).unwrap();
            assert!(panes::open(&app).contains(&panes::Pane::LanguageText));
            assert!(app.prefs().editing.text_tools_enabled);
        }
    }
}
