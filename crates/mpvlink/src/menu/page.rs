//! The settings page: every setting on one page, under headings, scrolling
//! when they don't all fit. The rows come from three groups (general,
//! advanced and encoding settings), which keep the values; this page lays
//! them out, moves the focus between them, and saves them all together.

use super::advanced::AdvancedGroup;
use super::encoding::EncodingGroup;
use super::settings::GeneralGroup;
use super::{
    ACCENT, AdvancedContext, AdvancedValues, Action, ButtonKind, Caret, EncodingContext, FIELD_EDGE, Group, Hit, Layout,
    SECONDARY_HOVER, SettingsContext, SettingsField, SettingsValues, draw_button, draw_panel,
};
use crate::ass::{Ass, Rect, TextStyle};
use crate::encoding::EncodingValues;
use std::cell::Cell;

/// What the page needs from the plugin besides the values: one context per group.
#[derive(Clone, Debug, Default)]
pub struct SettingsContexts {
    pub general: SettingsContext,
    pub advanced: AdvancedContext,
    pub encoding: EncodingContext,
}

/// Every setting, as saved ("" = the default).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsSaved {
    pub general: SettingsValues,
    pub advanced: AdvancedValues,
    pub encoding: EncodingValues,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum G {
    General,
    Advanced,
    Encoding,
}

/// The headings, and the rows under each: (group, row in that group).
const SECTIONS: &[(&str, &[(G, usize)])] = &[
    // Server, STUN.
    ("CONNECTION", &[(G::General, 0), (G::Advanced, 5)]),
    // ffmpeg, subtitles for viewers, bitrate choice, amount.
    ("YOUR STREAM", &[(G::General, 1), (G::Advanced, 4), (G::Advanced, 0), (G::Advanced, 1)]),
    ("VIDEO ENCODING", &[(G::Encoding, 0), (G::Encoding, 1), (G::Encoding, 2), (G::Encoding, 3), (G::Encoding, 4), (G::Encoding, 5)]),
    // Smoothing, statistics.
    ("WATCHING", &[(G::Advanced, 2), (G::Advanced, 3)]),
    ("ANILIST", &[(G::General, 2)]),
];

/// Heights in the scrolling content, in overlay pixels.
const HEADING_H: f64 = 44.0;
/// A row: its label, its box, the line under it, and a gap.
const ROW_H: f64 = 112.0;
/// From a row's top to its box (room for the label).
const BOX_TOP: f64 = 26.0;
const BOX_H: f64 = 50.0;
/// Room above the first heading and below the last row.
const CONTENT_PAD: f64 = 6.0;
/// Pixels per mouse wheel notch.
const WHEEL_STEP: f64 = 64.0;

/// A row as laid out: whose, and where its top is in the content.
#[derive(Clone, Copy)]
struct Entry {
    group: G,
    index: usize,
    top: f64,
}

