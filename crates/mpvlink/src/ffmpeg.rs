//! Streaming a file: ffmpeg encodes its video (H.264, H.265 or AV1; see
//! [`crate::encoding`]) or passes it through as it is, and frames are sent
//! as mpv's own playback reaches them.
//!
//! mpv is the only clock. ffmpeg runs as fast as it can (its output pipe
//! fills up and makes it wait), each frame carries its position in the file,
//! and a frame goes out when mpv's `time-pos` gets there. So pausing, speed
//! changes and encoder delay are all handled by the same rule. Seeks restart
//! ffmpeg at the new position.

use crate::bitrate::{self, Bitrate, SourceVideo};
use crate::encoding::{self, Encoding, Format};
use crate::jitter::{SendMeter, SmoothClock};
use crate::mpegts::{Kind, TsDemuxer, TsFrame, opus_samples};
use crate::substyle::{AssHeader, SubStyle};
use mpvlink_rtc::codec::{HeaderCache, Position, VideoCodec};
use mpvlink_rtc::publish::Frame;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

/// mpv's playback position in seconds, or None while there isn't one.
pub type Clock = Arc<dyn Fn() -> Option<f64> + Send + Sync>;

/// Encoded frames ffmpeg can get ahead of playback by: in the pipe to us,
/// and waiting here to be sent (video and audio together).
const LOOKAHEAD_FRAMES: usize = 48;
const MAX_PENDING: usize = 96;
/// Video this late goes out in a burst (copied video after a seek starts at
/// the keyframe before it): it's stamped as the burst it is, so viewers'
/// smoothing doesn't take it for network delay.
const BURST_LATE: f64 = 0.05;
const BURST_GAP: f64 = 0.001;
/// A frame due this far after mpv's position means playback jumped back
/// (start over there); this far before it, ffmpeg is behind (skip ahead to
/// the next keyframe rather than sending a backlog).
const MAX_DRIFT: f64 = 1.5;
/// After a seek, restart unless the next frame is already this close.
const SEEK_TOLERANCE: f64 = 0.15;
/// How often to look at the clock while waiting.
const POLL: Duration = Duration::from_millis(10);
/// A frame this close to its time goes now, rather than after another
/// sleep (which may overshoot by more).
const DUE_EARLY: f64 = 0.001;
/// How often to read mpv's playback position.
const CLOCK_POLL: Duration = Duration::from_millis(4);
/// Audio goes out this much ahead of its place in playback: about what the
/// viewer buffers before playing it (video is shown as soon as it arrives),
/// so the two come out together.
const AUDIO_LEAD: f64 = 0.1;
/// Audio this late is dropped: sending it would only add delay on the other side.
const AUDIO_MAX_LATE: f64 = 0.25;

/// Where image subtitle lines usually are (fraction of the height from the
/// top): what `sub-scale` scales them about.
const IMAGE_SUB_ANCHOR: f64 = 0.9;

/// Image subtitles are read from this many seconds before the position, to
/// catch any already on screen there.
const SUBTITLE_LOOKBACK: f64 = 10.0;

/// Which audio to stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioChoice {
    /// None (audio is turned off in mpv).
    Off,
    /// This stream of the file (ffmpeg's index).
    Stream(i64),
    /// The file's first audio stream, if it has one.
    First,
}

/// A subtitle track to draw into the video.
#[derive(Clone, Debug, PartialEq)]
pub enum BurnIn {
    /// Bitmaps (Blu-ray PGS, DVD), laid over the picture.
    Image {
        /// The file they're in, if not the one being streamed.
        file: Option<String>,
        /// ffmpeg's stream index in that file.
        stream: i64,
        /// mpv's `sub-delay`, in seconds.
        delay: f64,
        style: SubStyle,
    },
    /// Text (ASS, SRT, WebVTT…), rendered with libass like mpv does,
    /// including fonts attached to the file.
    Text {
        /// The file they're in, if not the one being streamed.
        file: Option<String>,
        /// Which of that file's subtitle streams (0 = the first).
        index: usize,
        /// Seconds to add to a playback position to get subtitle time: the
        /// file's start time, minus mpv's `sub-delay`.
        shift: f64,
        /// ASS (styled by the file) rather than plain text (styled by mpv).
        ass: bool,
        /// The video's width / height, for plain text's canvas.
        aspect: f64,
        style: SubStyle,
    },
}

pub struct StreamSource {
    /// Absolute file path, or an http(s) URL.
    pub path: String,
    pub title: String,
    /// The file's video stream to send (ffmpeg's index), else the first.
    pub video_stream: Option<i64>,
    pub audio: AudioChoice,
    /// Subtitles to draw into the video, as mpv shows them.
    pub subtitles: Option<BurnIn>,
    /// Viewers get the subtitle tracks as files (see `subexport`), so
    /// nothing is drawn in and no subtitle text is sent.
    pub tracks_for_viewers: bool,
    /// The ffmpeg executable.
    pub ffmpeg: String,
    pub bitrate: Bitrate,
    pub encoding: Encoding,
    pub clock: Clock,
    /// mpv's playback speed.
    pub speed: Clock,
    /// Bumped by the plugin each time mpv finishes a seek.
    pub seeks: Arc<AtomicU64>,
}

#[derive(Debug)]
pub enum PipelineEvent {
    /// The video will be in this codec (sent before any frame of it).
    Codec(VideoCodec),
    /// Encoding works; `encoder` is the one in use ("copy": none).
    Started { encoder: String, kbps: u32, codec: VideoCodec },
    /// The video isn't made as asked (and why), for the streamer to see.
    Notice(String),
    /// This ffmpeg can't draw text subtitles (no libass): they're left out
    /// of the video, so viewers need them as text instead.
    TextSubtitlesUnsupported,
    /// Streaming can't continue.
    Failed(String),
}

