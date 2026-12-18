use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use lantern_word_engine::cmd::file::{AutoSaveKey, PreparedAutoSave, PreparedSave, SaveSnapshot};
use lantern_word_engine::file_access;
use serde_json::{Value, json};

use crate::file_dialogs::AfterSave;

use super::WordApp;

struct PendingSave {
    key: AutoSaveKey,
    roots: Option<Arc<file_access::AutomationRoots>>,
    result: mpsc::Receiver<Result<PreparedAutoSave, String>>,
}

struct ManualSave {
    id: &'static str,
    result: mpsc::Receiver<Result<PreparedSave, String>>,
    after: Option<SaveContinuation>,
}

struct SaveContinuation {
    action: AfterSave,
    roots: Option<Arc<file_access::AutomationRoots>>,
}

#[derive(Default)]
pub(crate) struct State {
    enabled: bool,
    pending: HashMap<u64, PendingSave>,
    manual: HashMap<u64, ManualSave>,
}

impl WordApp {
    pub(super) fn enable_background_autosave(&mut self) {
        self.background_autosave.enabled = true;
    }

    pub(crate) fn manual_save_pending(&self, document: u64) -> bool {
        self.background_autosave.manual.contains_key(&document)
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
        let snapshot = SaveSnapshot::new(&mut self.session, id, params, path).map_err(|e| e.to_string())?;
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
                .unwrap_or_else(|_| Err("The save worker stopped.".into()));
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
                Err(mpsc::TryRecvError::Disconnected) => Err("The save worker stopped.".into()),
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
                        })
                        .map_err(|e| e.to_string())?
                })
                .map_err(|error| tl!(&error).to_string());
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
        self.host.jobs().spawn(
            "document-autosave",
            Box::new(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    file_access::confine(worker_roots.as_ref(), || snapshot.write())
                }))
                .unwrap_or_else(|_| Err("the AutoSave worker panicked".into()));
                let _ = tx.send(result);
                wake.request_repaint();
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
}
