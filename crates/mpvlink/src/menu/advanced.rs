//! Advanced settings, groups of rows on the settings page: the bitrate of
//! your stream, smoothing of streams you watch, the statistics panel, how
//! viewers get subtitles, and the STUN server. Like the rest of the page, it
//! covers what --script-opts can set.

use super::{
    Action, Caret, FieldView, Group, MONO_FONT, PASTE_HINT, TEXT, TEXT_FAINT, WARNING, draw_field, draw_row, segments,
};
use crate::ass::{Ass, Color, Rect, TextStyle};
use crate::bitrate::{self, Bitrate};
use crate::jitter::Smoothing;
use crate::menu::settings::MAX_VALUE_CHARS;

/// How many characters of the STUN server fit in its field.
const VISIBLE_CHARS: usize = 36;
/// Long enough for any multiplier or bitrate.
const MAX_AMOUNT_CHARS: usize = 8;
/// The multiplier when none is typed.
const DEFAULT_TIMES: &str = "1.5";

/// The page's fields, in Tab order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdvancedField {
    /// Match source / × Source / Custom.
    Mode,
    /// The multiplier or the custom bitrate.
    Amount,
    /// Off / Auto / fixed delays.
    Smoothing,
    /// The statistics panel: Off / On.
    Stats,
    /// Subtitles for viewers: drawn in / as tracks.
    ViewerSubs,
    Stun,
}

impl AdvancedField {
    const ALL: [AdvancedField; 6] = [
        AdvancedField::Mode,
        AdvancedField::Amount,
        AdvancedField::Smoothing,
        AdvancedField::Stats,
        AdvancedField::ViewerSubs,
        AdvancedField::Stun,
    ];

    fn index(self) -> usize {
        self as usize
    }
}

/// How the stream's bitrate is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitrateMode {
    Source,
    Times,
    Custom,
}

impl BitrateMode {
    const ALL: [BitrateMode; 3] = [BitrateMode::Source, BitrateMode::Times, BitrateMode::Custom];

    fn label(self) -> &'static str {
        match self {
            Self::Source => "Match source",
            Self::Times => "× Source",
            Self::Custom => "Custom",
        }
    }
}

/// The smoothing choices offered, and their labels.
const SMOOTHING_CHOICES: [(Smoothing, &str); 4] = [
    (Smoothing::Off, "Off"),
    (Smoothing::Auto, "Auto"),
    (Smoothing::Fixed(100), "100 ms"),
    (Smoothing::Fixed(250), "250 ms"),
];

/// Saved values ("" = the default): the bitrate as `6000`, `source` or
/// `1.5x`, smoothing as `off`, `auto` or a delay in ms, and the STUN server
/// (`no` for none).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdvancedValues {
    pub bitrate: String,
    pub smoothing: String,
    /// `on` shows the statistics panel; "" (off) is the default.
    pub stats: String,
    /// `tracks`: viewers get the subtitle tracks; "" (drawn in) is the default.
    pub viewer_subtitles: String,
    pub stun: String,
}

/// Values from --script-opts, which take precedence over saved ones.
#[derive(Clone, Debug, Default)]
pub struct AdvancedContext {
    pub bitrate_override: Option<String>,
    pub smoothing_override: Option<String>,
    pub stats_override: Option<String>,
    pub viewer_subtitles_override: Option<String>,
    pub stun_override: Option<String>,
}

pub struct AdvancedGroup {
    mode: BitrateMode,
    /// What's typed for each mode that takes a number, kept apart so
    /// switching modes doesn't lose either.
    times: String,
    kbps: String,
    smoothing: Smoothing,
    stats: bool,
    viewer_tracks: bool,
    stun: String,
    context: AdvancedContext,
    focus: AdvancedField,
    error: Option<(AdvancedField, String)>,
    caret: Caret,
}

