//! The video codecs a stream can be in (H.264, H.265, AV1) and what's
//! particular to each: its RTP codec, where decoding can start, the headers
//! a decoder needs, and how a frame carries its position in the streamed
//! file.
//!
//! Frames are passed around as their codec's byte stream: Annex B (NAL
//! units after start codes) for H.264 and H.265, and AV1's low-overhead
//! format (OBUs with size fields) for AV1, without delimiters between
//! frames (access unit delimiters, temporal delimiters): each frame is
//! already separate, and whoever writes a byte stream adds them.

use crate::h264::{START_CODE, nal_units};
use bytes::{BufMut, Bytes, BytesMut};
use rtc::rtp::codec::av1::Av1Depacketizer;
use rtc::rtp::codec::h264::H264Packet;
use rtc::rtp::packetizer::Depacketizer;
use rtc::rtp_transceiver::PayloadType;
use rtc::rtp_transceiver::rtp_sender::RTCRtpCodec;
use rtc::peer_connection::configuration::media_engine::{MIME_TYPE_AV1, MIME_TYPE_H264, MIME_TYPE_HEVC};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    #[default]
    H264,
    H265,
    Av1,
}

impl VideoCodec {
    pub const ALL: [VideoCodec; 3] = [VideoCodec::H264, VideoCodec::H265, VideoCodec::Av1];

