use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use lantern_word_engine::cmd::file::{AutoSaveKey, PdfExport, PreparedAutoSave, PreparedSave, SaveSnapshot};
use lantern_word_engine::{CmdError, file_access};
use lantern_word_engine::print::{PrintSnapshot, RenderedPrint};
use serde_json::{Value, json};

use crate::file_dialogs::AfterSave;
use crate::i18n::engine_error;
use crate::printing::{PrintJobSpec, finish_submit};

use super::WordApp;

type AutoSaveWorkers = (mpsc::Sender<()>, mpsc::Receiver<()>);

struct PendingSave {
    key: AutoSaveKey,
    roots: Option<Arc<file_access::AutomationRoots>>,
    result: mpsc::Receiver<Result<PreparedAutoSave, String>>,
}

struct ManualSave {
    id: &'static str,
    result: mpsc::Receiver<Result<PreparedSave, CmdError>>,
    after: Option<SaveContinuation>,
}

struct SaveContinuation {
    action: AfterSave,
    roots: Option<Arc<file_access::AutomationRoots>>,
}

struct PendingExport {
    document: u64,
    path: String,
    result: mpsc::Receiver<Result<Value, CmdError>>,
}

struct PendingPrintRender {
    job: PrintJobSpec,
    result: mpsc::Receiver<Result<RenderedPrint, CmdError>>,
}

#[derive(Default)]
pub(crate) struct State {
    enabled: bool,
    pending: HashMap<u64, PendingSave>,
    workers: Option<AutoSaveWorkers>,
    manual: HashMap<u64, ManualSave>,
    exports: Vec<PendingExport>,
    print_render: Option<PendingPrintRender>,
}

impl WordApp {
    pub(super) fn enable_background_autosave(&mut self) {
        self.background_autosave.enabled = true;
    }

    /// Let outstanding AutoSave workers release their staged files before the process exits.
    pub fn finish_autosaves(&mut self) {
        let state = &mut self.background_autosave;
        state.enabled = false;
        state.pending.clear();
        if let Some((sender, receiver)) = state.workers.take() {
            // Each worker holds a sender until it has dropped its result channel, even if
            // its document was closed or a manual save already superseded its result.
            drop(sender);
            let _ = receiver.recv();
        }
    }

    pub(crate) fn manual_save_pending(&self, document: u64) -> bool {
        self.background_autosave.manual.contains_key(&document)
    }

    pub(crate) fn export_pending(&self, document: u64) -> bool {
        self.background_autosave.exports.iter().any(|job| job.document == document)
    }

    pub(crate) fn print_render_pending(&self) -> bool {
        self.background_autosave.print_render.is_some()
    }

    pub(crate) fn cancel_print_render(&mut self) -> bool {
        self.background_autosave.print_render.take().is_some()
    }

