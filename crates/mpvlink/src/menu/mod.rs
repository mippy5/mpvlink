//! The plugin's menu: a panel drawn on the OSD with the "Join a room" page,
//! the settings page (opened with the gear) and the AniList match picker.
//! Shared layout and drawing widgets live here.
//!
//! This module is pure logic (no mpv calls) so it stays easy to test; the
//! plugin feeds it input and draws whatever `render` returns.

mod advanced;
mod encoding;
mod join;
mod page;
mod picker;
mod settings;

pub use advanced::{AdvancedContext, AdvancedValues};
pub use encoding::EncodingContext;
pub use join::JoinMenu;
pub use page::{SettingsContexts, SettingsPage, SettingsSaved};
pub use picker::PickerMenu;
pub use settings::{SettingsContext, SettingsField, SettingsValues};

use crate::ass::{Ass, Color, Rect, TextStyle, escape, span};
use std::time::Instant;

const CARET_BLINK_MS: u128 = 530;

// Palette.
pub(crate) const BACKDROP: Color = Color::rgb(0x000000).with_opacity(150);
pub(crate) const SHADOW: Color = Color::rgb(0x000000).with_opacity(140);
pub(crate) const PANEL: Color = Color::rgb(0x2B2D31);
pub(crate) const PANEL_EDGE: Color = Color::rgb(0x3F4147);
pub(crate) const FIELD: Color = Color::rgb(0x1E1F22);
pub(crate) const FIELD_EDGE: Color = Color::rgb(0x3F4147);
pub(crate) const ACCENT: Color = Color::rgb(0x5865F2);
pub(crate) const ACCENT_HOVER: Color = Color::rgb(0x4752C4);
pub(crate) const ACCENT_DISABLED: Color = Color::rgb(0x5865F2).with_opacity(110);
pub(crate) const GHOST_HOVER: Color = Color::rgb(0x3A3C42);
pub(crate) const SECONDARY: Color = Color::rgb(0x4E5058);
pub(crate) const SECONDARY_HOVER: Color = Color::rgb(0x6D6F78);
pub(crate) const TEXT: Color = Color::rgb(0xF2F3F5);
pub(crate) const TEXT_MUTED: Color = Color::rgb(0xB5BAC1);
pub(crate) const TEXT_FAINT: Color = Color::rgb(0x80848E);
pub(crate) const ERROR: Color = Color::rgb(0xFA777C);
pub(crate) const WARNING: Color = Color::rgb(0xF0B232);

#[cfg(target_os = "macos")]
const MONO_FONT: &str = "Menlo";
#[cfg(windows)]
const MONO_FONT: &str = "Consolas";
#[cfg(not(any(target_os = "macos", windows)))]
const MONO_FONT: &str = "monospace";

#[cfg(target_os = "macos")]
const PASTE_HINT: &str = "Cmd+V to paste";
#[cfg(not(target_os = "macos"))]
const PASTE_HINT: &str = "Ctrl+V to paste";

/// What the plugin should do after the menu handled some input.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Redraw,
    /// Close the whole menu.
    Close,
    Join { name: String, code: String },
    /// Create a new room; the plugin picks the code.
    Create { name: String },
    /// Switch to the settings page (the plugin supplies the current values).
    OpenSettings,
    /// Leave the settings page without saving.
    CloseSettings,
    /// Save every setting and go back. Empty values mean "use the default".
    SaveSettings(Box<SettingsSaved>),
    /// Open AniList's page for getting a sign-in code (in the browser).
    OpenAniList,
    /// Match picker: search AniList for `query`.
    SearchShows { query: String },
    /// Match picker: what's playing is this show (None: don't track it).
    PickShow { media_id: Option<u32> },
}

// ---- Layout -----------------------------------------------------------------

/// Something under the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    None,
    /// The main button at the bottom right (Join / Save).
    Primary,
    /// Cancel, left of the primary button.
    Cancel,
    /// The bottom-left button (Create room / Use default).
    Left,
    /// The small button at the top right (the gear, for settings).
    Header,
    Field(usize),
}