    /// For people: "H.264".
    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::H265 => "H.265",
            Self::Av1 => "AV1",
        }
    }

    /// For settings and URLs: "h264", "h265", "av1".
    pub fn id(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::H265 => "h265",
            Self::Av1 => "av1",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            "h264" | "h.264" | "avc" => Some(Self::H264),
            "h265" | "h.265" | "hevc" => Some(Self::H265),
            "av1" => Some(Self::Av1),
            _ => None,
        }
    }

    /// What ffmpeg calls it (in `ffmpeg -i` output, and its raw demuxers).
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::H265 => "hevc",
            Self::Av1 => "av1",
        }
    }

    /// The raw-stream demuxer for it (lavf's format name).
    pub fn raw_format(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::H265 => "hevc",
            Self::Av1 => "obu",
        }
    }

    /// Fixed payload types, so every peer agrees on them.
    pub fn payload_type(self) -> PayloadType {
        match self {
            Self::H264 => 102,
            Self::H265 => 104,
            Self::Av1 => 45,
        }
    }

    pub fn from_mime(mime: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.rtp_codec().mime_type.eq_ignore_ascii_case(mime))
    }

    pub fn from_payload_type(pt: PayloadType) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.payload_type() == pt)
    }

    pub fn rtp_codec(self) -> RTCRtpCodec {
        let (mime, fmtp) = match self {
            // Constrained Baseline, packetization-mode 1 (what browsers
            // expect); the profile is only a label here, every profile
            // ffmpeg encodes plays.
            Self::H264 => (MIME_TYPE_H264, "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"),
            Self::H265 => (MIME_TYPE_HEVC, ""),
            Self::Av1 => (MIME_TYPE_AV1, ""),
        };
        RTCRtpCodec { mime_type: mime.to_owned(), clock_rate: 90_000, channels: 0, sdp_fmtp_line: fmtp.to_owned(), rtcp_feedback: vec![] }
    }

    /// Can decoding start at this frame?
    pub fn is_keyframe(self, frame: &[u8]) -> bool {
        match self {
            Self::H264 => nal_units(frame).any(|n| n[0] & 0x1F == 5),
            // IDR, CRA and BLA pictures (16-21: IRAP).
            Self::H265 => nal_units(frame).any(|n| (16..=21).contains(&hevc_type(n))),
            Self::Av1 => obus(frame).any(|o| {
                // The first frame header: shown (not show_existing_frame), KEY_FRAME.
                matches!(o.kind, OBU_FRAME | OBU_FRAME_HEADER) && o.payload.first().is_some_and(|b| b & 0xE0 == 0)
            }),
        }
    }

    /// The headers a decoder needs that this frame carries (H.264: SPS
    /// and PPS; H.265: VPS, SPS and PPS; AV1: the sequence header), each
    /// as a NAL unit without start code / a whole OBU.
    pub fn headers(self, frame: &[u8]) -> Vec<(u8, &[u8])> {
        match self {
            Self::H264 => nal_units(frame).filter(|n| matches!(n[0] & 0x1F, 7 | 8)).map(|n| (n[0] & 0x1F, n)).collect(),
            Self::H265 => nal_units(frame).filter(|n| (32..=34).contains(&hevc_type(n))).map(|n| (hevc_type(n), n)).collect(),
            Self::Av1 => obus(frame).filter(|o| o.kind == OBU_SEQUENCE_HEADER).map(|o| (o.kind, o.whole)).collect(),
        }
    }

    /// `frame` as it's sent: delimiters left out, start codes all 4 bytes,
    /// and (if given) its position added where decoders ignore it.
    pub fn prepare(self, frame: &[u8], position: Option<Position>) -> Bytes {
        let mut out = BytesMut::with_capacity(frame.len() + 64);
        let extra = position.map(|p| self.position_units(p)).unwrap_or_default();
        let mut inserted = extra.is_empty();
        match self {
            Self::H264 | Self::H265 => {
                for nal in nal_units(frame) {
                    let (delimiter, picture) = match self {
                        Self::H264 => (nal[0] & 0x1F == 9, matches!(nal[0] & 0x1F, 1..=5)),
                        _ => (hevc_type(nal) == 35, hevc_type(nal) < 32),
                    };
                    if delimiter {
                        continue;
                    }
                    // SEI goes before the picture's first slice.
                    if picture && !inserted {
                        for unit in &extra {
                            out.put_slice(START_CODE);
                            out.put_slice(unit);
                        }
                        inserted = true;
                    }
                    out.put_slice(START_CODE);
                    out.put_slice(nal);
                }
            }
            Self::Av1 => {
                for obu in obus(frame) {
                    if obu.kind == OBU_TEMPORAL_DELIMITER {
                        continue;
                    }
                    // Metadata goes before the frame (after the sequence header).
                    if matches!(obu.kind, OBU_FRAME | OBU_FRAME_HEADER | OBU_TILE_GROUP) && !inserted {
                        extra.iter().for_each(|unit| out.put_slice(unit));
                        inserted = true;
                    }
                    out.put_slice(obu.whole);
                }
            }
        }
        out.freeze()
    }

    /// The position a frame carries, if it does (see [`prepare`](Self::prepare)).
    pub fn read_position(self, frame: &[u8]) -> Option<Position> {
        match self {
            Self::H264 => nal_units(frame).filter(|n| n[0] & 0x1F == 6).find_map(|n| read_sei(&n[1..])),
            Self::H265 => nal_units(frame).filter(|n| hevc_type(n) == 39).find_map(|n| read_sei(n.get(2..)?)),
            Self::Av1 => obus(frame).filter(|o| o.kind == OBU_METADATA).find_map(|o| {
                let rest = o.payload.strip_prefix(&[METADATA_ITUT_T35, T35_COUNTRY])?;
                Position::decode(rest.strip_prefix(&T35_PROVIDER)?)
            }),
        }
    }

    /// The NAL units (H.264, H.265; without start code) or OBU (AV1) that
    /// carry `position`.
    fn position_units(self, position: Position) -> Vec<Vec<u8>> {
        match self {
            // SEI: user data unregistered (5), our UUID. Then the shown time
            // alone, as v0.1.4 and older read it (they need exactly that
            // size, and take the first SEI they can read; this reader takes
            // the first, full one).
            Self::H264 => vec![
                [&[6u8][..], &escape(&sei_rbsp(&position.encode()))].concat(),
                [&[6u8][..], &escape(&sei_rbsp(&position.encode_legacy()))].concat(),
            ],
            // Prefix SEI (39), layer 0, temporal id 1.
            Self::H265 => vec![[&[39 << 1, 1][..], &escape(&sei_rbsp(&position.encode()))].concat()],
            // Metadata: ITU-T T.35 (decoders pass on providers they don't
            // know without complaint, unlike unregistered metadata types).
            Self::Av1 => {
                let mut payload = vec![METADATA_ITUT_T35, T35_COUNTRY];
                payload.extend(T35_PROVIDER);
                payload.extend(position.encode());
                payload.push(0x80); // trailing bits
                let mut obu = vec![(OBU_METADATA << 3) | 0x02];
                put_leb128(&mut obu, payload.len());
                obu.extend(payload);
                vec![obu]
            }
        }
    }

    /// Bytes that start a raw byte stream of this codec, before its first frame.
    pub fn stream_start(self) -> &'static [u8] {
        match self {
            Self::Av1 => TEMPORAL_DELIMITER,
            _ => &[],
        }
    }

    /// Bytes that end each frame in a raw byte stream: a delimiter, which
    /// tells the demuxer the frame is complete right away, rather than when
    /// the next one begins (a frame of latency).
    pub fn frame_end(self) -> &'static [u8] {
        match self {
            Self::H264 => &[0, 0, 0, 1, 0x09, 0xF0],
            Self::H265 => &[0, 0, 0, 1, 35 << 1, 1, 0x50],
            Self::Av1 => TEMPORAL_DELIMITER,
        }
    }
}

