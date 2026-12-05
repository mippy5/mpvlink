//! Video encoding, a group of rows on the settings page: how your stream's
//! video is made. Sent as the file has it, or encoded as H.264, H.265 or
//! AV1 by an encoder of your choice; speed or quality; how often keyframes
//! come; and the largest size and frame rate sent.

use super::{Action, Caret, Group, TEXT_FAINT, WARNING, draw_row, segments};
use crate::ass::{Ass, Color, Rect};
use crate::encoding::{self, EncodingValues, FPS_CHOICES, Format, HEIGHT_CHOICES, KEYFRAME_CHOICES, Speed};
use mpvlink_rtc::codec::VideoCodec;

/// What the page needs from the plugin: the encoders this ffmpeg has, and
/// values set in --script-opts (which take precedence over saved ones).
#[derive(Clone, Debug, Default)]
pub struct EncodingContext {
    pub encoders: Vec<&'static str>,
    pub overrides: EncodingValues,
}

/// The rows, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Format,
    Encoder,
    Speed,
    Keyframes,
    Resolution,
    Fps,
}

impl Row {
    const ALL: [Row; 6] = [Row::Format, Row::Encoder, Row::Speed, Row::Keyframes, Row::Resolution, Row::Fps];

    fn index(self) -> usize {
        self as usize
    }

    fn label(self) -> &'static str {
        match self {
            Row::Format => "VIDEO FOR VIEWERS",
            Row::Encoder => "ENCODER",
            Row::Speed => "ENCODER SPEED",
            Row::Keyframes => "KEYFRAME EVERY",
            Row::Resolution => "LARGEST SIZE SENT",
            Row::Fps => "HIGHEST FRAME RATE SENT",
        }
    }
}

/// One row's options: (as saved, as shown), and which is chosen (None: the
/// saved value isn't one of them, and is kept unless another is picked).
struct Choice {
    options: Vec<(String, String)>,
    chosen: Option<usize>,
    saved: String,
}

impl Choice {
    fn new(options: Vec<(String, String)>, saved: &str, same: impl Fn(&str, &str) -> bool) -> Self {
        let chosen = options.iter().position(|(value, _)| same(value, saved));
        Self { options, chosen, saved: saved.to_string() }
    }

    fn value(&self) -> String {
        self.chosen.map_or_else(|| self.saved.clone(), |i| self.options[i].0.clone())
    }

    fn step(&mut self, by: isize) -> bool {
        let n = self.options.len() as isize;
        let next = match self.chosen {
            Some(i) => (i as isize + by).rem_euclid(n) as usize,
            None => 0,
        };
        self.pick(next)
    }

    fn pick(&mut self, i: usize) -> bool {
        if i >= self.options.len() || self.chosen == Some(i) {
            return false;
        }
        self.chosen = Some(i);
        true
    }
}

pub struct EncodingGroup {
    rows: [Choice; 6],
    context: EncodingContext,
    focus: Row,
    caret: Caret,
}

fn seconds(s: f64) -> String {
    let n = format!("{s:.2}");
    n.trim_end_matches('0').trim_end_matches('.').to_string()
}

