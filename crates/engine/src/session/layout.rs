// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use lantern_word_layout::HideDeleted;

use super::doc_state::{Selection, TypedWord, typed_range};
use super::locale::SYSTEM_LOCALE;
use super::snapshot_types::{LayoutEntry, LayoutKey, ProgressiveState};
use super::view::DRAFT_WIDTH;
use super::{Arc, DocLayout, Document, LayoutCache, LayoutOptions, Session, StoryRef, Value, ViewMode};

use std::sync::Mutex;

#[derive(Clone, PartialEq)]
struct OutputKey {
    document: (u64, u64),
    fonts: u64,
    visibility: (bool, bool, HideDeleted),
    numeral: lantern_word_layout::NumeralMode,
    filenames: (String, String),
    bookmark_error: Option<Arc<str>>,
    reference_error: Option<Arc<str>>,
}

#[derive(Clone)]
struct OutputLayout {
    layout: Arc<DocLayout>,
    refreshed: Option<Arc<Document>>,
}

#[derive(Clone, Default)]
pub(super) struct OutputCache {
    entry: Arc<Mutex<Option<(OutputKey, OutputLayout)>>>,
    #[cfg(any(test, feature = "test-support"))]
    full_layouts: Arc<std::sync::atomic::AtomicUsize>,
}

/// Immutable document and pagination inputs for a preview, PDF export, or print job.
pub struct OutputSnapshot {
    pub(crate) doc: Document,
    key: OutputKey,
    cache: OutputCache,
}

impl OutputSnapshot {
    fn paginated(&self) -> OutputLayout {
        use lantern_word_fonts::FontDb;
        FontDb::global().with_complete_system_fonts(|| {
            let mut key = self.key.clone();
            key.fonts = FontDb::global_background_generation();
            if let Some((_, output)) = self.cache.entry.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref().filter(|(cached, _)| *cached == key)
            {
                return output.clone();
            }
            let refreshed = crate::cmd::references::output_fields_with(
                &self.doc,
                key.reference_error.as_deref().unwrap_or(crate::cmd::references::REFERENCE_NOT_FOUND),
            ).map(Arc::new);
            let (hide_deleted, comment_balloons, hide_marked) = key.visibility;
            let opts = LayoutOptions {
                view: ViewMode::Print,
                hide_deleted,
                comment_balloons,
                hide_marked,
                numeral: key.numeral,
                filename: Some(Arc::from(key.filenames.0.as_str())),
                filepath: Some(Arc::from(key.filenames.1.as_str())),
                output_page_refs: true,
                bookmark_error: key.bookmark_error.clone(),
                ..Default::default()
            };
            #[cfg(any(test, feature = "test-support"))]
            self.cache.full_layouts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let doc = refreshed.as_deref().unwrap_or(&self.doc);
            let layout = Arc::new(lantern_word_layout::layout(doc, &mut LayoutCache::new(), &opts));
            let output = OutputLayout { layout, refreshed };
            *self.cache.entry.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((key, output.clone()));
            output
        })
    }

    /// Get the output pages, paginating only on a cache miss.
    pub fn layout(&self) -> Arc<DocLayout> {
        self.paginated().layout
    }

    pub(crate) fn with_layout<T>(&self, draw: impl FnOnce(&Document, &DocLayout) -> T) -> T {
        let output = self.paginated();
        draw(output.refreshed.as_deref().unwrap_or(&self.doc), &output.layout)
    }

    pub(crate) fn export_pdf(&self, opts: &crate::io::ExportOptions) -> Result<Vec<u8>, String> {
        self.with_layout(|doc, layout| {
            crate::strict::export_pdf_layout(&crate::io_ext::pdf_document(doc), layout, opts)
        })
    }
}

impl Session {
    /// The current layout (recomputed when the document or view changed).
    pub fn layout(&mut self) -> Arc<DocLayout> {
        let typing = self.typing_word();
        self.layout_with(typing)
    }