/// Where a frame is in the streamed file, in seconds: when it's shown,
/// and when it's decoded (earlier, for frames that come before ones they
/// depend on, as with B-frames). And which run of the sender's encoder it's
/// from: a new run (after a seek, say) starts the stream's timing afresh.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position {
    pub shown: f64,
    pub decoded: f64,
    pub run: u32,
}

/// Identifies our position message (16 bytes, as SEI requires).
const POSITION_UUID: &[u8; 16] = b"mpvlink.position";

impl Position {
    pub fn at(shown: f64) -> Self {
        Self { shown, decoded: shown, run: 0 }
    }

    fn encode(self) -> Vec<u8> {
        [&POSITION_UUID[..], &self.shown.to_be_bytes(), &self.decoded.to_be_bytes(), &self.run.to_be_bytes()].concat()
    }

    /// The UUID and the shown time only: the form v0.1.4 and older send
    /// and read.
    fn encode_legacy(self) -> Vec<u8> {
        [&POSITION_UUID[..], &self.shown.to_be_bytes()].concat()
    }

    /// From the UUID on. (Older senders had only the one time.)
    fn decode(data: &[u8]) -> Option<Self> {
        let rest = data.strip_prefix(POSITION_UUID.as_slice())?;
        let number = |at: usize| Some(f64::from_be_bytes(rest.get(at..at + 8)?.try_into().ok()?));
        let shown = number(0)?;
        let run = rest.get(16..20).and_then(|b| b.try_into().ok()).map_or(0, u32::from_be_bytes);
        Some(Self { shown, decoded: number(8).unwrap_or(shown), run })
    }
}

/// The SEI payload (user data unregistered) carrying `payload`, with
/// trailing bits; not yet escaped.
fn sei_rbsp(payload: &[u8]) -> Vec<u8> {
    let mut rbsp = vec![5, payload.len() as u8];
    rbsp.extend(payload);
    rbsp.push(0x80);
    rbsp
}

/// Our position from an SEI NAL unit's body (after its header), if it's ours.
fn read_sei(body: &[u8]) -> Option<Position> {
    let rbsp = unescape(body);
    let (&kind, rest) = rbsp.split_first()?;
    let (&size, rest) = rest.split_first()?;
    if kind != 5 {
        return None;
    }
    Position::decode(rest.get(..usize::from(size))?)
}

/// Emulation prevention: never 00 00 followed by 00..03 inside a NAL unit.
fn escape(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + 4);
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

/// An H.265 NAL unit's type.
pub fn hevc_type(nal: &[u8]) -> u8 {
    (nal[0] >> 1) & 0x3F
}

// ---- AV1 OBUs -------------------------------------------------------------------

pub const OBU_SEQUENCE_HEADER: u8 = 1;
const OBU_TEMPORAL_DELIMITER: u8 = 2;
const OBU_FRAME_HEADER: u8 = 3;
const OBU_TILE_GROUP: u8 = 4;
const OBU_METADATA: u8 = 5;
const OBU_FRAME: u8 = 6;
const TEMPORAL_DELIMITER: &[u8] = &[OBU_TEMPORAL_DELIMITER << 3 | 0x02, 0];
const METADATA_ITUT_T35: u8 = 4;
/// T.35 country code (United States) and a provider code no one uses.
const T35_COUNTRY: u8 = 0xB5;
const T35_PROVIDER: [u8; 2] = [0x6D, 0x6C];

