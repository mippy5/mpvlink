//! A minimal live Matroska writer for one track: how received media is
//! handed to mpv. Opus audio (as WebM) always; video (H.264, H.265 or AV1)
//! when the stream should play on the streamed file's timeline (viewers
//! choosing subtitle tracks need that; raw video has no timestamps).
//!
//! The stream is a header (EBML header, a Segment of unknown size, Info and
//! Tracks) followed by one Cluster per packet or frame. Clusters are
//! self-contained, so packets can be dropped anywhere to keep latency down.

use mpvlink_rtc::codec::{OBU_SEQUENCE_HEADER, VideoCodec, hevc_type, obus};
use mpvlink_rtc::h264::nal_units;

/// Video timestamps count tenths of a millisecond: the start of a stream
/// is squeezed (see `stream::VideoFormat`), and frames there are still
/// apart at high frame rates.
pub const VIDEO_TICKS_PER_SECOND: f64 = 10_000.0;

/// Opus at 48 kHz (always, for Opus), stereo (what the sender encodes).
pub const CHANNELS: u8 = 2;
/// Samples the decoder drops at the start (libopus' usual encoder delay).
const PRE_SKIP: u16 = 312;

/// The stream header: everything before the first audio packet.
pub fn header() -> Vec<u8> {
    let audio = [
        element(0xB5, &48_000f64.to_be_bytes()), // SamplingFrequency
        element(0x9F, &uint(CHANNELS.into())),   // Channels
    ]
    .concat();
    let track = [
        element(0xD7, &uint(1)),       // TrackNumber
        element(0x73C5, &uint(1)),     // TrackUID
        element(0x83, &uint(2)),       // TrackType: audio
        element(0x86, b"A_OPUS"),      // CodecID
        element(0x63A2, &opus_head()), // CodecPrivate
        element(0xE1, &audio),         // Audio
    ]
    .concat();
    stream_header(b"webm", &track, 1_000_000)
}

/// The header of a video stream in `codec`, from a keyframe that carries
/// the codec's headers (None if it doesn't: the stream can't start there).
pub fn video_header(codec: VideoCodec, keyframe: &[u8]) -> Option<Vec<u8>> {
    let headers = codec.headers(keyframe);
    let find = |kind: u8| headers.iter().find(|(k, _)| *k == kind).map(|(_, unit)| *unit);
    let (id, private): (&[u8], Vec<u8>) = match codec {
        VideoCodec::H264 => (b"V_MPEG4/ISO/AVC", avc_config(find(7)?, find(8)?)),
        VideoCodec::H265 => (b"V_MPEGH/ISO/HEVC", hevc_config(find(32)?, find(33)?, find(34)?)),
        VideoCodec::Av1 => (b"V_AV1", av1_config(find(OBU_SEQUENCE_HEADER)?)),
    };
    let track = [
        element(0xD7, &uint(1)),   // TrackNumber
        element(0x73C5, &uint(1)), // TrackUID
        element(0x83, &uint(1)),   // TrackType: video
        element(0x86, id),         // CodecID
        element(0x63A2, &private), // CodecPrivate
    ]
    .concat();
    Some(stream_header(b"matroska", &track, (1e9 / VIDEO_TICKS_PER_SECOND) as u64))
}

/// A Cluster holding one video frame at `ticks` ([`VIDEO_TICKS_PER_SECOND`]).
pub fn video_cluster(codec: VideoCodec, ticks: u64, keyframe: bool, frame: &[u8]) -> Vec<u8> {
    // SimpleBlock: track 1, timecode 0 relative to the cluster, flags.
    let mut block = vec![0x81, 0x00, 0x00, if keyframe { 0x80 } else { 0x00 }];
    match codec {
        // Matroska's H.264 and H.265 are length-prefixed; access unit
        // delimiters (which only mattered to Annex B parsing) are left out.
        VideoCodec::H264 | VideoCodec::H265 => {
            let delimiter = |n: &[u8]| if codec == VideoCodec::H264 { n[0] & 0x1F == 9 } else { hevc_type(n) == 35 };
            for nal in nal_units(frame).filter(|n| !delimiter(n)) {
                block.extend((nal.len() as u32).to_be_bytes());
                block.extend_from_slice(nal);
            }
        }
        // OBUs as they are, without temporal delimiters.
        VideoCodec::Av1 => {
            for obu in obus(frame).filter(|o| o.kind != 2) {
                block.extend_from_slice(obu.whole);
            }
        }
    }
    let body = [element(0xE7, &uint(ticks)), element(0xA3, &block)].concat();
    element(0x1F43B675, &body)
}