/// Every row, top to bottom, and the headings (text, top), and the content's height.
fn content() -> (Vec<Entry>, Vec<(&'static str, f64)>, f64) {
    let mut y = CONTENT_PAD;
    let (mut entries, mut headings) = (Vec::new(), Vec::new());
    for (title, rows) in SECTIONS {
        headings.push((*title, y));
        y += HEADING_H;
        for &(group, index) in *rows {
            entries.push(Entry { group, index, top: y });
            y += ROW_H;
        }
    }
    (entries, headings, y + CONTENT_PAD)
}

pub struct SettingsPage {
    general: GeneralGroup,
    advanced: AdvancedGroup,
    encoding: EncodingGroup,
    entries: Vec<Entry>,
    headings: Vec<(&'static str, f64)>,
    content_h: f64,
    /// Which entry has the focus.
    focus: usize,
    /// How far the content is scrolled. Settled against the viewport (kept
    /// in range, and the focus shown) when drawn or clicked, as only the
    /// layout knows the viewport's height.
    scroll: Cell<f64>,
    /// Bring the focused row into view at the next settle.
    reveal: Cell<bool>,
    hover: Hit,
}

impl SettingsPage {
    pub fn new(values: &SettingsSaved, contexts: SettingsContexts) -> Self {
        let (entries, headings, content_h) = content();
        let mut page = Self {
            general: GeneralGroup::new(&values.general, contexts.general),
            advanced: AdvancedGroup::new(&values.advanced, contexts.advanced),
            encoding: EncodingGroup::new(&values.encoding, contexts.encoding),
            entries,
            headings,
            content_h,
            focus: 0,
            scroll: Cell::new(0.0),
            reveal: Cell::new(false),
            hover: Hit::None,
        };
        // Every row of every group is laid out once.
        debug_assert_eq!(
            page.entries.len(),
            [G::General, G::Advanced, G::Encoding].iter().map(|&g| page.group(g).len()).sum::<usize>()
        );
        page.focus_entry(0);
        page
    }

    fn group(&self, g: G) -> &dyn Group {
        match g {
            G::General => &self.general,
            G::Advanced => &self.advanced,
            G::Encoding => &self.encoding,
        }
    }

    fn group_mut(&mut self, g: G) -> &mut dyn Group {
        match g {
            G::General => &mut self.general,
            G::Advanced => &mut self.advanced,
            G::Encoding => &mut self.encoding,
        }
    }

    fn active(&self) -> &dyn Group {
        self.group(self.entries[self.focus].group)
    }

    fn active_mut(&mut self) -> &mut dyn Group {
        self.group_mut(self.entries[self.focus].group)
    }

    fn focusable(&self, e: usize) -> bool {
        let Entry { group, index, .. } = self.entries[e];
        self.group(group).focusable(index)
    }

    /// Put the focus on entry `e`, and bring it into view.
    fn focus_entry(&mut self, e: usize) {
        self.focus = e;
        let Entry { group, index, .. } = self.entries[e];
        self.group_mut(group).set_focus(index);
        self.reveal.set(true);
    }

    /// The entry showing (group `g`'s) row `index`.
    fn entry_of(&self, g: G, index: usize) -> usize {
        self.entries.iter().position(|e| e.group == g && e.index == index).unwrap_or(0)
    }

    /// Tab / Shift+Tab, Down / Up: the next row that can take focus.
    pub fn focus_step(&mut self, by: isize) -> Action {
        let n = self.entries.len() as isize;
        let mut e = self.focus as isize;
        for _ in 0..n {
            e = (e + by.signum()).rem_euclid(n);
            if self.focusable(e as usize) {
                self.focus_entry(e as usize);
                return Action::Redraw;
            }
        }
        Action::None
    }

    pub fn insert(&mut self, text: &str) -> Action {
        self.active_mut().insert(text)
    }

    pub fn backspace(&mut self) -> Action {
        self.active_mut().backspace()
    }

    pub fn clear(&mut self) -> Action {
        self.active_mut().clear()
    }

    pub fn arrow(&mut self, by: isize) -> Action {
        self.active_mut().arrow(by)
    }

    pub(super) fn caret(&self) -> &Caret {
        self.active().caret()
    }

    /// The mouse wheel, `by` notches (down is +).
    pub fn scroll(&mut self, by: f64) -> Action {
        self.reveal.set(false);
        let before = self.scroll.get();
        self.scroll.set((before + by * WHEEL_STEP).max(0.0));
        // Kept from running past the end when drawn (see `settle`).
        if self.scroll.get() != before { Action::Redraw } else { Action::None }
    }

    /// Keep the scroll in range for `view` and, if asked, the focused row in view.
    fn settle(&self, view: Rect) {
        let max = (self.content_h - view.h).max(0.0);
        let mut scroll = self.scroll.get();
        if self.reveal.replace(false) {
            let top = self.entries[self.focus].top;
            // The section's heading too, for the first row under one.
            let top = match self.headings.iter().find(|(_, y)| y + HEADING_H == top) {
                Some((_, heading)) => heading - CONTENT_PAD,
                None => top,
            };
            let bottom = self.entries[self.focus].top + ROW_H;
            if top < scroll {
                scroll = top;
            } else if bottom > scroll + view.h {
                scroll = bottom - view.h;
            }
        }
        self.scroll.set(scroll.clamp(0.0, max));
    }

    /// Where entry `e`'s box is on screen.
    fn box_rect(&self, l: &Layout, e: usize) -> Rect {
        let view = l.viewport();
        let top = view.y + self.entries[e].top - self.scroll.get();
        Rect::new(view.x + Layout::PAD, top + BOX_TOP, view.w - 2.0 * Layout::PAD, BOX_H)
    }

    /// Save if every value is valid; otherwise show the first problem.
    pub fn submit(&mut self) -> Action {
        let Ok(general) = self.general.submit() else {
            let e = self.entry_of(G::General, self.general.focused());
            self.focus_entry(e);
            return Action::Redraw;
        };
        let Ok(advanced) = self.advanced.submit() else {
            let e = self.entry_of(G::Advanced, self.advanced.focused());
            self.focus_entry(e);
            return Action::Redraw;
        };
        let encoding = self.encoding.submit();
        Action::SaveSettings(Box::new(SettingsSaved { general, advanced, encoding }))
    }

    /// A problem the plugin found (e.g. an ffmpeg that doesn't run).
    pub fn reject(&mut self, field: SettingsField, message: String) {
        self.general.reject(field, message);
        let e = self.entry_of(G::General, field as usize);
        self.focus_entry(e);
    }

    pub fn click(&mut self, pos: (f64, f64), l: &Layout) -> Action {
        self.settle(l.viewport());
        match l.hit(pos) {
            Hit::Primary => return self.submit(),
            Hit::Cancel => return Action::CloseSettings,
            Hit::Left => return self.active_mut().use_default(),
            _ => {}
        }
        if !l.viewport().contains(pos) {
            return Action::None;
        }
        let Some(e) = (0..self.entries.len()).find(|&e| self.box_rect(l, e).contains(pos)) else { return Action::None };
        if !self.focusable(e) {
            return Action::None;
        }
        let rect = self.box_rect(l, e);
        let Entry { group, index, .. } = self.entries[e];
        self.focus = e;
        self.group_mut(group).click_field(index, pos, rect);
        Action::Redraw
    }

    pub fn hover(&mut self, hit: Hit) -> Action {
        let hit = if matches!(hit, Hit::Primary | Hit::Cancel | Hit::Left) { hit } else { Hit::None };
        if hit == self.hover {
            return Action::None;
        }
        self.hover = hit;
        Action::Redraw
    }

    pub fn render(&self, l: &Layout) -> String {
        let view = l.viewport();
        self.settle(view);
        let mut ass = Ass::new();
        draw_panel(&mut ass, l, "Settings", "Scroll for more. Save applies them all.");

        ass.set_clip(Some(view));
        let scroll = self.scroll.get();
        let x = view.x + Layout::PAD;
        let w = view.w - 2.0 * Layout::PAD;
        let shows = |top: f64, h: f64| top + h > view.y && top < view.y + view.h;
        for (title, top) in &self.headings {
            let y = view.y + top - scroll;
            if shows(y, HEADING_H) {
                let style = TextStyle { align: 1, size: 15.0, bold: true, spacing: 1.5, color: ACCENT, ..Default::default() };
                ass.text(x, y + HEADING_H - 14.0, &style, title);
                ass.rect(Rect::new(x, y + HEADING_H - 8.0, w, 1.0), 0.0, FIELD_EDGE, None, 0.0);
            }
        }
        for (e, entry) in self.entries.iter().enumerate() {
            if !shows(view.y + entry.top - scroll, ROW_H) {
                continue;
            }
            let active = e == self.focus;
            self.group(entry.group).draw(&mut ass, entry.index, self.box_rect(l, e), active);
        }
        ass.set_clip(None);

        // Where in the list the view is.
        if self.content_h > view.h {
            let track = Rect::new(view.x + view.w - 12.0, view.y + 4.0, 4.0, view.h - 8.0);
            ass.rect(track, 2.0, FIELD_EDGE.with_opacity(120), None, 0.0);
            let thumb_h = (track.h * view.h / self.content_h).max(24.0);
            let thumb_y = track.y + (track.h - thumb_h) * scroll / (self.content_h - view.h);
            ass.rect(Rect::new(track.x, thumb_y, track.w, thumb_h), 2.0, SECONDARY_HOVER, None, 0.0);
        }
        // The edge of the list, above the buttons.
        ass.rect(Rect::new(view.x, view.y + view.h, view.w, 1.0), 0.0, FIELD_EDGE, None, 0.0);

        let (left, enabled) = self.active().left_button();
        draw_button(&mut ass, l.left, left, ButtonKind::Secondary { enabled }, self.hover == Hit::Left);
        draw_button(&mut ass, l.cancel, "Cancel", ButtonKind::Ghost, self.hover == Hit::Cancel);
        draw_button(&mut ass, l.primary, "Save", ButtonKind::Primary { enabled: true }, self.hover == Hit::Primary);
        ass.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu::Placement;

    fn layout() -> Layout {
        Layout::scrolling(1280.0, 720.0, Placement::default())
    }

    fn page() -> SettingsPage {
        let mut contexts = SettingsContexts::default();
        contexts.general.ffmpeg_found = Ok("/usr/bin/ffmpeg".into());
        contexts.encoding.encoders = vec!["libx264", "libx265"];
        SettingsPage::new(&SettingsSaved::default(), contexts)
    }

    fn saved(page: &mut SettingsPage) -> SettingsSaved {
        match page.submit() {
            Action::SaveSettings(values) => *values,
            other => panic!("not saved: {other:?}"),
        }
    }

    #[test]
    fn every_setting_has_a_row_once() {
        let (entries, headings, _) = content();
        assert_eq!(headings.len(), SECTIONS.len());
        let p = page();
        for g in [G::General, G::Advanced, G::Encoding] {
            let rows: Vec<usize> = entries.iter().filter(|e| e.group == g).map(|e| e.index).collect();
            let mut sorted = rows.clone();
            sorted.sort();
            assert_eq!(sorted, (0..p.group(g).len()).collect::<Vec<_>>(), "{g:?}");
        }
    }

    #[test]
    fn defaults_save_as_defaults() {
        let mut p = page();
        assert_eq!(saved(&mut p), SettingsSaved::default());
    }

    #[test]
    fn tab_goes_through_every_group_and_scrolls_to_the_focus() {
        let l = layout();
        let mut p = page();
        p.render(&l);
        assert_eq!(p.scroll.get(), 0.0);
        // To the statistics row (Watching), skipping rows that don't apply.
        while !(p.entries[p.focus].group == G::Advanced && p.entries[p.focus].index == 3) {
            assert_eq!(p.focus_step(1), Action::Redraw);
        }
        p.render(&l);
        let box_ = p.box_rect(&l, p.focus);
        let view = l.viewport();
        assert!(p.scroll.get() > 0.0, "scrolled down");
        assert!(box_.y >= view.y && box_.y + box_.h <= view.y + view.h, "the focused row shows");
        // Turn it on with the arrow keys; it saves with the rest.
        p.arrow(1);
        assert_eq!(saved(&mut p).advanced.stats, "on");
        // Around the end and back to the top.
        while p.focus != 0 {
            p.focus_step(1);
        }
        p.render(&l);
        assert_eq!(p.scroll.get(), 0.0);
    }

    #[test]
    fn the_wheel_scrolls_within_the_content() {
        let l = layout();
        let mut p = page();
        p.scroll(-3.0);
        p.render(&l);
        assert_eq!(p.scroll.get(), 0.0);
        p.scroll(1000.0);
        p.render(&l);
        assert_eq!(p.scroll.get(), p.content_h - l.viewport().h, "stops at the end");
        assert!(p.render(&l).contains("AniList".to_uppercase().as_str()));
    }

    #[test]
    fn clicks_reach_the_rows_where_they_are_drawn() {
        let l = layout();
        let mut p = page();
        p.scroll(1000.0);
        p.render(&l);
        // The statistics row's "On", scrolled into view.
        let e = p.entry_of(G::Advanced, 3);
        let on = super::super::segments(p.box_rect(&l, e), 2)[1].center();
        assert_eq!(p.click(on, &l), Action::Redraw);
        assert_eq!(p.focus, e);
        assert_eq!(saved(&mut p).advanced.stats, "on");
        // Rows scrolled out of view don't take clicks.
        let hidden = p.box_rect(&l, 0).center();
        assert!(!l.viewport().contains(hidden));
        assert_eq!(p.click(hidden, &l), Action::None);
    }

    #[test]
    fn problems_bring_their_row_into_view() {
        let l = layout();
        let mut p = page();
        // A bad STUN address, typed in the Connection section.
        p.focus_step(1);
        p.insert("turn:relay.example");
        p.scroll(1000.0);
        p.render(&l);
        assert_eq!(p.submit(), Action::Redraw);
        assert_eq!(p.focus, p.entry_of(G::Advanced, 5));
        let rendered = p.render(&l);
        let (box_, view) = (p.box_rect(&l, p.focus), l.viewport());
        assert!(box_.y >= view.y && box_.y + box_.h <= view.y + view.h, "scrolled back up to it");
        assert!(rendered.contains("Use a stun: address"));

        p.reject(SettingsField::Ffmpeg, "Couldn't run it.".into());
        assert_eq!(p.focus, p.entry_of(G::General, 1));
        assert!(p.render(&l).contains("Couldn't run it."));
    }

    #[test]
    fn buttons_save_cancel_and_use_default() {
        let l = layout();
        let mut p = page();
        p.insert("wss://signal.example.com");
        let Action::SaveSettings(values) = p.click(l.primary.center(), &l) else { panic!() };
        assert_eq!(values.general.server, "wss://signal.example.com");
        assert_eq!(p.click(l.left.center(), &l), Action::Redraw, "Use default clears it");
        assert_eq!(saved(&mut p).general.server, "");
        assert_eq!(p.click(l.cancel.center(), &l), Action::CloseSettings);
    }
}