impl AdvancedGroup {
    pub fn new(values: &AdvancedValues, context: AdvancedContext) -> Self {
        let (mode, times, kbps) = match Bitrate::parse(&values.bitrate) {
            Ok(Bitrate::SOURCE) => (BitrateMode::Source, String::new(), String::new()),
            Ok(Bitrate::Times(t)) => (BitrateMode::Times, bitrate::trim_number(t), String::new()),
            Ok(Bitrate::Kbps(k)) => (BitrateMode::Custom, String::new(), k.to_string()),
            Err(_) => (BitrateMode::Custom, String::new(), String::new()),
        };
        let mut menu = Self {
            mode,
            times,
            kbps,
            smoothing: Smoothing::parse(&values.smoothing).unwrap_or_default(),
            stats: values.stats == "on",
            viewer_tracks: values.viewer_subtitles == "tracks",
            stun: String::new(),
            context,
            focus: AdvancedField::Mode,
            error: None,
            caret: Caret::new(),
        };
        menu.insert_into(AdvancedField::Stun, &values.stun);
        menu
    }

    /// The text field holding the focused value, if it is one.
    fn text_mut(&mut self, f: AdvancedField) -> Option<&mut String> {
        match (f, self.mode) {
            (AdvancedField::Amount, BitrateMode::Times) => Some(&mut self.times),
            (AdvancedField::Amount, BitrateMode::Custom) => Some(&mut self.kbps),
            (AdvancedField::Stun, _) => Some(&mut self.stun),
            _ => None,
        }
    }

    /// Append text to a field: digits (and a point for a multiplier) for
    /// the amount, anything but spaces for the STUN server. On the bitrate
    /// choice, a space picks the next option.
    fn insert_into(&mut self, f: AdvancedField, text: &str) -> bool {
        match f {
            AdvancedField::Mode => return text == " " && self.step_mode(1),
            AdvancedField::Smoothing => return text == " " && self.step_smoothing(1),
            AdvancedField::Stats => {
                if text == " " {
                    self.stats = !self.stats;
                }
                return text == " ";
            }
            AdvancedField::ViewerSubs => {
                if text == " " {
                    self.viewer_tracks = !self.viewer_tracks;
                }
                return text == " ";
            }
            _ => {}
        }
        let mode = self.mode;
        let Some(value) = self.text_mut(f) else { return false };
        let before = value.len();
        let (keep, max): (fn(&char) -> bool, usize) = match (f, mode) {
            (AdvancedField::Amount, BitrateMode::Times) => (|c| c.is_ascii_digit() || *c == '.', MAX_AMOUNT_CHARS),
            (AdvancedField::Amount, _) => (char::is_ascii_digit, MAX_AMOUNT_CHARS),
            _ => (|c| !c.is_control() && !c.is_whitespace(), MAX_VALUE_CHARS),
        };
        let room = max.saturating_sub(value.chars().count());
        value.extend(text.chars().filter(keep).take(room));
        value.len() != before
    }

    /// Move the bitrate choice by `by` (wrapping); whether it changed.
    fn step_mode(&mut self, by: isize) -> bool {
        let all = BitrateMode::ALL;
        let i = all.iter().position(|m| *m == self.mode).unwrap_or(0) as isize;
        self.set_mode(all[(i + by).rem_euclid(all.len() as isize) as usize])
    }

    /// Move the smoothing choice by `by` (wrapping); whether it changed. A
    /// delay set elsewhere that isn't offered counts as Auto's place.
    fn step_smoothing(&mut self, by: isize) -> bool {
        let n = SMOOTHING_CHOICES.len() as isize;
        let i = SMOOTHING_CHOICES.iter().position(|(s, _)| *s == self.smoothing).unwrap_or(1) as isize;
        let next = SMOOTHING_CHOICES[(i + by).rem_euclid(n) as usize].0;
        std::mem::replace(&mut self.smoothing, next) != next
    }

    fn set_mode(&mut self, mode: BitrateMode) -> bool {
        if mode == self.mode {
            return false;
        }
        self.mode = mode;
        if self.error.as_ref().is_some_and(|(f, _)| *f != AdvancedField::Stun) {
            self.error = None;
        }
        true
    }

    fn edited(&mut self) -> Action {
        if self.error.as_ref().is_some_and(|(f, _)| *f == self.focus) {
            self.error = None;
        }
        self.caret.touch();
        Action::Redraw
    }


