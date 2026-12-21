// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Explicit desktop uploads. A receipt can only authorize an update to the same URL
//! for the same open document. Every other upload tries to create a new resource.

use std::sync::mpsc::{Receiver, TryRecvError, channel};

use base64::Engine as _;
use lantern::ui::buttons::Button;
use lantern::ui::choice::Checkbox;
use lantern::ui::contract::{Bind, Props as _, Show};
use lantern::ui::display::Text;
use lantern::ui::text::TextField;
use lantern_word_engine::Password;
use lantern_word_engine::cmd::file::DocxCopy;
use ureq::http::{HeaderName, HeaderValue, StatusCode, Uri, header};

use crate::WordApp;

#[derive(PartialEq, Eq)]
struct Target {
    document: u64,
    uri: Uri,
}

struct Receipt {
    target: Target,
    tag: Option<HeaderValue>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Offline,
    Address,
    Credentials,
    Copy,
    Start,
    Conflict,
    Refused,
    Uncertain,
}

impl Failure {
    fn message(self) -> &'static str {
        match self {
            Self::Offline => tl!("Allow network access for this upload first."),
            Self::Address => tl!("Enter a full HTTPS URL ending in .docx, without credentials or a query."),
            Self::Credentials => tl!("Enter a valid username and password, or leave both blank."),
            Self::Copy => tl!("Could not prepare a DOCX copy of the current document."),
            Self::Start => tl!("Could not start the WebDAV upload."),
            Self::Conflict => tl!("The remote file already exists or has changed. Choose a new URL for this copy."),
            Self::Refused => tl!("The WebDAV server rejected the upload. Check the URL, credentials and server permissions."),
            Self::Uncertain => tl!("The upload could not be confirmed. Check the destination before trying again."),
        }
    }
}

fn destination(text: &str) -> Result<Uri, Failure> {
    crate::https::destination(text)
        .filter(|uri| uri.path().rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("docx")))
        .ok_or(Failure::Address)
}

fn credentials(user: &str, password: &Password) -> Result<Option<HeaderValue>, Failure> {
    if user.is_empty() && password.is_empty() {
        return Ok(None);
    }
    if user.is_empty() || password.is_empty() || user.contains(':') || user.chars().any(char::is_control) {
        return Err(Failure::Credentials);
    }
    let raw = Password::new(&format!("{user}:{}", password.as_str()));
    let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_str());
    let mut value = HeaderValue::from_str(&format!("Basic {encoded}")).map_err(|_| Failure::Credentials)?;
    value.set_sensitive(true);
    Ok(Some(value))
}

fn strong_etag(tag: &HeaderValue) -> bool {
    let bytes = tag.as_bytes();
    matches!(bytes, [b'"', value @ .., b'"'] if value.iter().all(|&b| b == b'!' || (b'#'..=b'~').contains(&b) || b >= 0x80))
}

type Condition = (HeaderName, HeaderValue);

trait Put {
    fn put(&self, uri: &Uri, condition: Condition, bytes: &[u8]) -> Result<(StatusCode, Option<HeaderValue>), Failure>;
}

struct HttpsPut(Option<HeaderValue>);

impl Put for HttpsPut {
    fn put(&self, uri: &Uri, (key, value): Condition, bytes: &[u8]) -> Result<(StatusCode, Option<HeaderValue>), Failure> {
        let agent = crate::https::direct_agent();
        let mut request = agent
            .put(uri.clone())
            .header(key, value)
            .header(header::CONTENT_TYPE, "application/vnd.openxmlformats-officedocument.wordprocessingml.document");
        if let Some(auth) = &self.0 {
            request = request.header(header::AUTHORIZATION, auth.clone());
        }
        let response = request.send(bytes).map_err(|_| Failure::Uncertain)?;
        let all = response.headers().get_all(header::ETAG);
        let mut tags = all.iter();
        let tag = tags.next().filter(|tag| strong_etag(tag) && tags.next().is_none()).cloned();
        Ok((response.status(), tag))
    }
}

