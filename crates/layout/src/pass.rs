// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use std::collections::VecDeque;

use super::cache::{LayoutCache, Totals, env_hash, hash_of};
use super::ctx::{Ctx, Pass, with_pct_base};
use super::fields::{BOOKMARK_NOT_DEFINED, BookmarkPages};
use super::floats::{EarlyFloats, WrapArea, early_covered, left_out_objects};
use super::flow::{OutlinePass, place_outline_para, place_para};
use super::headers::{
    HfLinks, bookmark_names, bookmark_pages, headers_footers, headers_footers_refer_to_pages, marks_key, mirror_even_pages, section_side,
};
use super::notes::{MAX_NOTE_PAGES, NoteSeps, note_info, place_endnotes};
use super::page::{PageBuilder, body_top_for, foot_top_for, item_bottom};
use super::placed::Placed;
use super::table_flow::place_table;
use super::{
    Arc, Block, Counters, DocLayout, Document, FieldCtx, HashMap, InlineObject, LayoutOptions, Page, Paragraph, Path, SectionProps, SectionStart,
    StoryRef, TextDirection, ViewMode, balloons, para, textbox, vertical,
};
use lantern_word_doc::legacy_form::LegacyForm;

/// How the view lays the document out: `web` for the continuous views, `reflow` for those and
/// the reading view, which both ignore the sections' page geometry.
#[derive(Clone, Copy)]
struct Mode {
    web: bool,
    reflow: bool,
}

impl Mode {
    fn of(view: ViewMode) -> Self {
        let web = matches!(view, ViewMode::Web | ViewMode::Draft | ViewMode::Outline);
        Mode { web, reflow: web || view == ViewMode::Read }
    }
}

/// Where a section's pages start and end: the body below the headers (on the first page, and on
/// the others) and the foot above the footers.
struct Tops {
    body: f32,
    first: f32,
    foot: f32,
    first_foot: f32,
}

/// A section being laid out: its index, its properties as laid out (turned for vertical text),
/// how it starts and its [`Tops`].
struct Sec<'p> {
    si: usize,
    sect: &'p SectionProps,
    page_format: lantern_word_doc::section::NumFormat,
    start: SectionStart,
    tops: Tops,
}

/// Forget cached layouts made for another environment, and what the last pass used.
fn reset_cache(doc: &Document, cache: &mut LayoutCache, opts: &LayoutOptions) {
    let env = env_hash(doc, cache, opts);
    if env != cache.env {
        cache.paras.clear();
        cache.measures.clear();
        cache.env = env;
    }
    cache.used.clear();
}

/// The walk state at the start of a pass, with the note references the body shows and the pages
/// of the bookmarks its `PAGEREF`s show (`None` until output has found them).
fn new_ctx<'a>(
    doc: &'a Document,
    cache: &'a mut LayoutCache,
    opts: &'a LayoutOptions,
    (note_pages, marks, totals): (&HashMap<u32, usize>, Option<&Arc<BookmarkPages>>, &Totals),
) -> Ctx<'a> {
    let notes = note_info(doc, opts.hides_deleted(StoryRef::Body), note_pages);
    let notes_hash = hash_of(&{
        let mut v: Vec<_> = notes.iter().map(|(a, b)| (*a, b.n, b.fmt)).collect();
        v.sort_by_key(|(a, ..)| *a);
        v
    });
    Ctx {
        doc,
        numbering: lantern_word_doc::numbering::NumberingIndex::new(&doc.numbering),
        cache,
        opts,
        hide_deleted: opts.hides_deleted(StoryRef::Body),
        counters: Counters::default(),
        fields: FieldCtx {
            page: 1,
            pages: totals.pages,
            section_pages: totals.section(0),
            section: 1,
            notes: Arc::new(notes),
            title: doc.core.title.as_str().into(),
            author: doc.core.creator.as_str().into(),
            filename: opts.filename.clone().unwrap_or_else(|| "".into()),
            filepath: opts.filepath.clone().unwrap_or_else(|| "".into()),
            bookmark_pages: marks.cloned().unwrap_or_default(),
            bookmarks_key: marks_key(marks.map(|m| &**m)),
            output: opts.output_page_refs && marks.is_some(),
            bookmarks: if opts.output_page_refs { Arc::new(bookmark_names(doc)) } else { Arc::default() },
            bookmark_error: opts.bookmark_error.clone().unwrap_or_else(|| BOOKMARK_NOT_DEFINED.into()),
            ..Default::default()
        },
        notes_hash,
        numbers: HashMap::new(),
        eq_count: 0,
        boxes: lantern_word_doc::BoxBudget::default(),
        chains: Default::default(),
        grid: para::Grid::default(),
        uses_totals: false,
        track_totals: true,
        pct_base: None,
        quiet_marks: Vec::new(),
        joined: None,
        stacked_marks: Vec::new(),
        mirror: false,
        table_keys: Vec::new(),
        fitted: HashMap::new(),
        header_tables: HashMap::new(),
        footer_wraps: HashMap::new(),
        pin: None,
        floats_above: HashMap::new(),
        hf: Arc::new(HfLinks::new(doc.sections())),
        alphas: Default::default(),
        header_repeats: 0,
    }
}

/// The blocks whose paragraph mark takes no room: the empty paragraph ending a section that a
/// continuous break follows, and empty paragraphs with hidden marks while hidden text is not shown.
fn section_marks(doc: &Document, opts: &LayoutOptions, sections: &[(usize, &SectionProps)]) -> (Vec<usize>, Vec<usize>) {
    let (stacked, mut quiet): (Vec<_>, Vec<_>) = sections
        .windows(2)
        .filter(|w| w[1].1.start == SectionStart::Continuous)
        .map(|w| w[0].0)
        .filter(|end| doc.body.get(*end).and_then(|b| b.as_para()).is_some_and(|p| p.text.is_empty()))
        .partition(|end| {
            // Only a leading run mark is quiet; later marks stack at the page bottom (Word, #3907).
            end.checked_sub(1).and_then(|i| doc.body.get(i)).and_then(|b| b.as_para()).is_some_and(|p| p.section.is_some() && p.text.is_empty())
        });
    if !opts.show_hidden {
        quiet.extend(doc.body.iter().enumerate().filter_map(|(i, b)| {
            b.as_para().filter(|p| p.mark.hidden == Some(true) && p.plain_text().is_empty() && !has_inline_content(doc, opts, p)).map(|_| i)
        }));
    }
    quiet.sort_unstable();
    quiet.dedup();
    (stacked, quiet)
}

/// An in-line picture, shape or chart, a note reference mark, or a field shown as something other
/// than its result, is visible content with no plain text, so its line keeps its room even when
/// the paragraph mark is hidden (#5288). Not one the layout leaves out (a hidden drawing, or one
/// in hidden or deleted text).
fn has_inline_content(doc: &Document, opts: &LayoutOptions, p: &Paragraph) -> bool {
    let left_out = left_out_objects(doc, p, None, opts.show_hidden, opts.hides_deleted(StoryRef::Body));
    // As the paragraph layout shows a field: its code, a legacy check box, a drop-down's entry.
    let shown_field = |o: &InlineObject| match o {
        InlineObject::Field { code, .. } => {
            *code != opts.field_codes
                || o.legacy_form().is_some_and(|f| matches!(f, LegacyForm::CheckBox { .. }) || f.shown_text().is_some_and(|t| !t.is_empty()))
        }
        _ => false,
    };
    p.objects
        .iter()
        .enumerate()
        .any(|(k, o)| !left_out(k) && (matches!(o, InlineObject::NoteRef { .. }) || (o.frame().is_some() && !o.is_floating()) || shown_field(o)))
}

/// The page the continuous views lay out on: the first section's, as wide as the window (and as
/// high in the reading view), with small margins and one column.
fn reflow_sect(first: &SectionProps, opts: &LayoutOptions) -> SectionProps {
    let mut s = first.clone();
    s.page_w = if opts.web_width.is_finite() { opts.web_width.clamp(144.0, 20_000.0) } else { 300.0 };
    if opts.view == ViewMode::Read {
        s.page_h = if opts.read_height.is_finite() { opts.read_height.clamp(144.0, 20_000.0) } else { 500.0 };
        s.margin_bottom = 18.0;
        s.page_borders = None;
        s.line_numbers = None;
    }
    s.margin_left = 18.0;
    s.margin_right = 18.0;
    s.margin_top = 18.0;
    s.gutter = 0.0;
    s.columns = Default::default();
    s.valign = lantern_word_doc::section::PageVAlign::Top;
    s
}

/// What a share of `from` is a share of, across or down, for a floating object drawn on `page` and
/// anchored in section `si` (`None`: a header's or footer's, laid out upright on the page with its section's own frame), in a layout
/// made with `opts`: as layout sized it, on the page frame it placed that section's objects with
/// there ([`Page::sect_frames`]: as wide as the window in the continuous views, on its side in a
/// turned section). Ungrouping a share-sized group works its members' shares out from it (#9830).
pub fn share_base_on(doc: &Document, page: &Page, si: Option<usize>, opts: &LayoutOptions, from: lantern_word_doc::para::SizeFrom, across: bool) -> f32 {
    let sections = doc.sections();
    let sect: &SectionProps = match si {
        // Headers and footers are laid out upright on the page, with its section's own frame.
        None => match sections.get(page.section) {
            Some((_, s)) => s,
            None => return 0.0,
        },
        Some(si) => match page.sect_frames.iter().rev().find(|(s, _)| *s <= si).or_else(|| page.sect_frames.first()) {
            Some((_, s)) => s,
            None => return 0.0,
        },
    };
    let mirror = doc.settings.mirror_margins && !Mode::of(opts.view).reflow;
    crate::floats::share_base(&crate::page::PageFrame { sect, margin_area: None, origin: (0.0, 0.0), number: page.number, mirror }, from, across)
}
fn new_page_builder<'p>(
    sect: &'p SectionProps,
    page_format: lantern_word_doc::section::NumFormat,
    early: &'p EarlyFloats,
    web: bool,
    settle: bool,
) -> PageBuilder<'p> {
    PageBuilder {
        pages: Vec::new(),
        sect,
        page_format,
        sect_idx: 0,
        col: 0,
        cols: Vec::new(),
        y: 0.0,
        top: 0.0,
        page_top: 0.0,
        bottom: 0.0,
        number: 0,
        web,
        notes: Vec::new(),
        carry: Vec::new(),
        orig_bottom: 0.0,
        prev: None,
        after_break_mark: false,
        joint: None,
        next_starts_page: false,
        restart_at: None,
        excl: Vec::new(),
        float_tables: Vec::new(),
        line_no: 0,
        page_items_start: 0,
        block_marks: Vec::new(),
        page_valign: lantern_word_doc::section::PageVAlign::Top,
        seps: NoteSeps::default(),
        para_end: None,
        behind: Vec::new(),
        front: Vec::new(),
        max_y: 0.0,
        content_bottom: 0.0,
        balance: None,
        relaxed: false,
        col_break_page: None,
        sect_beneath: false,
        beneath: false,
        foot_top: f32::MAX,
        leading_floor: 0.0,
        early,
        seeded: 0,
        framed: Vec::new(),
        settle,
        column_lines: None,
    }
}