/// Where the menu panel sits: how far across the space left around it, 0
/// (left/top edge) to 1 (right/bottom edge). Fractions rather than pixels,
/// so a dragged menu stays in the same place at any window size or
/// resolution, and always on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub x: f64,
    pub y: f64,
}

impl Default for Placement {
    /// Centered.
    fn default() -> Self {
        Self { x: 0.5, y: 0.5 }
    }
}

impl Placement {
    fn clamped(self) -> Self {
        let c = |v: f64| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.5 };
        Self { x: c(self.x), y: c(self.y) }
    }

    /// As saved: `0.250,0.700`. Empty (or unreadable): centered.
    pub fn parse(text: &str) -> Self {
        let parsed = text.split_once(',').and_then(|(x, y)| Some(Self { x: x.trim().parse().ok()?, y: y.trim().parse().ok()? }));
        parsed.unwrap_or_default().clamped()
    }

    pub fn to_saved(self) -> String {
        if self == Self::default() { String::new() } else { format!("{:.4},{:.4}", self.x, self.y) }
    }
}

/// Positions of everything, in overlay (virtual) pixels. Every page uses the
/// same panel structure: heading, `fields` stacked text fields, a button row.
pub struct Layout {
    pub res_x: u32,
    pub res_y: u32,
    /// OSD size in real pixels, for converting mouse coordinates.
    osd_w: f64,
    osd_h: f64,
    panel: Rect,
    fields: Vec<Rect>,
    primary: Rect,
    cancel: Rect,
    left: Rect,
    header: Rect,
    /// Where a scrolling page's rows show (empty on other pages).
    viewport: Rect,
    /// Height of the heading (title and subtitle), from the panel's top.
    heading_h: f64,
}

impl Layout {
    const PANEL_W: f64 = 560.0;
    const PAD: f64 = 32.0;
    const FIELD_H: f64 = 56.0;
    /// Vertical distance from one field's top to the next field's top
    /// (field + message line + next label).
    const FIELD_PITCH: f64 = 120.0;
    const FIRST_FIELD_Y: f64 = 144.0;
    /// From the last field's bottom to the buttons: its message line + a gap.
    const FIELD_TO_BUTTONS: f64 = 44.0;
    const BUTTON_H: f64 = 44.0;

    /// Build a layout with `fields` text fields for an OSD of `osd_w` x `osd_h` real pixels,
    /// the panel centered.
    #[cfg(test)]
    pub fn new(osd_w: f64, osd_h: f64, fields: usize) -> Self {
        Self::placed(osd_w, osd_h, fields, Placement::default())
    }

    /// The same, with the panel where it was dragged to.
    pub fn placed(osd_w: f64, osd_h: f64, fields: usize, place: Placement) -> Self {
        let panel_h = Self::FIRST_FIELD_Y
            + Self::FIELD_PITCH * fields.saturating_sub(1) as f64
            + Self::FIELD_H
            + Self::FIELD_TO_BUTTONS
            + Self::BUTTON_H
            + Self::PAD;
        Self::with_panel(osd_w, osd_h, fields, panel_h, place, false)
    }

    /// For a page whose rows scroll (settings): a panel as tall as fits
    /// (up to `SCROLL_PANEL_H`), its rows shown in [`viewport`](Self::viewport).
    pub fn scrolling(osd_w: f64, osd_h: f64, place: Placement) -> Self {
        Self::with_panel(osd_w, osd_h, 0, Self::SCROLL_PANEL_H, place, true)
    }

    const SCROLL_PANEL_H: f64 = 660.0;
    /// From the panel's top to a scrolling page's rows.
    const SCROLL_TOP: f64 = 112.0;