pub struct Pipeline {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    thread: Option<JoinHandle<()>>,
}

impl Pipeline {
    pub fn start(
        source: StreamSource,
        frames: broadcast::Sender<Frame>,
        events: tokio::sync::mpsc::UnboundedSender<PipelineEvent>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(None));
        let (s, c) = (stop.clone(), child.clone());
        let thread = std::thread::Builder::new()
            .name("mpvlink-ffmpeg".into())
            .spawn(move || Runner { source, frames, events, stop: s, child: c, extras: Extras::default(), runs: AtomicU64::new(0) }.run())
            .ok();
        Self { stop, child, thread }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(child) = self.child.lock().unwrap().as_mut() {
            let _ = child.kill();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A frame waiting until it's due.
struct Pending {
    data: bytes::Bytes,
    audio: bool,
    keyframe: bool,
    /// Its position in the file (when it's shown, and decoded), and when
    /// (on mpv's clock) to send it: when it's decoded, so frames go out in
    /// the order and at the pace a decoder takes them.
    position: Position,
    at: f64,
    duration: Duration,
}

/// How the video is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Video {
    /// The file's own, as it is.
    Copy(VideoCodec),
    Encode { codec: VideoCodec, encoder: &'static str },
}

impl Video {
    fn codec(self) -> VideoCodec {
        match self {
            Self::Copy(c) | Self::Encode { codec: c, .. } => c,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Copy(_) => "copy",
            Self::Encode { encoder, .. } => encoder,
        }
    }
}

/// What one ffmpeg run's frames are put through before they're due.
#[derive(Default)]
struct Intake {
    /// A timestamp, and the file position it stands for.
    origin: Option<(i64, f64)>,
    previous_dts: Option<i64>,
    /// Frames read from ffmpeg, per kind (video, audio).
    queues: [VecDeque<Pending>; 2],
    headers: HeaderCache,
}

/// Why one ffmpeg run ended.
enum Ended {
    Stopped,
    /// Start over at this position (a seek, or too far out of step).
    Restart(f64),
    /// ffmpeg exited before producing anything; its error output.
    NoOutput(String),
}

struct Runner {
    source: StreamSource,
    frames: broadcast::Sender<Frame>,
    events: tokio::sync::mpsc::UnboundedSender<PipelineEvent>,
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    /// Worked out once per stream: the bitrate and what drawing subtitles needs.
    extras: Extras,
    /// ffmpeg runs so far (each frame says which it's from).
    runs: AtomicU64,
}

/// Prepared once per stream, before ffmpeg first runs.
#[derive(Default)]
struct Extras {
    /// The streamed file's attached fonts, for subtitles from another file.
    fonts: Option<FontsDir>,
    /// libass style overrides: mpv's subtitle style options.
    force_style: String,
    /// The video bitrate, kb/s.
    kbps: u32,
    /// What the file's video is.
    source: SourceVideo,
}

impl Runner {
    fn run(mut self) {
        let available = match find_ffmpeg(&self.source.ffmpeg) {
            Ok((path, found)) => {
                self.source.ffmpeg = path;
                if !found.opus {
                    self.source.audio = AudioChoice::Off;
                    eprintln!("[mpvlink] this ffmpeg has no libopus: streaming video only");
                }
                if !found.libass && matches!(self.source.subtitles, Some(BurnIn::Text { .. })) {
                    self.source.subtitles = None;
                    eprintln!("[mpvlink] this ffmpeg has no libass: sending subtitles as text");
                    let _ = self.events.send(PipelineEvent::TextSubtitlesUnsupported);
                }
                found.video
            }
            Err(e) => {
                return self.fail(format!(
                    "couldn't run ffmpeg ({e}).\nInstall it, or set script-opts mpvlink-ffmpeg=/path/to/ffmpeg."
                ));
            }
        };
        self.extras.source =
            probe_source(&self.source.ffmpeg, &self.source.path, self.source.video_stream).unwrap_or_default();
        let plans = self.plans(&available);
        if plans.is_empty() {
            return self.fail("This ffmpeg has no H.264 encoder.".into());
        }
        if plans.iter().any(|p| matches!(p, Video::Encode { .. })) {
            self.prepare_subtitles();
        }

        let mut plan = 0;
        let mut start = (self.source.clock)().unwrap_or(0.0);
        let mut announced = false;
        self.begin(plans[0], None);
        loop {
            match self.encode_from(start, plans[plan], &mut announced) {
                Ended::Stopped => return,
                Ended::Restart(at) => start = at,
                // Nothing from this position (e.g. a seek to the very end):
                // wait for the next seek.
                Ended::NoOutput(_) if announced => match self.wait_for_seek() {
                    Some(at) => start = at,
                    None => return,
                },
                Ended::NoOutput(error) => {
                    let error = error.trim();
                    eprintln!("[mpvlink] {} didn't work: {}", plans[plan].name(), if error.is_empty() { "no output" } else { error });
                    plan += 1;
                    if plan == plans.len() {
                        let detail = if error.is_empty() { "no output" } else { error };
                        return self.fail(format!("ffmpeg couldn't encode {}: {detail}", self.source.title));
                    }
                    self.begin(plans[plan], Some(plans[plan - 1]));
                }
            }
        }
    }

    /// The ways to make the video, in the order to try them: as asked
    /// first, then H.264 encoders (which every viewer plays).
    fn plans(&self, available: &[&'static str]) -> Vec<Video> {
        let settings = &self.source.encoding;
        let mut plans = Vec::new();
        let encode = |plans: &mut Vec<Video>, codec| {
            for encoder in encoding::candidates(available, codec, settings.encoder.as_deref()) {
                plans.push(Video::Encode { codec, encoder });
            }
        };
        match settings.format {
            // Drawn-in subtitles need encoding (the plugin sends them as
            // tracks when copying, so this is only a backstop).
            Format::Copy => match self.extras.source.codec {
                Some(codec) if self.source.subtitles.is_none() => plans.push(Video::Copy(codec)),
                Some(_) => self.notice("Subtitles are drawn in, so the video is encoded (H.264).".into()),
                None => self.notice("This file's video can't be sent as is (it isn't H.264, H.265 or AV1): encoding it as H.264.".into()),
            },
            Format::Encode(codec) => {
                encode(&mut plans, codec);
                if plans.is_empty() && codec != VideoCodec::H264 {
                    self.notice(format!("This ffmpeg has no {} encoder: streaming H.264.", codec.name()));
                }
            }
        }
        if settings.format != Format::Encode(VideoCodec::H264) {
            encode(&mut plans, VideoCodec::H264);
        }
        plans
    }

    /// Start making the video with `plan` (after `previous` didn't work).
    fn begin(&mut self, plan: Video, previous: Option<Video>) {
        if let Some(previous) = previous
            && previous.codec() != plan.codec()
        {
            let what = match previous {
                Video::Copy(_) => "Sending the video as is didn't work".to_string(),
                Video::Encode { codec, .. } => format!("{} encoding didn't work", codec.name()),
            };
            self.notice(format!("{what}: streaming {} instead.", plan.codec().name()));
        }
        self.extras.kbps = match plan {
            Video::Copy(_) => self.extras.source.kbps.round() as u32,
            Video::Encode { .. } => match self.source.bitrate {
                Bitrate::Kbps(k) => k,
                b => b.kbps(Some(&self.extras.source), self.source.encoding.max_size()),
            },
        };
        let _ = self.events.send(PipelineEvent::Codec(plan.codec()));
    }

    /// What drawing subtitles needs: fonts, and mpv's style overrides.
    fn prepare_subtitles(&mut self) {
        // mpv draws a separate subtitle file with the fonts attached
        // to the video (common with anime releases); so must we.
        if let Some(BurnIn::Text { file, index, ass, aspect, style, .. }) = &self.source.subtitles {
            if file.is_some() && !self.source.path.contains("://") {
                self.extras.fonts = FontsDir::extract(&self.source.ffmpeg, &self.source.path);
            }
            self.extras.force_style = if *ass {
                let file = file.as_deref().unwrap_or(&self.source.path);
                let header = ass_header(&self.source.ffmpeg, file, *index).unwrap_or_default();
                style.ass(&AssHeader::parse(&header))
            } else {
                style.plain_text(*aspect)
            };
        }
    }

    fn notice(&self, message: String) {
        eprintln!("[mpvlink] {message}");
        let _ = self.events.send(PipelineEvent::Notice(message));
    }

    /// Block until mpv seeks; its new position, or None if stopped.
    fn wait_for_seek(&self) -> Option<f64> {
        let seeks = self.source.seeks.load(Ordering::SeqCst);
        while !self.stopped() {
            if self.source.seeks.load(Ordering::SeqCst) != seeks {
                return Some((self.source.clock)().unwrap_or(0.0));
            }
            std::thread::sleep(POLL * 5);
        }
        None
    }

    fn fail(&self, message: String) {
        let _ = self.events.send(PipelineEvent::Failed(message));
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Run ffmpeg from `start` seconds and pace its frames to mpv's clock.
    fn encode_from(&self, start: f64, video: Video, announced: &mut bool) -> Ended {
        let mut command = ffmpeg_command(&self.source, start, video, &self.extras);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => return Ended::NoOutput(e.to_string()),
        };
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        *self.child.lock().unwrap() = Some(child);
        if self.stopped() {
            self.kill_child();
            return Ended::Stopped;
        }

        let errors = Arc::new(Mutex::new(String::new()));
        let stderr_thread = stderr.map(|mut stderr| {
            let errors = errors.clone();
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = stderr.read_to_string(&mut text);
                *errors.lock().unwrap() = text;
            })
        });
        let (tx, rx) = sync_channel(LOOKAHEAD_FRAMES);
        let reader = stdout.map(|stdout| std::thread::spawn(move || read_frames(stdout, tx)));

        let ended = self.pace(start, &rx, video, announced);

        self.kill_child();
        drop(rx); // unblocks the reader if it's waiting to hand over a frame
        if let Some(reader) = reader {
            let _ = reader.join();
        }
        if let Some(t) = stderr_thread {
            let _ = t.join();
        }
        match ended {
            Ended::NoOutput(_) => Ended::NoOutput(errors.lock().unwrap().clone()),
            other => other,
        }
    }

    fn kill_child(&self) {
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Send frames as playback reaches them. A thread of its own reads
    /// mpv's position into a [`SmoothClock`]: reading it waits on mpv, which
    /// may be busy, and frames shouldn't go out late because of that.
    fn pace(&self, start: f64, rx: &Receiver<TsFrame>, video: Video, announced: &mut bool) -> Ended {
        crate::jitter::timing_critical();
        let clock = Mutex::new(SmoothClock::default());
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let position = (self.source.clock)();
                    let speed = (self.source.speed)().filter(|s| *s > 0.0).unwrap_or(1.0);
                    clock.lock().unwrap().update(Instant::now(), position, speed);
                    std::thread::sleep(CLOCK_POLL);
                }
            });
            let ended = self.pace_frames(start, rx, video, announced, &clock);
            done.store(true, Ordering::Relaxed);
            ended
        })
    }

    fn pace_frames(
        &self,
        start: f64,
        rx: &Receiver<TsFrame>,
        video: Video,
        announced: &mut bool,
        clock: &Mutex<SmoothClock>,
    ) -> Ended {
        let mut seeks = self.source.seeks.load(Ordering::SeqCst);
        let mut intake = Intake::default();
        let run = self.runs.fetch_add(1, Ordering::Relaxed) as u32;
        // Where the next video frame's timestamp is (on mpv's clock): the
        // timestamps follow when frames go out.
        let mut stamp: Option<f64> = None;
        // Copied video keeps the file's timestamps (-copyts): they count
        // from the file's start. Encoded video's first frame is at `start`.
        if let Video::Copy(_) = video {
            intake.origin = Some(((self.extras.source.start * 90_000.0).round() as i64, 0.0));
        }
        let mut position = start; // file position of the last frame sent
        let mut finished = false;
        // Behind schedule: dropping video until a keyframe to resume from.
        let mut skipping = false;
        let mut meter = SendMeter::default();
        // Frames read from ffmpeg wait in `intake.queues`, per kind. ffmpeg's
        // output has audio ahead of video (the video encoder holds frames
        // back), so each kind waits in its own queue and whichever is due
        // first goes first.

        loop {
            if self.stopped() {
                return Ended::Stopped;
            }
            // Take what ffmpeg has produced, up to a limit (beyond it, ffmpeg
            // waits: that's what keeps it from running far ahead).
            let room = |queues: &[VecDeque<Pending>; 2]| queues.iter().map(VecDeque::len).sum::<usize>() < MAX_PENDING;
            while !finished && room(&intake.queues) {
                match rx.try_recv() {
                    Ok(frame) => self.queue_frame(frame, start, &mut intake, video, announced),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => finished = true,
                }
            }
            let next = intake
                .queues
                .iter()
                .enumerate()
                .filter_map(|(i, q)| q.front().map(|f| (i, f.at)))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, _)| i);
            let (now, speed) = {
                let mut clock = clock.lock().unwrap();
                (clock.predict(Instant::now()), clock.speed())
            };
            let Some(now) = now else {
                std::thread::sleep(POLL);
                continue;
            };

            let Some(kind) = next else {
                if finished && !*announced {
                    return Ended::NoOutput(String::new());
                }
                // Waiting on ffmpeg (or at the end): still follow seeks.
                if let Some(restart) = self.check_seek(&mut seeks, position) {
                    return restart;
                }
                if finished {
                    std::thread::sleep(POLL * 5);
                } else if let Ok(frame) = rx.recv_timeout(POLL) {
                    self.queue_frame(frame, start, &mut intake, video, announced);
                }
                continue;
            };
            let frame = intake.queues[kind].front().expect("picked a non-empty queue");

            let seeked = self.source.seeks.load(Ordering::SeqCst);
            if seeked != seeks {
                seeks = seeked;
                if (frame.at - now).abs() > SEEK_TOLERANCE.max(Self::lead(frame)) {
                    return Ended::Restart(now);
                }
            }
            if frame.at - now > MAX_DRIFT {
                return Ended::Restart(now); // playback went back
            }
            // Video behind: drop frames until a keyframe to resume from
            // (frames in between can't be decoded without the ones dropped).
            if !frame.audio {
                if frame.keyframe {
                    skipping = false;
                } else if now - frame.at > MAX_DRIFT {
                    skipping = true;
                }
            }
            let due = frame.at <= now + DUE_EARLY || (!frame.audio && skipping);
            if !due {
                // Wait for it, but keep reading: a frame of the other kind
                // that's due sooner may arrive meanwhile.
                let wait = Duration::from_secs_f64(frame.at - now).min(POLL * 2);
                if !finished && room(&intake.queues) {
                    if let Ok(frame) = rx.recv_timeout(wait) {
                        self.queue_frame(frame, start, &mut intake, video, announced);
                    }
                } else {
                    std::thread::sleep(wait);
                }
                continue;
            }
            let frame = intake.queues[kind].pop_front().expect("non-empty");
            position = frame.position.decoded;
            if frame.audio {
                if now - frame.at <= AUDIO_MAX_LATE {
                    let _ = self.frames.send(Frame::audio(&frame.data, frame.duration));
                }
            } else if !skipping {
                // The RTP timestamp advances by this after the frame, so
                // it's the time until the next frame where that's known.
                // Timestamps advance in real time (viewers time frames by
                // them), so at 2x speed a frame lasts half as long.
                // Until the next frame goes: when it's due, or right away if
                // it's late too (a burst). Timestamps then follow when frames
                // are sent, which is what viewers time them by.
                let this = *stamp.get_or_insert(now);
                let next = intake.queues[kind].front().map(|next| next.at);
                let duration = match next {
                    Some(next) if next > frame.at && next - frame.at < 1.0 => (next.max(now) - this).max(BURST_GAP),
                    _ => frame.duration.as_secs_f64(),
                };
                stamp = Some(this + duration);
                let duration = Duration::from_secs_f64(duration).div_f64(speed);
                let mut position = Position { run, ..frame.position };
                if now - frame.at > BURST_LATE {
                    // The gap to the next frame is squeezed: so is the time
                    // to when each is shown, so frames shown out of decode
                    // order (B-frames) keep their order.
                    let gap = frame.duration.as_secs_f64().max(BURST_GAP);
                    let squeeze = (duration.as_secs_f64() / gap).min(1.0);
                    position.shown = position.decoded + (position.shown - position.decoded) * squeeze;
                }
                meter.sent(duration);
                crate::telemetry::frame_sent(frame.data.len(), meter.last_spread_ms());
                // Tagged with its place in the file: viewers can play on the
                // file's timeline (see stream::VideoFormat).
                let codec = video.codec();
                let _ = self.frames.send(Frame::video(codec, &frame.data, frame.keyframe, duration, Some(position)));
                if let Some(report) = meter.report() {
                    eprintln!("[mpvlink] sending: {report}");
                }
            }
        }
    }

    /// Work out when a frame from ffmpeg is due and queue it by kind.
    fn queue_frame(&self, frame: TsFrame, start: f64, intake: &mut Intake, video: Video, announced: &mut bool) {
        if !*announced {
            *announced = true;
            let (encoder, codec) = (video.name().to_string(), video.codec());
            let _ = self.events.send(PipelineEvent::Started { encoder, kbps: self.extras.kbps, codec });
        }
        let (origin, at) = *intake.origin.get_or_insert((frame.pts, start));
        let time = |ts: i64| at + (ts - origin) as f64 / 90_000.0;
        let position = Position { shown: time(frame.pts), decoded: time(frame.dts), run: 0 };
        let audio = frame.kind == Kind::Audio;
        let (due, duration) = if audio {
            let samples = opus_samples(&frame.data).unwrap_or(960);
            (position.shown - AUDIO_LEAD, Duration::from_secs_f64(f64::from(samples) / 48_000.0))
        } else {
            let d = intake.previous_dts.map(|p| ((frame.dts - p) as f64 / 90_000.0).clamp(0.001, 1.0)).unwrap_or(0.033);
            intake.previous_dts = Some(frame.dts);
            (position.decoded, Duration::from_secs_f64(d))
        };
        let codec = video.codec();
        let keyframe = !audio && codec.is_keyframe(&frame.data);
        let data = bytes::Bytes::from(frame.data);
        // A viewer can only start at a keyframe that has the headers.
        let data = if audio { data } else { intake.headers.complete(codec, data, keyframe) };
        intake.queues[usize::from(audio)].push_back(Pending { data, audio, keyframe, position, at: due, duration });
    }

    /// How far ahead of being shown a frame is sent (B-frames: decoded
    /// before frames shown earlier).
    fn lead(frame: &Pending) -> f64 {
        (frame.position.shown - frame.position.decoded).max(0.0)
    }

    /// While no frame is due: restart if mpv seeked away from `position`, or
    /// jumped back (e.g. looping).
    fn check_seek(&self, seeks: &mut u64, position: f64) -> Option<Ended> {
        let now = (self.source.clock)()?;
        let seeked = self.source.seeks.load(Ordering::SeqCst);
        let moved = seeked != *seeks && (now - position).abs() > SEEK_TOLERANCE;
        *seeks = seeked;
        (moved || now < position - MAX_DRIFT).then_some(Ended::Restart(now))
    }
}