#[cfg(test)]
pub(super) fn with_flow_page(doc: &Document, test: impl FnOnce(&mut Ctx<'_>, &mut PageBuilder<'_>)) {
    let mut cache = LayoutCache::new();
    let opts = LayoutOptions::default();
    let mut ctx = new_ctx(doc, &mut cache, &opts, (&HashMap::new(), None, &Totals::first_guess(1)));
    let sect = &doc.last_section;
    let early = EarlyFloats::new();
    let mut page = new_page_builder(sect, sect.page_num_format, &early, false, false);
    page.new_page(0, sect.margin_top);
    test(&mut ctx, &mut page);
}

/// Endnotes in document order, with the section of their reference; placed at the end of a
/// section that keeps them there, else at the end of the document.
fn endnote_queue(ctx: &Ctx) -> VecDeque<(u32, usize)> {
    let mut ids: Vec<(u32, u32, usize)> = ctx
        .fields
        .notes
        .iter()
        .filter(|(id, _)| ctx.doc.parts.get(id).is_some_and(|p| p.kind == lantern_word_doc::PartKind::Endnote))
        .map(|(id, n)| (n.order, *id, n.section))
        .collect();
    ids.sort();
    ids.into_iter().map(|(_, id, sect)| (id, sect)).collect()
}

/// Vertical sections are laid out on their pages turned on their side (see `vertical`).
fn turned_sections(ctx: &mut Ctx, sections: &[(usize, &SectionProps)], web: bool) -> Vec<Option<SectionProps>> {
    sections
        .iter()
        .map(|(_, s)| {
            (!web && s.text_direction.is_turned()).then(|| {
                ctx.fields.page_format = s.page_num_format;
                let top = body_top_for(ctx, s, s.headers.default);
                vertical::unturned_sect(s, top)
            })
        })
        .collect()
}

/// Where section `si`'s pages start and end. Headers and footers left out are linked to the
/// previous section's, and take its room. `fixed`: the margins are the room (continuous views and
/// turned sections).
fn section_tops(ctx: &mut Ctx, hf: &HfLinks, (si, sect): (usize, &SectionProps), fixed: bool) -> Tops {
    ctx.fields.page_format = sect.page_num_format;
    let (heads, feet) = (hf.heads.set(si), hf.feet.set(si));
    let hb = |i: Option<u32>| hf.defining_width(false, si, i);
    let fb = |i: Option<u32>| hf.defining_width(true, si, i);
    let body = if fixed { sect.margin_top.abs() } else { with_pct_base(ctx, hb(heads.default), |c| body_top_for(c, sect, heads.default)) };
    let first = if fixed || !sect.title_page { body } else { with_pct_base(ctx, hb(heads.first), |c| body_top_for(c, sect, heads.first)) };
    let foot = if fixed { f32::MAX } else { with_pct_base(ctx, fb(feet.default), |c| foot_top_for(c, sect, feet.default)) };
    let first_foot = if fixed || !sect.title_page { foot } else { with_pct_base(ctx, fb(feet.first), |c| foot_top_for(c, sect, feet.first)) };
    Tops { body, first, foot, first_foot }
}

/// Set up the walk state for a section before its header and footer room is measured: no grid yet
/// (the previous section's must not leak into headers, footers and separators), the field values
/// and the footnote separators.
fn begin_section_state<'p>(
    ctx: &mut Ctx,
    pb: &mut PageBuilder<'p>,
    (si, sect, page_format): (usize, &'p SectionProps, lantern_word_doc::section::NumFormat),
    totals: &Totals,
    web: bool,
) {
    let doc = ctx.doc;
    ctx.grid = para::Grid::default();
    pb.sect = sect;
    pb.page_format = page_format;
    ctx.fields.page_format = page_format;
    pb.sect_idx = si;
    pb.sect_beneath = doc.note_options(sect, false).pos == lantern_word_doc::section::NotePos::BeneathText;
    if !web && !doc.footnote_separators.is_empty() {
        pb.seps = NoteSeps::new(ctx, &doc.footnote_separators, sect.text_width());
    }
    ctx.fields.section = u32::try_from(si).unwrap_or(u32::MAX).saturating_add(1);
    ctx.fields.section_pages = totals.section(si);
}

/// The section's own grid and line numbering, once its header and footer room is known.
fn apply_section_grid(ctx: &mut Ctx, pb: &mut PageBuilder<'_>, sect: &SectionProps) {
    ctx.grid = para::Grid::of(ctx.doc, sect);
    if sect.line_numbers.as_ref().is_some_and(|l| l.restart == lantern_word_doc::section::LineNumberRestart::Section) {
        pb.line_no = 0;
    }
}

/// The blank page that puts a section on the right side ends the previous section. It is
/// finished here, with the footnotes continued onto it, under that section's margins and
/// footnote separators: the page is the previous section's, and the new section's state is
/// already in place for the page that follows (#5620, as #5291 for the page before the break).
fn end_previous_section<'p>(ctx: &mut Ctx, pb: &mut PageBuilder<'p>, hf: &HfLinks<'p>, si: usize, block: usize, totals: &Totals) {
    let Some((_, prev)) = si.checked_sub(1).and_then(|k| hf.sections.get(k)) else { return };
    pb.sect = prev;
    pb.page_format = prev.page_num_format;
    ctx.fields.page_format = prev.page_num_format;
    pb.sect_idx = si - 1;
    let (ph, pf) = (hf.heads.set(si - 1), hf.feet.set(si - 1));
    let top = body_top_for(ctx, prev, ph.default);
    pb.foot_top = foot_top_for(ctx, prev, pf.default);
    // `begin_section_state` has laid the separators out for the new section's text width.
    let doc = ctx.doc;
    let seps = if doc.footnote_separators.is_empty() {
        None
    } else {
        // The temporary separators are the ending section's, so any SECTION or
        // SECTIONPAGES field in them counts that section — not the following one,
        // whose field context `begin_section_state` has already installed.
        let saved = (ctx.fields.section, ctx.fields.section_pages);
        ctx.fields.section = u32::try_from(si - 1).unwrap_or(u32::MAX).saturating_add(1);
        ctx.fields.section_pages = totals.section(si - 1);
        let built = NoteSeps::new(ctx, &doc.footnote_separators, prev.text_width());
        ctx.fields.section = saved.0;
        ctx.fields.section_pages = saved.1;
        Some(std::mem::replace(&mut pb.seps, built))
    };
    // The filler is the previous section's page for footnote placement too: a note
    // continued onto it sits where that section puts its footnotes, not where the new
    // section (whose state is already in place) puts its own.
    let beneath = std::mem::replace(&mut pb.sect_beneath, doc.note_options(prev, false).pos == lantern_word_doc::section::NotePos::BeneathText);
    pb.new_page(block, top);
    pb.finish_page();
    pb.sect_beneath = beneath;
    if let Some(seps) = seps {
        pb.seps = seps;
    }
}

/// Start the section on a new page, after the blank one that puts it on the right side if any.
fn start_section_page<'p>(ctx: &mut Ctx, pb: &mut PageBuilder<'p>, hf: &HfLinks<'p>, sec: &Sec<'p>, (mode, block): (Mode, usize), totals: &Totals) {
    // A page holds text running one way: a section turning the other way starts a page.
    if !mode.web {
        pb.take_back_break_page();
    }
    let s = &ctx.doc.settings;
    let (filler, restart) = section_side(sec.start, sec.sect.page_num_start, pb.number, pb.pages.len(), s.even_odd_headers, s.mirror_margins);
    if filler && !mode.web {
        end_previous_section(ctx, pb, hf, sec.si, block, totals);
        pb.sect = sec.sect;
        pb.page_format = sec.page_format;
        ctx.fields.page_format = sec.page_format;
        pb.sect_idx = sec.si;
    }
    if restart.is_some() {
        pb.restart_at = restart;
    }
    pb.foot_top = sec.tops.first_foot;
    pb.new_page(block, sec.tops.first);
}

/// Continuous: new column layout below the current text (its tallest column).
fn continue_page(pb: &mut PageBuilder, sect: &SectionProps, block: usize) {
    // Its objects are placed with its own section frame from here down.
    let frame = (pb.sect_idx, Arc::new(sect.clone()));
    if let Some(page) = pb.pages.last_mut() {
        page.sect_frames.push(frame);
    }
    pb.close_column_lines();
    pb.cols = sect.column_boxes();
    pb.col = 0;
    pb.top = pb.text_bottom();
    pb.y = pb.top;
    pb.max_y = pb.top;
    pb.open_column_lines(block);
}

/// Whether the section's last page balances its columns (see [`balance_columns`]), and set what
/// the builder needs to know about the sections after it. Newspaper columns are balanced when the
/// next section starts on the same page (a continuous break), as in Word. That page is laid out
/// again from the start of the block that reaches it, with shorter columns.
fn prepare_section_end(pb: &mut PageBuilder, sections: &[(usize, &SectionProps)], (si, web): (usize, bool)) -> bool {
    let next = sections.get(si + 1).map(|(_, s)| s.start);
    // An ODF section may ask for balanced columns at the end of the document too, or for none.
    let follows = match pb.sect.balance_columns {
        None => next == Some(SectionStart::Continuous),
        Some(true) => next.is_none() || next == Some(SectionStart::Continuous),
        Some(false) => false,
    };
    let balance = !web && pb.cols.len() > 1 && pb.sect.valign == lantern_word_doc::section::PageVAlign::Top && follows;
    pb.col_break_page = None;
    pb.next_starts_page = !web && next.is_some_and(|s| s != SectionStart::Continuous);
    balance
}

fn place_block(ctx: &mut Ctx, pb: &mut PageBuilder, outline: &Option<OutlinePass>, block: usize, body_top: f32) {
    let Some(b) = ctx.doc.body.get(block) else { return };
    match (&**b, outline) {
        (Block::Para(p), Some(o)) => place_outline_para(ctx, pb, p, block, o),
        (Block::Table(_), Some(o)) if o.hidden.get(block).copied().unwrap_or(false) => {}
        (Block::Para(p), None) => place_para(ctx, pb, p, block, body_top),
        (Block::Table(t), _) => place_table(ctx, pb, t, block, body_top),
    }
    after_block(ctx, block);
}

