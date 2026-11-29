//! How your stream's video is made: sent as the file has it, or encoded
//! (H.264, H.265 or AV1) by an encoder of your choice, at a speed/quality
//! trade-off, with keyframes this often, at most this big and this fast.
//!
//! Each setting is saved (and set in --script-opts) as text; empty means
//! the default.

use mpvlink_rtc::codec::VideoCodec;

/// What viewers get.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// The file's own video, as it is (when it's H.264, H.265 or AV1).
    Copy,
    /// Encoded as this.
    Encode(VideoCodec),
}

/// H.264: what every version of mpvlink plays.
impl Default for Format {
    fn default() -> Self {
        Self::Encode(VideoCodec::H264)
    }
}

impl Format {
    pub const CHOICES: [Format; 4] = [
        Format::Copy,
        Format::Encode(VideoCodec::H264),
        Format::Encode(VideoCodec::H265),
        Format::Encode(VideoCodec::Av1),
    ];

    /// `copy`, `h264`, `h265`, `av1`; "" is H.264.
    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" => Ok(Self::default()),
            "copy" | "source" | "file" | "raw" => Ok(Self::Copy),
            t => VideoCodec::from_id(t).map(Self::Encode).ok_or_else(|| format!("Unknown video format {t:?}: copy, h264, h265 or av1.")),
        }
    }

    /// As saved: the default is "".
    pub fn saved(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Encode(VideoCodec::H264) => "",
            Self::Encode(c) => c.id(),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Copy => "As the file",
            Self::Encode(c) => c.name(),
        }
    }

    /// The codec it's encoded in (None: copied).
    pub fn codec(self) -> Option<VideoCodec> {
        match self {
            Self::Copy => None,
            Self::Encode(c) => Some(c),
        }
    }
}

/// How much effort the encoder spends per frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Speed {
    Faster,
    #[default]
    Balanced,
    Quality,
}

impl Speed {
    pub const ALL: [Speed; 3] = [Speed::Faster, Speed::Balanced, Speed::Quality];

    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "balanced" => Ok(Self::Balanced),
            "fast" | "faster" | "speed" => Ok(Self::Faster),
            "quality" | "slow" => Ok(Self::Quality),
            t => Err(format!("Unknown encoder speed {t:?}: fast, balanced or quality.")),
        }
    }

    pub fn saved(self) -> &'static str {
        match self {
            Self::Faster => "fast",
            Self::Balanced => "",
            Self::Quality => "quality",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Faster => "Faster",
            Self::Balanced => "Balanced",
            Self::Quality => "Better quality",
        }
    }
}

/// Seconds between keyframes, offered.
pub const KEYFRAME_CHOICES: [f64; 4] = [0.5, 1.0, 2.0, 4.0];
pub const DEFAULT_KEYFRAME_SECS: f64 = 1.0;
/// Largest heights offered (None: the source's own).
pub const HEIGHT_CHOICES: [Option<u32>; 5] = [None, Some(1440), Some(1080), Some(720), Some(480)];
pub const DEFAULT_MAX_HEIGHT: Option<u32> = Some(1080);
/// Frame rate caps offered (None: the source's own).
pub const FPS_CHOICES: [Option<u32>; 4] = [None, Some(60), Some(30), Some(24)];

/// Everything about making the stream's video.
#[derive(Clone, Debug, PartialEq)]
pub struct Encoding {
    pub format: Format,
    /// An encoder to use first (ffmpeg's name); None: the best one found.
    pub encoder: Option<String>,
    pub speed: Speed,
    pub keyframe_secs: f64,
    pub max_height: Option<u32>,
    pub max_fps: Option<u32>,
}

impl Default for Encoding {
    fn default() -> Self {
        Self {
            format: Format::default(),
            encoder: None,
            speed: Speed::default(),
            keyframe_secs: DEFAULT_KEYFRAME_SECS,
            max_height: DEFAULT_MAX_HEIGHT,
            max_fps: None,
        }
    }
}

/// The settings as text (saved or from --script-opts).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EncodingValues {
    pub format: String,
    pub encoder: String,
    pub speed: String,
    pub keyframes: String,
    pub resolution: String,
    pub fps: String,
}