    fn reject(&mut self, f: AdvancedField, message: String) -> Result<AdvancedValues, ()> {
        self.error = Some((f, message));
        self.focus = f;
        self.caret.touch();
        Err(())
    }

    /// Save if the values are valid. Empty means the default.
    pub(super) fn submit(&mut self) -> Result<AdvancedValues, ()> {
        let bitrate = match self.mode {
            BitrateMode::Source => Bitrate::SOURCE.to_string(),
            BitrateMode::Times => {
                let typed = if self.times.is_empty() { DEFAULT_TIMES } else { &self.times };
                match bitrate::parse_multiplier(typed) {
                    Ok(t) => Bitrate::Times(t).to_string(),
                    Err(problem) => return self.reject(AdvancedField::Amount, problem),
                }
            }
            BitrateMode::Custom if self.kbps.is_empty() => String::new(),
            BitrateMode::Custom => match bitrate::parse_kbps(&self.kbps) {
                Ok(k) => k.to_string(),
                Err(problem) => return self.reject(AdvancedField::Amount, problem),
            },
        };
        let stun = match self.stun.trim() {
            "" => String::new(),
            s if s.eq_ignore_ascii_case("no") || s.eq_ignore_ascii_case("none") => "no".into(),
            s if s.starts_with("stun:") || s.starts_with("stuns:") => s.into(),
            s if s.contains("://") || s.starts_with("turn") => {
                return self.reject(AdvancedField::Stun, "Use a stun: address, e.g. stun:stun.example.com:3478.".into());
            }
            // "host:port" without the scheme.
            s => format!("stun:{s}"),
        };
        // Auto is the default: saved as "".
        let smoothing = if self.smoothing == Smoothing::Auto { String::new() } else { self.smoothing.to_string() };
        let stats = if self.stats { "on".to_string() } else { String::new() };
        let viewer_subtitles = if self.viewer_tracks { "tracks".to_string() } else { String::new() };
        Ok(AdvancedValues { bitrate, smoothing, stats, viewer_subtitles, stun })
    }

    fn error_for(&self, f: AdvancedField) -> Option<&str> {
        self.error.as_ref().filter(|(ef, _)| *ef == f).map(|(_, m)| m.as_str())
    }

    /// Change the focused choice by `by`; whether it changed.
    fn step(&mut self, by: isize) -> bool {
        match self.focus {
            AdvancedField::Mode => self.step_mode(by),
            AdvancedField::Smoothing => self.step_smoothing(by),
            AdvancedField::Stats => {
                self.stats = !self.stats;
                true
            }
            AdvancedField::ViewerSubs => {
                self.viewer_tracks = !self.viewer_tracks;
                true
            }
            _ => false,
        }
    }
}

impl Group for AdvancedGroup {
    fn len(&self) -> usize {
        AdvancedField::ALL.len()
    }

    /// No amount to type when matching the source.
    fn focusable(&self, i: usize) -> bool {
        !(AdvancedField::ALL[i] == AdvancedField::Amount && self.mode == BitrateMode::Source)
    }

    fn focused(&self) -> usize {
        self.focus.index()
    }

    fn set_focus(&mut self, i: usize) {
        self.focus = AdvancedField::ALL[i];
        self.caret.touch();
    }

    fn insert(&mut self, text: &str) -> Action {
        if self.insert_into(self.focus, text) { self.edited() } else { Action::None }
    }

    fn backspace(&mut self) -> Action {
        match self.text_mut(self.focus).and_then(String::pop) {
            Some(_) => self.edited(),
            None => Action::None,
        }
    }

    fn clear(&mut self) -> Action {
        match self.text_mut(self.focus) {
            Some(value) if !value.is_empty() => {
                value.clear();
                self.edited()
            }
            _ => Action::None,
        }
    }

    /// Left/Right arrows: change the focused choice.
    fn arrow(&mut self, by: isize) -> Action {
        if self.step(by) { self.edited() } else { Action::None }
    }