/// After body block `block` is placed: where it ends a section, the lists that start over after
/// a section break do (#7382). Every pass that places blocks in order calls it.
fn after_block(ctx: &mut Ctx, block: usize) {
    if let Some(Block::Para(p)) = ctx.doc.body.get(block).map(|b| &**b)
        && p.section.is_some()
    {
        ctx.counters.section_break(&ctx.doc.numbering);
    }
}

/// Place the blocks from `block` to `last`, balancing the columns of the last page if asked.
/// Returns the block after them and the text boxes laid out in the balancing attempts thrown away.
fn place_section_blocks<'p>(
    ctx: &mut Ctx,
    pb: &mut PageBuilder<'p>,
    outline: &Option<OutlinePass>,
    (mut block, last): (usize, usize),
    (balance, body_top): (bool, f32),
) -> (usize, usize) {
    let mut from = balance.then(|| (block, Snap::take(pb, ctx)));
    while block <= last && ctx.doc.body.get(block).is_some() {
        let before = balance.then(|| (pb.pages.len(), Snap::take(pb, ctx)));
        pb.mark_block();
        place_block(ctx, pb, outline, block, body_top);
        if let Some((pages, snap)) = before
            && pb.pages.len() != pages
        {
            from = Some((block, snap));
        }
        block += 1;
    }
    let discarded = from.map_or(0, |(first, snap)| balance_columns(ctx, pb, (first, block), &snap, body_top));
    (block, discarded)
}

/// Endnotes at the end of the section: those referenced so far.
fn section_endnotes(ctx: &mut Ctx, pb: &mut PageBuilder, endnotes: &mut VecDeque<(u32, usize)>, (sect, si, block): (&SectionProps, usize, usize)) {
    if ctx.doc.note_options(sect, true).pos != lantern_word_doc::section::NotePos::SectEnd || pb.pages.is_empty() {
        return;
    }
    let mut here = Vec::new();
    while let Some((id, _)) = endnotes.front().filter(|(_, s)| *s <= si).copied() {
        endnotes.pop_front();
        here.push(id);
    }
    place_endnotes(ctx, pb, here, block.saturating_sub(1));
}

/// Finish the pages: vertical alignment, the footnotes still continuing after the last page
/// (each page takes at least a line of the first note, so this ends; the cap is a backstop), and
/// the turned pages of vertical sections.
fn finish_pages(pb: PageBuilder, doc: &Document, sections: &[(usize, &SectionProps)], web: bool) -> Vec<Page> {
    let mut pb = pb;
    // Each page is aligned once, before its notes go on it: `finish_page` leaves the page
    // top-aligned after, so a page of continued notes isn't moved down again past the bottom
    // margin when the next one starts.
    pb.finish_page();
    let last_block = doc.body.len().saturating_sub(1);
    for _ in 0..MAX_NOTE_PAGES {
        if pb.carry.is_empty() {
            break;
        }
        let top = pb.top;
        pb.new_page(last_block, top);
        pb.finish_page();
    }
    pb.carry.clear();
    pb.raise_front();
    let mut pages = pb.pages;
    if !web {
        for p in &mut pages {
            if let Some((_, s)) = sections.get(p.section) {
                vertical::turn_page(p, s.text_direction, s);
            }
        }
    }
    pages
}

/// The web page is one long page as high as its text.
fn fit_web_page(pages: &mut [Page]) {
    let Some(p) = pages.first_mut() else { return };
    let bottom = p
        .items
        .iter()
        .filter_map(|it| if let Placed::Lines { y, para, l0, l1, .. } = it { item_bottom(*y, para, *l0, *l1) } else { None })
        .fold(0.0f32, f32::max);
    p.h = bottom + 36.0;
}

/// The floats found above their anchors, if they aren't all in the `early` floats' wrap areas.
fn uncovered_floats(ctx: &mut Ctx, early: &EarlyFloats) -> Option<EarlyFloats> {
    let mut above: Vec<((usize, usize), usize, WrapArea)> =
        ctx.floats_above.drain().filter_map(|(k, v)| v.map(|(page, area)| (k, page, area))).collect();
    above.sort_by_key(|(k, ..)| *k);
    let mut found = EarlyFloats::new();
    for ((block, oi), page, area) in above {
        found.entry(page).or_default().push((block, oi, area));
    }
    (!early_covered(&found, early)).then_some(found)
}

/// Fill in what depends on the finished pagination: page totals and page references in headers
/// and footers (they don't make the body lay out again), mirrored margins. The totals found if the
/// body must be laid out again for them.
fn fill_headers_footers(
    ctx: &mut Ctx,
    pages: &mut [Page],
    sections: &[(usize, &SectionProps)],
    (totals, may_repeat): (&Totals, bool),
) -> Option<Totals> {
    let found = Totals::of(pages, sections);
    if ctx.uses_totals && may_repeat && found != *totals {
        return Some(found);
    }
    ctx.track_totals = false;
    if headers_footers_refer_to_pages(ctx.doc) {
        let marks = bookmark_pages(ctx.doc, pages, sections);
        ctx.fields.bookmarks_key = marks_key(Some(&marks));
        ctx.fields.bookmark_pages = Arc::new(marks);
        // The pages are known now: output shows a reference to a missing bookmark as Word does.
        ctx.fields.output = ctx.opts.output_page_refs;
    }
    headers_footers(ctx, pages, sections, &found);
    if ctx.doc.settings.mirror_margins {
        mirror_even_pages(pages, sections);
    }
    None
}

/// Evict paragraph layouts that weren't used this pass if the cache accumulated too many stale entries.
fn evict_unused(cache: &mut LayoutCache) {
    if cache.paras.len() + cache.measures.len() > cache.used.len() + cache.used.len().clamp(512, 1024) {
        let used = std::mem::take(&mut cache.used);
        cache.paras.retain(|k, _| used.contains(k));
        cache.measures.retain(|k, _| used.contains(k));
        if cache.paras.capacity() > cache.paras.len().max(512) * 4 {
            cache.paras.shrink_to(cache.paras.len() * 2);
        }
        if cache.measures.capacity() > cache.measures.len().max(256) * 4 {
            cache.measures.shrink_to(cache.measures.len() * 2);
        }
        cache.used = used;
    }
}

fn index_lines(pages: &[Page]) -> HashMap<(StoryRef, Path), Vec<(usize, usize)>> {
    let mut index: HashMap<(StoryRef, Path), Vec<(usize, usize)>> = HashMap::new();
    for (pi, p) in pages.iter().enumerate() {
        for (ii, it) in p.items.iter().enumerate() {
            if let Placed::Lines { story, path, .. } = it {
                index.entry((*story, path.clone())).or_default().push((pi, ii));
            }
        }
    }
    index
}

/// One layout pass, numbering footnotes restarted on each page by `note_pages` ([`note_info`]),
/// with `totals` assumed for the page totals in the body, `marks` for the pages its `PAGEREF`s
/// show and `chain_even` for the share-sized linked boxes on even pages
/// ([`textbox::chain_pages`]). With `may_repeat`, a pass whose body shows totals that turn out different asks to be
/// done again. Pages start with the wrap areas of the `early` floats; with `may_rewrap`, a pass
/// that finds others asks to be done again.
pub(crate) fn layout_pass(
    doc: &Document,
    cache: &mut LayoutCache,
    opts: &LayoutOptions,
    (note_pages, marks, chain_even): (&HashMap<u32, usize>, Option<&Arc<BookmarkPages>>, &Arc<std::collections::BTreeSet<u32>>),
    totals: &Totals,
    may_repeat: bool,
    (early, may_rewrap): (&EarlyFloats, bool),
) -> Pass {
    reset_cache(doc, cache, opts);
    let mut ctx = new_ctx(doc, cache, opts, (note_pages, marks, totals));
    ctx.chains = textbox::Chains::with_even(Arc::clone(chain_even));
    let hf = Arc::clone(&ctx.hf);
    let sections = &hf.sections;
    let mode = Mode::of(opts.view);
    ctx.mirror = doc.settings.mirror_margins && !mode.reflow;
    (ctx.stacked_marks, ctx.quiet_marks) = section_marks(doc, opts, sections);
    let outline = (opts.view == ViewMode::Outline).then(|| OutlinePass::new(doc, opts.outline.clone().unwrap_or_default()));
    let default_sect = SectionProps::default();
    let first_sect = sections.first().map_or(&default_sect, |(_, s)| *s);
    let web_sect = mode.reflow.then(|| reflow_sect(first_sect, opts));
    let sect_ref = web_sect.as_ref().unwrap_or(first_sect);
    let mut pb = new_page_builder(sect_ref, first_sect.page_num_format, early, mode.web, !may_rewrap && !mode.reflow);
    let mut endnotes = endnote_queue(&ctx);
    // Text boxes laid out in balancing attempts that were thrown away.
    let mut boxes_discarded = 0usize;
    let mut block = 0usize;
    let turned = turned_sections(&mut ctx, sections, mode.web);
    let mut prev_turn = TextDirection::Horizontal;
    for (si, (end, sect)) in sections.iter().enumerate() {
        let page_format = sect.page_num_format;
        let turn = if mode.reflow { TextDirection::Horizontal } else { sect.text_direction };
        let sect: &SectionProps = match turned.get(si) {
            Some(Some(t)) => t,
            _ if mode.reflow => sect_ref,
            _ => sect,
        };
        let start = if si == 0 { SectionStart::NextPage } else { sect.start };
        if !mode.web && !pb.pages.is_empty() && (start != SectionStart::Continuous || turn != prev_turn) {
            // The page the section before ends on is finished with its own margins and footnote
            // separators, before this section's replace them: the footnotes pending on it
            // belong to the section whose page it is (#5289).
            pb.finish_page();
        }
        // This section's fields and separators, without the previous section's grid, before its
        // header and footer room is measured; its own grid once that room is known (#4501).
        begin_section_state(&mut ctx, &mut pb, (si, sect, page_format), totals, mode.web);
        let tops = section_tops(&mut ctx, &hf, (si, sect), mode.reflow || turn.is_turned());
        // Measuring the room took the (reflow) section's own number format; the body keeps the
        // document section's.
        ctx.fields.page_format = page_format;
        apply_section_grid(&mut ctx, &mut pb, sect);
        let sec = Sec { si, sect, page_format, start, tops };
        if mode.web && si > 0 {
            // one long page
        } else if pb.pages.is_empty() || start != SectionStart::Continuous || turn != prev_turn {
            start_section_page(&mut ctx, &mut pb, &hf, &sec, (mode, block), totals);
        } else {
            continue_page(&mut pb, sect, block);
        }
        prev_turn = turn;
        pb.foot_top = sec.tops.foot;
        let last = (*end).min(doc.body.len().saturating_sub(1));
        let balance = prepare_section_end(&mut pb, sections, (si, mode.web));
        let (next, discarded) = place_section_blocks(&mut ctx, &mut pb, &outline, (block, last), (balance, sec.tops.body));
        (block, boxes_discarded) = (next, boxes_discarded + discarded);
        section_endnotes(&mut ctx, &mut pb, &mut endnotes, (sect, si, block));
    }
    if pb.pages.is_empty() {
        pb.new_page(0, sect_ref.margin_top.abs());
    }
    // The rest of the endnotes after the last paragraph.
    let rest: Vec<u32> = endnotes.into_iter().map(|(id, _)| id).collect();
    place_endnotes(&mut ctx, &mut pb, rest, block);
    let mut pages = finish_pages(pb, doc, sections, mode.web);
    if mode.web {
        fit_web_page(&mut pages);
    }
    ctx.grid = para::Grid::default();
    if !mode.reflow
        && may_rewrap
        && let Some(found) = uncovered_floats(&mut ctx, early)
    {
        return Pass::Rewrap(found);
    }
    if !mode.reflow
        && let Some(found) = fill_headers_footers(&mut ctx, &mut pages, sections, (totals, may_repeat))
    {
        return Pass::Again(found);
    }
    evict_unused(ctx.cache);
    let mut lay = DocLayout { index: index_lines(&pages), pages, ms: 0.0, text_boxes: 0 };
    if opts.comment_balloons && !mode.web {
        balloons::add(&mut ctx, &mut lay);
    }
    lay.text_boxes = ctx.boxes.total().saturating_sub(boxes_discarded);
    Pass::Done(lay)
}

