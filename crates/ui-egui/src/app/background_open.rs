use std::collections::VecDeque;
use std::sync::{Arc, mpsc};

use lantern_word_engine::{CmdError, cmd::file, file_access};
use serde_json::{Value, json};

use super::WordApp;

type OpenResult = Result<file::PreparedOpen, CmdError>;

struct Request {
    document: u64,
    revision: Option<u64>,
    id: &'static str,
    params: Value,
    roots: Option<Arc<file_access::AutomationRoots>>,
}

struct Pending {
    request: Request,
    revision: u64,
    result: mpsc::Receiver<OpenResult>,
}

#[derive(Default)]
pub(crate) struct State {
    enabled: bool,
    waiting: VecDeque<Request>,
    pending: Option<Pending>,
}

impl WordApp {
    /// Use the desktop host's job runner for interactive path opens and AutoSave. Embedded
    /// hosts can keep the immediate result contract of their existing file entry points.
    pub fn enable_background_files(&mut self) {
        self.background_open.enabled = true;
        self.enable_background_autosave();
    }

    pub(crate) fn queue_open(&mut self, id: &str, params: &Value) -> Option<Value> {
        self.enqueue_open(id, params, false)
    }

    pub(crate) fn queue_password_open(&mut self, id: &str, params: &Value) -> Option<Value> {
        self.enqueue_open(id, params, true)
    }

    pub(crate) fn opening_document(&self, document: u64) -> bool {
        self.background_open.pending.as_ref().is_some_and(|job| job.request.document == document)
            || self.background_open.waiting.iter().any(|request| request.document == document)
    }

    pub(super) fn open_jobs_pending(&self) -> bool {
        self.background_open.pending.is_some() || !self.background_open.waiting.is_empty()
    }

    fn enqueue_open(&mut self, id: &str, params: &Value, retry: bool) -> Option<Value> {
        if !self.background_open.enabled
            || self.browser_saves()
            || self.session.md_source.is_some()
            || params.get("data").and_then(Value::as_str).is_some()
        {
            return None;
        }
        let path = params.get("path")?.as_str()?;
        let id = match id {
            "file.open" if self.session.find_open(std::path::Path::new(path)).is_none() => "file.open",
            "file.newFromTemplate" => "file.newFromTemplate",
            _ => return None,
        };
        let request = Request {
            document: self.session.document_id(),
            // Startup applies the saved editing language before dispatching the first job.
            revision: self.ctx.as_ref().map(|_| self.session.rev()),
            id,
            params: params.clone(),
            roots: file_access::current(),
        };
        if retry {
            self.background_open.waiting.push_front(request);
        } else {
            self.background_open.waiting.push_back(request);
        }
        if let Some(ctx) = &self.ctx {
            ctx.request_repaint();
        }
        Some(json!({"pending": "open"}))
    }

    pub(super) fn poll_background_open(&mut self, ctx: &egui::Context) {
        if self.quit_requested || self.modal_open() {
            return;
        }
        if let Some(pending) = &self.background_open.pending {
            let result = match pending.result.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => Err(CmdError::Failed("the document reader stopped".into())),
            };
            let pending = self.background_open.pending.take().expect("pending open was just polled");
            self.finish_background_open(pending, result);
        }
        if self.modal_open() {
            return;
        }
        while let Some(request) = self.background_open.waiting.pop_front() {
            let Some(revision) = self.session.document_revision(request.document) else { continue };
            if request.revision.is_some_and(|queued| queued != revision) {
                continue;
            }
            // Region settings are shared by all document windows.
            let region = self.session.region();
            let params = request.params.clone();
            let roots = request.roots.clone();
            let template = request.id == "file.newFromTemplate";
            let (tx, rx) = mpsc::channel();
            let wake = ctx.clone();
            self.host.jobs().spawn(
                "document-open",
                Box::new(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        file_access::confine(roots.as_ref(), || {
                            let path = params.get("path").and_then(Value::as_str).expect("open job has a path");
                            file::prepare_open(path, &params, &region, template)
                        })
                    }))
                    .unwrap_or_else(|_| Err(CmdError::Failed("the document reader panicked".into())));
                    let _ = tx.send(result);
                    wake.request_repaint();
                }),
            );
            self.background_open.pending = Some(Pending { request, revision, result: rx });
            // A host that fails to launch the job drops the sender without ever waking us.
            ctx.request_repaint();
            break;
        }
    }

    fn finish_background_open(&mut self, pending: Pending, result: OpenResult) {
        let Request { document, id, params, roots, .. } = pending.request;
        if self.quit_requested
            || self.session.document_revision(document) != Some(pending.revision)
            || (self.session.document_id() != document && self.show_document(document).is_err())
            || self.session.rev() != pending.revision
            || self.session.md_source.is_some()
        {
            return;
        }
        match file_access::confine(roots.as_ref(), || self.finish_user_command(id, params, Some(result))) {
            Err(error) if self.ui.backstage && id == "file.newFromTemplate" => self.backstage_state.personal_error = Some(error),
            Err(error) if self.ui.backstage => self.backstage_state.open_error = Some(error),
            Ok(value) if value.get("pending").is_none() => self.open_completed(document, pending.revision),
            _ => {}
        }
    }

    fn open_completed(&mut self, document: u64, revision: u64) {
        let opened = self.session.document_id();
        self.ui.backstage = false;
        self.canvas.focus_page_after_pass();
        // Treat a group of requests from the same window like successive opens. The first
        // open can replace the blank document, which retired its id.
        if document != opened {
            let opened_revision = self.session.rev();
            for request in &mut self.background_open.waiting {
                if request.document == document && request.revision.is_none_or(|queued| queued == revision) {
                    request.document = opened;
                    request.revision = Some(opened_revision);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lantern::host::{Host, ManualJobs};
    use lantern_word_doc::Document;
    use lantern_word_engine::Session;

    #[test]
    fn queued_open_applies_only_to_the_revision_that_started_it() {
        let path = std::env::temp_dir().join(format!("lantern-word-background-open-{}.txt", std::process::id()));
        std::fs::write(&path, "Opened on a job").unwrap();
        let jobs = Arc::new(ManualJobs::new());
        let host = Host::builder(crate::APP).jobs(jobs.clone()).build();
        let mut app = WordApp::new(Session::new(Document::new()), crate::Services::default()).with_host(Arc::new(host));
        app.enable_background_files();
        let id = app.session.document_id();
        let ctx = egui::Context::default();
        let params = json!({"path": path.to_string_lossy()});

        assert_eq!(app.run("file.open", params.clone()).unwrap()["pending"], "open");
        app.poll_background_open(&ctx);
        assert_eq!(app.session.document_id(), id);
        assert!(jobs.run_next());
        app.session.touch();
        app.poll_background_open(&ctx);
        assert_eq!(app.session.document_id(), id);
        assert!(app.session.path.is_none());

        app.run("file.open", params).unwrap();
        app.poll_background_open(&ctx);
        assert!(jobs.run_next());
        app.poll_background_open(&ctx);
        assert_ne!(app.session.document_id(), id);
        assert_eq!(app.session.path.as_deref(), Some(path.as_path()));
        let _ = std::fs::remove_file(path);
    }
}