    /// [`Session::layout`] as Print Layout lays the document out, whatever view is showing: where
    /// page numbers stored in the document come from (#9871), since Web Layout, Draft and Outline
    /// have one continuous page. The view's own layout stays cached beside it.
    pub(crate) fn page_layout(&mut self) -> Arc<DocLayout> {
        let (mode, read_mode) = (self.view.mode, self.view.read_mode);
        (self.view.mode, self.view.read_mode) = (ViewMode::Print, false);
        let l = self.layout();
        (self.view.mode, self.view.read_mode) = (mode, read_mode);
        l
    }

    /// Most recently computed layout for the current document revision, if any.
    pub(crate) fn cached_layout(&self) -> Option<&DocLayout> {
        let fonts = lantern_word_fonts::FontDb::global_background_generation();
        self.layout.iter().flatten().find(|e| e.0.0 == self.rev && e.0.2 == fonts).map(|e| &*e.5)
    }

    fn revision_layout_options(&self) -> LayoutOptions {
        LayoutOptions {
            hide_deleted: !self.view.show_markup,
            hide_marked: self.prefs.markup.hidden_deletions(),
            deletions_in_balloons: self.revisions_in_balloons(),
            ..LayoutOptions::default()
        }
    }

    /// Which tracked deletions the editor leaves out of this story.
    pub(crate) fn layout_hides_deleted(&self, story: StoryRef) -> HideDeleted {
        self.revision_layout_options().hides_deleted(story)
    }

    /// The view's options [`Session::layout`] lays the pages out with: the view, and the width
    /// and height of the page the continuous views lay out on.
    pub(crate) fn view_layout_options(&self) -> LayoutOptions {
        let mode = if self.view.read_mode { ViewMode::Read } else { self.view.mode };
        let width = match mode {
            ViewMode::Read => self.view.read_width,
            ViewMode::Web => self.view.web_width,
            _ => DRAFT_WIDTH,
        };
        let height = if self.view.read_mode { self.view.read_height } else { 0.0 };
        LayoutOptions { view: mode, web_width: width, read_height: height, ..LayoutOptions::default() }
    }
    fn layout_key_and_opts(&self, typing: Option<lantern_word_layout::TypingWord>) -> (LayoutKey, LayoutOptions) {
        let LayoutOptions { view: mode, web_width: width, read_height: height, .. } = self.view_layout_options();
        let spacing = if self.view.read_mode { self.view.read_line_spacing.map(f32::to_bits) } else { None };
        // Deletions in balloons depend on the view (the Comments pane, Read Mode, side by side), so
        // a view change that moves them in or out of the text lays it out again.
        let revisions = self.revision_layout_options();
        let deleted = (revisions.hide_deleted, revisions.hide_marked, revisions.deletions_in_balloons);
        let outline = (mode == ViewMode::Outline).then(|| self.view.outline.view());
        let shown = (self.view.marks || self.prefs.marks.hidden, self.view.field_codes);
        // A dictionary or Language pack installed, removed or edited (in this document's window or
        // any other) proofs it again, open or parked.
        let rev = (self.rev, lantern_word_proof::dictionary_generation(), lantern_word_fonts::FontDb::global_background_generation());
        let key: LayoutKey =
            (rev, width, height, mode, spacing, self.view.proofing, outline.clone(), deleted, self.view.numeral, typing, shown);
        let (fn_name, fn_path) = self.resolved_filenames();
        let (filename, filepath): (Option<Arc<str>>, Option<Arc<str>>) = (Some(Arc::from(fn_name.as_str())), Some(Arc::from(fn_path.as_str())));
        let opts = LayoutOptions {
            view: mode,
            web_width: width,
            read_height: height,
            read_line_spacing: spacing.map(f32::from_bits),
            show_hidden: shown.0,
            proofing: self.view.proofing,
            numeral: self.view.numeral.resolve(SYSTEM_LOCALE.get().map(String::as_str)),
            comment_balloons: false,
            field_codes: shown.1,
            outline,
            proof: lantern_word_layout::ProofOptions { grammar: self.prefs.mark_grammar, spelling: self.prefs.spelling() },
            typing_word: typing,
            filename,
            filepath,
            // The editor shows a body page reference as stored until fields are updated.
            output_page_refs: false,
            bookmark_error: None,
            ..revisions
        };
        (key, opts)
    }