    /// Clear the focused value (for the bitrate choice, back to the default
    /// fixed bitrate).
    fn use_default(&mut self) -> Action {
        match self.focus {
            AdvancedField::Mode => {
                self.set_mode(BitrateMode::Custom);
                self.kbps.clear();
            }
            AdvancedField::Smoothing => self.smoothing = Smoothing::default(),
            AdvancedField::Stats => self.stats = false,
            AdvancedField::ViewerSubs => self.viewer_tracks = false,
            f => {
                if let Some(value) = self.text_mut(f) {
                    value.clear();
                }
            }
        }
        self.edited()
    }

    /// Focus it; on a choice, pick the option clicked.
    fn click_field(&mut self, i: usize, pos: (f64, f64), rect: Rect) -> Action {
        if !self.focusable(i) {
            return Action::None;
        }
        self.set_focus(i);
        let f = AdvancedField::ALL[i];
        let options = match f {
            AdvancedField::Mode => BitrateMode::ALL.len(),
            AdvancedField::Smoothing => SMOOTHING_CHOICES.len(),
            AdvancedField::Stats | AdvancedField::ViewerSubs => 2,
            _ => return Action::Redraw,
        };
        let Some(picked) = segments(rect, options).iter().position(|s| s.contains(pos)) else { return Action::Redraw };
        match f {
            AdvancedField::Mode => {
                self.set_mode(BitrateMode::ALL[picked]);
            }
            AdvancedField::Smoothing => self.smoothing = SMOOTHING_CHOICES[picked].0,
            AdvancedField::Stats => self.stats = picked == 1,
            _ => self.viewer_tracks = picked == 1,
        }
        self.edited()
    }

    fn caret(&self) -> &Caret {
        &self.caret
    }