    fn with_panel(osd_w: f64, osd_h: f64, fields: usize, panel_h: f64, place: Placement, scrolling: bool) -> Self {
        let (osd_w, osd_h) = if osd_w > 0.0 && osd_h > 0.0 { (osd_w, osd_h) } else { (1280.0, 720.0) };
        // 720 virtual pixels tall, but grow the virtual canvas (shrinking
        // everything a little) so the panel, plus a margin, always fits: on
        // narrow windows, and for pages with many fields.
        let res_y = 720.0_f64.max((Self::PANEL_W + 64.0) * osd_h / osd_w).max(panel_h + 40.0).round();
        let res_x = (res_y * osd_w / osd_h).round();
        let place = place.clamped();
        let panel = Rect::new(
            ((res_x - Self::PANEL_W) * place.x).round(),
            ((res_y - panel_h) * place.y).round(),
            Self::PANEL_W,
            panel_h,
        );
        let inner_x = panel.x + Self::PAD;
        let inner_w = panel.w - 2.0 * Self::PAD;
        let fields = (0..fields)
            .map(|i| {
                let y = panel.y + Self::FIRST_FIELD_Y + i as f64 * Self::FIELD_PITCH;
                Rect::new(inner_x, y, inner_w, Self::FIELD_H)
            })
            .collect();
        let btn_y = panel.y + panel.h - Self::PAD - Self::BUTTON_H;
        let primary = Rect::new(panel.x + panel.w - Self::PAD - 112.0, btn_y, 112.0, Self::BUTTON_H);
        let cancel = Rect::new(primary.x - 8.0 - 96.0, btn_y, 96.0, Self::BUTTON_H);
        // Left-aligned, apart from Cancel/primary, since it's a different path.
        let left = Rect::new(inner_x, btn_y, 140.0, Self::BUTTON_H);
        // A square for the gear, level with the title.
        let header = Rect::new(panel.x + panel.w - Self::PAD - 40.0, panel.y + Self::PAD - 6.0, 40.0, 40.0);
        let (viewport, heading_h) = if scrolling {
            let top = panel.y + Self::SCROLL_TOP;
            (Rect::new(panel.x, top, panel.w, btn_y - 16.0 - top), Self::SCROLL_TOP - 8.0)
        } else {
            (Rect::default(), Self::FIRST_FIELD_Y - 34.0)
        };

        Self {
            res_x: res_x as u32,
            res_y: res_y as u32,
            osd_w,
            osd_h,
            panel,
            fields,
            primary,
            cancel,
            left,
            header,
            viewport,
            heading_h,
        }
    }

    /// Where a scrolling page's rows show.
    pub fn viewport(&self) -> Rect {
        self.viewport
    }

    fn field(&self, i: usize) -> Rect {
        self.fields[i]
    }

    /// The top-left corner of the panel.
    pub fn panel_origin(&self) -> (f64, f64) {
        (self.panel.x, self.panel.y)
    }

    /// Whether the menu can be dragged from here: the panel's heading
    /// (title and subtitle), apart from the button up there.
    pub fn drag_handle(&self, pos: (f64, f64)) -> bool {
        let heading = Rect::new(self.panel.x, self.panel.y, self.panel.w, self.heading_h);
        heading.contains(pos) && !self.header.contains(pos)
    }

    /// Where the panel is when its top-left corner is at `origin` (kept on
    /// screen), as a placement that holds at any window size.
    pub fn placement_at(&self, origin: (f64, f64)) -> Placement {
        let free = |total: u32, size: f64| (total as f64 - size).max(0.0);
        let (free_x, free_y) = (free(self.res_x, self.panel.w), free(self.res_y, self.panel.h));
        let fraction = |offset: f64, free: f64| if free > 0.0 { offset / free } else { 0.5 };
        Placement { x: fraction(origin.0, free_x), y: fraction(origin.1, free_y) }.clamped()
    }

    /// Convert a mouse position in real OSD pixels to overlay pixels.
    pub fn to_virtual(&self, x: f64, y: f64) -> (f64, f64) {
        (x * self.res_x as f64 / self.osd_w, y * self.res_y as f64 / self.osd_h)
    }

    /// What's at this position. Pages ignore hits on things they don't draw.
    pub fn hit(&self, pos: (f64, f64)) -> Hit {
        if self.primary.contains(pos) {
            Hit::Primary
        } else if self.cancel.contains(pos) {
            Hit::Cancel
        } else if self.left.contains(pos) {
            Hit::Left
        } else if self.header.contains(pos) {
            Hit::Header
        } else {
            self.fields.iter().position(|f| f.contains(pos)).map_or(Hit::None, Hit::Field)
        }
    }
}