/// Pagination state saved before a block, to lay the blocks from there out again (balancing
/// columns): the builder without its pages, how far its last page had got, and the walk state.
struct Snap<'a> {
    pb: PageBuilder<'a>,
    pages: usize,
    items: usize,
    behind: usize,
    counters: Counters,
    eq_count: u32,
    page_field: u32,
    boxes: usize,
    header_repeats: usize,
}

impl<'a> Snap<'a> {
    fn take(pb: &mut PageBuilder<'a>, ctx: &Ctx) -> Self {
        // The pages stay out of the copy: it would cost the whole document per block.
        let (pages, behind, front) = (std::mem::take(&mut pb.pages), std::mem::take(&mut pb.behind), std::mem::take(&mut pb.front));
        let copy = pb.clone();
        (pb.pages, pb.behind, pb.front) = (pages, behind, front);
        Snap {
            pb: copy,
            pages: pb.pages.len(),
            items: pb.pages.last().map_or(0, |p| p.items.len()),
            behind: pb.behind.last().copied().unwrap_or(0),
            counters: ctx.counters.clone(),
            eq_count: ctx.eq_count,
            page_field: ctx.fields.page,
            boxes: ctx.boxes.total(),
            header_repeats: ctx.header_repeats,
        }
    }

    /// Go back to this state: drop the pages added since and what was added to the last one
    /// (appended, or inserted at the front behind the text).
    fn restore(&self, pb: &mut PageBuilder<'a>, ctx: &mut Ctx) {
        let (mut pages, mut behind, mut front) = (std::mem::take(&mut pb.pages), std::mem::take(&mut pb.behind), std::mem::take(&mut pb.front));
        pages.truncate(self.pages);
        behind.truncate(self.pages);
        front.truncate(self.pages);
        // The objects in front of the text that were added to the last page since go with them.
        let kept = self.items.saturating_sub(self.behind);
        if let Some(f) = front.last_mut() {
            f.retain(|r| r.end <= kept);
        }
        if let Some(pg) = pages.last_mut() {
            let k = behind.last().copied().unwrap_or(0).saturating_sub(self.behind).min(pg.items.len());
            pg.items.drain(..k);
            pg.items.truncate(self.items);
        }
        if let Some(b) = behind.last_mut() {
            *b = self.behind;
        }
        *pb = self.pb.clone();
        (pb.pages, pb.behind, pb.front) = (pages, behind, front);
        ctx.counters = self.counters.clone();
        ctx.eq_count = self.eq_count;
        ctx.fields.page = self.page_field;
        ctx.header_repeats = self.header_repeats;
    }
}

/// One balancing pass: blocks `first..end` laid out again from `snap` with the columns on `page`
/// ending `h` below `top`; true if the page's text fits them.
fn balance_pass<'a>(
    ctx: &mut Ctx,
    pb: &mut PageBuilder<'a>,
    snap: &Snap<'a>,
    (first, end): (usize, usize),
    (page, top, h): (usize, f32, f32),
    body_top: f32,
) -> bool {
    let relaxed = pb.relaxed;
    snap.restore(pb, ctx);
    pb.relaxed = relaxed;
    pb.balance = Some((page, h));
    pb.cap_columns();
    for block in first..end {
        match ctx.doc.body.get(block).map(|b| &**b) {
            Some(Block::Para(p)) => place_para(ctx, pb, p, block, body_top),
            Some(Block::Table(t)) => place_table(ctx, pb, t, block, body_top),
            None => break,
        }
        after_block(ctx, block);
        // Spilled onto another page: too short (and no need to lay out the rest).
        if pb.pages.len() > page + 1 {
            break;
        }
    }
    pb.balance = None;
    pb.cap_columns();
    pb.pages.len() == page + 1 && pb.content_bottom <= top + h + 0.5
}

/// Balancing lays out at most this many pages again per pass (a block reaching the last page
/// from further back is left unbalanced), so its cost stays a small multiple of one page.
const BALANCE_MAX_PAGES: usize = 16;

/// Passes of the binary search on the column height (enough for well under a point).
const BALANCE_PASSES: usize = 12;

/// Balance the columns on the last page of a section followed by a continuous break, as Word
/// does: lay blocks `first..end` out again from `snap` (taken before `first`) with the shortest
/// columns that still hold that page's text — a binary search on the column height, where a
/// height fits when nothing moves to another page and nothing (an unsplittable row, a line
/// taller than the column) runs past it. Keep-together, keep-with-next and widow/orphan control
/// apply as usual, so the columns may come out a little uneven. Not balanced: a page with an
/// explicit column break, which says where the columns end. Returns the text boxes laid out in the
/// passes thrown away.
fn balance_columns<'a>(ctx: &mut Ctx, pb: &mut PageBuilder<'a>, blocks: (usize, usize), snap: &Snap<'a>, body_top: f32) -> usize {
    let page = pb.pages.len().saturating_sub(1);
    let ncols = pb.cols.len().max(1) as f32;
    let top = pb.top;
    let full = pb.uncapped_bottom() - top;
    let used = pb.content_bottom.min(pb.uncapped_bottom()) - top;
    if pb.col_break_page == Some(page)
        || snap.pages == 0
        || (page + 1).saturating_sub(snap.pages) > BALANCE_MAX_PAGES
        || used <= 1.0
        || full <= 1.0
        || pb.cols.len() < 2
    {
        return 0;
    }
    let pass = |ctx: &mut Ctx, pb: &mut PageBuilder<'a>, h: f32| balance_pass(ctx, pb, snap, blocks, (page, top, h), body_top);
    // The text on the page fills `ncols` columns at least `used / ncols` high; the original layout
    // (`full`) fits, and so, nearly always, do columns as high as its tallest one.
    let mut lo = (used / ncols - 1.0).max(0.0);
    let mut hi = full;
    let mut last = None;
    let discard = |ctx: &Ctx| ctx.boxes.total().saturating_sub(snap.boxes);
    let mut thrown = discard(ctx);
    if used < full - 0.5 {
        let ok = pass(ctx, pb, used);
        if ok {
            hi = used;
        }
        last = Some((used, ok));
    }
    for _ in 0..BALANCE_PASSES {
        if hi - lo <= 1.0 {
            break;
        }
        let mid = (lo + hi) / 2.0;
        thrown = discard(ctx);
        let ok = pass(ctx, pb, mid);
        if ok {
            hi = mid;
        } else {
            lo = mid;
        }
        last = Some((mid, ok));
    }
    // End on the best height (the full column, as laid out first, when none was shorter).
    let mut fits = true;
    if last != Some((hi, true)) {
        thrown = discard(ctx);
        fits = pass(ctx, pb, hi);
        if !fits && hi < full {
            thrown = discard(ctx);
            fits = pass(ctx, pb, full);
        }
    }
    // From Word 2013's layout the strict widow/orphan and keep rules (`Flow::strict_widow_control`)
    // can push text past even the full column (on a page whose columns are only a couple of lines
    // high, where moving a line on to the next column never helps). The layout first made, without
    // them, always fit it, so lay the page out as it was then rather than leave the pass that
    // spilled to a new page.
    if !fits {
        thrown = discard(ctx);
        pb.relaxed = true;
        pass(ctx, pb, full);
        pb.relaxed = false;
    }
    thrown
}

/// Progress of a progressive layout pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutProgress {
    pub blocks_done: usize,
    pub blocks_total: usize,
    pub pages_done: usize,
}

/// Result of one progressive layout slice.
pub enum LayoutSlice {
    Partial { layout: DocLayout, progress: LayoutProgress },
    Done(DocLayout),
}

#[derive(Clone)]
struct SavedBuilder {
    pages: Vec<Page>,
    page_format: lantern_word_doc::section::NumFormat,
    sect_idx: usize,
    col: usize,
    cols: Vec<(f32, f32)>,
    y: f32,
    top: f32,
    page_top: f32,
    bottom: f32,
    number: u32,
    web: bool,
    notes: Vec<super::notes::NoteBox>,
    carry: Vec<super::notes::NoteBox>,
    orig_bottom: f32,
    prev: Option<(String, bool, f32, bool, bool)>,
    after_break_mark: bool,
    joint: Option<super::boxes::Joint>,
    next_starts_page: bool,
    restart_at: Option<u32>,
    excl: Vec<WrapArea>,
    float_tables: Vec<super::Rect>,
    line_no: u32,
    page_items_start: usize,
    block_marks: Vec<usize>,
    page_valign: lantern_word_doc::section::PageVAlign,
    seps: NoteSeps,
    para_end: Option<(usize, usize, f32)>,
    behind: Vec<usize>,
    front: Vec<Vec<std::ops::Range<usize>>>,
    max_y: f32,
    content_bottom: f32,
    balance: Option<(usize, f32)>,
    relaxed: bool,
    col_break_page: Option<usize>,
    sect_beneath: bool,
    beneath: bool,
    foot_top: f32,
    leading_floor: f32,
    seeded: usize,
    framed: Vec<super::Rect>,
    settle: bool,
    column_lines: Option<super::page::ColumnLines>,
}

