//! General settings, a group of the settings page: the signaling server
//! address, the ffmpeg used for streaming your own videos, and the AniList
//! sign-in for list tracking.

use super::{Action, Caret, FieldView, Group, MONO_FONT, PASTE_HINT, TEXT, TEXT_FAINT, WARNING, draw_field};
use crate::ass::{Ass, Color, Rect, TextStyle};
use mpvlink_proto::validate_server_url;

/// Long enough for any sensible URL or path.
pub const MAX_VALUE_CHARS: usize = 256;
/// AniList's codes (access tokens) run to about a thousand characters.
const MAX_TOKEN_CHARS: usize = 4096;

/// How many characters of a value fit in a field at the font size used.
const VISIBLE_CHARS: usize = 36;

/// The page's text fields, in Tab order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsField {
    Server,
    Ffmpeg,
    /// The code (access token) AniList gives after approving mpvlink.
    AniList,
}

impl SettingsField {
    const ALL: [SettingsField; 3] = [SettingsField::Server, SettingsField::Ffmpeg, SettingsField::AniList];

    fn index(self) -> usize {
        self as usize
    }
}

/// Saved values ("" = the default) as the page opens with them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsValues {
    pub server: String,
    pub ffmpeg: String,
    /// The AniList code ("" = not signed in).
    pub anilist: String,
}

/// What the page shows besides the values themselves.
#[derive(Clone, Debug)]
pub struct SettingsContext {
    /// Values from --script-opts, which take precedence over saved ones.
    pub server_override: Option<String>,
    pub ffmpeg_override: Option<String>,
    /// The ffmpeg the current setting finds, or why none was found.
    pub ffmpeg_found: Result<String, String>,
    /// No server is set yet, and joining a room needs one.
    pub server_required: bool,
    /// Who's signed in to AniList, if anyone.
    pub anilist_user: Option<String>,
    /// mpvlink has an AniList client id (without one, there's no code to get).
    pub anilist_ready: bool,
}

impl Default for SettingsContext {
    fn default() -> Self {
        Self {
            server_override: None,
            ffmpeg_override: None,
            ffmpeg_found: Err("No ffmpeg found.".into()),
            server_required: false,
            anilist_user: None,
            anilist_ready: true,
        }
    }
}

pub struct GeneralGroup {
    values: [String; 3],
    /// The code saved when the page opened (to tell a new one apart).
    saved_anilist: String,
    context: SettingsContext,
    focus: SettingsField,
    /// A validation error and the field it belongs to.
    error: Option<(SettingsField, String)>,
    caret: Caret,
}

impl GeneralGroup {
    pub fn new(values: &SettingsValues, context: SettingsContext) -> Self {
        let mut menu = Self {
            values: Default::default(),
            saved_anilist: values.anilist.clone(),
            context,
            focus: SettingsField::Server,
            error: None,
            caret: Caret::new(),
        };
        menu.insert_into(SettingsField::Server, &values.server);
        menu.insert_into(SettingsField::Ffmpeg, &values.ffmpeg);
        menu.insert_into(SettingsField::AniList, &values.anilist);
        menu
    }

    fn value(&self, f: SettingsField) -> &str {
        &self.values[f.index()]
    }

    /// Append text to a field. URLs have no spaces, so those are dropped from
    /// the server; paths may have them (C:\Program Files\...), so the ffmpeg
    /// field keeps them. Control characters never make it in. Returns whether
    /// anything was added.
    fn insert_into(&mut self, f: SettingsField, text: &str) -> bool {
        let value = &mut self.values[f.index()];
        let before = value.len();
        let max = if f == SettingsField::AniList { MAX_TOKEN_CHARS } else { MAX_VALUE_CHARS };
        let room = max.saturating_sub(value.chars().count());
        let keep = |c: &char| !c.is_control() && (f == SettingsField::Ffmpeg || !c.is_whitespace());
        value.extend(text.chars().filter(keep).take(room));
        value.len() != before
    }

