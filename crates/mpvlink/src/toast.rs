//! The toast: a short message at the top middle, in the menu's style, for
//! what just happened ("Copied to clipboard", AniList updates, settings
//! saved...). Drawn above everything else of ours, and hidden again by the
//! plugin when its time is up.
//!
//! Pure drawing (no mpv calls).

use crate::ass::{Ass, Rect, TextStyle, escape, text_width};
use crate::menu::{ACCENT, PANEL, PANEL_EDGE, SHADOW, TEXT};

/// The same canvas as the panels: 720 high, so it scales with the window.
const RES_Y: f64 = 720.0;
const TOP: f64 = 20.0;
const TEXT_SIZE: f64 = 17.0;
const LINE_H: f64 = 24.0;
const PAD_X: f64 = 20.0;
const PAD_Y: f64 = 12.0;
/// The accent stripe down the left side.
const STRIPE_W: f64 = 4.0;
/// The widest a toast gets (longer lines wrap), and the narrowest.
const MAX_W: f64 = 620.0;
const MIN_W: f64 = 160.0;

pub struct Overlay {
    pub data: String,
    pub res_x: u32,
    pub res_y: u32,
}

/// Draw `text` (lines split at `\n`) for an OSD of `osd_w` x `osd_h` real pixels.
pub fn render(text: &str, osd_w: f64, osd_h: f64) -> Overlay {
    let (osd_w, osd_h) = if osd_w > 0.0 && osd_h > 0.0 { (osd_w, osd_h) } else { (1280.0, 720.0) };
    let res_x = (RES_Y * osd_w / osd_h).round();
    // Not wider than the window, with a margin.
    let max_text = (MAX_W.min(res_x - 32.0) - 2.0 * PAD_X - STRIPE_W).max(80.0);
    let lines: Vec<String> = text.lines().flat_map(|line| wrap(line, max_text)).collect();
    let widest = lines.iter().map(|l| text_width(l, TEXT_SIZE)).fold(0.0, f64::max);
    let w = (widest + 2.0 * PAD_X + STRIPE_W).clamp(MIN_W, max_text + 2.0 * PAD_X + STRIPE_W);
    let h = lines.len().max(1) as f64 * LINE_H + 2.0 * PAD_Y;
    let frame = Rect::new(((res_x - w) / 2.0).round(), TOP, w, h);

    let mut ass = Ass::new();
    ass.rect(Rect { y: frame.y + 4.0, ..frame }.grow(2.0), 14.0, SHADOW, None, 10.0);
    ass.rect(frame, 12.0, PANEL, Some((1.0, PANEL_EDGE)), 0.0);
    // The stripe, inside the rounded corners' reach.
    ass.rect(Rect::new(frame.x + 10.0, frame.y + 10.0, STRIPE_W, h - 20.0), 2.0, ACCENT, None, 0.0);
    let x = frame.x + 10.0 + STRIPE_W + PAD_X - 6.0;
    let style = TextStyle { align: 4, size: TEXT_SIZE, color: TEXT, clip: Some(frame), ..Default::default() };
    for (i, line) in lines.iter().enumerate() {
        let y = frame.y + PAD_Y + (i as f64 + 0.5) * LINE_H;
        ass.text(x, y, &style, &escape(line));
    }
    Overlay { data: ass.finish(), res_x: res_x as u32, res_y: RES_Y as u32 }
}

/// `line` broken at spaces into lines no wider than `max` (a word longer
/// than that, like a URL, is broken where it has to be).
fn wrap(line: &str, max: f64) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for word in line.split(' ') {
        let candidate = if current.is_empty() { word.to_string() } else { format!("{current} {word}") };
        if text_width(&candidate, TEXT_SIZE) <= max {
            current = candidate;
            continue;
        }
        if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
        // On a line of its own, and still too wide: by the character.
        for c in word.chars() {
            let mut next = current.clone();
            next.push(c);
            if text_width(&next, TEXT_SIZE) > max && !current.is_empty() {
                out.push(std::mem::replace(&mut current, c.to_string()));
            } else {
                current = next;
            }
        }
    }
    out.push(current);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_messages_fit_on_a_line() {
        assert_eq!(wrap("Copied to clipboard", 400.0), ["Copied to clipboard"]);
        let out = render("Room code ABC123 copied to the clipboard", 1280.0, 720.0);
        assert_eq!((out.res_x, out.res_y), (1280, 720));
        assert!(out.data.contains("ABC123"));
    }

    #[test]
    fn long_lines_and_urls_wrap_within_the_width() {
        let url = format!("Open this in a browser: https://anilist.co/api/v2/oauth/authorize?client_id={}", "9".repeat(80));
        let lines = wrap(&url, 300.0);
        assert!(lines.len() > 2);
        assert!(lines.iter().all(|l| text_width(l, TEXT_SIZE) <= 300.0 + 1.0), "{lines:?}");
        assert_eq!(lines.concat().replace(' ', ""), url.replace(' ', ""), "nothing lost");
    }

    #[test]
    fn several_lines_make_a_taller_toast_centred_at_the_top() {
        let one = render("Saved", 1920.0, 1080.0);
        let three = render("Stream bitrate: source\nSmooth playback: off\nStatistics panel: on", 1920.0, 1080.0);
        assert!(three.data.matches("\\pos").count() == one.data.matches("\\pos").count() + 2);
        // Narrow windows: kept on screen.
        let narrow = render(&"word ".repeat(60), 400.0, 900.0);
        assert!(narrow.res_x < 400);
    }
}
