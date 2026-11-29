//! The "Encoding" page (opened from Advanced settings): how your stream's
//! video is made. Sent as the file has it, or encoded as H.264, H.265 or
//! AV1 by an encoder of your choice; speed or quality; how often keyframes
//! come; and the largest size and frame rate sent.

use super::advanced::segments;
use super::{
    ACCENT, Action, ButtonKind, Caret, FIELD, FIELD_EDGE, Hit, Layout, TEXT, TEXT_FAINT, TEXT_MUTED, WARNING, draw_button,
    draw_panel,
};
use crate::ass::{Ass, Color, Rect, TextStyle, escape};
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

pub struct EncodingMenu {
    rows: [Choice; 6],
    context: EncodingContext,
    focus: Row,
    hover: Hit,
    pub(super) caret: Caret,
}

fn seconds(s: f64) -> String {
    let n = format!("{s:.2}");
    n.trim_end_matches('0').trim_end_matches('.').to_string()
}

impl EncodingMenu {
    pub const FIELDS: usize = Row::ALL.len();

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
            hover: Hit::None,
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

    fn focus(&mut self, row: Row) -> Action {
        if row == self.focus || !self.enabled(row) {
            return Action::None;
        }
        self.focus = row;
        Action::Redraw
    }

    pub fn insert(&mut self, text: &str) -> Action {
        if text == " " { self.arrow(1) } else { Action::None }
    }

    pub fn backspace(&mut self) -> Action {
        Action::None
    }

    pub fn clear(&mut self) -> Action {
        Action::None
    }

    /// Left/Right arrows: change the focused choice.
    pub fn arrow(&mut self, by: isize) -> Action {
        let row = self.focus;
        if self.rows[row.index()].step(by) { self.changed(row) } else { Action::None }
    }

    fn focus_step(&mut self, by: usize) -> Action {
        let mut i = self.focus.index();
        for _ in 0..Row::ALL.len() {
            i = (i + by) % Row::ALL.len();
            if self.enabled(Row::ALL[i]) {
                return self.focus(Row::ALL[i]);
            }
        }
        Action::None
    }

    pub fn focus_next(&mut self) -> Action {
        self.focus_step(1)
    }

    pub fn focus_prev(&mut self) -> Action {
        self.focus_step(Row::ALL.len() - 1)
    }

    pub fn submit(&mut self) -> Action {
        let value = |row: Row| self.rows[row.index()].value();
        Action::SaveEncoding {
            values: EncodingValues {
                format: value(Row::Format),
                encoder: value(Row::Encoder),
                speed: value(Row::Speed),
                keyframes: value(Row::Keyframes),
                resolution: value(Row::Resolution),
                fps: value(Row::Fps),
            },
        }
    }

    pub fn click(&mut self, hit: Hit, pos: (f64, f64), l: &Layout) -> Action {
        match hit {
            Hit::Primary => self.submit(),
            Hit::Cancel => Action::CloseEncoding,
            // "Use default": the focused row back to its default.
            Hit::Left => {
                let row = self.focus;
                let choice = &mut self.rows[row.index()];
                let default = choice.options.iter().position(|(saved, _)| saved.is_empty());
                match default {
                    Some(i) if choice.pick(i) => self.changed(row),
                    _ => Action::None,
                }
            }
            Hit::Field(i) => {
                let Some(&row) = Row::ALL.get(i) else { return Action::None };
                if !self.enabled(row) {
                    return Action::None;
                }
                let focused = self.focus(row);
                let choice = &mut self.rows[i];
                let picked = segments(l.field(i), choice.options.len()).iter().position(|s| s.contains(pos));
                match picked {
                    Some(p) if choice.pick(p) => self.changed(row),
                    _ => focused,
                }
            }
            Hit::Header | Hit::None => Action::None,
        }
    }

