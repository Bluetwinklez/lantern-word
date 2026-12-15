use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use lantern_word_engine::cmd::file::{AutoSaveKey, PreparedAutoSave};
use lantern_word_engine::file_access;

use super::WordApp;

struct PendingSave {
    key: AutoSaveKey,
    roots: Option<Arc<file_access::AutomationRoots>>,
    result: mpsc::Receiver<Result<PreparedAutoSave, String>>,
}

#[derive(Default)]
pub(crate) struct State {
    enabled: bool,
    pending: HashMap<u64, PendingSave>,
}

impl WordApp {
    pub(super) fn enable_background_autosave(&mut self) {
        self.background_autosave.enabled = true;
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