/// Read ffmpeg's MPEG-TS output and hand over whole frames.
fn read_frames(mut stdout: impl Read, tx: SyncSender<TsFrame>) {
    let mut demux = TsDemuxer::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut out = Vec::new();
    loop {
        let n = match stdout.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        demux.push(&buf[..n], &mut out);
        for frame in out.drain(..) {
            if tx.send(frame).is_err() {
                return;
            }
        }
    }
    demux.finish(&mut out);
    for frame in out {
        let _ = tx.send(frame);
    }
}

fn ffmpeg_command(source: &StreamSource, start: f64, video_out: Video, extras: &Extras) -> Command {
    let mut c = Command::new(&source.ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    let copy = matches!(video_out, Video::Copy(_));
    if copy {
        // Keep the file's timestamps: copying starts at the keyframe
        // before `start`, and these say where each frame really is.
        c.arg("-copyts");
    }
    if start > 0.0 {
        // Before -i: a fast seek that still starts exactly at `start`.
        c.args(["-ss", &format!("{start:.3}")]);
    }
    let video = source.video_stream.map_or_else(|| "0:v:0".to_string(), |i| format!("0:{i}"));
    c.args(["-i", &source.path]);
    // Sized, paced and in a pixel format for sending.
    let settings = &source.encoding;
    let scale = encoding::video_filter(settings.max_height, settings.max_fps, extras.source.fps);
    // Subtitles are drawn at the source resolution, then scaled with the picture.
    let graph = match &source.subtitles {
        _ if copy => None,
        None => None,
        Some(BurnIn::Image { file, stream, delay, style }) => {
            // The subtitles get their own input: a seek skips subtitles that
            // started before it but are still on screen, so it's read from a
            // little earlier, keeping everything read (-noaccurate_seek).
            // Its timestamps count from where it was sought to, and an
            // offset lines that up with the video, `delay` later. (A web
            // stream only gets that with a delay: it means reading the file
            // twice.)
            let input = if file.is_some() || *delay != 0.0 || !source.path.contains("://") {
                let from = start - delay;
                let seek = (from - SUBTITLE_LOOKBACK).max(0.0);
                if seek > 0.0 {
                    c.args(["-noaccurate_seek", "-ss", &format!("{seek:.3}")]);
                }
                let offset = seek - from;
                if offset.abs() >= 0.0005 {
                    c.args(["-itsoffset", &format!("{offset:.3}")]);
                }
                c.args(["-i", file.as_deref().unwrap_or(&source.path)]);
                1
            } else {
                0
            };
            // Scaled and raised. mpv scales each bitmap about its own center;
            // here the whole subtitle layer is scaled about where subtitle
            // lines usually are, which puts those in the same place.
            let (size, raise) = style.image();
            let mut subs = Vec::new();
            if size != 1.0 {
                subs.push(format!("scale=w=iw*{size}:h=ih*{size}"));
            }
            if style.gray {
                subs.push("colorchannelmixer=.3:.59:.11:0:.3:.59:.11:0:.3:.59:.11".to_string());
            }
            let subs = if subs.is_empty() { "null".to_string() } else { subs.join(",") };
            let mut y = if size != 1.0 { format!("{IMAGE_SUB_ANCHOR}*(H-h)") } else { "0".to_string() };
            if raise != 0.0 {
                y += &format!("-{raise:.4}*H");
            }
            // "pass" keeps the video going after the last subtitle.
            Some(format!(
                "[{input}:{stream}]{subs}[s];[{video}][s]overlay=x=(W-w)/2:y={y}:eof_action=pass,{scale}[v]"
            ))
        }
        Some(BurnIn::Text { file, index, shift, .. }) => {
            // libass reads the subtitles (and attached fonts) from the file
            // itself and draws by timestamp, but after -ss ours start at 0:
            // shift them to subtitle time and back.
            let file = filter_value(file.as_deref().unwrap_or(&source.path));
            let offset = start + shift;
            let to_subs = format!("setpts=PTS{offset:+.3}/TB");
            let back = format!("setpts=PTS{:+.3}/TB", -offset);
            let mut options = format!("filename={file}:si={index}");
            if let Some(fonts) = &extras.fonts {
                options += &format!(":fontsdir={}", filter_value(&fonts.0.to_string_lossy()));
            }
            if !extras.force_style.is_empty() {
                options += &format!(":force_style={}", filter_value(&extras.force_style));
            }
            Some(format!("[{video}]{to_subs},subtitles={options},{back},{scale}[v]"))
        }
    };
    match graph {
        Some(graph) => c.args(["-filter_complex", &graph, "-map", "[v]"]),
        None if copy => c.args(["-map", &video]),
        None => c.args(["-map", &video, "-vf", &scale]),
    };
    let audio = match source.audio {
        AudioChoice::Off => None,
        AudioChoice::Stream(i) => Some(format!("0:{i}")),
        AudioChoice::First => Some("0:a:0?".to_string()), // "?": fine if there's none
    };
    match audio {
        // Opus, 48 kHz stereo, 20 ms packets (what WebRTC expects).
        Some(map) => c.args(["-map", &map, "-c:a", "libopus", "-b:a", "128k", "-ac", "2", "-ar", "48000"])
            .args(["-frame_duration", "20", "-application", "audio"]),
        None => c.arg("-an"),
    };
    c.args(["-sn", "-dn"]);
    match video_out {
        Video::Copy(_) => c.args(["-c:v", "copy"]),
        Video::Encode { encoder, .. } => c.args(encoding::encoder_args(encoder, extras.kbps, settings.speed, settings.keyframe_secs)),
    };
    // One PES per audio packet, so audio arrives evenly rather than in bursts.
    c.args(["-f", "mpegts", "-muxdelay", "0", "-muxpreload", "0", "-pes_payload_size", "0", "pipe:1"]);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    hide_console_window(&mut c);
    c
}

/// The ffmpeg that streaming would use for the `configured` setting, or a
/// short explanation of why there isn't a usable one. Runs ffmpeg once.
pub fn locate(configured: &str) -> Result<String, String> {
    match find_ffmpeg(configured) {
        Ok((path, found)) if found.has(VideoCodec::H264) => Ok(on_path(&path).unwrap_or(path)),
        Ok((path, _)) => Err(format!("{path} has no H.264 encoder.")),
        Err(_) if configured == "ffmpeg" => Err("No ffmpeg found.".into()),
        Err(e) => Err(format!("Couldn't run it ({e}).")),
    }
}

/// Where a bare program name like "ffmpeg" is found on PATH (to show it).
fn on_path(name: &str) -> Option<String> {
    if name.contains(['/', '\\']) {
        return None;
    }
    let exe = if cfg!(windows) && !name.to_ascii_lowercase().ends_with(".exe") { format!("{name}.exe") } else { name.to_string() };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(&exe))
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
}