impl Encoding {
    /// From text; anything unreadable is the default (and reported).
    pub fn from_values(v: &EncodingValues) -> (Self, Vec<String>) {
        fn ok<T>(r: Result<T, String>, default: T, problems: &mut Vec<String>) -> T {
            r.unwrap_or_else(|e| {
                problems.push(e);
                default
            })
        }
        let mut p = Vec::new();
        let encoding = Self {
            format: ok(Format::parse(&v.format), Format::default(), &mut p),
            encoder: Some(v.encoder.trim().to_string()).filter(|e| !e.is_empty() && e != "auto"),
            speed: ok(Speed::parse(&v.speed), Speed::default(), &mut p),
            keyframe_secs: ok(parse_keyframes(&v.keyframes), DEFAULT_KEYFRAME_SECS, &mut p),
            max_height: ok(parse_height(&v.resolution), DEFAULT_MAX_HEIGHT, &mut p),
            max_fps: ok(parse_fps(&v.fps), None, &mut p),
        };
        (encoding, p)
    }

    /// The codec viewers will most likely get (copying: unknown until the
    /// file is looked at).
    pub fn expected_codec(&self) -> Option<VideoCodec> {
        self.format.codec()
    }

    /// The largest size sent, if limited.
    pub fn max_size(&self) -> Option<(f64, f64)> {
        self.max_height.map(|h| (width_for(h) as f64, f64::from(h)))
    }
}

/// `1`, `0.5s`: seconds, within reason.
pub fn parse_keyframes(text: &str) -> Result<f64, String> {
    let t = text.trim().trim_end_matches('s').trim();
    if t.is_empty() {
        return Ok(DEFAULT_KEYFRAME_SECS);
    }
    match t.parse::<f64>() {
        Ok(s) if (0.1..=10.0).contains(&s) => Ok(s),
        _ => Err(format!("Keyframe interval {text:?}: seconds from 0.1 to 10.")),
    }
}

/// `1080`, `1080p`, `source`.
pub fn parse_height(text: &str) -> Result<Option<u32>, String> {
    let t = text.trim().to_ascii_lowercase();
    match t.trim_end_matches('p') {
        "" => Ok(DEFAULT_MAX_HEIGHT),
        "source" | "none" | "no" => Ok(None),
        h => match h.parse::<u32>() {
            Ok(h) if (144..=4320).contains(&h) => Ok(Some(h)),
            _ => Err(format!("Resolution {text:?}: a height like 1080, or source.")),
        },
    }
}

/// `30`, `source`.
pub fn parse_fps(text: &str) -> Result<Option<u32>, String> {
    let t = text.trim().to_ascii_lowercase();
    match t.trim_end_matches("fps").trim() {
        "" | "source" | "none" | "no" => Ok(None),
        f => match f.parse::<u32>() {
            Ok(f) if (1..=240).contains(&f) => Ok(Some(f)),
            _ => Err(format!("Frame rate {text:?}: a number like 30, or source.")),
        },
    }
}

/// The width that goes with a 16:9 `height` (even).
fn width_for(height: u32) -> u32 {
    (height * 16 / 9).div_ceil(2) * 2
}

// ---- Encoders -------------------------------------------------------------------

/// An encoder ffmpeg may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Encoder {
    /// ffmpeg's name.
    pub name: &'static str,
    pub codec: VideoCodec,
    /// For people (short: it's a button).
    pub label: &'static str,
}

const fn enc(name: &'static str, codec: VideoCodec, label: &'static str) -> Encoder {
    Encoder { name, codec, label }
}

/// Encoders, best first for each codec: hardware ones are nearly free; any
/// this ffmpeg lacks, or that fail to start (no such GPU), are skipped.
pub const ENCODERS: &[Encoder] = &[
    enc("h264_videotoolbox", VideoCodec::H264, "VideoToolbox"),
    enc("h264_nvenc", VideoCodec::H264, "NVENC"),
    enc("h264_qsv", VideoCodec::H264, "Quick Sync"),
    enc("h264_amf", VideoCodec::H264, "AMF"),
    enc("libx264", VideoCodec::H264, "x264"),
    enc("libopenh264", VideoCodec::H264, "OpenH264"),
    enc("hevc_videotoolbox", VideoCodec::H265, "VideoToolbox"),
    enc("hevc_nvenc", VideoCodec::H265, "NVENC"),
    enc("hevc_qsv", VideoCodec::H265, "Quick Sync"),
    enc("hevc_amf", VideoCodec::H265, "AMF"),
    enc("libx265", VideoCodec::H265, "x265"),
    enc("av1_nvenc", VideoCodec::Av1, "NVENC"),
    enc("av1_qsv", VideoCodec::Av1, "Quick Sync"),
    enc("av1_amf", VideoCodec::Av1, "AMF"),
    enc("libsvtav1", VideoCodec::Av1, "SVT-AV1"),
];