    fn key_matches(e: &Option<LayoutEntry>, key: &LayoutKey) -> bool {
        e.as_ref().is_some_and(|(r, w, h, m, sp, _, pf, o, hd, n, t, sh)| {
            *r == key.0
                && (*w == key.1 || key.3 == ViewMode::Print)
                && *h == key.2
                && *m == key.3
                && *sp == key.4
                && *pf == key.5
                && *o == key.6
                && *hd == key.7
                && *n == key.8
                && *t == key.9
                && *sh == key.10
        })
    }

    fn prog_matches(p: &ProgressiveState, key: &LayoutKey) -> bool {
        p.key.0 == key.0
            && (p.key.1 == key.1 || key.3 == ViewMode::Print)
            && p.key.2 == key.2
            && p.key.3 == key.3
            && p.key.4 == key.4
            && p.key.5 == key.5
            && p.key.6 == key.6
            && p.key.7 == key.7
            && p.key.8 == key.8
            && p.key.9 == key.9
            && p.key.10 == key.10
    }

    fn store_layout(&mut self, key: LayoutKey, l: Arc<DocLayout>) {
        if Self::key_matches(&self.layout[0], &key) {
            self.layout[0] =
                Some((key.0, key.1, key.2, key.3, key.4, l, key.5, key.6, key.7, key.8, key.9, key.10));
            return;
        }
        let [newest, _] = std::mem::take(&mut self.layout);
        // Only preserve the alternate layout slot for the current document revision (e.g. Print vs
        // Web/Draft toggling); a superseded revision can never hit `fits()` again and would keep an
        // obsolete DocLayout live in memory.
        let prev = newest.filter(|e| e.0 == key.0);
        self.layout =
            [Some((key.0, key.1, key.2, key.3, key.4, l, key.5, key.6, key.7, key.8, key.9, key.10)), prev];
    }

    /// The current layout for display: returns a matching partial progressive layout if one is
    /// still slicing, otherwise starts a slice for the visible pages.
    pub fn display_layout(&mut self) -> Arc<DocLayout> {
        let typing = self.typing_word();
        let (key, _) = self.layout_key_and_opts(typing);
        if Self::key_matches(&self.layout[0], &key)
            && let Some(e) = &self.layout[0]
        {
            return e.5.clone();
        }
        let min_pages = self.page_hint.saturating_add(2).max(2);
        self.layout_slice(min_pages, 12.0).0
    }

    /// Start or advance progressive layout for up to `budget_ms` milliseconds (and at least
    /// `min_pages` pages on the first slice).
    pub fn layout_slice(&mut self, min_pages: usize, budget_ms: f64) -> (Arc<DocLayout>, Option<lantern_word_layout::LayoutProgress>) {
        let typing = self.typing_word();
        let (key, opts) = self.layout_key_and_opts(typing);
        if self.progressive.as_ref().is_none_or(|p| !Self::prog_matches(p, &key)) {
            if !Self::key_matches(&self.layout[0], &key) && Self::key_matches(&self.layout[1], &key) {
                self.layout.swap(0, 1);
            }
            if Self::key_matches(&self.layout[0], &key)
                && let Some(e) = &self.layout[0]
            {
                self.progressive = None;
                return (e.5.clone(), None);
            }
        }
        let mut prog = match self.progressive.take() {
            Some(p) if Self::prog_matches(&p, &key) => p,
            _ => ProgressiveState {
                key: key.clone(),
                pass: lantern_word_layout::ProgressiveLayout::resume_or_start(&self.doc, &mut self.cache, opts),
                progress: lantern_word_layout::LayoutProgress { blocks_done: 0, blocks_total: self.doc.body.len(), pages_done: 0 },
            },
        };
        match prog.pass.step(&self.doc, &mut self.cache, min_pages, budget_ms) {
            lantern_word_layout::LayoutSlice::Done(lay) => {
                let l = Arc::new(lay);
                self.store_layout(key, l.clone());
                (l, None)
            }
            lantern_word_layout::LayoutSlice::Partial { layout, progress } => {
                let l = Arc::new(layout);
                prog.progress = progress;
                self.store_layout(key, l.clone());
                self.progressive = Some(prog);
                (l, Some(progress))
            }
        }
    }