/// Find a working ffmpeg: `configured`, or when that's the plain default
/// "ffmpeg", also the usual install locations (mpv started from the macOS
/// Dock or Finder doesn't get Homebrew's directory on its PATH). Returns its
/// path and encoders.
fn find_ffmpeg(configured: &str) -> std::io::Result<(String, Encoders)> {
    let fallbacks: &[&str] = if configured == "ffmpeg" { &["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg"] } else { &[] };
    let mut first_error = None;
    for path in std::iter::once(configured).chain(fallbacks.iter().copied()) {
        match available_encoders(path) {
            Ok(list) => return Ok((path.to_string(), list)),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    Err(first_error.expect("tried at least one"))
}

/// The video encoders (of [`encoding::ENCODERS`]) the ffmpeg that
/// `configured` finds has; empty if there's none.
pub fn video_encoders(configured: &str) -> Vec<&'static str> {
    find_ffmpeg(configured).map(|(_, found)| found.video).unwrap_or_default()
}

struct Encoders {
    /// Video encoders from [`encoding::ENCODERS`], best first.
    video: Vec<&'static str>,
    /// libopus, for audio.
    opus: bool,
    /// The `subtitles` filter (libass), for text subtitles.
    libass: bool,
}

impl Encoders {
    fn has(&self, codec: VideoCodec) -> bool {
        self.video.iter().any(|e| encoding::encoder(e).is_some_and(|e| e.codec == codec))
    }
}

/// The encoders this ffmpeg has.
fn available_encoders(ffmpeg: &str) -> std::io::Result<Encoders> {
    let list = |what: &str| -> std::io::Result<String> {
        let mut c = Command::new(ffmpeg);
        c.args(["-hide_banner", what]).stdin(Stdio::null()).stderr(Stdio::null());
        hide_console_window(&mut c);
        Ok(String::from_utf8_lossy(&c.output()?.stdout).into_owned())
    };
    let (encoders, filters) = (list("-encoders")?, list("-filters")?);
    let has = |listing: &str, name: &str| listing.split_whitespace().any(|word| word == name);
    Ok(Encoders {
        video: encoding::ENCODERS.iter().map(|e| e.name).filter(|e| has(&encoders, e)).collect(),
        opus: has(&encoders, "libopus"),
        libass: has(&filters, "subtitles"),
    })
}

/// The header of an ASS subtitle stream (styles, canvas size): the
/// `index`th subtitle stream of `file`. Only the header is read.
/// The bitrate and size of the video in `file`, from what `ffmpeg -i` says.
fn probe_source(ffmpeg: &str, file: &str, stream: Option<i64>) -> Option<bitrate::SourceVideo> {
    let mut c = Command::new(ffmpeg);
    c.args(["-hide_banner", "-nostdin", "-i", file]).stdin(Stdio::null()).stdout(Stdio::null());
    hide_console_window(&mut c);
    let out = c.output().ok()?;
    let found = bitrate::probe_source(&String::from_utf8_lossy(&out.stderr), stream);
    if found.is_none() {
        eprintln!("[mpvlink] couldn't tell the source's bitrate; streaming at the default");
    }
    found
}

fn ass_header(ffmpeg: &str, file: &str, index: usize) -> Option<String> {
    let mut c = Command::new(ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i", file])
        .args(["-map", &format!("0:s:{index}"), "-c:s", "copy", "-frames:s", "0", "-f", "ass", "-"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    hide_console_window(&mut c);
    let out = c.output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned()).filter(|h| !h.is_empty())
}

/// A temporary folder of fonts, deleted when dropped.
struct FontsDir(PathBuf);

impl FontsDir {
    /// Copy the fonts attached to `video` (MKV attachments) into a new
    /// temporary folder; None if it has none.
    fn extract(ffmpeg: &str, video: &str) -> Option<Self> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let n = COUNT.fetch_add(1, Ordering::SeqCst);
        let dir = Self(std::env::temp_dir().join(format!("mpvlink-fonts-{}-{n}", std::process::id())));
        std::fs::create_dir_all(&dir.0).ok()?;
        // Attachments are written (under their own names, into the current
        // folder) when the input opens; nothing else is decoded.
        let mut c = Command::new(ffmpeg);
        c.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-dump_attachment:t", "", "-i", video])
            .args(["-t", "0", "-f", "null", "-"])
            .current_dir(&dir.0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hide_console_window(&mut c);
        let _ = c.status();
        let found = std::fs::read_dir(&dir.0).ok()?.count();
        (found > 0).then(|| {
            eprintln!("[mpvlink] using {found} fonts attached to the video for subtitles");
            dir
        })
    }
}

/// The fonts attached to `video` (MKV attachments): (file name, bytes).
pub fn attached_fonts(ffmpeg: &str, video: &str) -> Vec<(String, Vec<u8>)> {
    let Some(dir) = FontsDir::extract(ffmpeg, video) else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(&dir.0) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path()).ok()?)))
        .collect()
}

