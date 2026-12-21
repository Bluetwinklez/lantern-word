// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Desktop client for an explicitly supplied JSON translation endpoint.

use std::sync::mpsc::{Receiver, TryRecvError, channel};

use lantern::ui::buttons::Button;
use lantern::ui::choice::Checkbox;
use lantern::ui::contract::{Bind, Props as _, Show};
use lantern::ui::display::Text;
use lantern::ui::text::TextField;
use serde::Deserialize;
use serde_json::json;
use ureq::http::Uri;

const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
enum Failure {
    Address,
    Language,
    Service,
}

impl Failure {
    fn message(self) -> &'static str {
        match self {
            Self::Address => tl!("Enter the full HTTPS translation endpoint URL, without credentials or a query."),
            Self::Language => tl!("Enter a language code such as fr or pt-BR."),
            Self::Service => tl!("The translation service did not return a usable response."),
        }
    }
}

fn request_body(source: &str, target: &str) -> String {
    json!({"q": source, "source": "auto", "target": target, "format": "text"}).to_string()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Translation {
    translated_text: String,
}

fn translate(uri: Uri, source: &str, target: &str) -> Result<String, Failure> {
    let agent = crate::https::direct_agent();
    let body = request_body(source, target);
    let mut response = agent
        .post(uri)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .send(body.as_bytes())
        .map_err(|_| Failure::Service)?;
    if !response.status().is_success() {
        return Err(Failure::Service);
    }
    let bytes = response.body_mut().with_config().limit(MAX_RESPONSE_BYTES).read_to_vec().map_err(|_| Failure::Service)?;
    serde_json::from_slice::<Translation>(&bytes).map(|out| out.translated_text).map_err(|_| Failure::Service)
}

#[derive(Default)]
pub(crate) struct Endpoint {
    enabled: bool,
    url: String,
    language: String,
    pending: Option<Receiver<Result<String, Failure>>>,
    error: Option<Failure>,
}

pub(crate) enum PreviewUpdate {
    Clear,
    Translated(String),
}

impl Endpoint {
    pub(crate) fn choose(&mut self, ui: &mut egui::Ui) -> (bool, bool) {
        let before = self.enabled;
        Checkbox::new(Bind::bound(&mut self.enabled)).label(tl!("Enable network translation for this pane")).enabled(self.pending.is_none()).show(ui);
        (self.enabled, self.enabled != before)
    }

    fn poll(&mut self) -> Option<String> {
        let rx = self.pending.as_ref()?;
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(Failure::Service),
        };
        self.pending = None;
        match result {
            Ok(translated) => Some(translated),
            Err(error) => {
                self.error = Some(error);
                None
            }
        }
    }

    fn start(&mut self, ctx: egui::Context, source: &str) -> Result<(), Failure> {
        if !self.enabled || self.pending.is_some() || source.trim().is_empty() || source.len() > MAX_SOURCE_BYTES {
            return Err(Failure::Service);
        }
        let uri = crate::https::destination(&self.url).filter(|uri| uri.path() != "/").ok_or(Failure::Address)?;
        crate::https::warn_if_private(&uri);
        let language = self.language.trim();
        if language.is_empty() || !language.split('-').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric())) {
            return Err(Failure::Language);
        }
        let (source, language) = (source.to_owned(), language.to_owned());
        let (tx, rx) = channel();
        let viewport = ctx.viewport_id();
        std::thread::Builder::new()
            .name("lantern-word-translate".into())
            .spawn(move || {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| translate(uri, &source, &language))).unwrap_or(Err(Failure::Service));
                let _ = tx.send(result);
                ctx.request_repaint_of(viewport);
            })
            .map_err(|_| Failure::Service)?;
        self.pending = Some(rx);
        self.error = None;
        Ok(())
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui, source: &str) -> Option<PreviewUpdate> {
        let result = self.poll().map(PreviewUpdate::Translated);
        if self.pending.is_some() {
            Text::new(tl!("Waiting for the translation service…")).show(ui);
            return None;
        }
        Text::new(tl!("Sending text shares the selected range or document body with the server at this URL.")).show(ui);
        let address = TextField::new(tl!("HTTPS translation endpoint URL"), Bind::bound(&mut self.url)).limit(4096).show(ui);
        let language = TextField::new(tl!("Target language code"), Bind::bound(&mut self.language)).limit(35).show(ui);
        if source.len() > MAX_SOURCE_BYTES {
            Text::new(tl!("This text is too large for a single request. Select a smaller range.")).show(ui);
        } else if Button::new(tl!("Send text for translation")).show(ui).clicked() {
            let start = self.start(ui.ctx().clone(), source);
            self.error = start.err();
            return Some(PreviewUpdate::Clear);
        }
        if let Some(error) = self.error {
            Text::new(error.message()).show(ui);
        }
        if !address.events.is_empty() || !language.events.is_empty() { Some(PreviewUpdate::Clear) } else { result }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Endpoint, Translation, request_body};

    #[test]
    fn endpoint_is_off_by_default_and_payload_contains_only_plain_text_and_language() {
        let mut endpoint = Endpoint { url: "https://translations.example.test/translate".into(), language: "fr".into(), ..Endpoint::default() };
        assert!(!endpoint.enabled);
        assert!(endpoint.start(egui::Context::default(), "Hello").is_err());
        assert!(endpoint.pending.is_none());
        let body: Value = serde_json::from_str(&request_body("Hello\n世界", "fr")).unwrap();
        assert_eq!(body, json!({"q": "Hello\n世界", "target": "fr", "source": "auto", "format": "text"}));
        let translation: Translation = serde_json::from_value(json!({"translatedText": "Bonjour"})).unwrap();
        assert_eq!(translation.translated_text, "Bonjour");
    }
}