impl SavedBuilder {
    fn from_pb(pb: &mut PageBuilder<'_>) -> Self {
        SavedBuilder {
            pages: std::mem::take(&mut pb.pages),
            page_format: pb.page_format,
            sect_idx: pb.sect_idx,
            col: pb.col,
            cols: std::mem::take(&mut pb.cols),
            y: pb.y,
            top: pb.top,
            page_top: pb.page_top,
            bottom: pb.bottom,
            number: pb.number,
            web: pb.web,
            notes: std::mem::take(&mut pb.notes),
            carry: std::mem::take(&mut pb.carry),
            orig_bottom: pb.orig_bottom,
            prev: pb.prev.take(),
            after_break_mark: pb.after_break_mark,
            joint: pb.joint.take(),
            next_starts_page: pb.next_starts_page,
            restart_at: pb.restart_at,
            excl: std::mem::take(&mut pb.excl),
            float_tables: std::mem::take(&mut pb.float_tables),
            line_no: pb.line_no,
            page_items_start: pb.page_items_start,
            block_marks: std::mem::take(&mut pb.block_marks),
            page_valign: pb.page_valign,
            seps: std::mem::take(&mut pb.seps),
            para_end: pb.para_end,
            behind: std::mem::take(&mut pb.behind),
            front: std::mem::take(&mut pb.front),
            max_y: pb.max_y,
            content_bottom: pb.content_bottom,
            balance: pb.balance,
            relaxed: pb.relaxed,
            col_break_page: pb.col_break_page,
            sect_beneath: pb.sect_beneath,
            beneath: pb.beneath,
            foot_top: pb.foot_top,
            leading_floor: pb.leading_floor,
            seeded: pb.seeded,
            framed: std::mem::take(&mut pb.framed),
            settle: pb.settle,
            column_lines: pb.column_lines.take(),
        }
    }

    fn into_pb<'p>(self, sect: &'p SectionProps, early: &'p EarlyFloats) -> PageBuilder<'p> {
        PageBuilder {
            pages: self.pages,
            sect,
            page_format: self.page_format,
            sect_idx: self.sect_idx,
            col: self.col,
            cols: self.cols,
            y: self.y,
            top: self.top,
            page_top: self.page_top,
            bottom: self.bottom,
            number: self.number,
            web: self.web,
            notes: self.notes,
            carry: self.carry,
            orig_bottom: self.orig_bottom,
            prev: self.prev,
            after_break_mark: self.after_break_mark,
            joint: self.joint,
            next_starts_page: self.next_starts_page,
            restart_at: self.restart_at,
            excl: self.excl,
            float_tables: self.float_tables,
            line_no: self.line_no,
            page_items_start: self.page_items_start,
            block_marks: self.block_marks,
            page_valign: self.page_valign,
            seps: self.seps,
            para_end: self.para_end,
            behind: self.behind,
            front: self.front,
            max_y: self.max_y,
            content_bottom: self.content_bottom,
            balance: self.balance,
            relaxed: self.relaxed,
            col_break_page: self.col_break_page,
            sect_beneath: self.sect_beneath,
            beneath: self.beneath,
            foot_top: self.foot_top,
            leading_floor: self.leading_floor,
            early,
            seeded: self.seeded,
            framed: self.framed,
            settle: self.settle,
            column_lines: self.column_lines,
        }
    }
}

struct SavedCtx {
    counters: Counters,
    fields: FieldCtx,
    notes_hash: u64,
    numbers: HashMap<u32, Arc<super::ParaLayout>>,
    eq_count: u32,
    boxes: lantern_word_doc::BoxBudget,
    chains: textbox::Chains,
    grid: para::Grid,
    hide_deleted: super::HideDeleted,
    uses_totals: bool,
    track_totals: bool,
    pct_base: Option<f32>,
    quiet_marks: Vec<usize>,
    joined: Option<super::ctx::Joining>,
    stacked_marks: Vec<usize>,
    mirror: bool,
    table_keys: Vec<(para::CellText, u64)>,
    pin: Option<super::ctx::Pin>,
    footer_wraps: HashMap<(usize, u32, bool), Vec<WrapArea>>,
    header_tables: HashMap<(usize, u32, bool), Vec<super::Rect>>,
    fitted: HashMap<(u32, u32, (u32, u32, u32, u32, u64, lantern_word_doc::section::NumFormat)), Option<f32>>,
    floats_above: HashMap<(usize, usize), Option<(usize, WrapArea)>>,
    alphas: super::contour::Alphas,
    header_repeats: usize,
}

impl SavedCtx {
    fn from_ctx(ctx: &mut Ctx<'_>) -> Self {
        SavedCtx {
            counters: std::mem::take(&mut ctx.counters),
            fields: std::mem::take(&mut ctx.fields),
            notes_hash: ctx.notes_hash,
            numbers: std::mem::take(&mut ctx.numbers),
            eq_count: ctx.eq_count,
            boxes: std::mem::take(&mut ctx.boxes),
            chains: std::mem::take(&mut ctx.chains),
            grid: std::mem::take(&mut ctx.grid),
            hide_deleted: ctx.hide_deleted,
            uses_totals: ctx.uses_totals,
            track_totals: ctx.track_totals,
            pct_base: ctx.pct_base,
            quiet_marks: std::mem::take(&mut ctx.quiet_marks),
            joined: ctx.joined.take(),
            stacked_marks: std::mem::take(&mut ctx.stacked_marks),
            mirror: ctx.mirror,
            table_keys: std::mem::take(&mut ctx.table_keys),
            pin: ctx.pin.take(),
            footer_wraps: std::mem::take(&mut ctx.footer_wraps),
            header_tables: std::mem::take(&mut ctx.header_tables),
            fitted: std::mem::take(&mut ctx.fitted),
            floats_above: std::mem::take(&mut ctx.floats_above),
            alphas: std::mem::take(&mut ctx.alphas),
            header_repeats: ctx.header_repeats,
        }
    }

    fn into_ctx<'a>(self, doc: &'a Document, cache: &'a mut LayoutCache, opts: &'a LayoutOptions, hf: Arc<HfLinks<'a>>) -> Ctx<'a> {
        Ctx {
            doc,
            numbering: lantern_word_doc::numbering::NumberingIndex::new(&doc.numbering),
            cache,
            opts,
            counters: self.counters,
            fields: self.fields,
            notes_hash: self.notes_hash,
            numbers: self.numbers,
            eq_count: self.eq_count,
            boxes: self.boxes,
            chains: self.chains,
            grid: self.grid,
            hide_deleted: self.hide_deleted,
            uses_totals: self.uses_totals,
            track_totals: self.track_totals,
            pct_base: self.pct_base,
            quiet_marks: self.quiet_marks,
            joined: self.joined,
            stacked_marks: self.stacked_marks,
            mirror: self.mirror,
            table_keys: self.table_keys,
            pin: self.pin,
            footer_wraps: self.footer_wraps,
            header_tables: self.header_tables,
            fitted: self.fitted,
            floats_above: self.floats_above,
            hf,
            alphas: self.alphas,
            header_repeats: self.header_repeats,
        }
    }
}

#[derive(Clone)]
struct SavedSnap {
    pb: SavedBuilder,
    pages: usize,
    items: usize,
    behind: usize,
    counters: Counters,
    eq_count: u32,
    page_field: u32,
    boxes: usize,
    header_repeats: usize,
}

impl SavedSnap {
    fn from_snap(mut s: Snap<'_>) -> Self {
        SavedSnap {
            pb: SavedBuilder::from_pb(&mut s.pb),
            pages: s.pages,
            items: s.items,
            behind: s.behind,
            counters: s.counters,
            eq_count: s.eq_count,
            page_field: s.page_field,
            boxes: s.boxes,
            header_repeats: s.header_repeats,
        }
    }

    fn into_snap<'a>(self, sect: &'a SectionProps, early: &'a EarlyFloats) -> Snap<'a> {
        Snap {
            pb: self.pb.into_pb(sect, early),
            pages: self.pages,
            items: self.items,
            behind: self.behind,
            counters: self.counters,
            eq_count: self.eq_count,
            page_field: self.page_field,
            boxes: self.boxes,
            header_repeats: self.header_repeats,
        }
    }
}

struct PassState {
    mode: Mode,
    outline: Option<OutlinePass>,
    first_sect: SectionProps,
    web_sect: Option<SectionProps>,
    turned: Vec<Option<SectionProps>>,
    endnotes: VecDeque<(u32, usize)>,
    boxes_discarded: usize,
    block: usize,
    si: usize,
    section_started: bool,
    section_last: usize,
    section_balance: bool,
    section_body_top: f32,
    section_from: Option<(usize, SavedSnap)>,
    prev_turn: TextDirection,
    builder: SavedBuilder,
    ctx: SavedCtx,
}

#[derive(Clone)]
struct PageCheckpoint {
    page_idx: usize,
    pb_len: usize,
    last_page: Option<(Page, usize, Vec<std::ops::Range<usize>>)>,
    si: usize,
    block: usize,
    section_started: bool,
    section_last: usize,
    section_balance: bool,
    section_body_top: f32,
    section_from: Option<(usize, SavedSnap)>,
    prev_turn: TextDirection,
    endnotes: VecDeque<(u32, usize)>,
    boxes_discarded: usize,
    builder: SavedBuilder,
    counters: Counters,
    fields: FieldCtx,
    notes_hash: u64,
    eq_count: u32,
    boxes: lantern_word_doc::BoxBudget,
    grid: para::Grid,
    hide_deleted: super::HideDeleted,
    uses_totals: bool,
    track_totals: bool,
    pct_base: Option<f32>,
    joined: Option<super::ctx::Joining>,
    mirror: bool,
    pin: Option<super::ctx::Pin>,
    floats_above: HashMap<(usize, usize), Option<(usize, WrapArea)>>,
    header_repeats: usize,
}

