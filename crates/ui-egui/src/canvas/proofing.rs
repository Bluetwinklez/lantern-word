// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Weak, mpsc};

use lantern_word_doc::Document;
use lantern_word_layout::para::ProofMarks;
use lantern_word_layout::{DocLayout, ProofOptions, TypingWord};

use super::WordApp;

#[derive(Clone)]
pub(super) struct Scope {
    layout: Weak<DocLayout>,
    document: (u64, u64),
    generation: u64,
    options: ProofOptions,
    typing: Option<TypingWord>,
}

impl Scope {
    pub(super) fn new(app: &mut WordApp, layout: &Arc<DocLayout>) -> Option<Self> {
        let preview = app.canvas.table_preview_layout.as_ref().map(|(_, doc, _, _)| doc);
        let typing = app.session.proofing_word(preview);
        app.session.view.proofing.then(|| Self {
            layout: Arc::downgrade(layout),
            document: (app.session.document_id(), app.session.rev()),
            generation: lantern_word_engine::proof::dictionary_generation(),
            options: ProofOptions { grammar: app.session.prefs.mark_grammar, spelling: app.session.prefs.spelling() },
            typing,
        })
    }

    fn matches(&self, other: &Self) -> bool {
        self.layout.ptr_eq(&other.layout)
            && self.document == other.document
            && self.generation == other.generation
            && self.options == other.options
            && self.typing == other.typing
    }
}

type CheckedPage = Option<(u64, Arc<ProofMarks>)>;
pub(super) type CheckedPages = BTreeMap<usize, CheckedPage>;

struct Pending {
    scope: Scope,
    page: usize,
    result: mpsc::Receiver<CheckedPage>,
    #[cfg(target_arch = "wasm32")]
    deferred: Option<Deferred>,
}

#[cfg(target_arch = "wasm32")]
struct Deferred {
    ctx: egui::Context,
    frame: u64,
    run: Box<dyn FnOnce() + Send>,
}

/// Keep at most one job in flight. When it finishes, the current viewport supplies the next
/// page, so scrolling or editing cannot build up a queue of superseded snapshots.
#[derive(Default)]
pub(super) struct Proofing {
    scope: Option<Scope>,
    checked: CheckedPages,
    pending: Option<Pending>,
}