    fn edited(&mut self) -> Action {
        if self.error.as_ref().is_some_and(|(f, _)| *f == self.focus) {
            self.error = None;
        }
        self.caret.touch();
        Action::Redraw
    }

    /// Show a problem with a field (found by the plugin, e.g. an ffmpeg that
    /// doesn't run) and put the cursor there.
    pub(super) fn reject(&mut self, f: SettingsField, message: String) {
        self.error = Some((f, message));
        self.focus = f;
        self.caret.touch();
    }

    /// Save if the values look valid. Empty means the default.
    pub(super) fn submit(&mut self) -> Result<SettingsValues, ()> {
        let server = self.value(SettingsField::Server).trim().to_string();
        if !server.is_empty()
            && let Err(problem) = validate_server_url(&server)
        {
            self.reject(SettingsField::Server, problem);
            return Err(());
        }
        // Windows' "Copy as path" adds quotes; they're not part of the path.
        let ffmpeg = self.value(SettingsField::Ffmpeg).trim().trim_matches('"').trim().to_string();
        let anilist = self.value(SettingsField::AniList).trim().to_string();
        Ok(SettingsValues { server, ffmpeg, anilist })
    }

    fn error_for(&self, f: SettingsField) -> Option<&str> {
        self.error.as_ref().filter(|(ef, _)| *ef == f).map(|(_, m)| m.as_str())
    }
}

impl Group for GeneralGroup {
    fn len(&self) -> usize {
        SettingsField::ALL.len()
    }

    fn focusable(&self, _: usize) -> bool {
        true
    }

    fn focused(&self) -> usize {
        self.focus.index()
    }

    fn set_focus(&mut self, i: usize) {
        self.focus = SettingsField::ALL[i];
        self.caret.touch();
    }

    fn insert(&mut self, text: &str) -> Action {
        if self.insert_into(self.focus, text) { self.edited() } else { Action::None }
    }

    fn backspace(&mut self) -> Action {
        if self.values[self.focus.index()].pop().is_none() {
            return Action::None;
        }
        self.edited()
    }

    fn clear(&mut self) -> Action {
        if self.value(self.focus).is_empty() {
            return Action::None;
        }
        self.values[self.focus.index()].clear();
        self.edited()
    }

    fn arrow(&mut self, _: isize) -> Action {
        Action::None
    }

    /// "Use default" (or "Sign out"): clear the focused field. On an empty
    /// AniList field, "Get code" (opens AniList's page).
    fn use_default(&mut self) -> Action {
        if self.focus == SettingsField::AniList && self.value(SettingsField::AniList).is_empty() {
            return if self.context.anilist_ready { Action::OpenAniList } else { Action::None };
        }
        self.values[self.focus.index()].clear();
        self.edited()
    }

    fn left_button(&self) -> (&'static str, bool) {
        let empty = self.value(SettingsField::AniList).is_empty();
        match (self.focus == SettingsField::AniList, empty) {
            (true, true) => ("Get code", self.context.anilist_ready),
            (true, false) => ("Sign out", true),
            _ => ("Use default", true),
        }
    }

    fn click_field(&mut self, i: usize, _: (f64, f64), _: Rect) -> Action {
        self.set_focus(i);
        Action::Redraw
    }

    fn caret(&self) -> &Caret {
        &self.caret
    }