/// Cached pagination state for incremental repagination from the changed page.
pub struct IncrementalLayout {
    env_hash: u64,
    opts: LayoutOptions,
    body: super::Blocks,
    sections: Vec<SectionProps>,
    last_section: SectionProps,
    parts: std::collections::BTreeMap<u32, lantern_word_doc::Part>,
    settings: lantern_word_doc::Settings,
    core_title: String,
    core_creator: String,
    footnote_separators: lantern_word_doc::NoteSeparators,
    endnote_separators: lantern_word_doc::NoteSeparators,
    comments: std::collections::BTreeMap<u32, lantern_word_doc::Comment>,
    revisions: Vec<lantern_word_doc::Revision>,
    media: std::collections::BTreeMap<String, Arc<Vec<u8>>>,
    mode: Mode,
    first_sect: SectionProps,
    web_sect: Option<SectionProps>,
    turned: Vec<Option<SectionProps>>,
    totals: Totals,
    early: EarlyFloats,
    note_pages: HashMap<u32, usize>,
    marks: Option<Arc<BookmarkPages>>,
    chain_even: Arc<std::collections::BTreeSet<u32>>,
    raw_pages: Vec<Page>,
    raw_behind: Vec<usize>,
    raw_front: Vec<Vec<std::ops::Range<usize>>>,
    checkpoints: Vec<PageCheckpoint>,
}

/// Resumable multi-pass document layout.
pub struct ProgressiveLayout {
    t0: f64,
    opts: LayoutOptions,
    per_page: bool,
    note_pages: HashMap<u32, usize>,
    note_passes: usize,
    totals: Totals,
    passes: usize,
    early: EarlyFloats,
    rewraps: usize,
    page_refs: bool,
    marks: Option<Arc<BookmarkPages>>,
    mark_passes: usize,
    chain_even: Arc<std::collections::BTreeSet<u32>>,
    chain_passes: usize,
    active: Option<PassState>,
    blocks_done: usize,
    blocks_total: usize,
    pages_done: usize,
    resumed: bool,
    resumed_from_page: usize,
    blocks_laid_out: usize,
    checkpoints: Vec<PageCheckpoint>,
}

impl ProgressiveLayout {
    /// Start a progressive layout for `doc` with `opts`.
    pub fn start(doc: &Document, opts: LayoutOptions) -> Self {
        let t0 = now_ms();
        let per_page = opts.view == ViewMode::Print
            && doc.sections().iter().any(|(_, s)| doc.note_options(s, false).num_restart == lantern_word_doc::section::NoteRestart::EachPage);
        let totals = Totals::first_guess(doc.sections().len());
        let page_refs = opts.output_page_refs && super::headers::flow_refers_to_pages(doc);
        ProgressiveLayout {
            t0,
            opts,
            per_page,
            note_pages: HashMap::new(),
            note_passes: 1,
            totals,
            passes: 0,
            early: EarlyFloats::new(),
            rewraps: 0,
            page_refs,
            marks: None,
            mark_passes: 0,
            chain_even: Arc::new(std::collections::BTreeSet::new()),
            chain_passes: 0,
            active: None,
            blocks_done: 0,
            blocks_total: doc.body.len(),
            pages_done: 0,
            resumed: false,
            resumed_from_page: 0,
            blocks_laid_out: 0,
            checkpoints: Vec::new(),
        }
    }

    /// Start a progressive layout, resuming from the changed page if `cache` holds a
    /// compatible previous pagination state.
    pub fn resume_or_start(doc: &Document, cache: &mut LayoutCache, opts: LayoutOptions) -> Self {
        if let Some(prog) = try_resume(doc, cache, &opts) {
            cache.used.clear();
            return prog;
        }
        Self::start(doc, opts)
    }

    /// Page index this layout resumed from (`0` for a cold full layout).
    pub fn resumed_from_page(&self) -> usize {
        self.resumed_from_page
    }

    /// Number of body blocks placed during this layout pass.
    pub fn blocks_laid_out(&self) -> usize {
        self.blocks_laid_out
    }

    pub fn progress(&self) -> LayoutProgress {
        LayoutProgress { blocks_done: self.blocks_done, blocks_total: self.blocks_total, pages_done: self.pages_done }
    }

    pub fn opts(&self) -> &LayoutOptions {
        &self.opts
    }

    /// Finish the remaining layout synchronously.
    pub fn finish(mut self, doc: &Document, cache: &mut LayoutCache) -> DocLayout {
        loop {
            match self.step(doc, cache, usize::MAX, f64::INFINITY) {
                LayoutSlice::Done(lay) => return lay,
                LayoutSlice::Partial { .. } => {}
            }
        }
    }

    /// Advance the layout by at least `min_pages` (when starting) and up to `budget_ms` milliseconds.
    pub fn step(&mut self, doc: &Document, cache: &mut LayoutCache, min_pages: usize, budget_ms: f64) -> LayoutSlice {
        #[cfg(test)]
        crate::test_fonts();
        let slice_start = now_ms();
        let may_repeat = self.passes < super::MAX_TOTAL_PASSES;
        let may_rewrap = self.rewraps < super::MAX_REWRAP_PASSES;
        loop {
            let mut state = match self.active.take() {
                Some(s) => s,
                None => init_pass_state(doc, cache, &self.opts, (&self.note_pages, self.marks.as_ref(), &self.chain_even), &self.totals, may_rewrap),
            };
            let hf = Arc::new(HfLinks::new(doc.sections()));
            let mut ctx = state.ctx.into_ctx(doc, cache, &self.opts, Arc::clone(&hf));
            let sections = &hf.sections;
            let sect_ref_owned = state.web_sect.clone().unwrap_or_else(|| state.first_sect.clone());
            let current_sect = |si: usize| -> &SectionProps {
                match state.turned.get(si) {
                    Some(Some(t)) => t,
                    _ if state.mode.reflow => &sect_ref_owned,
                    _ => sections.get(si).map_or(&sect_ref_owned, |(_, s)| *s),
                }
            };
            let pb_sect: &SectionProps = if state.section_started { current_sect(state.si) } else { &sect_ref_owned };
            let mut pb = state.builder.into_pb(pb_sect, &self.early);

            while state.si < sections.len() {
                let si = state.si;
                let (end, raw_sect) = sections[si];
                let page_format = raw_sect.page_num_format;
                let turn = if state.mode.reflow { TextDirection::Horizontal } else { raw_sect.text_direction };
                let sect: &SectionProps = match state.turned.get(si) {
                    Some(Some(t)) => t,
                    _ if state.mode.reflow => &sect_ref_owned,
                    _ => raw_sect,
                };
                if !state.section_started {
                    let start = if si == 0 { SectionStart::NextPage } else { sect.start };
                    if !state.mode.web && !pb.pages.is_empty() && (start != SectionStart::Continuous || turn != state.prev_turn) {
                        pb.finish_page();
                    }
                    begin_section_state(&mut ctx, &mut pb, (si, sect, page_format), &self.totals, state.mode.web);
                    let tops = section_tops(&mut ctx, &hf, (si, sect), state.mode.reflow || turn.is_turned());
                    ctx.fields.page_format = page_format;
                    apply_section_grid(&mut ctx, &mut pb, sect);
                    let sec = Sec { si, sect, page_format, start, tops };
                    if state.mode.web && si > 0 {
                        // one long page
                    } else if pb.pages.is_empty() || start != SectionStart::Continuous || turn != state.prev_turn {
                        start_section_page(&mut ctx, &mut pb, &hf, &sec, (state.mode, state.block), &self.totals);
                    } else {
                        continue_page(&mut pb, sect, state.block);
                    }
                    state.prev_turn = turn;
                    pb.foot_top = sec.tops.foot;
                    state.section_last = end.min(doc.body.len().saturating_sub(1));
                    state.section_balance = prepare_section_end(&mut pb, sections, (si, state.mode.web));
                    state.section_body_top = sec.tops.body;
                    state.section_from = state.section_balance.then(|| (state.block, SavedSnap::from_snap(Snap::take(&mut pb, &ctx))));
                    state.section_started = true;
                }

                let mut from = state.section_from.take().map(|(b, s)| (b, s.into_snap(sect, &self.early)));
                while state.block <= state.section_last && ctx.doc.body.get(state.block).is_some() {
                    if !state.mode.web && !pb.pages.is_empty() {
                        let cur_page = pb.pages.len() - 1;
                        if self.checkpoints.last().is_none_or(|c| c.page_idx < cur_page) {
                            self.checkpoints.push(capture_checkpoint(&CheckpointView {
                                si: state.si,
                                block: state.block,
                                section_started: state.section_started,
                                section_last: state.section_last,
                                section_balance: state.section_balance,
                                section_body_top: state.section_body_top,
                                prev_turn: state.prev_turn,
                                endnotes: &state.endnotes,
                                boxes_discarded: state.boxes_discarded,
                            }, &pb, &ctx, from.as_ref(), cur_page));
                        }
                    }
                    let before = state.section_balance.then(|| (pb.pages.len(), Snap::take(&mut pb, &ctx)));
                    pb.mark_block();
                    place_block(&mut ctx, &mut pb, &state.outline, state.block, state.section_body_top);
                    self.blocks_laid_out += 1;
                    if let Some((pages, snap)) = before
                        && pb.pages.len() != pages
                    {
                        from = Some((state.block, snap));
                    }
                    state.block += 1;

                    let ready_pages = ready_page_count(&pb, state.mode.web, state.section_balance, from.as_ref().map(|(_, s)| s.pages));
                    if ready_pages >= min_pages && budget_ms.is_finite() && now_ms() - slice_start >= budget_ms {
                        state.section_from = from.map(|(b, s)| (b, SavedSnap::from_snap(s)));
                        let preview = build_partial_layout(&mut ctx, &pb, sections, &self.totals, state.mode, ready_pages, state.boxes_discarded, self.t0);
                        self.blocks_done = state.block;
                        self.blocks_total = doc.body.len();
                        self.pages_done = preview.pages.len();
                        state.builder = SavedBuilder::from_pb(&mut pb);
                        state.ctx = SavedCtx::from_ctx(&mut ctx);
                        self.active = Some(state);
                        return LayoutSlice::Partial { layout: preview, progress: self.progress() };
                    }
                }
                let discarded = from.map_or(0, |(first, snap)| {
                    self.checkpoints.retain(|c| c.page_idx < snap.pages.saturating_sub(1));
                    balance_columns(&mut ctx, &mut pb, (first, state.block), &snap, state.section_body_top)
                });
                state.boxes_discarded += discarded;
                section_endnotes(&mut ctx, &mut pb, &mut state.endnotes, (sect, si, state.block));
                state.section_started = false;
                state.si += 1;
            }

            if pb.pages.is_empty() {
                pb.new_page(0, sect_ref_owned.margin_top.abs());
            }
            let rest: Vec<u32> = state.endnotes.into_iter().map(|(id, _)| id).collect();
            place_endnotes(&mut ctx, &mut pb, rest, state.block);
            let raw_snapshot = (!state.mode.web).then(|| (pb.pages.clone(), pb.behind.clone(), pb.front.clone()));
            let mut pages = finish_pages(pb, doc, sections, state.mode.web);
            if state.mode.web {
                fit_web_page(&mut pages);
            }
            ctx.grid = para::Grid::default();
            if !state.mode.reflow
                && may_rewrap
                && let Some(found) = uncovered_floats(&mut ctx, &self.early)
            {
                super::merge_early(&mut self.early, found);
                self.rewraps += 1;
                self.checkpoints.clear();
                self.resumed = false;
                self.resumed_from_page = 0;
                self.blocks_laid_out = 0;
                continue;
            }
            if !state.mode.reflow
                && let Some(found) = fill_headers_footers(&mut ctx, &mut pages, sections, (&self.totals, may_repeat))
            {
                self.totals = found;
                self.passes += 1;
                self.checkpoints.clear();
                self.resumed = false;
                self.resumed_from_page = 0;
                self.blocks_laid_out = 0;
                continue;
            }
            if !self.resumed {
                evict_unused(ctx.cache);
            }
            let mut lay = DocLayout { index: index_lines(&pages), pages, ms: 0.0, text_boxes: 0 };
            if self.opts.comment_balloons && !state.mode.web {
                balloons::add(&mut ctx, &mut lay);
            }
            lay.text_boxes = ctx.boxes.total().saturating_sub(state.boxes_discarded);

            if self.per_page && self.note_passes < super::MAX_NOTE_PASSES {
                let placed = super::footnote_pages(doc, &lay.pages);
                if placed != self.note_pages {
                    self.note_pages = placed;
                    self.note_passes += 1;
                    self.checkpoints.clear();
                    self.resumed = false;
                    self.resumed_from_page = 0;
                    self.blocks_laid_out = 0;
                    continue;
                }
            }
            if self.page_refs && self.mark_passes < super::MAX_PAGE_REF_PASSES {
                let found = super::headers::bookmark_pages(doc, &lay.pages, &doc.sections());
                if self.marks.as_deref() != Some(&found) {
                    self.marks = Some(Arc::new(found));
                    self.mark_passes += 1;
                    self.passes = 0;
                    self.note_passes = 1;
                    self.checkpoints.clear();
                    self.resumed = false;
                    self.resumed_from_page = 0;
                    self.blocks_laid_out = 0;
                    continue;
                }
            }
            if self.chain_passes < textbox::MAX_CHAIN_PASSES {
                let even = textbox::chain_pages(doc, &lay.pages);
                if even != *self.chain_even {
                    self.chain_even = Arc::new(even);
                    self.chain_passes += 1;
                    self.passes = 0;
                    self.note_passes = 1;
                    self.checkpoints.clear();
                    self.resumed = false;
                    self.resumed_from_page = 0;
                    self.blocks_laid_out = 0;
                    continue;
                }
            }
            if let Some((raw_pages, raw_behind, raw_front)) = raw_snapshot {
                let checkpoints = std::mem::take(&mut self.checkpoints);
                let env_hash = ctx.cache.env;
                let sections_props: Vec<SectionProps> = sections.iter().map(|(_, s)| (*s).clone()).collect();
                ctx.cache.incremental = Some(Box::new(IncrementalLayout {
                    env_hash,
                    opts: self.opts.clone(),
                    body: doc.body.to_vec(),
                    sections: sections_props,
                    last_section: doc.last_section.clone(),
                    parts: doc.parts.clone(),
                    settings: doc.settings.clone(),
                    core_title: doc.core.title.clone(),
                    core_creator: doc.core.creator.clone(),
                    footnote_separators: doc.footnote_separators.clone(),
                    endnote_separators: doc.endnote_separators.clone(),
                    comments: doc.comments.clone(),
                    revisions: doc.revisions.clone(),
                    media: doc.media.clone(),
                    mode: state.mode,
                    first_sect: state.first_sect,
                    web_sect: state.web_sect,
                    turned: state.turned,
                    totals: self.totals.clone(),
                    early: self.early.clone(),
                    note_pages: self.note_pages.clone(),
                    marks: self.marks.clone(),
                    chain_even: Arc::clone(&self.chain_even),
                    raw_pages,
                    raw_behind,
                    raw_front,
                    checkpoints,
                }));
            }
            lay.ms = now_ms() - self.t0;
            self.blocks_done = doc.body.len();
            self.blocks_total = doc.body.len();
            self.pages_done = lay.pages.len();
            return LayoutSlice::Done(lay);
        }
    }
}