// ---- Widgets ----------------------------------------------------------------

/// A blinking text caret. Reset on every edit or focus change so it's solid
/// while typing.
struct Caret {
    epoch: Instant,
}

impl Caret {
    fn new() -> Self {
        Self { epoch: Instant::now() }
    }

    fn touch(&mut self) {
        self.epoch = Instant::now();
    }

    fn visible(&self) -> bool {
        (self.epoch.elapsed().as_millis() / CARET_BLINK_MS).is_multiple_of(2)
    }

    /// Seconds until the caret next blinks, for the event loop's wait timeout.
    fn until_next_blink(&self) -> f64 {
        let ms = self.epoch.elapsed().as_millis();
        (CARET_BLINK_MS - ms % CARET_BLINK_MS) as f64 / 1000.0
    }
}

/// Backdrop, panel, title and subtitle.
fn draw_panel(ass: &mut Ass, l: &Layout, title: &str, subtitle: &str) {
    let full = Rect::new(0.0, 0.0, l.res_x as f64, l.res_y as f64);
    ass.rect(full, 0.0, BACKDROP, None, 0.0);
    ass.rect(Rect { y: l.panel.y + 8.0, ..l.panel }.grow(4.0), 20.0, SHADOW, None, 16.0);
    ass.rect(l.panel, 16.0, PANEL, Some((1.0, PANEL_EDGE)), 0.0);

    let x = l.panel.x + Layout::PAD;
    let y = l.panel.y + Layout::PAD;
    ass.text(x, y, &TextStyle { size: 30.0, bold: true, color: TEXT, ..Default::default() }, &escape(title));
    ass.text(x, y + 44.0, &TextStyle { size: 19.0, color: TEXT_MUTED, ..Default::default() }, &escape(subtitle));
}

/// How a text field should be drawn.
struct FieldView<'a> {
    label: &'a str,
    value: &'a str,
    placeholder: &'a str,
    /// Shown under the field when there's no error.
    helper: &'a str,
    helper_color: Color,
    error: Option<&'a str>,
    focused: bool,
    caret_visible: bool,
    style: TextStyle<'a>,
    /// If the value is longer than this many characters, show only its end
    /// (where the caret is), prefixed with an ellipsis.
    max_visible_chars: Option<usize>,
}