    /// Progress of the active progressive layout, if any matches the current revision.
    pub fn layout_progress(&self) -> Option<lantern_word_layout::LayoutProgress> {
        self.progressive.as_ref().filter(|p| p.key.0 .0 == self.rev).map(|p| p.progress)
    }

    /// [`Session::layout`] with `typing` as the word being typed.
    fn layout_with(&mut self, typing: Option<lantern_word_layout::TypingWord>) -> Arc<DocLayout> {
        let (key, opts) = self.layout_key_and_opts(typing);
        if self.progressive.as_ref().is_some_and(|p| Self::prog_matches(p, &key))
            && let Some(prog) = self.progressive.take()
        {
            let l = Arc::new(prog.pass.finish(&self.doc, &mut self.cache));
            self.store_layout(key, l.clone());
            return l;
        }
        if !Self::key_matches(&self.layout[0], &key) && Self::key_matches(&self.layout[1], &key) {
            self.layout.swap(0, 1);
        }
        if Self::key_matches(&self.layout[0], &key)
            && let Some(e) = &self.layout[0]
        {
            self.progressive = None;
            return e.5.clone();
        }
        self.progressive = None;
        let l = Arc::new(lantern_word_layout::layout_incremental(&self.doc, &mut self.cache, &opts));
        self.store_layout(key, l.clone());
        l
    }

    /// The recorded word while the caret and the word are as typing left them; else drops it.
    fn typing_word(&mut self) -> Option<lantern_word_layout::TypingWord> {
        let t = self.typing.as_ref()?;
        let p = if self.sel.is_collapsed() && self.sel.focus == t.at { self.doc.para_at(&t.at) } else { None };
        match p {
            Some(p) if typed_range(&p.text, t.at.off) == Some((t.start, t.end)) => {
                Some(lantern_word_layout::TypingWord { rev: p.rev, start: t.start, end: t.end })
            }
            _ => {
                self.typing = None;
                None
            }
        }
    }

    /// After a successful command: a `text.*` edit at the caret records the word being typed;
    /// any other caret move ends it.
    pub(super) fn note_typing(&mut self, id: &str, before: Option<&Document>, sel_before: &Selection) {
        let at = &self.sel.focus;
        let edited = || before.is_some_and(|d| d.para_at(at).map(|p| &p.text) != self.doc.para_at(at).map(|p| &p.text));
        if id.starts_with("text.") && edited() {
            self.typing = self.word_being_typed();
        } else if self.sel != *sel_before {
            self.typing = None;
        }
    }

    /// The word the collapsed caret ends or sits in, as [`TypedWord`].
    fn word_being_typed(&self) -> Option<TypedWord> {
        if !self.sel.is_collapsed() {
            return None;
        }
        let at = self.sel.focus.clone();
        let (start, end) = typed_range(&self.doc.para_at(&at)?.text, at.off)?;
        Some(TypedWord { at, start, end })
    }

    /// The page as command `id` would leave it, for a live preview (Insert › Table's grid, #3931):
    /// the command runs on a copy of the document, with this caret and view, and the copy is laid
    /// out. The copy comes back with its layout, which is drawn from it: the layout's paragraph
    /// paths name the copy's paragraphs, not this document's, and so is the copy's selection,
    /// which is where the caret would be. The document, the selection, the undo history and Repeat
    /// are untouched. `None` when the command fails or isn't allowed here.
    pub fn preview_layout(&mut self, id: &str, params: &Value) -> Option<(Document, Selection, Arc<DocLayout>)> {
        // The word being typed keeps going without a squiggle on the preview: the command moves
        // the copy's caret off it and may split its paragraph, so it is found again by its place.
        let typing = self.typing_word();
        let at = self.sel.focus.clone();
        let mut copy = Session::with_registry(self.doc.clone(), self.registry.clone());
        copy.sel = self.sel.clone();
        copy.column = self.column.clone();
        copy.widened = self.widened.clone();
        copy.view = self.view.clone();
        copy.page_hint = self.page_hint;
        copy.hf_section = self.hf_section;
        copy.prefs = self.prefs.clone();
        copy.path = self.path.clone();
        copy.file_name = self.file_name.clone();
        copy.author = self.author.clone();
        copy.last_highlight = self.last_highlight;
        copy.system_region = self.system_region.clone();
        copy.editing_lang = self.editing_lang.clone();
        // The copy shares the paragraph layouts, so only what the command changed is laid out.
        let saved_inc = self.cache.take_incremental();
        std::mem::swap(&mut copy.cache, &mut self.cache);
        let layout = copy.run(id, params).is_ok().then(|| {
            let typing = typing.and_then(|t| {
                let p = copy.doc.para_at(&at)?;
                (t.end <= p.len()).then_some(lantern_word_layout::TypingWord { rev: p.rev, ..t })
            });
            copy.layout_with(typing)
        });
        std::mem::swap(&mut copy.cache, &mut self.cache);
        self.cache.restore_incremental(saved_inc);
        layout.map(|l| (copy.doc, copy.sel, l))
    }