fn init_pass_state(
    doc: &Document,
    cache: &mut LayoutCache,
    opts: &LayoutOptions,
    (note_pages, marks, chain_even): (&HashMap<u32, usize>, Option<&Arc<BookmarkPages>>, &Arc<std::collections::BTreeSet<u32>>),
    totals: &Totals,
    may_rewrap: bool,
) -> PassState {
    reset_cache(doc, cache, opts);
    let mut ctx = new_ctx(doc, cache, opts, (note_pages, marks, totals));
    ctx.chains = textbox::Chains::with_even(Arc::clone(chain_even));
    let hf = Arc::clone(&ctx.hf);
    let sections = &hf.sections;
    let mode = Mode::of(opts.view);
    ctx.mirror = doc.settings.mirror_margins && !mode.reflow;
    (ctx.stacked_marks, ctx.quiet_marks) = section_marks(doc, opts, sections);
    let outline = (opts.view == ViewMode::Outline).then(|| OutlinePass::new(doc, opts.outline.clone().unwrap_or_default()));
    let default_sect = SectionProps::default();
    let first_sect = sections.first().map_or(&default_sect, |(_, s)| *s).clone();
    let web_sect = mode.reflow.then(|| reflow_sect(&first_sect, opts));
    let sect_ref = web_sect.as_ref().unwrap_or(&first_sect);
    let early_empty = EarlyFloats::new();
    let mut pb = new_page_builder(sect_ref, first_sect.page_num_format, &early_empty, mode.web, !may_rewrap && !mode.reflow);
    let endnotes = endnote_queue(&ctx);
    let turned = turned_sections(&mut ctx, sections, mode.web);
    let builder = SavedBuilder::from_pb(&mut pb);
    let saved_ctx = SavedCtx::from_ctx(&mut ctx);
    PassState {
        mode,
        outline,
        first_sect,
        web_sect,
        turned,
        endnotes,
        boxes_discarded: 0,
        block: 0,
        si: 0,
        section_started: false,
        section_last: 0,
        section_balance: false,
        section_body_top: 0.0,
        section_from: None,
        prev_turn: TextDirection::Horizontal,
        builder,
        ctx: saved_ctx,
    }
}

fn ready_page_count(pb: &PageBuilder<'_>, web: bool, balance: bool, snap_pages: Option<usize>) -> usize {
    if web {
        return pb.pages.len();
    }
    let finished = pb.pages.len().saturating_sub(1);
    if balance {
        finished.min(snap_pages.map_or(finished, |p| p.saturating_sub(1)))
    } else {
        finished
    }
}

fn build_partial_layout(
    ctx: &mut Ctx<'_>,
    pb: &PageBuilder<'_>,
    sections: &[(usize, &SectionProps)],
    totals: &Totals,
    mode: Mode,
    ready_pages: usize,
    boxes_discarded: usize,
    t0: f64,
) -> DocLayout {
    let mut pages = pb.pages[..ready_pages].to_vec();
    for ((pg, ranges), behind) in pages.iter_mut().zip(&pb.front[..ready_pages]).zip(&pb.behind[..ready_pages]) {
        if ranges.is_empty() {
            continue;
        }
        let mut raised = vec![false; pg.items.len()];
        for r in ranges {
            let (start, end) = (r.start.saturating_add(*behind), r.end.saturating_add(*behind));
            raised.get_mut(start..end.min(pg.items.len())).into_iter().flatten().for_each(|f| *f = true);
        }
        let (top, under): (Vec<_>, Vec<_>) = std::mem::take(&mut pg.items).into_iter().zip(raised).enumerate().partition(|(_, (_, up))| *up);
        (pg.reading, pg.items) = under.into_iter().chain(top).map(|(at, (it, _))| (at, it)).unzip();
    }
    if !mode.web {
        for p in &mut pages {
            if let Some((_, s)) = sections.get(p.section) {
                vertical::turn_page(p, s.text_direction, s);
            }
        }
    } else {
        fit_web_page(&mut pages);
    }
    if !mode.reflow {
        let saved_fields = ctx.fields.clone();
        let saved_track = ctx.track_totals;
        let saved_grid = std::mem::take(&mut ctx.grid);
        ctx.track_totals = false;
        headers_footers(ctx, &mut pages, sections, totals);
        if ctx.doc.settings.mirror_margins {
            mirror_even_pages(&mut pages, sections);
        }
        ctx.fields = saved_fields;
        ctx.track_totals = saved_track;
        ctx.grid = saved_grid;
    }
    let mut lay = DocLayout { index: index_lines(&pages), pages, ms: now_ms() - t0, text_boxes: 0 };
    if ctx.opts.comment_balloons && !mode.web {
        balloons::add(ctx, &mut lay);
    }
    lay.text_boxes = ctx.boxes.total().saturating_sub(boxes_discarded);
    lay
}

fn snapshot_builder(pb: &PageBuilder<'_>) -> SavedBuilder {
    SavedBuilder {
        pages: Vec::new(),
        page_format: pb.page_format,
        sect_idx: pb.sect_idx,
        col: pb.col,
        cols: pb.cols.clone(),
        y: pb.y,
        top: pb.top,
        page_top: pb.page_top,
        bottom: pb.bottom,
        number: pb.number,
        web: pb.web,
        notes: pb.notes.clone(),
        carry: pb.carry.clone(),
        orig_bottom: pb.orig_bottom,
        prev: pb.prev.clone(),
        after_break_mark: pb.after_break_mark,
        joint: pb.joint.clone(),
        next_starts_page: pb.next_starts_page,
        restart_at: pb.restart_at,
        excl: pb.excl.clone(),
        float_tables: pb.float_tables.clone(),
        line_no: pb.line_no,
        page_items_start: pb.page_items_start,
        block_marks: pb.block_marks.clone(),
        page_valign: pb.page_valign,
        seps: pb.seps.clone(),
        para_end: pb.para_end,
        behind: Vec::new(),
        front: Vec::new(),
        max_y: pb.max_y,
        content_bottom: pb.content_bottom,
        balance: pb.balance,
        relaxed: pb.relaxed,
        col_break_page: pb.col_break_page,
        sect_beneath: pb.sect_beneath,
        beneath: pb.beneath,
        foot_top: pb.foot_top,
        leading_floor: pb.leading_floor,
        seeded: pb.seeded,
        framed: pb.framed.clone(),
        settle: pb.settle,
        column_lines: pb.column_lines.clone(),
    }
}