/// Label, box (ring shows focus/error), value with caret or placeholder, and a
/// helper line that turns into the error message when there is one.
fn draw_field(ass: &mut Ass, rect: Rect, f: &FieldView) {
    ass.text(
        rect.x,
        rect.y - 24.0,
        &TextStyle { size: 14.0, bold: true, color: TEXT_MUTED, spacing: 1.0, ..Default::default() },
        f.label,
    );

    let ring = match (f.error.is_some(), f.focused) {
        (true, _) => ERROR,
        (false, true) => ACCENT,
        (false, false) => FIELD_EDGE,
    };
    let ring_width = if f.focused || f.error.is_some() { 2.0 } else { 1.0 };
    ass.rect(rect, 8.0, FIELD, Some((ring_width, ring)), 0.0);

    let shown = match f.max_visible_chars {
        Some(max) if f.value.chars().count() > max => {
            let skip = f.value.chars().count() - (max - 1);
            format!("…{}", f.value.chars().skip(skip).collect::<String>())
        }
        _ => f.value.to_string(),
    };
    let mut body = escape(&shown);
    if f.focused {
        // Accent-colored so it can't be mistaken for an "l" or "I" in the text.
        let caret = if f.caret_visible { ACCENT } else { ACCENT.with_opacity(0) };
        body.push_str(&span("|", caret));
    }
    if f.value.is_empty() {
        body.push_str(&span(f.placeholder, TEXT_FAINT));
    }
    ass.text(rect.x + 18.0, rect.center().1, &f.style, &body);

    let (msg, color) = match f.error {
        Some(err) => (err, ERROR),
        None => (f.helper, f.helper_color),
    };
    ass.text(rect.x, rect.y + rect.h + 10.0, &TextStyle { size: 15.0, color, ..Default::default() }, &escape(msg));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ButtonKind {
    /// Filled accent color; dimmed when disabled.
    Primary { enabled: bool },
    /// Filled gray; dimmed when disabled.
    Secondary { enabled: bool },
    /// Text only; background on hover.
    Ghost,
}

fn draw_button(ass: &mut Ass, rect: Rect, label: &str, kind: ButtonKind, hovered: bool) {
    let (fill, text) = match kind {
        ButtonKind::Primary { enabled: false } => (Some(ACCENT_DISABLED), TEXT.with_opacity(140)),
        ButtonKind::Primary { enabled: true } => (Some(if hovered { ACCENT_HOVER } else { ACCENT }), TEXT),
        ButtonKind::Secondary { enabled: false } => (Some(SECONDARY.with_opacity(110)), TEXT.with_opacity(140)),
        ButtonKind::Secondary { enabled: true } => (Some(if hovered { SECONDARY_HOVER } else { SECONDARY }), TEXT),
        ButtonKind::Ghost => (hovered.then_some(GHOST_HOVER), TEXT),
    };
    if let Some(fill) = fill {
        ass.rect(rect, 8.0, fill, None, 0.0);
    }
    let (x, y) = rect.center();
    ass.text(x, y, &TextStyle { align: 5, size: 18.0, bold: true, color: text, ..Default::default() }, label);
}

/// `n` side-by-side segments inside a choice's box.
fn segments(r: Rect, n: usize) -> Vec<Rect> {
    const INSET: f64 = 5.0;
    const GAP: f64 = 4.0;
    let w = (r.w - 2.0 * INSET - (n.max(1) - 1) as f64 * GAP) / n.max(1) as f64;
    (0..n).map(|i| Rect::new(r.x + INSET + i as f64 * (w + GAP), r.y + INSET, w, r.h - 2.0 * INSET)).collect()
}

/// A row of options in a field-sized box (the chosen one filled), with its
/// label above and a helper line below; dimmed when it doesn't apply.
#[allow(clippy::too_many_arguments)]
fn draw_row(
    ass: &mut Ass,
    rect: Rect,
    label: &str,
    options: &[&str],
    chosen: Option<usize>,
    focused: bool,
    enabled: bool,
    (helper, helper_color): (String, Color),
) {
    let dim = |c: Color| if enabled { c } else { c.with_opacity(90) };
    let label_style = TextStyle { size: 14.0, bold: true, color: dim(TEXT_MUTED), spacing: 1.0, ..Default::default() };
    ass.text(rect.x, rect.y - 24.0, &label_style, label);
    let ring = if focused && enabled { (2.0, ACCENT) } else { (1.0, FIELD_EDGE) };
    ass.rect(rect, 8.0, FIELD, Some(ring), 0.0);
    for (i, (seg, option)) in segments(rect, options.len()).into_iter().zip(options).enumerate() {
        let on = chosen == Some(i);
        if on {
            ass.rect(seg, 6.0, dim(ACCENT), None, 0.0);
        }
        let color = dim(if on { TEXT } else { TEXT_MUTED });
        // Small enough to fit (many encoders make narrow segments).
        let size = (seg.w / (option.chars().count().max(1) as f64 * 0.56)).clamp(11.0, 18.0);
        let (x, y) = seg.center();
        ass.text(x, y, &TextStyle { align: 5, size, bold: on, color, ..Default::default() }, &escape(option));
    }
    let small = TextStyle { size: 15.0, color: helper_color, ..Default::default() };
    ass.text(rect.x, rect.y + rect.h + 10.0, &small, &escape(&helper));
}

/// The settings button: a gear in a square, filled when `highlight` (when
/// settings are needed first).
fn draw_gear(ass: &mut Ass, rect: Rect, highlight: bool, hovered: bool) {
    let background = match (highlight, hovered) {
        (true, false) => ACCENT,
        (true, true) => ACCENT_HOVER,
        (false, true) => GHOST_HOVER,
        (false, false) => PANEL,
    };
    if highlight || hovered {
        ass.rect(rect, 8.0, background, None, 0.0);
    }
    let (cx, cy) = rect.center();
    let point = |r: f64, a: f64| format!("{:.2} {:.2}", cx + r * a.cos(), cy + r * a.sin());
    // Eight teeth: up the side of each, across its top, down; the base
    // circle between them is close enough to straight at this size.
    const TEETH: usize = 8;
    let (outer, base) = (rect.w * 0.36, rect.w * 0.27);
    let mut points = Vec::new();
    for k in 0..TEETH {
        let mid = k as f64 * std::f64::consts::TAU / TEETH as f64;
        points.push(point(base, mid - 0.30));
        points.push(point(outer, mid - 0.17));
        points.push(point(outer, mid + 0.17));
        points.push(point(base, mid + 0.30));
    }
    let path = |points: &[String]| format!("m {} l {}", points[0], points[1..].join(" "));
    let color = if highlight || hovered { TEXT } else { TEXT_MUTED };
    ass.shape(&path(&points), color);
    // The hole, in the colour behind.
    let hole: Vec<String> = (0..16).map(|k| point(rect.w * 0.12, k as f64 * std::f64::consts::TAU / 16.0)).collect();
    ass.shape(&path(&hole), background);
}

/// One part of the settings page: rows whose values it keeps, which the
/// page lays out (with others) under headings, and scrolls.
trait Group {
    /// How many rows.
    fn len(&self) -> usize;
    /// Whether row `i` can take focus now (some don't apply, e.g. encoder
    /// settings when the file's video is sent as it is).
    fn focusable(&self, i: usize) -> bool;
    fn focused(&self) -> usize;
    fn set_focus(&mut self, i: usize);
    /// Keys, for the focused row.
    fn insert(&mut self, text: &str) -> Action;
    fn backspace(&mut self) -> Action;
    fn clear(&mut self) -> Action;
    fn arrow(&mut self, by: isize) -> Action;
    /// The bottom-left button, for the focused row.
    fn use_default(&mut self) -> Action;
    /// What that button says, and whether it does anything.
    fn left_button(&self) -> (&'static str, bool) {
        ("Use default", true)
    }
    /// A click in row `i`'s box (at `rect`): focus it, or pick an option.
    fn click_field(&mut self, i: usize, pos: (f64, f64), rect: Rect) -> Action;
    /// Draw row `i` with its box at `rect` (label above, helper below);
    /// `active`: the page's focus is in this group.
    fn draw(&self, ass: &mut Ass, i: usize, rect: Rect, active: bool);
    fn caret(&self) -> &Caret;
}

// ---- The menu ---------------------------------------------------------------

/// The open menu: the join page, with the settings page on top when open.
/// Leaving settings returns to the join page with its fields as they were.
pub struct Menu {
    join: JoinMenu,
    settings: Option<SettingsPage>,
    /// The AniList match picker: opened on its own (from playback), on top
    /// of everything while it's open.
    picker: Option<PickerMenu>,
}

impl Menu {
    /// `needs_server`: no signaling server is set yet, so joining waits
    /// until one is (the join page sends people to Settings).
    pub fn new(name: &str, needs_server: bool) -> Self {
        Self { join: JoinMenu::new(name, needs_server), settings: None, picker: None }
    }

    /// Show the AniList match picker; the search it opens with.
    pub fn open_picker(&mut self, mut picker: PickerMenu) -> Action {
        let search = picker.first_search();
        self.picker = Some(picker);
        search
    }

    /// Search results for the picker.
    pub fn set_results(&mut self, query: &str, results: Vec<crate::tracking::Choice>) {
        if let Some(p) = self.picker.as_mut() {
            p.set_results(query, results);
        }
    }

    /// A signaling server was saved (or cleared).
    pub fn set_needs_server(&mut self, needs: bool) {
        self.join.set_needs_server(needs);
    }

    /// The display name as typed so far (untrimmed).
    pub fn name(&self) -> &str {
        self.join.name()
    }

    /// Show the settings page with the saved `values` ("" = default).
    pub fn open_settings(&mut self, values: &SettingsSaved, contexts: SettingsContexts) {
        self.settings = Some(SettingsPage::new(values, contexts));
    }

    /// The plugin found a problem with a setting: show it, stay on the page.
    pub fn reject_setting(&mut self, field: SettingsField, message: String) {
        if let Some(settings) = self.settings.as_mut() {
            settings.reject(field, message);
        }
    }

    pub fn close_settings(&mut self) {
        self.settings = None;
    }

    pub fn in_settings(&self) -> bool {
        self.settings.is_some()
    }

    /// Where everything goes, for an OSD of `osd_w` x `osd_h` real pixels.
    pub fn layout(&self, osd_w: f64, osd_h: f64, place: Placement) -> Layout {
        if self.picker.is_none() && self.settings.is_some() {
            return Layout::scrolling(osd_w, osd_h, place);
        }
        let fields = if self.picker.is_some() { PickerMenu::FIELDS } else { JoinMenu::FIELDS };
        Layout::placed(osd_w, osd_h, fields, place)
    }

    pub fn insert(&mut self, text: &str) -> Action {
        match (&mut self.picker, &mut self.settings) {
            (Some(p), _) => p.insert(text),
            (None, Some(s)) => s.insert(text),
            (None, None) => self.join.insert(text),
        }
    }

    pub fn backspace(&mut self) -> Action {
        match (&mut self.picker, &mut self.settings) {
            (Some(p), _) => p.backspace(),
            (None, Some(s)) => s.backspace(),
            (None, None) => self.join.backspace(),
        }
    }

    pub fn clear(&mut self) -> Action {
        match (&mut self.picker, &mut self.settings) {
            (Some(p), _) => p.clear(),
            (None, Some(s)) => s.clear(),
            (None, None) => self.join.clear(),
        }
    }

    pub fn focus_next(&mut self) -> Action {
        match (&mut self.picker, &mut self.settings) {
            (Some(p), _) => p.focus_next(),
            (None, Some(s)) => s.focus_step(1),
            (None, None) => self.join.focus_next(),
        }
    }

    pub fn focus_prev(&mut self) -> Action {
        match (&mut self.picker, &mut self.settings) {
            (Some(p), _) => p.focus_prev(),
            (None, Some(s)) => s.focus_step(-1),
            (None, None) => self.join.focus_prev(),
        }
    }

    /// Enter.
    pub fn submit(&mut self) -> Action {
        match (&mut self.picker, &mut self.settings) {
            (Some(p), _) => p.submit(),
            (None, Some(s)) => s.submit(),
            (None, None) => self.join.submit(),
        }
    }

    /// Left (-1) or Right (+1) arrow: change a settings choice.
    pub fn arrow(&mut self, by: isize) -> Action {
        match (&self.picker, &mut self.settings) {
            (None, Some(s)) => s.arrow(by),
            _ => Action::None,
        }
    }

    /// Up (-1) or Down (+1) arrow: the picker's results, or the setting
    /// above or below.
    pub fn vertical(&mut self, by: isize) -> Action {
        match (&mut self.picker, &mut self.settings) {
            (Some(p), _) => p.move_selection(by),
            (None, Some(s)) => s.focus_step(by),
            (None, None) => Action::None,
        }
    }

    /// The mouse wheel: scroll the settings, `by` notches (down is +).
    pub fn scroll(&mut self, by: f64) -> Action {
        match (&self.picker, &mut self.settings) {
            (None, Some(s)) => s.scroll(by),
            _ => Action::None,
        }
    }

    /// Esc: back out of settings, or close the menu (the picker was opened
    /// on its own, so it closes the menu).
    pub fn escape(&mut self) -> Action {
        match (&self.picker, &self.settings) {
            (None, Some(_)) => Action::CloseSettings,
            _ => Action::Close,
        }
    }

    pub fn click(&mut self, pos: (f64, f64), layout: &Layout) -> Action {
        let hit = layout.hit(pos);
        match (&mut self.picker, &mut self.settings) {
            (Some(p), _) => p.click(hit, pos, layout),
            (None, Some(s)) => s.click(pos, layout),
            (None, None) => self.join.click(hit),
        }
    }

    pub fn mouse_move(&mut self, pos: Option<(f64, f64)>, layout: &Layout) -> Action {
        let hit = pos.map_or(Hit::None, |p| layout.hit(p));
        match (&mut self.picker, &mut self.settings) {
            (Some(p), _) => p.hover(hit, pos, layout),
            (None, Some(s)) => s.hover(hit),
            (None, None) => self.join.hover(hit),
        }
    }

    fn caret(&self) -> &Caret {
        match (&self.picker, &self.settings) {
            (Some(p), _) => &p.caret,
            (None, Some(s)) => s.caret(),
            (None, None) => &self.join.caret,
        }
    }

    pub fn caret_visible(&self) -> bool {
        self.caret().visible()
    }

    pub fn until_next_blink(&self) -> f64 {
        self.caret().until_next_blink()
    }

    pub fn render(&self, layout: &Layout) -> String {
        match (&self.picker, &self.settings) {
            (Some(p), _) => p.render(layout),
            (None, Some(s)) => s.render(layout),
            (None, None) => self.join.render(layout),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_fits_narrow_windows() {
        for fields in [1, 2, 3, 4, 5, 6] {
            let l = Layout::new(400.0, 900.0, fields);
            assert!(l.panel.x >= 0.0 && l.panel.x + l.panel.w <= l.res_x as f64);
            assert!(l.panel.y >= 0.0 && l.panel.y + l.panel.h <= l.res_y as f64);
        }
    }

    #[test]
    fn layout_keeps_fields_above_buttons_and_buttons_apart() {
        for fields in [1, 2, 3, 4, 5, 6] {
            let l = Layout::new(1280.0, 720.0, fields);
            let last = l.field(fields - 1);
            // Field + its message line must end before the buttons start.
            assert!(last.y + last.h + 10.0 + 20.0 <= l.primary.y);
            assert!(l.left.x + l.left.w < l.cancel.x);
            assert!(l.header.y + l.header.h < l.field(0).y - 24.0, "header button clears the first label");
        }
    }

    #[test]
    fn dragging_places_the_panel_at_any_size() {
        let l = Layout::new(1280.0, 720.0, 2);
        let handle = (l.panel.x + 40.0, l.panel.y + 40.0);
        assert!(l.drag_handle(handle));
        assert!(!l.drag_handle(l.header.center()), "the header button still clicks");
        assert!(!l.drag_handle(l.field(0).center()));

        // Dragged to the top-left corner (and past it: kept on screen).
        let place = l.placement_at((-50.0, -50.0));
        assert_eq!(place, Placement { x: 0.0, y: 0.0 });
        let moved = Layout::placed(1280.0, 720.0, 2, place);
        assert_eq!(moved.panel_origin(), (0.0, 0.0));

        // Three quarters across: the same spot in a much bigger window.
        let place = l.placement_at(((l.res_x as f64 - l.panel.w) * 0.75, 0.0));
        let big = Layout::placed(3840.0, 2160.0, 2, place);
        let small = Layout::placed(1280.0, 720.0, 2, place);
        let across = |l: &Layout| l.panel.x / (l.res_x as f64 - l.panel.w);
        assert!((across(&big) - 0.75).abs() < 0.01 && (across(&small) - 0.75).abs() < 0.01);

        assert_eq!(Placement::parse(&place.to_saved()), Placement { x: 0.75, y: 0.0 });
        assert_eq!(Placement::parse(""), Placement::default());
        assert_eq!(Placement::parse("junk"), Placement::default());
        assert_eq!(Placement::parse("5,-1"), Placement { x: 1.0, y: 0.0 });
        assert_eq!(Placement::default().to_saved(), "");
    }

    #[test]
    fn settings_page_round_trip_keeps_join_fields() {
        let mut m = Menu::new("Ana", false);
        m.insert("room1");
        let values = SettingsSaved {
            general: SettingsValues { server: "wss://old.example".into(), ..Default::default() },
            ..Default::default()
        };
        m.open_settings(&values, SettingsContexts::default());
        assert!(m.in_settings());
        m.insert("/x"); // goes to the server field, not the room code
        assert_eq!(m.escape(), Action::CloseSettings);
        m.close_settings();
        assert_eq!(m.escape(), Action::Close);
        assert_eq!(m.submit(), Action::Join { name: "Ana".into(), code: "ROOM1".into() });
    }
}