    /// A layout for output (PDF, images, print): no proofing marks, print view, and page
    /// references in the body showing their bookmarks' pages, as Word prints them.
    pub fn export_layout(&self) -> Arc<DocLayout> {
        self.export_layout_with(false)
    }

    /// [`Session::export_layout`]; with `markup` (Print Markup) each page also has the markup
    /// area with the comments in balloons. Fields Word fills in for output show their fresh
    /// results ([`crate::cmd::references::output_fields`]).
    pub fn export_layout_with(&self, markup: bool) -> Arc<DocLayout> {
        self.output_layout(markup, false)
    }

    /// The layout a print job draws ([`Session::print_pdf`]): with `markup` as
    /// [`Session::export_layout_with`]; without it the final text, as Word's "No Markup", so tracked
    /// deletions, which the job doesn't draw, take no space either, whatever Track Changes
    /// Options say. Page images keep [`Session::export_layout_with`]: they always show markup.
    pub fn print_layout(&self, markup: bool) -> Arc<DocLayout> {
        self.output_layout(markup, !markup)
    }

    /// The print-view layout for output; `final_text` leaves tracked deletions out.
    fn output_layout(&self, markup: bool, final_text: bool) -> Arc<DocLayout> {
        self.output_snapshot(markup, final_text).layout()
    }

    /// Capture the print view and the cache it shares with PDF output.
    pub fn print_layout_snapshot(&self, markup: bool) -> OutputSnapshot {
        self.output_snapshot(markup, !markup)
    }

    pub(crate) fn output_snapshot(&self, markup: bool, final_text: bool) -> OutputSnapshot {
        OutputSnapshot {
            doc: self.doc.clone(),
            key: OutputKey {
                document: (self.document_id(), self.rev()),
                fonts: 0,
                visibility: (final_text, markup && self.prefs.markup.comments, self.prefs.markup.hidden_deletions()),
                numeral: self.view.numeral.resolve(SYSTEM_LOCALE.get().map(String::as_str)),
                filenames: self.resolved_filenames(),
                bookmark_error: crate::locale::bookmark_error(),
                reference_error: crate::locale::reference_error(),
            },
            cache: self.output_cache.clone(),
        }
    }

    /// [`Session::output_layout`] of `doc`, this document as it is output; `final_text` leaves tracked deletions out.
    pub(crate) fn output_layout_of(&self, doc: &Document, markup: bool, final_text: bool) -> Arc<DocLayout> {
        let (fn_name, fn_path) = self.resolved_filenames();
        let opts = LayoutOptions {
            view: ViewMode::Print,
            hide_deleted: final_text,
            comment_balloons: markup && self.prefs.markup.comments,
            // Deletions Track Changes Options mark Hidden take no space, as on screen.
            hide_marked: self.prefs.markup.hidden_deletions(),
            numeral: self.view.numeral.resolve(SYSTEM_LOCALE.get().map(String::as_str)),
            filename: Some(Arc::from(fn_name.as_str())),
            filepath: Some(Arc::from(fn_path.as_str())),
            output_page_refs: true,
            bookmark_error: crate::locale::bookmark_error(),
            ..Default::default()
        };
        lantern_word_fonts::FontDb::global()
            .with_complete_system_fonts(|| Arc::new(lantern_word_layout::layout(doc, &mut LayoutCache::new(), &opts)))
    }