fn upload(transport: Option<&dyn Put>, target: Target, tag: Option<HeaderValue>, bytes: &[u8]) -> Result<Receipt, Failure> {
    let transport = transport.ok_or(Failure::Offline)?;
    let condition = tag.filter(strong_etag).map_or_else(|| (header::IF_NONE_MATCH, HeaderValue::from_static("*")), |tag| (header::IF_MATCH, tag));
    let (status, tag) = transport.put(&target.uri, condition, bytes)?;
    match status {
        StatusCode::OK | StatusCode::CREATED | StatusCode::NO_CONTENT => Ok(Receipt { target, tag: tag.filter(strong_etag) }),
        StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT => Err(Failure::Conflict),
        _ if status.is_client_error() || status.is_redirection() => Err(Failure::Refused),
        _ => Err(Failure::Uncertain),
    }
}

#[derive(Default)]
pub(crate) struct WebDav {
    url: String,
    username: String,
    password: Password,
    consent: bool,
    draft_document: Option<u64>,
    receipt: Option<Receipt>,
    pending: Option<Receiver<Result<Receipt, Failure>>>,
    feedback: Option<Result<bool, Failure>>,
}

impl WebDav {
    fn poll(&mut self) {
        let Some(rx) = &self.pending else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(Failure::Uncertain),
        };
        self.pending = None;
        self.feedback = Some(result.map(|receipt| {
            let can_update = receipt.tag.is_some();
            self.receipt = Some(receipt);
            can_update
        }));
    }

    fn start(&mut self, ctx: egui::Context, session: &lantern_word_engine::Session) -> Result<(), Failure> {
        if self.pending.is_some() {
            return Err(Failure::Start);
        }
        if !std::mem::take(&mut self.consent) {
            return Err(Failure::Offline);
        }
        let target = Target { document: session.document_id(), uri: destination(&self.url)? };
        crate::https::warn_if_private(&target.uri);
        let tag = self.receipt.as_ref().filter(|receipt| receipt.target == target).and_then(|receipt| receipt.tag.clone());
        let password = std::mem::take(&mut self.password);
        let auth = credentials(&self.username, &password)?;
        let snapshot = DocxCopy::snapshot(session).ok_or(Failure::Copy)?;
        let (tx, rx) = channel();
        let viewport = ctx.viewport_id();
        std::thread::Builder::new()
            .name("lantern-word-webdav".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    snapshot.bytes().map_err(|_| Failure::Copy).and_then(|bytes| upload(Some(&HttpsPut(auth)), target, tag, &bytes))
                }))
                .unwrap_or(Err(Failure::Uncertain));
                let _ = tx.send(result);
                ctx.request_repaint_of(viewport);
            })
            .map_err(|_| Failure::Start)?;
        self.feedback = None;
        self.pending = Some(rx);
        Ok(())
    }
}

pub(crate) fn page(app: &mut WordApp, ui: &mut egui::Ui) -> bool {
    let has_document = app.has_document();
    let title = has_document.then(|| app.title_stem());
    let editing_comments = crate::panes::has_comment_drafts(app);
    let state = &mut app.webdav;
    state.poll();
    let document = app.session.document_id();
    if state.draft_document != Some(document) {
        state.draft_document = Some(document);
        state.password = Password::default();
        state.consent = false;
    }
    Text::new(tl!("Upload a DOCX copy to your WebDAV server. Each upload needs network permission. Local Save and AutoSave are separate.")).show(ui);
    let Some(title) = title else {
        Text::new(tl!("Open or create a document before uploading.")).show(ui);
        return false;
    };
    if state.pending.is_some() {
        Text::new(tl!("Uploading the document copy…")).show(ui);
        return false;
    }
    Text::new(crate::i18n::fmt(tl!("Document to upload: {name}"), &[("name", &title)])).show(ui);
    if editing_comments {
        Text::new(tl!("Finish editing comments before uploading the document.")).show(ui);
    }
    fields(state, ui);
    if Button::new(tl!("Upload DOCX copy")).enabled(state.consent && !editing_comments).show(ui).clicked()
        && let Err(error) = state.start(ui.ctx().clone(), &app.session)
    {
        state.feedback = Some(Err(error));
    }
    if let Some(result) = state.feedback {
        let message = match result {
            Ok(true) => tl!("The copy was uploaded. Further uploads to this URL check the server version."),
            Ok(false) => tl!("The copy was uploaded. The server supplied no strong version tag, so another upload requires a new URL."),
            Err(error) => error.message(),
        };
        Text::new(message).show(ui);
    }
    false
}