pub fn encoder(name: &str) -> Option<&'static Encoder> {
    ENCODERS.iter().find(|e| e.name == name)
}

/// The order to try `available` encoders of `codec` in: `preferred` first.
pub fn candidates(available: &[&'static str], codec: VideoCodec, preferred: Option<&str>) -> Vec<&'static str> {
    let mut list: Vec<&'static str> =
        ENCODERS.iter().filter(|e| e.codec == codec && available.contains(&e.name)).map(|e| e.name).collect();
    if let Some(i) = preferred.and_then(|p| list.iter().position(|e| *e == p)) {
        let first = list.remove(i);
        list.insert(0, first);
    }
    list
}

/// ffmpeg's options for `encoder` at `kbps`, for low latency: no B-frames
/// (no reordering delay), and keyframes every `keyframe_secs` (where new
/// viewers can start, and where a viewer recovers after packet loss), and
/// only then.
pub fn encoder_args(encoder: &str, kbps: u32, speed: Speed, keyframe_secs: f64) -> Vec<String> {
    let rate = format!("{kbps}k");
    let buffer = format!("{}k", kbps / 2);
    let pick = |faster: &'static str, balanced: &'static str, quality: &'static str| match speed {
        Speed::Faster => faster,
        Speed::Balanced => balanced,
        Speed::Quality => quality,
    };
    let mut a: Vec<&str> = vec!["-c:v", encoder];
    match encoder {
        "h264_videotoolbox" | "hevc_videotoolbox" => {
            a.extend(["-realtime", "1", "-b:v", &rate]);
            match speed {
                Speed::Faster => a.extend(["-prio_speed", "1"]),
                Speed::Quality => a.extend(["-prio_speed", "0"]),
                Speed::Balanced => {}
            }
        }
        "h264_nvenc" | "hevc_nvenc" | "av1_nvenc" => {
            a.extend(["-preset", pick("p2", "p4", "p6"), "-tune", "ll", "-forced-idr", "1"]);
            a.extend(["-b:v", &rate, "-maxrate", &rate, "-bufsize", &buffer]);
        }
        "h264_qsv" | "hevc_qsv" => {
            a.extend(["-preset", pick("veryfast", "faster", "medium"), "-forced_idr", "1", "-b:v", &rate, "-maxrate", &rate]);
        }
        "av1_qsv" => a.extend(["-preset", pick("veryfast", "faster", "medium"), "-b:v", &rate, "-maxrate", &rate]),
        "h264_amf" | "hevc_amf" | "av1_amf" => {
            a.extend(["-usage", "lowlatency", "-quality", pick("speed", "balanced", "quality"), "-rc", "cbr", "-b:v", &rate]);
        }
        "libx264" => {
            a.extend(["-preset", pick("superfast", "veryfast", "fast"), "-tune", "zerolatency"]);
            a.extend(["-b:v", &rate, "-maxrate", &rate, "-bufsize", &buffer]);
        }
        "libx265" => {
            a.extend(["-preset", pick("ultrafast", "superfast", "veryfast"), "-tune", "zerolatency"]);
            a.extend(["-b:v", &rate, "-maxrate", &rate, "-bufsize", &buffer]);
            a.extend(["-x265-params", "log-level=error:repeat-headers=1"]);
        }
        // Low delay (no frames held back to look ahead), constant bitrate.
        "libsvtav1" => a.extend(["-preset", pick("12", "10", "8"), "-b:v", &rate, "-svtav1-params", "pred-struct=1:rc=2"]),
        _ => a.extend(["-b:v", &rate]),
    }
    let keyframes = format!("expr:gte(t,n_forced*{})", trim(keyframe_secs));
    a.extend(["-bf", "0", "-g", "600", "-force_key_frames", &keyframes]);
    a.into_iter().map(String::from).collect()
}

/// The video filter that sizes (and paces) frames for sending: at most
/// `max_height` tall (keeping the shape), at most `max_fps` (when the
/// source is faster: `source_fps`), 8-bit 4:2:0 (what every decoder plays).
pub fn video_filter(max_height: Option<u32>, max_fps: Option<u32>, source_fps: Option<f64>) -> String {
    let mut parts = Vec::new();
    // Only when the source is known to be faster (else it would add frames).
    if let (Some(cap), Some(fps)) = (max_fps, source_fps)
        && fps > f64::from(cap) + 0.5
    {
        parts.push(format!("fps={cap}"));
    }
    parts.push(match max_height {
        Some(h) => format!(
            "scale=w='min(iw,{})':h='min(ih,{h})':force_original_aspect_ratio=decrease:force_divisible_by=2",
            width_for(h)
        ),
        None => "scale=w='trunc(iw/2)*2':h='trunc(ih/2)*2'".to_string(),
    });
    parts.push("format=yuv420p".to_string());
    parts.join(",")
}

fn trim(n: f64) -> String {
    let s = format!("{n:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_settings() {
        let (e, problems) = Encoding::from_values(&EncodingValues::default());
        assert_eq!(e, Encoding::default());
        assert!(problems.is_empty());
        assert_eq!(e.max_size(), Some((1920.0, 1080.0)));

        let v = EncodingValues {
            format: "h265".into(),
            encoder: "libx265".into(),
            speed: "quality".into(),
            keyframes: "2".into(),
            resolution: "720p".into(),
            fps: "30".into(),
        };
        let (e, _) = Encoding::from_values(&v);
        assert_eq!(e.format, Format::Encode(VideoCodec::H265));
        assert_eq!((e.encoder.as_deref(), e.speed, e.keyframe_secs, e.max_height, e.max_fps), (Some("libx265"), Speed::Quality, 2.0, Some(720), Some(30)));
        assert_eq!(e.max_size(), Some((1280.0, 720.0)));

        let (e, problems) = Encoding::from_values(&EncodingValues { format: "vp8".into(), fps: "lots".into(), ..Default::default() });
        assert_eq!(e, Encoding::default());
        assert_eq!(problems.len(), 2);
        assert_eq!(Format::parse("copy"), Ok(Format::Copy));
        assert_eq!(Format::parse("h264"), Ok(Format::default()));
        for f in Format::CHOICES {
            assert_eq!(Format::parse(f.saved()), Ok(f));
        }
        assert_eq!(parse_height("source"), Ok(None));
        assert_eq!(width_for(480), 854);
    }

    #[test]
    fn tries_the_chosen_encoder_first() {
        let available = ["libx264", "h264_videotoolbox", "libx265", "libsvtav1"];
        assert_eq!(candidates(&available, VideoCodec::H264, None), ["h264_videotoolbox", "libx264"]);
        assert_eq!(candidates(&available, VideoCodec::H264, Some("libx264")), ["libx264", "h264_videotoolbox"]);
        assert_eq!(candidates(&available, VideoCodec::H264, Some("libx265")), ["h264_videotoolbox", "libx264"], "another codec's: ignored");
        assert_eq!(candidates(&available, VideoCodec::Av1, None), ["libsvtav1"]);
        assert!(candidates(&["libx264"], VideoCodec::H265, None).is_empty());
    }

    #[test]
    fn encoder_options() {
        let args = encoder_args("libsvtav1", 4000, Speed::Faster, 0.5).join(" ");
        assert!(args.contains("-preset 12"));
        assert!(args.contains("pred-struct=1"), "low delay");
        assert!(args.contains("n_forced*0.5"));
        let args = encoder_args("libx264", 6000, Speed::Balanced, 1.0).join(" ");
        assert!(args.contains("-preset veryfast -tune zerolatency -b:v 6000k -maxrate 6000k -bufsize 3000k"));
        assert!(args.contains("-bf 0") && args.contains("n_forced*1)"));
    }

    #[test]
    fn filters() {
        assert_eq!(
            video_filter(Some(1080), None, Some(23.976)),
            "scale=w='min(iw,1920)':h='min(ih,1080)':force_original_aspect_ratio=decrease:force_divisible_by=2,format=yuv420p"
        );
        assert!(video_filter(None, Some(30), Some(60.0)).starts_with("fps=30,scale=w='trunc"));
        assert!(!video_filter(None, Some(30), Some(29.97)).contains("fps="), "already within the cap");
        assert!(!video_filter(None, Some(30), None).contains("fps="), "unknown rate: left alone");
    }
}