    pub fn hover(&mut self, hit: Hit) -> Action {
        let hit = if matches!(hit, Hit::Primary | Hit::Cancel | Hit::Left) { hit } else { Hit::None };
        if hit == self.hover {
            return Action::None;
        }
        self.hover = hit;
        Action::Redraw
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

    pub fn render(&self, l: &Layout) -> String {
        let mut ass = Ass::new();
        draw_panel(&mut ass, l, "Encoding", "How your stream's video is made. Applies to your stream right away.");
        for row in Row::ALL {
            let choice = &self.rows[row.index()];
            let labels: Vec<&str> = choice.options.iter().map(|(_, label)| label.as_str()).collect();
            let enabled = self.enabled(row);
            draw_row(&mut ass, l.field(row.index()), row.label(), &labels, choice.chosen, self.focus == row, enabled, self.helper(row));
        }
        draw_button(&mut ass, l.left, "Use default", ButtonKind::Secondary { enabled: true }, self.hover == Hit::Left);
        draw_button(&mut ass, l.cancel, "Cancel", ButtonKind::Ghost, self.hover == Hit::Cancel);
        draw_button(&mut ass, l.primary, "Save", ButtonKind::Primary { enabled: true }, self.hover == Hit::Primary);
        ass.finish()
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout::new(1280.0, 720.0, EncodingMenu::FIELDS)
    }

    fn context() -> EncodingContext {
        EncodingContext { encoders: vec!["h264_videotoolbox", "libx264", "libx265", "libsvtav1"], ..Default::default() }
    }

    fn saved(values: EncodingValues) -> Action {
        Action::SaveEncoding { values }
    }

    #[test]
    fn defaults_save_as_defaults() {
        let mut m = EncodingMenu::new(&EncodingValues::default(), context());
        assert_eq!(m.submit(), saved(EncodingValues::default()));
        assert_eq!(m.rows[Row::Format.index()].chosen, Some(1), "H.264");
        assert_eq!(m.rows[Row::Resolution.index()].chosen, Some(2), "1080p");
        let labels: Vec<_> = m.rows[Row::Encoder.index()].options.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(labels, ["Auto", "VideoToolbox", "x264"]);
    }

    #[test]
    fn picking_a_format_offers_its_encoders() {
        let l = layout();
        let mut m = EncodingMenu::new(&EncodingValues { encoder: "libx264".into(), ..Default::default() }, context());
        // AV1: its encoders, Auto chosen.
        let pos = segments(l.field(0), 4)[3].center();
        assert_eq!(m.click(l.hit(pos), pos, &l), Action::Redraw);
        let labels: Vec<_> = m.rows[Row::Encoder.index()].options.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(labels, ["Auto", "SVT-AV1"]);
        m.focus_next();
        m.arrow(1);
        let Action::SaveEncoding { values } = m.submit() else { panic!() };
        assert_eq!((values.format.as_str(), values.encoder.as_str()), ("av1", "libsvtav1"));
    }

    #[test]
    fn copying_leaves_only_the_format() {
        let l = layout();
        let mut m = EncodingMenu::new(&EncodingValues { fps: "30".into(), ..Default::default() }, context());
        m.arrow(-1); // H.264 -> As the file
        assert_eq!(m.format(), Format::Copy);
        assert_eq!(m.focus_next(), Action::None, "nothing else to focus");
        let pos = segments(l.field(5), 4)[0].center();
        assert_eq!(m.click(l.hit(pos), pos, &l), Action::None, "dimmed rows don't change");
        let Action::SaveEncoding { values } = m.submit() else { panic!() };
        assert_eq!((values.format.as_str(), values.fps.as_str()), ("copy", "30"), "the rest is kept");
        assert!(m.render(&l).contains("Only when encoding."));
    }

    #[test]
    fn rows_change_with_keys_and_use_default() {
        let l = layout();
        let mut m = EncodingMenu::new(&EncodingValues::default(), context());
        m.focus_next();
        m.focus_next(); // speed
        m.arrow(1);
        m.focus_next(); // keyframes
        m.insert(" "); // 1 s -> 2 s
        m.focus_next(); // resolution
        m.arrow(1); // 1080p -> 720p
        m.focus_next(); // fps
        m.arrow(-1); // Source -> 24
        let Action::SaveEncoding { values } = m.submit() else { panic!() };
        assert_eq!(
            values,
            EncodingValues { speed: "quality".into(), keyframes: "2".into(), resolution: "720".into(), fps: "24".into(), ..Default::default() }
        );
        let pos = l.left.center();
        m.click(l.hit(pos), pos, &l); // fps back to Source
        let Action::SaveEncoding { values } = m.submit() else { panic!() };
        assert_eq!(values.fps, "");
        let pos = l.cancel.center();
        assert_eq!(m.click(l.hit(pos), pos, &l), Action::CloseEncoding);
    }

    #[test]
    fn values_not_offered_are_kept() {
        let mut m = EncodingMenu::new(&EncodingValues { keyframes: "3".into(), ..Default::default() }, context());
        assert_eq!(m.rows[Row::Keyframes.index()].chosen, None);
        let Action::SaveEncoding { values } = m.submit() else { panic!() };
        assert_eq!(values.keyframes, "3");
    }

    #[test]
    fn shows_overrides_and_missing_encoders() {
        let context = EncodingContext {
            encoders: vec!["libx264"],
            overrides: EncodingValues { resolution: "720".into(), ..Default::default() },
        };
        let mut m = EncodingMenu::new(&EncodingValues { format: "h265".into(), ..Default::default() }, context);
        let ass = m.render(&layout());
        assert!(ass.contains("Overridden by --script-opts: 720"));
        assert!(ass.contains("This ffmpeg has no H.265 encoder"));
        m.arrow(1);
        assert!(m.render(&layout()).contains("Best picture for the bitrate"));
    }
}