fn clone_snap(s: &Snap<'_>) -> SavedSnap {
    let pb = s.pb.clone();
    SavedSnap {
        pb: snapshot_builder(&pb),
        pages: s.pages,
        items: s.items,
        behind: s.behind,
        counters: s.counters.clone(),
        eq_count: s.eq_count,
        page_field: s.page_field,
        boxes: s.boxes,
        header_repeats: s.header_repeats,
    }
}

struct CheckpointView<'a> {
    si: usize,
    block: usize,
    section_started: bool,
    section_last: usize,
    section_balance: bool,
    section_body_top: f32,
    prev_turn: TextDirection,
    endnotes: &'a VecDeque<(u32, usize)>,
    boxes_discarded: usize,
}

fn capture_checkpoint(
    state: &CheckpointView<'_>,
    pb: &PageBuilder<'_>,
    ctx: &Ctx<'_>,
    from: Option<&(usize, Snap<'_>)>,
    cur_page: usize,
) -> PageCheckpoint {
    let last_page = pb.pages.last().map(|pg| {
        (
            pg.clone(),
            pb.behind.last().copied().unwrap_or(0),
            pb.front.last().cloned().unwrap_or_default(),
        )
    });
    PageCheckpoint {
        page_idx: cur_page,
        pb_len: pb.pages.len(),
        last_page,
        si: state.si,
        block: state.block,
        section_started: state.section_started,
        section_last: state.section_last,
        section_balance: state.section_balance,
        section_body_top: state.section_body_top,
        section_from: from.map(|(b, s)| (*b, clone_snap(s))),
        prev_turn: state.prev_turn,
        endnotes: state.endnotes.clone(),
        boxes_discarded: state.boxes_discarded,
        builder: snapshot_builder(pb),
        counters: ctx.counters.clone(),
        fields: ctx.fields.clone(),
        notes_hash: ctx.notes_hash,
        eq_count: ctx.eq_count,
        boxes: ctx.boxes.clone(),
        grid: ctx.grid.clone(),
        hide_deleted: ctx.hide_deleted,
        uses_totals: ctx.uses_totals,
        track_totals: ctx.track_totals,
        pct_base: ctx.pct_base,
        joined: ctx.joined,
        mirror: ctx.mirror,
        pin: ctx.pin.clone(),
        floats_above: ctx.floats_above.clone(),
        header_repeats: ctx.header_repeats,
    }
}

fn opts_match_except_typing(a: &LayoutOptions, b: &LayoutOptions) -> bool {
    a.view == b.view
        && a.web_width.to_bits() == b.web_width.to_bits()
        && a.read_height.to_bits() == b.read_height.to_bits()
        && a.read_line_spacing.map(f32::to_bits) == b.read_line_spacing.map(f32::to_bits)
        && a.show_hidden == b.show_hidden
        && a.hide_deleted == b.hide_deleted
        && a.hide_marked == b.hide_marked
        && a.deletions_in_balloons == b.deletions_in_balloons
        && a.proofing == b.proofing
        && a.numeral == b.numeral
        && a.comment_balloons == b.comment_balloons
        && a.field_codes == b.field_codes
        && a.outline == b.outline
        && a.proof == b.proof
        && a.filename == b.filename
        && a.filepath == b.filepath
        && a.output_page_refs == b.output_page_refs
        && a.bookmark_error == b.bookmark_error
}

fn non_body_matches(doc: &Document, inc: &IncrementalLayout) -> bool {
    doc.last_section == inc.last_section
        && doc.settings == inc.settings
        && doc.core.title == inc.core_title
        && doc.core.creator == inc.core_creator
        && doc.footnote_separators == inc.footnote_separators
        && doc.endnote_separators == inc.endnote_separators
        && doc.comments == inc.comments
        && doc.revisions == inc.revisions
        && doc.parts.len() == inc.parts.len()
        && doc.parts.iter().zip(inc.parts.iter()).all(|((k1, p1), (k2, p2))| {
            k1 == k2
                && p1.kind == p2.kind
                && p1.body == p2.body
                && p1.blocks.len() == p2.blocks.len()
                && p1.blocks.iter().zip(p2.blocks.iter()).all(|(a, b)| Arc::ptr_eq(a, b))
        })
        && doc.media.len() == inc.media.len()
        && doc.media.iter().zip(inc.media.iter()).all(|((k1, v1), (k2, v2))| k1 == k2 && Arc::ptr_eq(v1, v2))
}

fn try_resume(doc: &Document, cache: &mut LayoutCache, opts: &LayoutOptions) -> Option<ProgressiveLayout> {
    let t0 = now_ms();
    let env = env_hash(doc, cache, opts);
    let inc = cache.incremental.as_deref()?;
    if inc.mode.web || env != inc.env_hash || !opts_match_except_typing(opts, &inc.opts) || !non_body_matches(doc, inc) {
        return None;
    }
    let sections = doc.sections();
    if sections.len() != inc.sections.len() || sections.iter().zip(inc.sections.iter()).any(|((_, a), b)| **a != *b) {
        return None;
    }

    let common = doc.body.len().min(inc.body.len());
    let mut changed = (0..common).find(|&i| !Arc::ptr_eq(&doc.body[i], &inc.body[i])).unwrap_or(common);
    if opts.typing_word != inc.opts.typing_word {
        let old_rev = inc.opts.typing_word.map(|t| t.rev);
        let new_rev = opts.typing_word.map(|t| t.rev);
        for (i, b) in doc.body.iter().take(changed).enumerate() {
            if let Block::Para(p) = &**b
                && (Some(p.rev) == old_rev || Some(p.rev) == new_rev)
            {
                changed = i;
                break;
            }
        }
        for (i, b) in inc.body.iter().take(changed).enumerate() {
            if let Block::Para(p) = &**b
                && (Some(p.rev) == old_rev || Some(p.rev) == new_rev)
            {
                changed = i;
                break;
            }
        }
    }

    let mut eff = changed;
    while eff > 0 {
        let Some(b) = doc.body.get(eff - 1) else { break };
        let keep = match &**b {
            Block::Para(p) => {
                let rp = doc.styles.resolve_para(&p.props);
                rp.keep_next || p.props.borders.is_some() || rp.borders.is_some() || p.section.is_some()
            }
            Block::Table(_) => false,
        };
        if keep {
            eff -= 1;
        } else {
            break;
        }
    }

    let idx = inc.checkpoints.partition_point(|cp| cp.block <= eff);
    let cp_idx = idx.checked_sub(1)?;
    let cp = &inc.checkpoints[cp_idx];
    if cp.page_idx == 0 {
        return None;
    }
    if inc.raw_pages.len() < cp.page_idx || inc.raw_behind.len() < cp.page_idx || inc.raw_front.len() < cp.page_idx {
        return None;
    }
    let (last_pg, last_behind, last_front) = cp.last_page.as_ref()?.clone();

    let (stacked_marks, quiet_marks) = section_marks(doc, opts, &sections);
    let section_last = sections.get(cp.si).map_or(0, |(end, _)| (*end).min(doc.body.len().saturating_sub(1)));

    let mut builder = cp.builder.clone();
    builder.pages = inc.raw_pages[..cp.page_idx].to_vec();
    builder.pages.push(last_pg);
    builder.behind = inc.raw_behind[..cp.page_idx].to_vec();
    builder.behind.push(last_behind);
    builder.front = inc.raw_front[..cp.page_idx].to_vec();
    builder.front.push(last_front);

    let saved_ctx = SavedCtx {
        counters: cp.counters.clone(),
        fields: cp.fields.clone(),
        notes_hash: cp.notes_hash,
        numbers: HashMap::new(),
        eq_count: cp.eq_count,
        boxes: cp.boxes.clone(),
        chains: textbox::Chains::with_even(Arc::clone(&inc.chain_even)),
        grid: cp.grid.clone(),
        hide_deleted: cp.hide_deleted,
        uses_totals: cp.uses_totals,
        track_totals: cp.track_totals,
        pct_base: cp.pct_base,
        quiet_marks,
        joined: cp.joined,
        stacked_marks,
        mirror: cp.mirror,
        table_keys: Vec::new(),
        pin: cp.pin.clone(),
        footer_wraps: HashMap::new(),
        header_tables: HashMap::new(),
        fitted: HashMap::new(),
        floats_above: cp.floats_above.clone(),
        alphas: Default::default(),
        header_repeats: cp.header_repeats,
    };

    let state = PassState {
        mode: inc.mode,
        outline: None,
        first_sect: inc.first_sect.clone(),
        web_sect: inc.web_sect.clone(),
        turned: inc.turned.clone(),
        endnotes: cp.endnotes.clone(),
        boxes_discarded: cp.boxes_discarded,
        block: cp.block,
        si: cp.si,
        section_started: cp.section_started,
        section_last,
        section_balance: cp.section_balance,
        section_body_top: cp.section_body_top,
        section_from: cp.section_from.clone(),
        prev_turn: cp.prev_turn,
        builder,
        ctx: saved_ctx,
    };

    let per_page = opts.view == ViewMode::Print
        && sections.iter().any(|(_, s)| doc.note_options(s, false).num_restart == lantern_word_doc::section::NoteRestart::EachPage);
    let page_refs = opts.output_page_refs && super::headers::flow_refers_to_pages(doc);

    Some(ProgressiveLayout {
        t0,
        opts: opts.clone(),
        per_page,
        note_pages: inc.note_pages.clone(),
        note_passes: 1,
        totals: inc.totals.clone(),
        passes: 0,
        early: inc.early.clone(),
        rewraps: 0,
        page_refs,
        marks: inc.marks.clone(),
        mark_passes: 0,
        chain_even: Arc::clone(&inc.chain_even),
        chain_passes: 0,
        active: Some(state),
        blocks_done: cp.block,
        blocks_total: doc.body.len(),
        pages_done: cp.page_idx,
        resumed: true,
        resumed_from_page: cp.page_idx,
        blocks_laid_out: 0,
        checkpoints: inc.checkpoints[..=cp_idx].to_vec(),
    })
}

/// Lay out the document, resuming from the changed page if `cache` holds a compatible previous layout.
pub fn layout_incremental(doc: &Document, cache: &mut LayoutCache, opts: &LayoutOptions) -> DocLayout {
    ProgressiveLayout::resume_or_start(doc, cache, opts.clone()).finish(doc, cache)
}

/// Milliseconds since an arbitrary epoch (monotonic on native; the browser's clock on the web).
pub fn now_ms() -> f64 {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        T0.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() * 1000.0
    }
    // `Instant::now()` panics on wasm32-unknown-unknown, so ask the browser's clock.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let ms = js_sys::Date::now();
        if ms.is_finite() { ms } else { 0.0 }
    }
}
