//! The user's local identity, saved between launches.
//!
//! Stored as `key=value` lines in `~~state/mpvlink/profile` (mpv's state
//! directory: ~/.config/mpv on macOS, ~/.local/state/mpv on Linux). Unknown
//! keys are ignored, so fields can be added later without breaking old files.

use std::fs;
use std::io;
use std::path::Path;

/// mpv path (expanded with `expand-path`) of the profile file.
pub const PROFILE_PATH: &str = "~~state/mpvlink/profile";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profile {
    pub display_name: String,
    /// Signaling server URL; empty means the default.
    pub server: String,
    /// ffmpeg executable for streaming; empty means find it automatically.
    pub ffmpeg: String,
    /// Stream bitrate as `6000`, `source` or `1.5x`; empty means the default.
    pub bitrate: String,
    /// Smoothing of watched streams: `off`, `auto` or ms; empty means auto.
    pub smoothing: String,
    /// `on` shows the statistics panel; empty means off.
    pub stats: String,
    /// `tracks`: viewers get the subtitle tracks to choose from; empty
    /// means they're drawn into the picture.
    pub viewer_subtitles: String,
    /// STUN server URL, `no` for none; empty means the default.
    pub stun: String,
    /// Where the menu was dragged to (`menu::Placement`); empty: centered.
    pub menu_position: String,
    /// How the stream's video is made (see `encoding`); empty: the default.
    pub video_format: String,
    pub encoder: String,
    pub encoder_speed: String,
    pub keyframes: String,
    pub max_resolution: String,
    pub max_fps: String,
}

impl Profile {
    /// Load the profile, or an empty one if the file is missing or unreadable.
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path).map(|text| Self::parse(&text)).unwrap_or_default()
    }

    /// Write the profile atomically (temp file + rename), creating the
    /// directory if needed, so a crash mid-write can't leave a torn file.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, self.serialize())?;
        fs::rename(&tmp, path)
    }

    fn parse(text: &str) -> Self {
        let mut profile = Self::default();
        for line in text.lines() {
            let line = line.trim_start();
            if line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim().to_string();
            match key.trim() {
                "name" => profile.display_name = value,
                "server" => profile.server = value,
                "ffmpeg" => profile.ffmpeg = value,
                "bitrate" => profile.bitrate = value,
                "smoothing" => profile.smoothing = value,
                "stats" => profile.stats = value,
                "viewer_subtitles" => profile.viewer_subtitles = value,
                "stun" => profile.stun = value,
                "menu_position" => profile.menu_position = value,
                "video_format" => profile.video_format = value,
                "encoder" => profile.encoder = value,
                "encoder_speed" => profile.encoder_speed = value,
                "keyframes" => profile.keyframes = value,
                "max_resolution" => profile.max_resolution = value,
                "max_fps" => profile.max_fps = value,
                _ => {}
            }
        }
        profile
    }

    fn serialize(&self) -> String {
        // Values never contain newlines (the menus filter them out), but strip
        // control characters anyway so one value can't inject extra keys.
        let clean = |v: &str| v.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string();
        let mut out = String::from("# mpvlink profile\n");
        for (key, value) in [
            ("name", &self.display_name),
            ("server", &self.server),
            ("ffmpeg", &self.ffmpeg),
            ("bitrate", &self.bitrate),
            ("smoothing", &self.smoothing),
            ("stats", &self.stats),
            ("viewer_subtitles", &self.viewer_subtitles),
            ("stun", &self.stun),
            ("menu_position", &self.menu_position),
            ("video_format", &self.video_format),
            ("encoder", &self.encoder),
            ("encoder_speed", &self.encoder_speed),
            ("keyframes", &self.keyframes),
            ("max_resolution", &self.max_resolution),
            ("max_fps", &self.max_fps),
        ] {
            let value = clean(value);
            if !value.is_empty() {
                out.push_str(&format!("{key}={value}\n"));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_text() {
        let p = Profile {
            display_name: "Zoë = the {cat}".into(),
            server: "wss://signal.example.com:8443/x?a=b".into(),
            ffmpeg: r"C:\Program Files\ffmpeg\bin\ffmpeg.exe".into(),
            bitrate: "1.5x".into(),
            smoothing: "off".into(),
            stats: "on".into(),
            viewer_subtitles: "tracks".into(),
            stun: "stun:stun.example.com:3478".into(),
            menu_position: "0.2500,1.0000".into(),
            video_format: "av1".into(),
            encoder: "libsvtav1".into(),
            encoder_speed: "quality".into(),
            keyframes: "2".into(),
            max_resolution: "720".into(),
            max_fps: "30".into(),
        };
        assert_eq!(Profile::parse(&p.serialize()), p);
        let no_server = Profile { display_name: "Ana".into(), ..Default::default() };
        assert!(!no_server.serialize().contains("server="), "default isn't written");
        assert!(!no_server.serialize().contains("ffmpeg="));
        assert_eq!(Profile::parse(&no_server.serialize()), no_server);
    }

    #[test]
    fn parse_ignores_comments_unknown_keys_and_junk() {
        let p = Profile::parse("# hi\nfuture_key=1\ngarbage\n  name =  Ana  \n");
        assert_eq!(p.display_name, "Ana");
        assert_eq!(Profile::parse(""), Profile::default());
    }

    #[test]
    fn serialize_strips_newlines() {
        let p = Profile { display_name: "Ana\nname=Evil".into(), ..Default::default() };
        assert_eq!(Profile::parse(&p.serialize()).display_name, "Ananame=Evil");
    }

    #[test]
    fn save_and_load_from_disk() {
        let dir = std::env::temp_dir().join(format!("mpvlink-test-{}", std::process::id()));
        let path = dir.join("nested/profile");
        assert_eq!(Profile::load(&path), Profile::default(), "missing file loads empty");

        let p = Profile { display_name: "Dana".into(), server: "wss://x.example".into(), ..Default::default() };
        p.save(&path).unwrap();
        assert_eq!(Profile::load(&path), p);
        assert!(!path.with_extension("tmp").exists());

        fs::remove_dir_all(&dir).unwrap();
    }
}