    /// How wide a picture put in at `pos` may be, as Word fits an inserted or pasted picture
    /// (#5428): the room its paragraph's lines have (the width available to its widest laid-out line,
    /// so the paragraph's indents are already taken out; inside a table cell, the innermost cell's
    /// text area, nested tables included; a turned cell isn't measured and falls back to the
    /// column width), never wider than the column it is in, of its own section. The narrowest
    /// section's text width ([`crate::io::text_width`]) when `pos` isn't laid out. It is measured on the pages, whatever the view: Web Layout and Read Mode reflow the
    /// text to the window, and a picture put in there keeps the size it gets in the document.
    pub(crate) fn room_at(&mut self, pos: &lantern_word_doc::Pos) -> f32 {
        let first = crate::io::text_width(&self.doc);
        let l = self.page_layout();
        let Some((caret, page)) = l.caret_on(pos, self.page_hint).and_then(|c| Some((c, l.pages.get(c.page)?))) else { return first };
        // A page can hold several continuous sections: the body's own comes from the position.
        let at = match (pos.story, pos.path.0.first()) {
            (StoryRef::Body, Some(b)) => self.doc.section_index_of(*b as usize),
            _ => page.section,
        };
        let section = self.doc.sections().get(at).map(|(_, sp)| (*sp).clone());
        let column = match (&section, pos.story) {
            (Some(sp), StoryRef::Body) => {
                let boxes = sp.column_boxes();
                let x = caret.x - page.body.x;
                boxes.iter().find(|(cx, w)| x >= cx - 0.5 && x <= cx + w + 0.5).map_or_else(|| sp.text_width(), |(_, w)| *w)
            }
            (Some(sp), StoryRef::Part(_)) => sp.text_width(),
            (None, _) => first,
        };
        let lines = lantern_word_layout::hit::page_lines(page, pos.story)
            .iter()
            .filter(|h| *h.path == pos.path)
            .map(|h| h.right - h.left)
            .filter(|w| w.is_finite())
            .fold(0.0f32, f32::max);
        let room = if lines >= 1.0 { lines.min(column) } else { column };
        if room.is_finite() && room >= 1.0 { room } else { first }
    }