    pub(super) fn queue_pdf_export(&mut self, id: &str, params: &Value) -> Result<Option<Value>, String> {
        if !self.background_autosave.enabled || self.browser_saves() {
            return Ok(None);
        }
        let Some(path) = params.get("path").and_then(Value::as_str) else {
            return Ok(None);
        };
        let document = self.session.document_id();
        let worker_roots = file_access::current();
        let wake = self.ctx.clone();
        let (tx, rx) = mpsc::channel();
        match id {
            "file.exportPdf" => {
                let export = PdfExport::new(&self.session, params, path).map_err(|e| engine_error(&e))?;
                self.host.jobs().spawn(
                    "pdf-export",
                    Box::new(move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            file_access::confine(worker_roots.as_ref(), || export.write())
                        }))
                        .unwrap_or_else(|_| Err(CmdError::Failed("The export worker stopped.".into())));
                        let _ = tx.send(result);
                        if let Some(wake) = wake {
                            wake.request_repaint();
                        }
                    }),
                );
            }
            "file.printPdf" => {
                let snapshot = self.session.print_snapshot(params, true).map_err(|e| engine_error(&e))?;
                let dest = path.to_string();
                self.host.jobs().spawn(
                    "print-pdf",
                    Box::new(move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            file_access::confine(worker_roots.as_ref(), || snapshot.write(&dest))
                        }))
                        .unwrap_or_else(|_| Err(CmdError::Failed("The export worker stopped.".into())));
                        let _ = tx.send(result);
                        if let Some(wake) = wake {
                            wake.request_repaint();
                        }
                    }),
                );
            }
            _ => return Ok(None),
        }
        self.background_autosave.exports.push(PendingExport { document, path: path.to_string(), result: rx });
        if let Some(ctx) = &self.ctx {
            ctx.request_repaint();
        }
        Ok(Some(json!({"pending": "export"})))
    }

    pub(crate) fn queue_print_render(&mut self, snapshot: PrintSnapshot, job: PrintJobSpec) {
        let wake = self.ctx.clone();
        let (tx, rx) = mpsc::channel();
        self.host.jobs().spawn(
            "print-render",
            Box::new(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    snapshot.render()
                }))
                .unwrap_or_else(|_| Err(CmdError::Failed("The print worker stopped.".into())));
                let _ = tx.send(result);
                if let Some(wake) = wake {
                    wake.request_repaint();
                }
            }),
        );
        self.background_autosave.print_render = Some(PendingPrintRender { job, result: rx });
        if let Some(ctx) = &self.ctx {
            ctx.request_repaint();
        }
    }

    pub(crate) fn manual_save_conflict(&self, document: u64, id: &str) -> Option<&str> {
        (matches!(id, "file.save" | "file.saveAs" | "file.saveTemplate" | "file.rename" | "file.encrypt")
            && self.manual_save_pending(document))
            .then(|| tl!("Waiting for the save to finish…"))
    }

    pub(super) fn queue_manual_save(&mut self, id: &str, params: &Value) -> Result<Option<Value>, String> {
        if !self.background_autosave.enabled || self.browser_saves() || params["copy"].as_bool() == Some(true) {
            return Ok(None);
        }
        let explicit_path = params["path"].as_str().map(std::path::PathBuf::from);
        let (id, path) = match id {
            "file.save" => ("file.save", explicit_path.or_else(|| self.session.path.clone())),
            "file.saveAs" => ("file.saveAs", explicit_path),
            _ => return Ok(None),
        };
        let Some(path) = path else { return Ok(None) };
        let document = self.session.document_id();
        if self.manual_save_pending(document) {
            return Err(tl!("Waiting for the save to finish…").to_string());
        }
        let snapshot = SaveSnapshot::new(&mut self.session, id, params, path).map_err(|e| engine_error(&e))?;
        // A pending AutoSave cannot publish its older snapshot during an explicit save.
        self.background_autosave.pending.remove(&document);
        let worker_roots = file_access::current();
        let wake = self.ctx.clone();
        let (tx, rx) = mpsc::channel();
        self.host.jobs().spawn(
            "document-save",
            Box::new(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    file_access::confine(worker_roots.as_ref(), || snapshot.write())
                }))
                .unwrap_or_else(|_| Err(CmdError::Failed("The save worker stopped.".into())));
                let _ = tx.send(result);
                if let Some(wake) = wake {
                    wake.request_repaint();
                }
            }),
        );
        self.background_autosave.manual.insert(document, ManualSave { id, result: rx, after: None });
        if let Some(ctx) = &self.ctx {
            ctx.request_repaint();
        }
        Ok(Some(json!({"pending": "save"})))
    }

    pub(crate) fn after_manual_save(&mut self, after: AfterSave) {
        if let Some(save) = self.background_autosave.manual.get_mut(&self.session.document_id()) {
            save.after = Some(SaveContinuation { action: after, roots: file_access::current() });
            self.ui.backstage = false;
            self.canvas.focus_page_after_pass();
        }
    }

    /// Applies the results of background jobs that have finished (saves, exports, print renders).
    pub fn settle_background_jobs(&mut self) {
        self.settle_manual_saves();
    }

    pub(super) fn settle_manual_saves(&mut self) {
        let session = &self.session;
        self.background_autosave.manual.retain(|id, _| session.is_open(*id));
        let documents: Vec<_> = self.background_autosave.manual.keys().copied().collect();
        for document in documents {
            if self.quit_requested || !self.session.is_open(document) {
                continue;
            }
            let Some(job) = self.background_autosave.manual.get(&document) else { continue };
            let result = match job.result.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => continue,
                Err(mpsc::TryRecvError::Disconnected) => Err(CmdError::Failed(tl!("The save worker stopped.").to_string())),
            };
            let Some(ManualSave { id, after, .. }) = self.background_autosave.manual.remove(&document) else { continue };
            let mut recorded = None;
            let result = result
                .and_then(|prepared| {
                    self.session
                        .with_document(document, |s| {
                            let value = prepared.finish(s)?;
                            let written = value["path"].as_str().map(std::path::Path::new);
                            recorded = s.path.as_ref().filter(|path| written == Some(path.as_path())).cloned();
                            Ok(value)
                        })?
                })
                .map_err(|error| engine_error(&error));
            let shown = self.session.document_id() == document;
            if let Ok(value) = &result {
                if shown {
                    self.note_manual_save(id, value);
                } else if let Some(path) = recorded {
                    self.note_parked_save(document, path, after.as_ref().is_some_and(|next| matches!(&next.action, AfterSave::AutoSave)));
                }
            }
            if let Some(SaveContinuation { action, roots }) = after {
                file_access::confine(roots.as_ref(), || match action {
                    AfterSave::Closing => self.finish_pending_close_save(document, result),
                    action if shown => {
                        let _ = self.finish_save_as(action, Some(result), false);
                    }
                    _ => {
                        if let Err(error) = result {
                            self.status(error);
                        }
                    }
                });
            } else if let Err(error) = result {
                self.status(error);
            }
        }
        self.settle_exports();
        self.settle_print_render();
    }

    fn settle_exports(&mut self) {
        let exports = std::mem::take(&mut self.background_autosave.exports);
        let mut remaining = Vec::with_capacity(exports.len());
        for export in exports {
            let result = match export.result.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => {
                    remaining.push(export);
                    continue;
                }
                Err(mpsc::TryRecvError::Disconnected) => Err(CmdError::Failed(tl!("The export worker stopped.").to_string())),
            };
            let shown = self.session.document_id() == export.document;
            match result {
                Ok(value) => {
                    if shown {
                        self.clear_export_error();
                    }
                    let written = value["path"].as_str().unwrap_or(&export.path);
                    self.status(crate::i18n::fmt(tl!("Exported {path}"), &[("path", &crate::file_dialogs::interface_path(written))]));
                }
                Err(error) => {
                    let error = engine_error(&error);
                    self.status(error.clone());
                    if shown {
                        self.export_error = error;
                    }
                }
            }
        }
        self.background_autosave.exports = remaining;
    }

    fn settle_print_render(&mut self) {
        let Some(pending) = &self.background_autosave.print_render else { return };
        let result = match pending.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(CmdError::Failed(tl!("The print worker stopped.").to_string())),
        };
        let Some(pending) = self.background_autosave.print_render.take() else { return };
        if self.quit_requested {
            return;
        }
        let _ = finish_submit(self, pending.job, result.map_err(|error| engine_error(&error)));
    }

    pub(super) fn autosave_pending(&self, document: u64) -> bool {
        self.background_autosave.pending.contains_key(&document)
    }

    /// The drawn window owns its document's AutoSave state and applies its result here.
    pub(super) fn settle_autosave(&mut self) {
        let document = self.session.document_id();
        let Some(pending) = self.background_autosave.pending.get(&document) else { return };
        let result = match pending.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("the AutoSave worker stopped".into()),
        };
        let Some(pending) = self.background_autosave.pending.remove(&document) else { return };
        if self.quit_requested || !self.autosaves() || !pending.key.matches(&self.session) {
            return;
        }
        let PendingSave { key, roots, .. } = pending;
        let result = result.and_then(|prepared| {
            file_access::confine(roots.as_ref(), || key.commit(&mut self.session, prepared))
        });
        if let Err(error) = result {
            self.disable_failed_autosave(&error);
        }
    }

    pub(super) fn prune_autosaves(&mut self) {
        let session = &self.session;
        self.background_autosave.pending.retain(|id, _| session.is_open(*id));
    }

    /// `true` covers both a new job and one already in progress for this document.
    pub(super) fn queue_autosave(&mut self) -> bool {
        if !self.background_autosave.enabled {
            return false;
        }
        let document = self.session.document_id();
        if self.background_autosave.pending.contains_key(&document) {
            return true;
        }
        let Some(wake) = self.ctx.clone() else { return false };
        let Some((key, snapshot)) = AutoSaveKey::snapshot(&self.session) else { return false };
        let roots = file_access::current();
        let worker_roots = roots.clone();
        let (tx, rx) = mpsc::channel();
        let worker = self.background_autosave.workers.get_or_insert_with(mpsc::channel).0.clone();
        self.host.jobs().spawn(
            "document-autosave",
            Box::new(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    file_access::confine(worker_roots.as_ref(), || snapshot.write())
                }))
                .unwrap_or_else(|_| Err("the AutoSave worker panicked".into()));
                let _ = tx.send(result);
                drop(tx);
                wake.request_repaint();
                drop(worker);
            }),
        );
        self.background_autosave.pending.insert(document, PendingSave { key, roots, result: rx });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lantern::host::{Host, ManualJobs};
    use lantern_word_doc::{Document, StoryRef};
    use lantern_word_engine::{Session, io};

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lantern-word-ui-{name}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn save_returns_pending_and_edit_during_save_as_keeps_document_dirty_at_new_path() {
        let dir = scratch("background-save");
        let original = dir.join("original.lword");
        let destination = dir.join("renamed.lword");
        let mut session = Session::new(Document::from_text("Saved text"));
        session.path = Some(original.clone());
        session.touch();
        let jobs = Arc::new(ManualJobs::new());
        let host = Host::builder(crate::APP).jobs(jobs.clone()).build();
        let mut app = WordApp::new(session, crate::Services::default()).with_host(Arc::new(host));
        app.enable_background_files();

        assert_eq!(app.run("file.save", json!({})).unwrap()["pending"], "save");
        assert!(!original.exists());
        assert!(app.session.dirty);
        assert!(jobs.run_next());
        assert!(original.exists());
        app.settle_manual_saves();
        assert!(!app.session.dirty);

        assert_eq!(app.run("file.saveAs", json!({"path": destination.to_string_lossy()})).unwrap()["pending"], "save");
        assert!(!destination.exists());
        assert_eq!(app.session.path.as_deref(), Some(original.as_path()));
        app.run("text.insert", json!({"text": "Later edit"})).unwrap();
        assert!(jobs.run_next());
        assert_eq!(app.session.path.as_deref(), Some(original.as_path()));
        app.settle_manual_saves();

        assert_eq!(app.session.path.as_deref(), Some(destination.as_path()));
        assert!(app.saved_here());
        assert!(app.session.dirty);
        assert!(app.session.doc.plain_text(StoryRef::Body).contains("Later edit"));
        assert_eq!(io::open_path(&destination).unwrap().plain_text(StoryRef::Body), "Saved text");

        assert_eq!(app.run("file.save", json!({})).unwrap()["pending"], "save");
        assert!(jobs.run_next());
        app.settle_manual_saves();
        assert!(!app.session.dirty);
        assert!(io::open_path(&destination).unwrap().plain_text(StoryRef::Body).contains("Later edit"));
        assert_eq!(io::open_path(&original).unwrap().plain_text(StoryRef::Body), "Saved text");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn close_prompt_waits_for_save_and_asks_again_after_an_edit() {
        let dir = scratch("background-close-save");
        let path = dir.join("draft.lword");
        let mut session = Session::new(Document::from_text("Draft"));
        session.path = Some(path.clone());
        session.touch();
        let jobs = Arc::new(ManualJobs::new());
        let host = Host::builder(crate::APP).jobs(jobs.clone()).build();
        let mut app = WordApp::new(session, crate::Services::default()).with_host(Arc::new(host));
        app.enable_background_files();

        let document = app.session.document_id();
        assert_eq!(app.run("file.close", json!({})).unwrap()["pending"], "saveChanges");
        assert_eq!(app.run("ui.saveChanges", json!({"answer": "save"})).unwrap()["pending"], "save");
        assert_eq!(app.session.document_id(), document);
        app.run("text.insert", json!({"text": "New work"})).unwrap();
        assert!(jobs.run_next());
        app.settle_manual_saves();
        assert_eq!(app.session.document_id(), document);
        assert!(app.closing.as_ref().is_some_and(|closing| closing.prompt.is_some()));

        assert_eq!(app.run("ui.saveChanges", json!({"answer": "save"})).unwrap()["pending"], "save");
        assert!(jobs.run_next());
        app.settle_manual_saves();
        assert!(!app.has_document());
        assert!(io::open_path(&path).unwrap().plain_text(StoryRef::Body).contains("New work"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pdf_export_after_print_layout_reuses_cached_layout_and_runs_as_job() {
        let dir = scratch("background-pdf-export");
        let export_path = dir.join("export.pdf");
        let print_path = dir.join("print.pdf");
        let session = Session::new(Document::from_text("Cached PDF export"));
        let jobs = Arc::new(ManualJobs::new());
        let host = Host::builder(crate::APP).jobs(jobs.clone()).build();
        let mut app = WordApp::new(session, crate::Services::default()).with_host(Arc::new(host));
        app.enable_background_files();

        let _ = app.session.print_layout(app.session.prefs.print_markup);
        assert_eq!(app.session.output_full_layout_count(), 1);

        assert_eq!(app.run("file.exportPdf", json!({"path": export_path.to_string_lossy()})).unwrap()["pending"], "export");
        assert!(!export_path.exists());
        assert!(jobs.run_next());
        assert!(std::fs::read(&export_path).unwrap().starts_with(b"%PDF"));
        app.settle_manual_saves();
        assert_eq!(app.session.output_full_layout_count(), 1);

        assert_eq!(app.run("file.printPdf", json!({"path": print_path.to_string_lossy()})).unwrap()["pending"], "export");
        assert!(!print_path.exists());
        assert!(jobs.run_next());
        assert!(std::fs::read(&print_path).unwrap().starts_with(b"%PDF"));
        app.settle_manual_saves();
        assert_eq!(app.session.output_full_layout_count(), 1);

        std::fs::remove_dir_all(dir).unwrap();
    }
}