    fn draw(&self, ass: &mut Ass, i: usize, rect: Rect, active: bool) {
        let mono = || TextStyle { align: 4, size: 20.0, color: TEXT, font: Some(MONO_FONT), ..Default::default() };
        let f = SettingsField::ALL[i];
        let focused = active && self.focus == f;
        let (error, caret_visible) = (self.error_for(f), focused && self.caret.visible());
        fn view<'a>(
            (label, value, placeholder): (&'a str, &'a str, &'a str),
            helper: &'a str,
            helper_color: Color,
            error: Option<&'a str>,
            (focused, caret_visible): (bool, bool),
            style: TextStyle<'a>,
        ) -> FieldView<'a> {
            FieldView {
                label,
                value,
                placeholder,
                helper,
                helper_color,
                error,
                focused,
                caret_visible,
                style,
                max_visible_chars: Some(VISIBLE_CHARS),
            }
        }
        let field = |label: &'static str, value, placeholder, helper, color| {
            view((label, value, placeholder), helper, color, error, (focused, caret_visible), mono())
        };
        match f {
            SettingsField::Server => {
                let placeholder = if self.context.server_required {
                    "e.g. wss://signal.example.com".to_string()
                } else {
                    format!("{} (this computer)", crate::DEFAULT_SERVER)
                };
                let (helper, color) = match &self.context.server_override {
                    Some(url) => (format!("Overridden by --script-opts: {url}"), WARNING),
                    // Saving with nothing typed leaves it unset.
                    None if self.context.server_required && self.value(f).trim().is_empty() => {
                        (format!("Needed to join or create rooms: ask whoever runs yours · {PASTE_HINT}"), WARNING)
                    }
                    None => (format!("e.g. wss://signal.example.com · {PASTE_HINT}"), TEXT_FAINT),
                };
                draw_field(ass, rect, &field("SIGNALING SERVER", self.value(f), &placeholder, &helper, color));
            }
            SettingsField::Ffmpeg => {
                let (helper, color) = match (&self.context.ffmpeg_override, &self.context.ffmpeg_found) {
                    (Some(path), _) => (format!("Overridden by --script-opts: {path}"), WARNING),
                    (None, Ok(path)) => (format!("Using {path}"), TEXT_FAINT),
                    (None, Err(problem)) => (format!("{problem} Streaming needs ffmpeg."), WARNING),
                };
                let view = field("FFMPEG (FOR STREAMING YOUR VIDEOS)", self.value(f), "Find it automatically", &helper, color);
                draw_field(ass, rect, &view);
            }
            SettingsField::AniList => {
                let token = self.value(f);
                // The code itself is a password of sorts: show only its end.
                let shown = match token.chars().count() {
                    0 => String::new(),
                    n => format!("{} {}", "•".repeat(12), token.chars().skip(n.saturating_sub(6)).collect::<String>()),
                };
                let (helper, color) = match (&self.context.anilist_user, token.is_empty()) {
                    (Some(user), false) if token == self.saved_anilist => {
                        (format!("Signed in as {user} · episodes you watch are added to your list"), TEXT_FAINT)
                    }
                    _ if !self.context.anilist_ready => {
                        ("Not available in this build (it has no AniList client id).".to_string(), WARNING)
                    }
                    (_, false) => ("Save to sign in with this code".to_string(), TEXT_FAINT),
                    (_, true) => (format!("Get code (below), approve mpvlink on AniList, then paste the code · {PASTE_HINT}"), TEXT_FAINT),
                };
                draw_field(ass, rect, &field("ANILIST (KEEPS YOUR LIST UP TO DATE)", &shown, "Not signed in", &helper, color));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a row's box is drawn (the page decides; any place will do).
    const BOX: Rect = Rect::new(40.0, 100.0, 496.0, 50.0);

    fn group(server: &str, ffmpeg: &str) -> GeneralGroup {
        let context = SettingsContext { ffmpeg_found: Ok("/usr/bin/ffmpeg".into()), ..Default::default() };
        GeneralGroup::new(&SettingsValues { server: server.into(), ffmpeg: ffmpeg.into(), ..Default::default() }, context)
    }

    fn saved(server: &str, ffmpeg: &str) -> Result<SettingsValues, ()> {
        Ok(SettingsValues { server: server.into(), ffmpeg: ffmpeg.into(), ..Default::default() })
    }

    fn drawn(g: &GeneralGroup, f: SettingsField) -> String {
        let mut ass = Ass::new();
        g.draw(&mut ass, f.index(), BOX, true);
        ass.finish()
    }

    #[test]
    fn anilist_code_get_paste_and_sign_out() {
        let mut g = group("", "");
        g.set_focus(SettingsField::AniList.index());
        assert_eq!(g.left_button(), ("Get code", true));
        assert_eq!(g.use_default(), Action::OpenAniList);
        g.insert("abc.def-ghi_123456");
        let ass = drawn(&g, SettingsField::AniList);
        assert!(!ass.contains("abc.def"), "the code is masked");
        assert!(ass.contains("123456"));
        assert_eq!(g.submit().unwrap().anilist, "abc.def-ghi_123456");
        assert_eq!(g.left_button().0, "Sign out");
        assert_eq!(g.use_default(), Action::Redraw, "Sign out clears it");
        assert!(g.value(SettingsField::AniList).is_empty());
    }

    #[test]
    fn saves_valid_urls_and_rejects_bad_ones() {
        let mut g = group("", "");
        g.insert("signal.example.com");
        assert_eq!(g.submit(), Err(()));
        assert!(g.error_for(SettingsField::Server).is_some());
        g.clear();
        assert!(g.error.is_none(), "editing clears the error");
        g.insert(" wss://signal.example.com \n");
        assert_eq!(g.value(SettingsField::Server), "wss://signal.example.com", "spaces are dropped");
        assert_eq!(g.submit(), saved("wss://signal.example.com", ""));
    }

    #[test]
    fn ffmpeg_paths_keep_spaces_and_lose_quotes() {
        let mut g = group("", "");
        g.set_focus(SettingsField::Ffmpeg.index());
        g.insert(r#""C:\Program Files\ffmpeg\bin\ffmpeg.exe""#);
        assert_eq!(g.submit(), saved("", r"C:\Program Files\ffmpeg\bin\ffmpeg.exe"));
    }

    #[test]
    fn clicks_move_focus_and_use_default_clears_the_focused_field() {
        let mut g = group("wss://old.example", "/opt/ffmpeg");
        assert_eq!(g.click_field(1, BOX.center(), BOX), Action::Redraw);
        assert_eq!(g.focus, SettingsField::Ffmpeg);
        assert_eq!(g.use_default(), Action::Redraw);
        assert_eq!(g.submit(), saved("wss://old.example", ""), "only the ffmpeg field was cleared");
    }

    #[test]
    fn plugin_can_reject_a_value() {
        let mut g = group("", "/nope");
        g.reject(SettingsField::Ffmpeg, "Couldn't run it.".into());
        assert_eq!(g.focus, SettingsField::Ffmpeg);
        assert!(drawn(&g, SettingsField::Ffmpeg).contains("Couldn't run it."));
    }

    #[test]
    fn long_values_are_capped_and_rendered_from_the_end() {
        let mut g = group("", "");
        g.insert(&format!("wss://{}.example.com", "a".repeat(400)));
        assert_eq!(g.value(SettingsField::Server).chars().count(), MAX_VALUE_CHARS);
        g.backspace();
        g.insert("Z");
        let ass = drawn(&g, SettingsField::Server);
        assert!(ass.contains("…"), "elided");
        assert!(ass.contains("aZ"), "the end (where you type) stays visible");
    }

    #[test]
    fn shows_overrides_and_what_was_found() {
        let context = SettingsContext {
            server_override: Some("wss://cli.example".into()),
            ffmpeg_found: Err("No ffmpeg found.".into()),
            ..Default::default()
        };
        let g = GeneralGroup::new(&SettingsValues::default(), context);
        assert!(drawn(&g, SettingsField::Server).contains("Overridden by --script-opts: wss://cli.example"));
        assert!(drawn(&g, SettingsField::Ffmpeg).contains("No ffmpeg found. Streaming needs ffmpeg."));
        assert!(drawn(&group("", ""), SettingsField::Ffmpeg).contains("Using /usr/bin/ffmpeg"));
    }

    #[test]
    fn says_when_a_server_is_needed() {
        let context = SettingsContext { server_required: true, ..Default::default() };
        let mut g = GeneralGroup::new(&SettingsValues::default(), context);
        assert!(drawn(&g, SettingsField::Server).contains("Needed to join or create rooms"));
        g.insert("wss://signal.example.com");
        assert!(!drawn(&g, SettingsField::Server).contains("Needed to join"), "not once one is typed");
    }
}