    /// Invalidate the cached layout (fonts changed etc.).
    pub fn relayout(&mut self) {
        self.layout = Default::default();
        self.progressive = None;
        self.output_cache = Default::default();
        self.cache.clear();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn output_full_layout_count(&self) -> usize {
        self.output_cache.full_layouts.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Set the language new documents are written in ([`Session::editing_lang`]; `None` or a
    /// malformed tag: US English). A document nobody has touched yet — untitled, unchanged, no
    /// undo steps, no text — switches too, so the blank document a session starts with follows
    /// the saved proofing default, or the interface language when none is saved. Nothing else
    /// changes and no undo step is added.
    pub fn set_editing_language(&mut self, tag: Option<&str>) {
        let tag = self
            .prefs
            .default_language
            .as_deref()
            .and_then(lantern_word_proof::lang::normalize_tag)
            .or_else(|| tag.and_then(lantern_word_proof::lang::normalize_tag));
        if self.editing_lang == tag {
            return;
        }
        self.editing_lang = tag;
        let untouched = self.path.is_none() && !self.dirty && self.history.is_empty() && self.redo.is_empty();
        if untouched && self.doc.plain_text(StoryRef::Body).trim().is_empty() && self.doc.paragraph_count() <= 1 {
            Arc::make_mut(&mut self.doc.styles).default_chr.lang = Some(self.editing_lang.clone().unwrap_or_else(|| "en-US".into()));
            self.rev = self.rev.wrapping_add(1);
            // Not an edit: the document is as untouched as it was.
            if self.made_rev == self.rev.wrapping_sub(1) {
                self.made_rev = self.rev;
            }
            self.relayout();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_drops_stale_revision_slot_but_keeps_same_revision_mode() {
        let _dict_guard = crate::custom_dict::dict_test_lock();
        let mut session = Session::new(Document::new());
        let first = session.layout();
        let first_weak = Arc::downgrade(&first);
        drop(first);

        // Switching view mode at the same revision keeps the prior layout in `layout[1]`.
        session.view.mode = ViewMode::Draft;
        let same_rev_other_mode = session.layout();
        assert!(first_weak.upgrade().is_some(), "same-revision alternate view mode stays cached");

        let draft_weak = Arc::downgrade(&same_rev_other_mode);
        drop(same_rev_other_mode);

        // Advancing `rev` makes earlier layouts unreachable: building the new layout must drop them.
        session.run("text.insert", &serde_json::json!({"text": "hello"})).expect("insert");
        let after_edit = session.layout();
        assert!(draft_weak.upgrade().is_none(), "superseded revision layout must be dropped");
        assert!(first_weak.upgrade().is_none(), "older revision layout must not remain live");
        drop(after_edit);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn export_after_layout_does_zero_extra_full_layouts() {
        let _dict_guard = crate::custom_dict::dict_test_lock();
        let session = Session::new(crate::sample::sample_document());
        assert_eq!(session.output_full_layout_count(), 0);

        let _ = session.print_layout(session.prefs.print_markup);
        assert_eq!(session.output_full_layout_count(), 1);

        let path = std::env::temp_dir().join(format!("wc-cached-export-{}.pdf", std::process::id()));
        let export = crate::cmd::file::PdfExport::new(&session, &serde_json::json!({}), &path.to_string_lossy()).expect("pdf export");
        export.write().expect("write pdf");
        assert_eq!(session.output_full_layout_count(), 1, "PDF export after print layout must reuse cached layout");
        let _ = std::fs::remove_file(&path);

        let _ = session.print_pdf(&serde_json::json!({})).expect("print_pdf");
        let _ = session.print_job_pdf(&serde_json::json!({})).expect("print_job_pdf");
        assert_eq!(session.output_full_layout_count(), 1, "print PDF rendering must reuse cached layout");
    }

    #[test]
    fn progressive_session_slice_yields_partial_then_completes() {
        let _dict_guard = crate::custom_dict::dict_test_lock();
        let mut doc = Document::new();
        let huge = lantern_word_doc::CharProps { size: Some(120.0), ..Default::default() };
        doc.body = (0..120)
            .map(|i| lantern_word_doc::para_block(lantern_word_doc::Paragraph::with_text(&format!("Line {i} content"), huge.clone())))
            .collect();
        let mut session = Session::new(doc);

        let (partial, prog) = session.layout_slice(2, 0.0);
        assert!(prog.is_some(), "expected progressive layout to yield after visible pages");
        assert!(partial.pages.len() >= 2);
        assert!(session.layout_progress().is_some());
        assert_eq!(session.display_layout().pages.len(), partial.pages.len());

        let full = session.layout();
        assert!(session.layout_progress().is_none());
        assert!(full.pages.len() > partial.pages.len());
    }

    #[test]
    fn incremental_session_edit_on_page_n_matches_cold_layout() {
        let _dict_guard = crate::custom_dict::dict_test_lock();
        let mut doc = Document::new();
        let huge = lantern_word_doc::CharProps { size: Some(120.0), ..Default::default() };
        doc.body = (0..120)
            .map(|i| lantern_word_doc::para_block(lantern_word_doc::Paragraph::with_text(&format!("Line {i} content"), huge.clone())))
            .collect();
        let mut session = Session::new(doc);

        let first = session.layout();
        assert!(first.pages.len() >= 6);

        let target_block = first.pages[4].first_block + 1;
        session.sel = Selection::caret(lantern_word_doc::Pos::body(target_block, 0));
        session.run("text.insert", &serde_json::json!({"text": "edited "})).expect("insert");

        let after = session.layout();
        let typing = session.typing_word();
        let (_, opts) = session.layout_key_and_opts(typing);
        let cold = lantern_word_layout::layout(&session.doc, &mut LayoutCache::new(), &opts);
        assert_eq!(after.pages.len(), cold.pages.len());
        assert_eq!(after.index, cold.index);
        for (i, (a, b)) in after.pages.iter().zip(&cold.pages).enumerate() {
            assert_eq!(a.first_block, b.first_block, "page {i} first_block");
            assert_eq!(a.number, b.number, "page {i} number");
            assert_eq!(format!("{:?}", a.items), format!("{:?}", b.items), "page {i} items");
        }
    }
}