impl Drop for FontsDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `value` as a filter option in a -filter_complex graph: escaped for the
/// option parser (`:` separates options), then for the graph parser
/// (`[` `]` are labels, `,` `;` separate filters). File paths need this.
fn filter_value(value: &str) -> String {
    let escape = |s: &str, special: &str| {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            if special.contains(c) {
                out.push('\\');
            }
            out.push(c);
        }
        out
    };
    escape(&escape(value, "\\':"), "\\'[],;")
}

/// ffmpeg is a console program; on Windows, don't flash a console window.
pub fn hide_console_window(c: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = c;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(subtitles: Option<BurnIn>) -> StreamSource {
        StreamSource {
            path: "/videos/Show [BD][1080p]/ep 1, part 2.mkv".into(),
            title: "ep".into(),
            video_stream: None,
            audio: AudioChoice::Off,
            subtitles,
            tracks_for_viewers: false,
            ffmpeg: "ffmpeg".into(),
            bitrate: Bitrate::Kbps(1000),
            encoding: Encoding::default(),
            clock: Arc::new(|| None),
            speed: Arc::new(|| None),
            seeks: Arc::default(),
        }
    }

    const X264: Video = Video::Encode { codec: VideoCodec::H264, encoder: "libx264" };

    fn args(source: &StreamSource, start: f64) -> Vec<String> {
        args_for(source, start, X264)
    }

    fn args_for(source: &StreamSource, start: f64, video: Video) -> Vec<String> {
        ffmpeg_command(source, start, video, &Extras { kbps: 1000, ..Extras::default() })
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    fn graph(args: &[String]) -> &str {
        let i = args.iter().position(|a| a == "-filter_complex").expect("a filter graph");
        &args[i + 1]
    }

    #[test]
    fn filter_values_are_escaped_for_both_parsers() {
        assert_eq!(filter_value("/a/b.mkv"), "/a/b.mkv");
        assert_eq!(filter_value("/x [BD]/a, b;c.mkv"), r"/x \[BD\]/a\, b\;c.mkv");
        // Option level first (\: \\ \'), then graph level (\\ \').
        assert_eq!(filter_value(r"C:\Videos\it's.mkv"), r"C\\:\\\\Videos\\\\it\\\'s.mkv");
    }

    #[test]
    fn text_subtitles_are_drawn_at_subtitle_time() {
        let text = BurnIn::Text { file: None, index: 1, shift: -0.5, ass: true, aspect: 1.0, style: SubStyle::default() };
        let args = args(&source(Some(text)), 600.0);
        assert!(graph(&args).starts_with(
            r"[0:v:0]setpts=PTS+599.500/TB,subtitles=filename=/videos/Show \[BD\]\[1080p\]/ep 1\, part 2.mkv:si=1,setpts=PTS-599.500/TB,scale="
        ));
        assert_eq!(args.iter().filter(|a| *a == "-i").count(), 1);
    }

    #[test]
    fn separate_image_subtitles_are_a_second_input() {
        let image = BurnIn::Image { file: Some("/videos/ep.sup".into()), stream: 0, delay: 0.0, style: SubStyle::default() };
        let args = args(&source(Some(image)), 12.0);
        let inputs: Vec<_> = args.windows(2).filter(|w| w[0] == "-i").map(|w| w[1].as_str()).collect();
        assert_eq!(inputs, [source(None).path.as_str(), "/videos/ep.sup"]);
        assert!(graph(&args).starts_with("[1:0]null[s];[0:v:0][s]overlay=x=(W-w)/2:y=0:eof_action=pass,scale="));
        assert_eq!(args.iter().filter(|a| *a == "-ss").count(), 2);
    }

    #[test]
    fn image_subtitles_take_delay_scale_and_position() {
        let style = SubStyle { scale: 1.5, pos: 90.0, ..SubStyle::default() };
        let image = |delay| BurnIn::Image { file: None, stream: 3, delay, style: style.clone() };
        // Delayed 2 s: the file again, as a second input, read from 10 s
        // before 2 s earlier, and offset to match.
        let delayed = args(&source(Some(image(2.0))), 30.0);
        let flag = |args: &[String], name: &str| -> Vec<String> {
            args.windows(2).filter(|w| w[0] == name).map(|w| w[1].clone()).collect()
        };
        assert_eq!(flag(&delayed, "-ss"), ["30.000", "18.000"]);
        assert_eq!(flag(&delayed, "-itsoffset"), ["-10.000"]);
        assert!(graph(&delayed).starts_with(
            "[1:3]scale=w=iw*1.5:h=ih*1.5[s];[0:v:0][s]overlay=x=(W-w)/2:y=0.9*(H-h)-0.1000*H:eof_action=pass,scale="
        ));
        // Near the start: from the start, offset by what's left.
        let early = args(&source(Some(image(4.0))), 1.0);
        assert_eq!(flag(&early, "-ss"), ["1.000"]);
        assert_eq!(flag(&early, "-itsoffset"), ["3.000"]);
        // A web stream without a delay: from the same input.
        let web = StreamSource { path: "https://example.com/a.mkv".into(), ..source(Some(image(0.0))) };
        assert!(graph(&args(&web, 10.0)).starts_with("[0:3]scale="));
    }

    #[test]
    fn text_style_overrides_are_escaped() {
        let text = BurnIn::Text { file: None, index: 0, shift: 0.0, ass: false, aspect: 1.0, style: SubStyle::default() };
        let extras = Extras { force_style: "FontName=Foo: Bar,MarginV=3".into(), kbps: 1000, ..Extras::default() };
        let args: Vec<String> = ffmpeg_command(&source(Some(text)), 0.0, X264, &extras)
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(graph(&args).contains(r":si=0:force_style=FontName=Foo\\: Bar\,MarginV=3,setpts="));
    }

    #[test]
    fn no_subtitles_no_graph() {
        let args = args(&source(None), 0.0);
        assert!(!args.iter().any(|a| a == "-filter_complex"));
        assert!(args.windows(2).any(|w| w[0] == "-vf" && w[1].starts_with("scale=w='min(iw,1920)'")), "1080p at most by default");
    }

    #[test]
    fn copying_keeps_the_files_video_and_timestamps() {
        let image = BurnIn::Image { file: None, stream: 3, delay: 0.0, style: SubStyle::default() };
        let args = args_for(&source(Some(image)), 30.0, Video::Copy(VideoCodec::H265));
        let joined = args.join(" ");
        assert!(joined.contains("-copyts"));
        assert!(joined.contains("-map 0:v:0 ") && joined.contains("-c:v copy"));
        assert!(!joined.contains("-vf") && !joined.contains("-filter_complex") && !joined.contains("-force_key_frames"));
    }

    #[test]
    fn encoding_settings_reach_ffmpeg() {
        let mut s = source(None);
        s.encoding = Encoding { max_height: Some(720), max_fps: Some(30), keyframe_secs: 2.0, ..Encoding::default() };
        let extras = Extras { kbps: 3000, source: SourceVideo { fps: Some(59.94), ..Default::default() }, ..Extras::default() };
        let video = Video::Encode { codec: VideoCodec::Av1, encoder: "libsvtav1" };
        let args: Vec<String> = ffmpeg_command(&s, 0.0, video, &extras).get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let joined = args.join(" ");
        assert!(joined.contains("-vf fps=30,scale=w='min(iw,1280)':h='min(ih,720)'"));
        assert!(joined.contains("-c:v libsvtav1") && joined.contains("-b:v 3000k") && joined.contains("n_forced*2)"));
    }
}