/// One OBU: its type, all of it, and its payload.
pub struct Obu<'a> {
    pub kind: u8,
    pub whole: &'a [u8],
    pub payload: &'a [u8],
}

/// The OBUs of an AV1 low-overhead byte stream (one without a size field
/// runs to the end).
pub fn obus(mut data: &[u8]) -> impl Iterator<Item = Obu<'_>> {
    std::iter::from_fn(move || {
        let &header = data.first()?;
        let kind = (header >> 3) & 0x0F;
        let mut at = 1 + usize::from(header & 0x04 != 0); // extension header
        let size = if header & 0x02 != 0 {
            let (size, n) = read_leb128(data.get(at..)?)?;
            at += n;
            size
        } else {
            data.len().saturating_sub(at)
        };
        let end = at.checked_add(size).filter(|e| *e <= data.len())?;
        let obu = Obu { kind, whole: &data[..end], payload: &data[at..end] };
        data = &data[end..];
        Some(obu)
    })
}

fn read_leb128(data: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0usize;
    for (i, &b) in data.iter().enumerate().take(8) {
        value |= usize::from(b & 0x7F) << (7 * i);
        if b & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

fn put_leb128(out: &mut Vec<u8>, mut value: usize) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

// ---- Headers on every keyframe -------------------------------------------------

/// Keeps the latest headers a stream has carried, and puts them on any
/// keyframe that lacks them: a viewer can only start at a keyframe that
/// comes with them, and not every encoder (or file) repeats them.
#[derive(Default)]
pub struct HeaderCache {
    codec: VideoCodec,
    headers: Vec<(u8, Vec<u8>)>,
}

impl HeaderCache {
    /// `frame`, with the headers it's missing if it's a keyframe.
    pub fn complete(&mut self, codec: VideoCodec, frame: Bytes, keyframe: bool) -> Bytes {
        if codec != self.codec {
            *self = Self { codec, headers: Vec::new() };
        }
        let present = codec.headers(&frame);
        for (kind, unit) in &present {
            match self.headers.iter_mut().find(|(k, _)| k == kind) {
                Some(h) => h.1 = unit.to_vec(),
                None => self.headers.push((*kind, unit.to_vec())),
            }
        }
        if !keyframe || self.headers.iter().all(|(k, _)| present.iter().any(|(p, _)| p == k)) {
            return frame;
        }
        // In order (VPS, SPS, PPS), before the rest.
        let mut headers = self.headers.clone();
        headers.sort_by_key(|(k, _)| *k);
        let mut out = BytesMut::with_capacity(frame.len() + 256);
        for (_, unit) in headers.iter().filter(|(k, _)| !present.iter().any(|(p, _)| p == k)) {
            if codec != VideoCodec::Av1 {
                out.put_slice(START_CODE);
            }
            out.put_slice(unit);
        }
        out.put_slice(&frame);
        out.freeze()
    }
}

// ---- Receiving ------------------------------------------------------------------

/// What one received packet produced.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pushed {
    /// A complete, decodable frame.
    pub frame: Option<Bytes>,
    /// Packets were lost; the caller should ask the sender for a keyframe.
    pub lost: bool,
}

enum Depacketizers {
    H264(H264Packet),
    H265(HevcDepacketizer),
    Av1(Av1Depacketizer),
}

impl Depacketizers {
    fn new(codec: VideoCodec) -> Self {
        match codec {
            VideoCodec::H264 => Self::H264(H264Packet::default()),
            VideoCodec::H265 => Self::H265(HevcDepacketizer::default()),
            VideoCodec::Av1 => Self::Av1(Av1Depacketizer::default()),
        }
    }

    fn depacketize(&mut self, payload: &Bytes) -> Option<Bytes> {
        match self {
            Self::H264(d) => d.depacketize(payload).ok(),
            Self::H265(d) => d.depacketize(payload),
            Self::Av1(d) => d.depacketize(payload).ok(),
        }
    }
}

/// Turns RTP payloads back into whole frames, for low latency:
///
/// - A frame is emitted as soon as its last packet (RTP marker bit) arrives.
/// - There's no jitter buffer: a sequence gap counts as loss. The damaged
///   frame is dropped and so is everything after it until the next keyframe,
///   since those frames would reference missing data and decode as garbage.
///   Retransmitted/reordered stragglers are ignored.
pub struct FrameAssembler {
    codec: VideoCodec,
    depacketizer: Depacketizers,
    next_seq: Option<u16>,
    frame: BytesMut,
    frame_damaged: bool,
    need_keyframe: bool,
}

impl FrameAssembler {
    pub fn new(codec: VideoCodec) -> Self {
        Self {
            codec,
            depacketizer: Depacketizers::new(codec),
            next_seq: None,
            frame: BytesMut::new(),
            frame_damaged: false,
            // Can't start decoding mid-stream.
            need_keyframe: true,
        }
    }

    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    /// Drop frames until the next keyframe (e.g. after the consumer fell behind
    /// and discarded data).
    pub fn require_keyframe(&mut self) {
        self.need_keyframe = true;
    }

    pub fn waiting_for_keyframe(&self) -> bool {
        self.need_keyframe
    }

    pub fn push(&mut self, seq: u16, marker: bool, payload: &Bytes) -> Pushed {
        let mut out = Pushed::default();

        if let Some(expected) = self.next_seq {
            let ahead = seq.wrapping_sub(expected);
            if ahead >= 0x8000 {
                return out; // older than expected: duplicate or late retransmission
            }
            if ahead > 0 {
                out.lost = true;
                self.frame_damaged = true;
                self.need_keyframe = true;
                // A half-received fragment can't be completed now.
                self.depacketizer = Depacketizers::new(self.codec);
            }
        }
        self.next_seq = Some(seq.wrapping_add(1));

        match self.depacketizer.depacketize(payload) {
            Some(data) => self.frame.extend_from_slice(&data),
            None => self.frame_damaged = true,
        }

        if marker {
            let frame = std::mem::take(&mut self.frame);
            let damaged = std::mem::replace(&mut self.frame_damaged, false);
            if !damaged && !frame.is_empty() && (!self.need_keyframe || self.codec.is_keyframe(&frame)) {
                self.need_keyframe = false;
                out.frame = Some(frame.freeze());
            }
        }
        out
    }
}

/// H.265 over RTP (RFC 7798) back to Annex B: single NAL units,
/// aggregation packets and fragmentation units (no DONL: never negotiated).
#[derive(Default)]
struct HevcDepacketizer {
    /// A fragmented NAL unit being put together.
    fragment: Option<BytesMut>,
}

impl HevcDepacketizer {
    fn depacketize(&mut self, payload: &Bytes) -> Option<Bytes> {
        const AGGREGATION: u8 = 48;
        const FRAGMENT: u8 = 49;
        const PACI: u8 = 50;
        if payload.len() < 3 {
            return None;
        }
        let mut out = BytesMut::new();
        match hevc_type(payload) {
            AGGREGATION => {
                let mut rest = &payload[2..];
                while rest.len() >= 2 {
                    let size = usize::from(u16::from_be_bytes([rest[0], rest[1]]));
                    let nal = rest.get(2..2 + size)?;
                    out.put_slice(START_CODE);
                    out.put_slice(nal);
                    rest = &rest[2 + size..];
                }
            }
            FRAGMENT => {
                let fu = payload[2];
                let (start, end, kind) = (fu & 0x80 != 0, fu & 0x40 != 0, fu & 0x3F);
                if start {
                    let mut nal = BytesMut::with_capacity(payload.len() * 4);
                    nal.put_u8((payload[0] & 0x81) | (kind << 1));
                    nal.put_u8(payload[1]);
                    self.fragment = Some(nal);
                }
                // A middle or end without its start: the start was lost.
                let nal = self.fragment.as_mut()?;
                nal.put_slice(&payload[3..]);
                if end {
                    out.put_slice(START_CODE);
                    out.put_slice(&self.fragment.take()?);
                }
            }
            PACI => {}
            _ => {
                out.put_slice(START_CODE);
                out.put_slice(payload);
            }
        }
        Some(out.freeze())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtc::rtp::packetizer::Payloader;

    const H264_IDR: &[u8] = &[0, 0, 0, 1, 0x09, 0xF0, 0, 0, 0, 1, 0x67, 0x42, 0xC0, 0x1F, 0, 0, 1, 0x68, 1, 0, 0, 1, 0x65, 0x88, 0x84, 0];
    // AUD, VPS, SPS, PPS, CRA slice.
    const HEVC_CRA: &[u8] = &[
        0, 0, 0, 1, 0x46, 1, 0x50, 0, 0, 0, 1, 0x40, 1, 0x0C, 0, 0, 0, 1, 0x42, 1, 1, 0, 0, 0, 1, 0x44, 1, 0xC1, 0, 0, 0, 1,
        0x2A, 1, 0xAF, 0x05,
    ];
    const HEVC_TRAIL: &[u8] = &[0, 0, 0, 1, 0x02, 1, 0xD0, 0x10];

    /// TD, sequence header, key frame; then TD, inter frame.
    fn av1_key() -> Vec<u8> {
        vec![0x12, 0, 0x0A, 3, 0, 0, 0, 0x32, 2, 0x10, 0xAA]
    }
    fn av1_inter() -> Vec<u8> {
        vec![0x12, 0, 0x32, 2, 0x30, 0xBB]
    }

    #[test]
    fn keyframes() {
        assert!(VideoCodec::H264.is_keyframe(H264_IDR));
        assert!(VideoCodec::H265.is_keyframe(HEVC_CRA));
        assert!(!VideoCodec::H265.is_keyframe(HEVC_TRAIL));
        assert!(VideoCodec::Av1.is_keyframe(&av1_key()));
        assert!(!VideoCodec::Av1.is_keyframe(&av1_inter()));
    }

    #[test]
    fn positions_round_trip_in_every_codec() {
        let frames: [(VideoCodec, Vec<u8>); 3] =
            [(VideoCodec::H264, H264_IDR.to_vec()), (VideoCodec::H265, HEVC_CRA.to_vec()), (VideoCodec::Av1, av1_key())];
        for (codec, frame) in frames {
            for p in [Position::at(0.0), Position { shown: 300.125, decoded: 300.0, run: 7 }, Position::at(1.0e-300)] {
                let sent = codec.prepare(&frame, Some(p));
                assert_eq!(codec.read_position(&sent), Some(p), "{codec:?}");
                assert!(codec.is_keyframe(&sent));
                assert!(!sent.windows(codec.frame_end().len()).any(|w| w == codec.frame_end()), "delimiters dropped");
            }
            assert_eq!(codec.read_position(&codec.prepare(&frame, None)), None);
        }
        // The SEI goes after the parameter sets, before the slice.
        let sent = VideoCodec::H265.prepare(HEVC_CRA, Some(Position::at(1.0)));
        let types: Vec<u8> = nal_units(&sent).map(hevc_type).collect();
        assert_eq!(types, vec![32, 33, 34, 39, 21]);
        // Metadata after the sequence header, before the frame.
        let sent = VideoCodec::Av1.prepare(&av1_key(), Some(Position::at(1.0)));
        let kinds: Vec<u8> = obus(&sent).map(|o| o.kind).collect();
        assert_eq!(kinds, vec![OBU_SEQUENCE_HEADER, OBU_METADATA, OBU_FRAME]);
    }

    #[test]
    fn reads_the_old_one_time_positions() {
        let mut sei = vec![5, 24];
        sei.extend(POSITION_UUID);
        sei.extend(2.5f64.to_be_bytes());
        sei.push(0x80);
        let frame = [&[0u8, 0, 0, 1, 6][..], &escape(&sei), &[0, 0, 0, 1, 0x65, 1]].concat();
        assert_eq!(VideoCodec::H264.read_position(&frame), Some(Position::at(2.5)));
    }

    #[test]
    fn older_viewers_still_read_the_shown_time() {
        // v0.1.4's reader: the first SEI whose message is exactly UUID + f64.
        fn v014_read(annex_b: &[u8]) -> Option<f64> {
            nal_units(annex_b).filter(|nal| nal[0] & 0x1F == 6).find_map(|nal| {
                let rbsp = unescape(&nal[1..]);
                let rest = rbsp.strip_prefix(&[5, 24])?;
                let value = rest.strip_prefix(POSITION_UUID.as_slice())?;
                Some(f64::from_be_bytes(value.get(..8)?.try_into().ok()?))
            })
        }
        let p = Position { shown: 42.5, decoded: 42.0, run: 3 };
        let sent = VideoCodec::H264.prepare(H264_IDR, Some(p));
        assert_eq!(v014_read(&sent), Some(42.5));
        assert_eq!(VideoCodec::H264.read_position(&sent), Some(p), "the full one comes first");
    }

    #[test]
    fn keyframes_get_the_headers_they_lack() {
        let mut cache = HeaderCache::default();
        let key = Bytes::from_static(HEVC_CRA);
        assert_eq!(cache.complete(VideoCodec::H265, key.clone(), true), key);
        // A keyframe with only its slice gets VPS, SPS and PPS in front.
        let bare = Bytes::from_static(&[0, 0, 0, 1, 0x2A, 1, 0xAF, 0x05]);
        let completed = cache.complete(VideoCodec::H265, bare.clone(), true);
        let types: Vec<u8> = nal_units(&completed).map(hevc_type).collect();
        assert_eq!(types, vec![32, 33, 34, 21]);
        assert_eq!(cache.complete(VideoCodec::H265, Bytes::from_static(HEVC_TRAIL), false), HEVC_TRAIL);

        let mut cache = HeaderCache::default();
        cache.complete(VideoCodec::Av1, Bytes::from(av1_key()), true);
        let bare = Bytes::from_static(&[0x32, 2, 0x10, 0xAA]);
        let kinds: Vec<u8> = obus(&cache.complete(VideoCodec::Av1, bare, true)).map(|o| o.kind).collect();
        assert_eq!(kinds, vec![OBU_SEQUENCE_HEADER, OBU_FRAME]);
    }

    /// Through the RTP payloaders and back, in small packets.
    fn round_trip(codec: VideoCodec, frame: &[u8], payloader: &mut dyn Payloader) -> Option<Bytes> {
        let mut assembler = FrameAssembler::new(codec);
        let packets = payloader.payload(12, &Bytes::copy_from_slice(frame)).unwrap();
        let n = packets.len();
        let mut out = None;
        for (i, p) in packets.into_iter().enumerate() {
            out = assembler.push(i as u16, i + 1 == n, &p).frame.or(out);
        }
        out
    }

    #[test]
    fn hevc_survives_rtp() {
        let sent = VideoCodec::H265.prepare(HEVC_CRA, Some(Position::at(7.0)));
        let got = round_trip(VideoCodec::H265, &sent, &mut rtc::rtp::codec::h265::HevcPayloader).expect("a frame");
        assert_eq!(got, sent, "fragmented and aggregated NAL units come back whole");
    }

    #[test]
    fn av1_survives_rtp() {
        let sent = VideoCodec::Av1.prepare(&av1_key(), Some(Position::at(7.0)));
        let got = round_trip(VideoCodec::Av1, &sent, &mut rtc::rtp::codec::av1::Av1Payloader::default()).expect("a frame");
        assert_eq!(VideoCodec::Av1.read_position(&got), Some(Position::at(7.0)));
        assert!(VideoCodec::Av1.is_keyframe(&got));
    }

    #[test]
    fn loss_waits_for_a_keyframe() {
        let mut a = FrameAssembler::new(VideoCodec::H265);
        // Single NAL unit packets (no start codes).
        let cra = Bytes::from_static(&[0x2A, 1, 0xAF, 0x05]);
        let trail = Bytes::from_static(&[0x02, 1, 0xD0, 0x10]);
        assert!(a.push(1, true, &trail).frame.is_none(), "can't start on a P-frame");
        assert!(a.push(2, true, &cra).frame.is_some());
        assert!(a.push(4, true, &trail).lost);
        assert!(a.push(5, true, &trail).frame.is_none());
        assert!(a.push(6, true, &cra).frame.is_some());
    }
}