    fn draw(&self, ass: &mut Ass, i: usize, rect: Rect, active: bool) {
        let f = AdvancedField::ALL[i];
        let focused = active && self.focus == f;
        let mono = || TextStyle { align: 4, size: 20.0, color: TEXT, font: Some(MONO_FONT), ..Default::default() };
        let faint = |s: &str| (s.to_string(), TEXT_FAINT);
        let overridden = |v: &str| (format!("Overridden by --script-opts: {v}"), WARNING);
        let choice = |ass: &mut Ass, label: &str, options: &[&str], chosen: Option<usize>, helper: (String, Color)| {
            draw_row(ass, rect, label, options, chosen, focused, true, helper);
        };
        match f {
            AdvancedField::Mode => {
                let labels = BitrateMode::ALL.map(BitrateMode::label);
                let chosen = BitrateMode::ALL.iter().position(|m| *m == self.mode);
                let helper = match &self.context.bitrate_override {
                    Some(v) => overridden(v),
                    None if focused => faint("←/→ or Space to choose"),
                    None => faint("Click to choose"),
                };
                choice(ass, "STREAM BITRATE", &labels, chosen, helper);
            }
            AdvancedField::Amount => {
                let (label, value, placeholder, helper) = match self.mode {
                    BitrateMode::Source => (
                        "BITRATE",
                        "",
                        "The source video's bitrate",
                        "Scaled down with videos bigger than the largest size sent.",
                    ),
                    BitrateMode::Times => (
                        "MULTIPLIER",
                        self.times.as_str(),
                        DEFAULT_TIMES,
                        "The source's bitrate times this. More than 1 makes up for H.264 vs HEVC/AV1.",
                    ),
                    BitrateMode::Custom => (
                        "BITRATE (KB/S)",
                        self.kbps.as_str(),
                        "6000",
                        "Kilobits per second, e.g. 6000 (the default) or 12000.",
                    ),
                };
                let view = FieldView {
                    label,
                    value,
                    placeholder,
                    helper,
                    helper_color: TEXT_FAINT,
                    error: self.error_for(f),
                    focused,
                    caret_visible: focused && self.caret.visible(),
                    style: mono(),
                    max_visible_chars: None,
                };
                draw_field(ass, rect, &view);
            }
            AdvancedField::Smoothing => {
                let labels = SMOOTHING_CHOICES.map(|(_, label)| label);
                let chosen = SMOOTHING_CHOICES.iter().position(|(s, _)| *s == self.smoothing);
                let helper = match (&self.context.smoothing_override, self.smoothing) {
                    (Some(v), _) => overridden(v),
                    (None, Smoothing::Off) => faint("Frames show the moment they arrive: least delay, but network hiccups stutter."),
                    (None, Smoothing::Auto) => faint("Just enough delay to even out the network's timing, measured as you watch."),
                    (None, Smoothing::Fixed(ms)) => faint(&format!("About {ms} ms of delay, for even timing on rough connections.")),
                };
                choice(ass, "SMOOTH PLAYBACK", &labels, chosen, helper);
            }
            AdvancedField::Stats => {
                let helper = match &self.context.stats_override {
                    Some(v) => overridden(v),
                    None => faint("Connection and timing figures, top right, shown with the member list."),
                };
                choice(ass, "STATISTICS PANEL", &["Off", "On"], Some(usize::from(self.stats)), helper);
            }
            AdvancedField::ViewerSubs => {
                let helper = match (&self.context.viewer_subtitles_override, self.viewer_tracks) {
                    (Some(v), _) => overridden(v),
                    (None, false) => faint("Your subtitles, drawn into the picture as you see them."),
                    (None, true) => faint("Every subtitle track goes to viewers; each picks and styles their own."),
                };
                let chosen = Some(usize::from(self.viewer_tracks));
                choice(ass, "SUBTITLES FOR VIEWERS", &["Drawn in", "As tracks"], chosen, helper);
            }
            AdvancedField::Stun => {
                let (helper, helper_color) = match &self.context.stun_override {
                    Some(v) => overridden(v),
                    None => faint(&format!("\"no\" for none · {PASTE_HINT} · applies when you next join")),
                };
                let placeholder = format!("{} (default)", mpvlink_rtc::peer::DEFAULT_STUN_SERVER);
                let view = FieldView {
                    label: "STUN SERVER (FOR CONNECTING THROUGH ROUTERS)",
                    value: &self.stun,
                    placeholder: &placeholder,
                    helper: &helper,
                    helper_color,
                    error: self.error_for(f),
                    focused,
                    caret_visible: focused && self.caret.visible(),
                    style: mono(),
                    max_visible_chars: Some(VISIBLE_CHARS),
                };
                draw_field(ass, rect, &view);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a row's box is drawn (the page decides; any place will do).
    const BOX: Rect = Rect::new(40.0, 100.0, 496.0, 50.0);

    fn group(bitrate: &str, stun: &str) -> AdvancedGroup {
        let values = AdvancedValues { bitrate: bitrate.into(), stun: stun.into(), ..Default::default() };
        AdvancedGroup::new(&values, AdvancedContext::default())
    }

    fn saved(bitrate: &str, stun: &str) -> Result<AdvancedValues, ()> {
        Ok(AdvancedValues { bitrate: bitrate.into(), stun: stun.into(), ..Default::default() })
    }

    /// Click option `option` of `n` in row `f`.
    fn pick(g: &mut AdvancedGroup, f: AdvancedField, option: usize, n: usize) -> Action {
        let pos = segments(BOX, n)[option].center();
        g.click_field(f.index(), pos, BOX)
    }

    fn drawn(g: &AdvancedGroup, f: AdvancedField) -> String {
        let mut ass = Ass::new();
        g.draw(&mut ass, f.index(), BOX, true);
        ass.finish()
    }

    #[test]
    fn opens_with_the_saved_values() {
        assert_eq!(group("", "").mode, BitrateMode::Custom);
        assert_eq!(group("", "").submit(), saved("", ""), "defaults stay defaults");
        assert_eq!(group("source", "no").submit(), saved("source", "no"));
        assert_eq!(group("1.25x", "").times, "1.25");
        assert_eq!(group("8000", "stun:a.example:3478").submit(), saved("8000", "stun:a.example:3478"));
    }

    #[test]
    fn keys_pick_the_mode_and_type_the_amount() {
        let mut g = group("", "");
        assert_eq!(g.insert(" "), Action::Redraw, "space cycles");
        assert_eq!(g.mode, BitrateMode::Source);
        assert!(!g.focusable(AdvancedField::Amount.index()), "no amount to type when matching the source");
        assert_eq!(g.arrow(1), Action::Redraw);
        assert_eq!(g.mode, BitrateMode::Times);
        assert_eq!(g.submit(), saved("1.5x", ""), "the default multiplier");
        g.set_focus(AdvancedField::Amount.index());
        g.insert("2a.5x");
        assert_eq!(g.submit(), saved("2.5x", ""));
        g.set_focus(AdvancedField::Mode.index());
        g.arrow(1);
        g.set_focus(AdvancedField::Amount.index());
        g.insert("12000");
        assert_eq!(g.submit(), saved("12000", ""));
        g.set_focus(AdvancedField::Mode.index());
        g.arrow(-1);
        assert_eq!(g.times, "2.5", "each mode keeps what was typed");
    }

    #[test]
    fn rejects_bad_amounts_and_stun_addresses() {
        let mut g = group("50", "");
        g.set_focus(AdvancedField::Amount.index());
        g.insert("50");
        assert_eq!(g.submit(), Err(()));
        assert!(g.error_for(AdvancedField::Amount).is_some());
        assert!(drawn(&g, AdvancedField::Amount).contains("Enter a bitrate"));
        g.clear();
        assert!(g.error.is_none());

        let mut g = group("", "turn:relay.example");
        assert_eq!(g.submit(), Err(()));
        assert_eq!(g.focus, AdvancedField::Stun);
        g.clear();
        g.insert("stun.example.com:3478");
        assert_eq!(g.submit(), saved("", "stun:stun.example.com:3478"), "the scheme is added");
    }

    #[test]
    fn clicks_pick_segments_and_use_default() {
        let mut g = group("", "");
        assert_eq!(pick(&mut g, AdvancedField::Mode, 0, 3), Action::Redraw);
        assert_eq!(g.mode, BitrateMode::Source);
        pick(&mut g, AdvancedField::Mode, 1, 3);
        assert_eq!(g.mode, BitrateMode::Times);
        // Use default with the choice focused: back to the fixed default.
        g.use_default();
        assert_eq!(g.submit(), saved("", ""));
    }

    #[test]
    fn smoothing_choices() {
        let mut g = group("", "");
        assert_eq!(g.smoothing, Smoothing::Auto, "the default");
        assert_eq!(pick(&mut g, AdvancedField::Smoothing, 0, 4), Action::Redraw);
        assert_eq!(g.submit().unwrap().smoothing, "off");
        assert_eq!(g.focus, AdvancedField::Smoothing);
        g.arrow(1);
        g.arrow(1);
        assert_eq!(g.submit().unwrap().smoothing, "100");
        g.arrow(-1);
        assert_eq!(g.submit(), saved("", ""), "Auto saves as the default");
        let values = AdvancedValues { smoothing: "250".into(), ..Default::default() };
        let g = AdvancedGroup::new(&values, AdvancedContext::default());
        assert!(drawn(&g, AdvancedField::Smoothing).contains("About 250 ms of delay"));
    }

    #[test]
    fn statistics_and_viewer_subtitles_toggle() {
        let mut g = group("", "");
        assert_eq!(pick(&mut g, AdvancedField::Stats, 1, 2), Action::Redraw);
        assert_eq!(g.submit().unwrap().stats, "on");
        g.arrow(1);
        assert_eq!(g.submit(), saved("", ""), "off is the default");
        pick(&mut g, AdvancedField::ViewerSubs, 1, 2);
        assert_eq!(g.submit().unwrap().viewer_subtitles, "tracks");
        g.arrow(1);
        assert_eq!(g.submit(), saved("", ""), "drawn in is the default");
    }

    #[test]
    fn shows_overrides() {
        let context = AdvancedContext {
            bitrate_override: Some("source".into()),
            stun_override: Some("no".into()),
            ..Default::default()
        };
        let g = AdvancedGroup::new(&AdvancedValues::default(), context);
        assert!(drawn(&g, AdvancedField::Mode).contains("Overridden by --script-opts: source"));
        assert!(drawn(&g, AdvancedField::Stun).contains("Overridden by --script-opts: no"));
    }
}