impl Proofing {
    pub(super) fn poll(&mut self, scope: Option<&Scope>) -> CheckedPages {
        if !scope.is_some_and(|scope| self.scope.as_ref().is_some_and(|previous| previous.matches(scope))) {
            self.checked.clear();
            self.scope = scope.cloned();
        }
        if let Some(pending) = &mut self.pending {
            #[cfg(target_arch = "wasm32")]
            if pending.deferred.as_ref().is_some_and(|job| job.ctx.cumulative_frame_nr() != job.frame)
                && let Some(job) = pending.deferred.take()
                && scope.is_some_and(|scope| pending.scope.matches(scope))
            {
                (job.run)();
            }
            let result = match pending.result.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => Some(None),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                if scope.is_some_and(|scope| pending.scope.matches(scope)) {
                    self.checked.insert(pending.page, result);
                }
                self.pending = None;
            }
        }
        self.checked.clone()
    }

    pub(super) fn schedule(
        &mut self,
        host: &lantern::host::Host,
        ctx: &egui::Context,
        scope: Scope,
        doc: Arc<Document>,
        layout: Arc<DocLayout>,
        visible: &[usize],
    ) {
        if self.pending.is_some() {
            return;
        }
        // Bound cached offscreen results while retaining everything in the current viewport.
        if self.checked.len() >= 64 {
            self.checked.retain(|page, _| visible.contains(page));
        }
        let Some(page) = visible.iter().copied().find(|&i| i < layout.pages.len() && !self.checked.contains_key(&i)) else { return };
        let (tx, result) = mpsc::channel();
        let wake = ctx.clone();
        let (options, typing) = (scope.options, scope.typing);
        let run = Box::new(move || {
            let marks = ProofMarks::check_page(&doc, &layout.pages[page], options, typing);
            let result = (!marks.is_empty()).then(|| {
                let mut h = DefaultHasher::new();
                marks.hash(&mut h);
                (h.finish(), Arc::new(marks))
            });
            let _ = tx.send(result);
            wake.request_repaint();
        });
        #[cfg(not(target_arch = "wasm32"))]
        {
            host.jobs().spawn("page-proofing", run);
            self.pending = Some(Pending { scope, page, result });
        }
        #[cfg(target_arch = "wasm32")]
        {
            // The single-threaded browser build checks one page on a later frame.
            let _ = host;
            let deferred = Some(Deferred { ctx: ctx.clone(), frame: ctx.cumulative_frame_nr(), run });
            self.pending = Some(Pending { scope, page, result, deferred });
        }
        ctx.request_repaint();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::Arc;

    use super::{Document, WordApp};
    use crate::canvas::source::WordPages;
    use lantern::host::{Host, ManualJobs};
    use lantern::ui::primitives::textures::{ThumbRequest, ThumbSource};
    use lantern_word_doc::{CharProps, Paragraph, para_block};
    use lantern_word_engine::Session;
    use lantern_word_layout::display::{Draw, Stroke, page_display};

    #[test]
    fn layout_is_the_same_with_proofing_disabled_and_enabled_and_results_arrive_async() {
        let mut doc = Document::new();
        let large = CharProps { size: Some(120.0), ..Default::default() };
        doc.body = (0..48).map(|_| para_block(Paragraph::with_text("The wrld", large.clone()))).collect();
        let jobs = Arc::new(ManualJobs::new());
        let host = Host::builder(crate::APP).jobs(jobs.clone()).build();
        let mut app = WordApp::new(Session::new(doc), Default::default()).with_host(Arc::new(host));
        let ctx = egui::Context::default();
        let request = ThumbRequest::for_cell(100.0, 1.0);

        app.session.view.proofing = false;
        let disabled = app.session.layout();
        assert!(disabled.pages.len() > 1);
        let visible = disabled.pages.len() - 1;
        let source = WordPages::new(&mut app, &disabled, false, None, None, None);
        let unmarked = source.revision(&visible, &request);
        source.schedule_proofing(&mut app, &ctx, &[visible]);
        app.canvas.page_keys = source.into_keys();
        assert!(!jobs.run_next());

        app.session.run("file.options", &serde_json::json!({"checkSpelling": true})).unwrap();
        let enabled = app.session.layout();
        assert!(Arc::ptr_eq(&disabled, &enabled), "proofing reuses the same pagination");
        let source = WordPages::new(&mut app, &enabled, false, None, None, None);
        source.schedule_proofing(&mut app, &ctx, &[visible]);
        assert_eq!(source.revision(&visible, &request), unmarked);
        app.canvas.page_keys = source.into_keys();

        assert!(jobs.run_next());
        assert!(!jobs.run_next(), "no offscreen pages were queued");
        let source = WordPages::new(&mut app, &enabled, false, None, None, None);
        assert_ne!(source.revision(&visible, &request), unmarked);
        assert!(source.plan(0, &request).unwrap().options.display.proof_marks.is_none());
        let plan = source.plan(visible, &request).unwrap();
        let draws = page_display(&app.session.doc, &enabled.pages[visible], &plan.options.display);
        assert!(draws.iter().any(|draw| matches!(draw, Draw::Line { stroke: Stroke::Wave, .. })));
        assert!(Arc::ptr_eq(&enabled, &app.session.layout()));
    }

    #[test]
    fn proofing_discards_results_after_the_document_changes() {
        let jobs = Arc::new(ManualJobs::new());
        let host = Host::builder(crate::APP).jobs(jobs.clone()).build();
        let mut app = WordApp::new(Session::new(Document::from_text("The wrld")), Default::default()).with_host(Arc::new(host));
        app.session.view.proofing = true;
        let ctx = egui::Context::default();
        let layout = app.session.layout();
        let source = WordPages::new(&mut app, &layout, false, None, None, None);
        source.schedule_proofing(&mut app, &ctx, &[0]);
        app.canvas.page_keys = source.into_keys();

        app.session.set_document(Document::from_text("The world"));
        assert!(jobs.run_next());
        let layout = app.session.layout();
        let source = WordPages::new(&mut app, &layout, false, None, None, None);
        let request = ThumbRequest::for_cell(100.0, 1.0);
        assert!(source.plan(0, &request).unwrap().options.display.proof_marks.is_none());
    }
}