/// AVCDecoderConfigurationRecord (ISO 14496-15): profile and level from
/// the SPS, 4-byte NAL lengths, one SPS and one PPS.
fn avc_config(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut out = vec![1, sps.get(1).copied().unwrap_or(66), sps.get(2).copied().unwrap_or(0), sps.get(3).copied().unwrap_or(31)];
    out.push(0xFF); // 6 reserved bits, lengthSizeMinusOne = 3
    out.push(0xE1); // 3 reserved bits, one SPS
    out.extend((sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1); // one PPS
    out.extend((pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    out
}

/// HEVCDecoderConfigurationRecord (ISO 14496-15): the profile, tier and
/// level from the SPS, 4-byte NAL lengths, and the VPS, SPS and PPS.
/// (Decoders take the rest from the parameter sets themselves.)
fn hevc_config(vps: &[u8], sps: &[u8], pps: &[u8]) -> Vec<u8> {
    // profile_tier_level's general part: 12 bytes after the NAL header and
    // one byte of ids (emulation prevention can't occur this early in
    // practice, but is undone anyway).
    let sps_body: Vec<u8> = unescape(sps.get(2..).unwrap_or_default());
    let mut ptl = sps_body.get(1..13).map(<[u8]>::to_vec).unwrap_or_else(|| vec![0; 12]);
    ptl.resize(12, 0);
    let mut out = vec![1];
    out.extend(&ptl); // profile space/tier/idc, compatibility flags, constraint flags, level
    out.extend([0xF0, 0x00]); // min_spatial_segmentation_idc = 0
    out.push(0xFC); // parallelismType = 0
    out.push(0xFD); // chroma_format_idc = 1 (4:2:0)
    out.push(0xF8); // bit_depth_luma_minus8
    out.push(0xF8); // bit_depth_chroma_minus8
    out.extend([0, 0]); // avgFrameRate
    out.push(0x0F); // constantFrameRate 0, one temporal layer, nested, lengthSizeMinusOne = 3
    out.push(3); // arrays: VPS, SPS, PPS
    for (kind, nal) in [(32u8, vps), (33, sps), (34, pps)] {
        out.push(0x80 | kind); // array_completeness
        out.extend(1u16.to_be_bytes());
        out.extend((nal.len() as u16).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

/// AV1CodecConfigurationRecord: the sequence header's profile, then the
/// sequence header itself (decoders read the details from that).
fn av1_config(sequence_header: &[u8]) -> Vec<u8> {
    let profile = obus(sequence_header).next().and_then(|o| o.payload.first().copied()).map_or(0, |b| b >> 5);
    // marker + version 1; profile (level unknown: 0); 4:2:0 subsampling; no delay info.
    let mut out = vec![0x81, profile << 5, 0x0C, 0];
    out.extend_from_slice(sequence_header);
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

/// `scale_ns`: nanoseconds per timestamp unit.
fn stream_header(doc_type: &[u8], track: &[u8], scale_ns: u64) -> Vec<u8> {
    let ebml = [
        element(0x4286, &uint(1)),     // EBMLVersion
        element(0x42F7, &uint(1)),     // EBMLReadVersion
        element(0x42F2, &uint(4)),     // EBMLMaxIDLength
        element(0x42F3, &uint(8)),     // EBMLMaxSizeLength
        element(0x4282, doc_type),     // DocType
        element(0x4287, &uint(4)),     // DocTypeVersion
        element(0x4285, &uint(2)),     // DocTypeReadVersion
    ]
    .concat();
    let info = [
        element(0x2AD7B1, &uint(scale_ns)), // TimecodeScale
        element(0x4D80, b"mpvlink"),         // MuxingApp
        element(0x5741, b"mpvlink"),         // WritingApp
    ]
    .concat();
    let tracks = element(0xAE, track); // TrackEntry

    let mut out = element(0x1A45DFA3, &ebml);
    out.extend(id(0x18538067)); // Segment, of unknown size: it's live
    out.extend([0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    out.extend(element(0x1549A966, &info));
    out.extend(element(0x1654AE6B, &tracks));
    out
}

/// A Cluster holding one Opus packet that starts at `timecode_ms`.
pub fn cluster(timecode_ms: u64, packet: &[u8]) -> Vec<u8> {
    // SimpleBlock: track 1, timecode 0 relative to the cluster, keyframe.
    let mut block = vec![0x81, 0x00, 0x00, 0x80];
    block.extend_from_slice(packet);
    let body = [element(0xE7, &uint(timecode_ms)), element(0xA3, &block)].concat();
    element(0x1F43B675, &body)
}

/// The Opus identification header (RFC 7845 5.1), Matroska's CodecPrivate.
fn opus_head() -> Vec<u8> {
    let mut head = b"OpusHead".to_vec();
    head.push(1); // version
    head.push(CHANNELS);
    head.extend(PRE_SKIP.to_le_bytes());
    head.extend(48_000u32.to_le_bytes()); // original sample rate
    head.extend(0i16.to_le_bytes()); // output gain
    head.push(0); // channel mapping family: mono/stereo
    head
}

/// An element: ID, size (always the 8-byte form, which is valid and simple),
/// payload.
fn element(element_id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = id(element_id);
    out.push(0x01);
    out.extend(&(payload.len() as u64).to_be_bytes()[1..]);
    out.extend_from_slice(payload);
    out
}

/// Element IDs are written as-is, without leading zero bytes.
fn id(element_id: u32) -> Vec<u8> {
    let bytes = element_id.to_be_bytes();
    let skip = bytes.iter().take_while(|b| **b == 0).count();
    bytes[skip..].to_vec()
}

/// An unsigned integer in as few bytes as possible (at least one).
fn uint(value: u64) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    let skip = bytes.iter().take_while(|b| **b == 0).count().min(7);
    bytes[skip..].to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_elements() {
        assert_eq!(uint(0), [0]);
        assert_eq!(uint(1_000_000), [0x0F, 0x42, 0x40]);
        assert_eq!(id(0xA3), [0xA3]);
        assert_eq!(id(0x1A45DFA3), [0x1A, 0x45, 0xDF, 0xA3]);
        assert_eq!(element(0xE7, &[5]), [0xE7, 0x01, 0, 0, 0, 0, 0, 0, 1, 5]);
    }

    #[test]
    fn header_and_cluster_shape() {
        let h = header();
        assert_eq!(&h[..4], [0x1A, 0x45, 0xDF, 0xA3], "starts with the EBML magic");
        assert!(h.windows(6).any(|w| w == b"A_OPUS"));
        assert!(h.windows(8).any(|w| w == b"OpusHead"));
        let c = cluster(40, &[0xFC, 9]);
        assert_eq!(&c[..4], [0x1F, 0x43, 0xB6, 0x75]);
        assert!(c.ends_with(&[0x81, 0, 0, 0x80, 0xFC, 9]));
    }

    #[test]
    fn video_headers_need_the_codecs_headers() {
        // VPS, SPS (escaped as in a real stream), PPS, a CRA slice.
        let sps = [0x42, 1, 1, 1, 0x60, 0, 0, 3, 0, 0x90, 0, 0, 3, 0, 0, 3, 0, 0x5D];
        let hevc = [&[0, 0, 0, 1, 0x40, 1, 0x0C, 0, 0, 0, 1][..], &sps, &[0, 0, 0, 1, 0x44, 1, 0xC1], &[0, 0, 0, 1, 0x2A, 1, 0xAF]].concat();
        let h = video_header(VideoCodec::H265, &hevc).expect("VPS, SPS and PPS are there");
        assert!(h.windows(16).any(|w| w == b"V_MPEGH/ISO/HEVC"));
        // Profile (Main = 1) and level (0x5D = 3.1) copied from the SPS.
        let private = h.windows(2).position(|w| w == [0x63, 0xA2]).unwrap() + 2 + 8;
        assert_eq!((h[private], h[private + 1], h[private + 12]), (1, 0x01, 0x5D));
        assert_eq!(video_header(VideoCodec::H265, &hevc[hevc.len() - 7..]), None, "a slice alone");

        let av1 = [0x0A, 3, 0x20, 0, 0, 0x32, 2, 0x10, 0xAA];
        let h = video_header(VideoCodec::Av1, &av1).expect("a sequence header");
        assert!(h.windows(5).any(|w| w == b"V_AV1"));
        assert!(h.windows(6).any(|w| w == [0x81, 1 << 5, 0x0C, 0, 0x0A, 3]), "av1C: profile 1, then the sequence header");
        let c = video_cluster(VideoCodec::Av1, 0, true, &[0x12, 0, 0x32, 2, 0x10, 0xAA]);
        assert!(c.ends_with(&[0x81, 0, 0, 0x80, 0x32, 2, 0x10, 0xAA]), "temporal delimiter left out");
    }
}