impl EncodingGroup {
    pub fn new(values: &EncodingValues, context: EncodingContext) -> Self {
        let format = Choice::new(
            Format::CHOICES.iter().map(|f| (f.saved().to_string(), f.label().to_string())).collect(),
            &values.format,
            |a, b| Format::parse(a) == Format::parse(b),
        );
        let speed = Choice::new(
            Speed::ALL.iter().map(|s| (s.saved().to_string(), s.label().to_string())).collect(),
            &values.speed,
            |a, b| Speed::parse(a) == Speed::parse(b),
        );
        let keyframes = Choice::new(
            KEYFRAME_CHOICES
                .iter()
                .map(|s| {
                    let saved = if *s == encoding::DEFAULT_KEYFRAME_SECS { String::new() } else { seconds(*s) };
                    (saved, format!("{} s", seconds(*s)))
                })
                .collect(),
            &values.keyframes,
            |a, b| encoding::parse_keyframes(a) == encoding::parse_keyframes(b),
        );
        let resolution = Choice::new(
            HEIGHT_CHOICES
                .iter()
                .map(|h| {
                    let saved = match h {
                        _ if *h == encoding::DEFAULT_MAX_HEIGHT => String::new(),
                        None => "source".to_string(),
                        Some(h) => h.to_string(),
                    };
                    (saved, h.map_or("Source".to_string(), |h| format!("{h}p")))
                })
                .collect(),
            &values.resolution,
            |a, b| encoding::parse_height(a) == encoding::parse_height(b),
        );
        let fps = Choice::new(
            FPS_CHOICES.iter().map(|f| (f.map_or(String::new(), |f| f.to_string()), f.map_or("Source".to_string(), |f| f.to_string()))).collect(),
            &values.fps,
            |a, b| encoding::parse_fps(a) == encoding::parse_fps(b),
        );
        let mut menu = Self {
            rows: [format, Choice::new(Vec::new(), "", |_, _| false), speed, keyframes, resolution, fps],
            context,
            focus: Row::Format,
            caret: Caret::new(),
        };
        menu.rows[Row::Encoder.index()] = menu.encoder_choice(&values.encoder);
        menu
    }

    fn format(&self) -> Format {
        Format::parse(&self.rows[Row::Format.index()].value()).unwrap_or_default()
    }

    /// The encoder options for the chosen format: Auto, then this ffmpeg's
    /// encoders for its codec.
    fn encoder_choice(&self, saved: &str) -> Choice {
        let codec = self.format().codec().unwrap_or(VideoCodec::H264);
        let mut options = vec![(String::new(), "Auto".to_string())];
        options.extend(
            encoding::ENCODERS
                .iter()
                .filter(|e| e.codec == codec && self.context.encoders.contains(&e.name))
                .map(|e| (e.name.to_string(), e.label.to_string())),
        );
        let saved = if saved == "auto" { "" } else { saved };
        Choice::new(options, saved, |a, b| a == b)
    }

    /// Rows that apply: copying the file's video, only the format does.
    fn enabled(&self, row: Row) -> bool {
        row == Row::Format || self.format() != Format::Copy
    }

    fn changed(&mut self, row: Row) -> Action {
        if row == Row::Format {
            // Another codec's encoders: back to Auto.
            self.rows[Row::Encoder.index()] = self.encoder_choice("");
        }
        self.caret.touch();
        Action::Redraw
    }

    pub(super) fn submit(&self) -> EncodingValues {
        let value = |row: Row| self.rows[row.index()].value();
        EncodingValues {
            format: value(Row::Format),
            encoder: value(Row::Encoder),
            speed: value(Row::Speed),
            keyframes: value(Row::Keyframes),
            resolution: value(Row::Resolution),
            fps: value(Row::Fps),
        }
    }