fn fields(state: &mut WebDav, ui: &mut egui::Ui) {
    let address = TextField::new(tl!("WebDAV document URL"), Bind::bound(&mut state.url)).limit(4096).show(ui);
    if !address.events.is_empty() {
        state.consent = false;
        state.password = Password::default();
        state.feedback = None;
    }
    TextField::new(tl!("WebDAV username"), Bind::bound(&mut state.username)).limit(512).show(ui);
    let label = ui.label(tl!("WebDAV password"));
    ui.add(egui::TextEdit::singleline(state.password.as_mut_string()).password(true).char_limit(1024)).labelled_by(label.id);
    Checkbox::new(Bind::bound(&mut state.consent)).label(tl!("Allow this upload over the network")).show(ui);
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::{Condition, Failure, Put, Target, WebDav, destination, upload};
    use ureq::http::{HeaderValue, StatusCode, Uri, header};

    struct Server {
        content: RefCell<Option<Vec<u8>>>,
        tag: RefCell<HeaderValue>,
    }

    impl Put for Server {
        fn put(&self, _: &Uri, (name, value): Condition, bytes: &[u8]) -> Result<(StatusCode, Option<HeaderValue>), Failure> {
            let mut content = self.content.borrow_mut();
            let mut tag = self.tag.borrow_mut();
            let status = if name == header::IF_NONE_MATCH && value == "*" && content.is_none() {
                StatusCode::CREATED
            } else if name == header::IF_MATCH && value == *tag && content.is_some() {
                StatusCode::NO_CONTENT
            } else {
                return Ok((StatusCode::PRECONDITION_FAILED, None));
            };
            *content = Some(bytes.to_vec());
            *tag = HeaderValue::from_static("\"saved\"");
            Ok((status, Some(tag.clone())))
        }
    }

    fn target() -> Target {
        Target { document: 1, uri: destination("https://docs.example.test/drafts/Letter.docx").unwrap() }
    }

    #[test]
    fn default_is_offline_and_existing_files_require_a_matching_strong_tag() {
        assert!(!WebDav::default().consent);
        let server = Server { content: RefCell::new(None), tag: RefCell::new(HeaderValue::from_static("\"empty\"")) };
        assert!(matches!(upload(None, target(), None, b"first"), Err(Failure::Offline)));
        assert!(server.content.borrow().is_none());

        let receipt = upload(Some(&server), target(), None, b"first").unwrap();
        assert!(matches!(upload(Some(&server), target(), None, b"replacement"), Err(Failure::Conflict)));
        let weak = HeaderValue::from_static("W/\"saved\"");
        assert!(matches!(upload(Some(&server), target(), Some(weak), b"replacement"), Err(Failure::Conflict)));
        let receipt = upload(Some(&server), receipt.target, receipt.tag, b"second").unwrap();
        assert_eq!(server.content.borrow().as_deref(), Some(b"second".as_slice()));

        *server.content.borrow_mut() = Some(b"other editor".to_vec());
        *server.tag.borrow_mut() = HeaderValue::from_static("\"other-version\"");
        assert!(matches!(upload(Some(&server), receipt.target, receipt.tag, b"third"), Err(Failure::Conflict)));
        assert_eq!(server.content.borrow().as_deref(), Some(b"other editor".as_slice()));
    }

    #[test]
    fn only_plain_https_document_urls_are_accepted() {
        for invalid in [
            "http://docs.example.test/draft.docx",
            "https://user:pass@docs.example.test/draft.docx",
            "https://docs.example.test/draft.docx?token=abc",
            "https://docs.example.test/draft.docx#fragment",
            "https://docs.example.test/draft.docx/notes",
            "/draft.docx",
        ] {
            assert_eq!(destination(invalid), Err(Failure::Address), "{invalid}");
        }
        assert!(destination("https://docs.example.test/drafts/Letter%201.DOCX").is_ok());
    }
}