    /// The line under a row.
    fn helper(&self, row: Row) -> (String, Color) {
        let o = &self.context.overrides;
        let overridden = match row {
            Row::Format => &o.format,
            Row::Encoder => &o.encoder,
            Row::Speed => &o.speed,
            Row::Keyframes => &o.keyframes,
            Row::Resolution => &o.resolution,
            Row::Fps => &o.fps,
        };
        if !overridden.is_empty() {
            return (format!("Overridden by --script-opts: {overridden}"), WARNING);
        }
        let faint = |s: &str| (s.to_string(), TEXT_FAINT);
        if !self.enabled(row) {
            return faint("Only when encoding.");
        }
        let format = self.format();
        let chosen = |row: Row| self.rows[row.index()].value();
        match row {
            Row::Format => faint(match format {
                Format::Copy => "No encoding, best quality. Viewers start only at the file's keyframes (can be seconds).",
                Format::Encode(VideoCodec::H264) => "Plays for every viewer, whatever version of mpvlink they have.",
                Format::Encode(VideoCodec::H265) => "Better picture for the bitrate. Viewers need this version of mpvlink.",
                Format::Encode(VideoCodec::Av1) => "Best picture for the bitrate, most work. Viewers need this version of mpvlink.",
            }),
            Row::Encoder => {
                let codec = format.codec().unwrap_or_default();
                let options = &self.rows[Row::Encoder.index()].options;
                if options.len() == 1 {
                    (format!("This ffmpeg has no {} encoder: H.264 is streamed instead.", codec.name()), WARNING)
                } else if chosen(Row::Encoder).is_empty() {
                    faint("The best one this ffmpeg has (hardware first).")
                } else {
                    faint(&format!("ffmpeg's {}; if it won't start, the next one is used.", chosen(Row::Encoder)))
                }
            }
            Row::Speed => faint(match Speed::parse(&chosen(Row::Speed)).unwrap_or_default() {
                Speed::Faster => "Least work for your computer; the picture suffers a little.",
                Speed::Balanced => "A good picture without much work.",
                Speed::Quality => "A better picture; if your computer can't keep up, the stream stutters.",
            }),
            Row::Keyframes => faint("Where viewers start and recover from lost packets. Longer: better picture."),
            Row::Resolution => faint("Bigger videos are scaled down to this (the bitrate goes to fewer pixels)."),
            Row::Fps => faint(if chosen(Row::Fps).is_empty() {
                "At the file's own frame rate."
            } else {
                "Faster videos drop frames to this (fewer frames, more bits each)."
            }),
        }
    }
}

impl Group for EncodingGroup {
    fn len(&self) -> usize {
        Row::ALL.len()
    }

    /// Copying the file's video, only the format applies.
    fn focusable(&self, i: usize) -> bool {
        self.enabled(Row::ALL[i])
    }

    fn focused(&self) -> usize {
        self.focus.index()
    }

    fn set_focus(&mut self, i: usize) {
        self.focus = Row::ALL[i];
    }

    fn insert(&mut self, text: &str) -> Action {
        if text == " " { self.arrow(1) } else { Action::None }
    }

    fn backspace(&mut self) -> Action {
        Action::None
    }

    fn clear(&mut self) -> Action {
        Action::None
    }

    /// Left/Right arrows: change the focused choice.
    fn arrow(&mut self, by: isize) -> Action {
        let row = self.focus;
        if self.rows[row.index()].step(by) { self.changed(row) } else { Action::None }
    }

    /// The focused row back to its default.
    fn use_default(&mut self) -> Action {
        let row = self.focus;
        let choice = &mut self.rows[row.index()];
        let default = choice.options.iter().position(|(saved, _)| saved.is_empty());
        match default {
            Some(i) if choice.pick(i) => self.changed(row),
            _ => Action::None,
        }
    }

    /// Focus the row and pick the option clicked.
    fn click_field(&mut self, i: usize, pos: (f64, f64), rect: Rect) -> Action {
        let row = Row::ALL[i];
        if !self.enabled(row) {
            return Action::None;
        }
        self.focus = row;
        let choice = &mut self.rows[i];
        match segments(rect, choice.options.len()).iter().position(|s| s.contains(pos)) {
            Some(p) if choice.pick(p) => self.changed(row),
            _ => Action::Redraw,
        }
    }

    fn caret(&self) -> &Caret {
        &self.caret
    }

    fn draw(&self, ass: &mut Ass, i: usize, rect: Rect, active: bool) {
        let row = Row::ALL[i];
        let choice = &self.rows[i];
        let labels: Vec<&str> = choice.options.iter().map(|(_, label)| label.as_str()).collect();
        let focused = active && self.focus == row;
        draw_row(ass, rect, row.label(), &labels, choice.chosen, focused, self.enabled(row), self.helper(row));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a row's box is drawn (the page decides; any place will do).
    const BOX: Rect = Rect::new(40.0, 100.0, 496.0, 50.0);

    fn context() -> EncodingContext {
        EncodingContext { encoders: vec!["h264_videotoolbox", "libx264", "libx265", "libsvtav1"], ..Default::default() }
    }

    fn labels(g: &EncodingGroup, row: Row) -> Vec<&str> {
        g.rows[row.index()].options.iter().map(|(_, l)| l.as_str()).collect()
    }

    fn pick(g: &mut EncodingGroup, row: Row, option: usize) -> Action {
        let n = g.rows[row.index()].options.len();
        g.click_field(row.index(), segments(BOX, n)[option].center(), BOX)
    }

    fn drawn(g: &EncodingGroup, row: Row) -> String {
        let mut ass = Ass::new();
        g.draw(&mut ass, row.index(), BOX, true);
        ass.finish()
    }

    #[test]
    fn defaults_save_as_defaults() {
        let g = EncodingGroup::new(&EncodingValues::default(), context());
        assert_eq!(g.submit(), EncodingValues::default());
        assert_eq!(g.rows[Row::Format.index()].chosen, Some(1), "H.264");
        assert_eq!(g.rows[Row::Resolution.index()].chosen, Some(2), "1080p");
        assert_eq!(labels(&g, Row::Encoder), ["Auto", "VideoToolbox", "x264"]);
    }

    #[test]
    fn picking_a_format_offers_its_encoders() {
        let mut g = EncodingGroup::new(&EncodingValues { encoder: "libx264".into(), ..Default::default() }, context());
        // AV1: its encoders, Auto chosen.
        assert_eq!(pick(&mut g, Row::Format, 3), Action::Redraw);
        assert_eq!(labels(&g, Row::Encoder), ["Auto", "SVT-AV1"]);
        g.set_focus(Row::Encoder.index());
        g.arrow(1);
        let values = g.submit();
        assert_eq!((values.format.as_str(), values.encoder.as_str()), ("av1", "libsvtav1"));
    }

    #[test]
    fn copying_leaves_only_the_format() {
        let mut g = EncodingGroup::new(&EncodingValues { fps: "30".into(), ..Default::default() }, context());
        g.arrow(-1); // H.264 -> As the file
        assert_eq!(g.format(), Format::Copy);
        assert!((1..Row::ALL.len()).all(|i| !g.focusable(i)), "nothing else to focus");
        assert_eq!(pick(&mut g, Row::Fps, 0), Action::None, "dimmed rows don't change");
        let values = g.submit();
        assert_eq!((values.format.as_str(), values.fps.as_str()), ("copy", "30"), "the rest is kept");
        assert!(drawn(&g, Row::Fps).contains("Only when encoding."));
    }

    #[test]
    fn rows_change_with_keys_and_use_default() {
        let mut g = EncodingGroup::new(&EncodingValues::default(), context());
        g.set_focus(Row::Speed.index());
        g.arrow(1);
        g.set_focus(Row::Keyframes.index());
        g.insert(" "); // 1 s -> 2 s
        g.set_focus(Row::Resolution.index());
        g.arrow(1); // 1080p -> 720p
        g.set_focus(Row::Fps.index());
        g.arrow(-1); // Source -> 24
        assert_eq!(
            g.submit(),
            EncodingValues { speed: "quality".into(), keyframes: "2".into(), resolution: "720".into(), fps: "24".into(), ..Default::default() }
        );
        g.use_default(); // fps back to Source
        assert_eq!(g.submit().fps, "");
    }

    #[test]
    fn values_not_offered_are_kept() {
        let g = EncodingGroup::new(&EncodingValues { keyframes: "3".into(), ..Default::default() }, context());
        assert_eq!(g.rows[Row::Keyframes.index()].chosen, None);
        assert_eq!(g.submit().keyframes, "3");
    }

    #[test]
    fn shows_overrides_and_missing_encoders() {
        let context = EncodingContext {
            encoders: vec!["libx264"],
            overrides: EncodingValues { resolution: "720".into(), ..Default::default() },
        };
        let mut g = EncodingGroup::new(&EncodingValues { format: "h265".into(), ..Default::default() }, context);
        assert!(drawn(&g, Row::Resolution).contains("Overridden by --script-opts: 720"));
        assert!(drawn(&g, Row::Encoder).contains("This ffmpeg has no H.265 encoder"));
        g.arrow(1);
        assert!(drawn(&g, Row::Format).contains("Best picture for the bitrate"));
    }
}
