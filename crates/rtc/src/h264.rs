//! Annex B byte streams (H.264 and H.265): NAL units after start codes.

use bytes::{BufMut, Bytes, BytesMut};

pub const START_CODE: &[u8] = &[0, 0, 0, 1];

const NAL_IDR: u8 = 5;

/// Split an Annex B byte stream into NAL units (without start codes).
pub fn nal_units(mut data: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        // Skip to just past the next start code (00 00 01; a 4-byte code is a 3-byte one plus a zero).
        let start = data.windows(3).position(|w| w == [0, 0, 1])? + 3;
        data = &data[start..];
        let end = data.windows(3).position(|w| w == [0, 0, 1] || w == [0, 0, 0]).unwrap_or(data.len());
        let nal = &data[..end];
        data = &data[end..];
        Some(nal)
    })
    .filter(|nal| !nal.is_empty())
}

/// Does this Annex B frame contain an IDR slice (i.e. can decoding start here)?
pub fn is_keyframe(annex_b: &[u8]) -> bool {
    nal_units(annex_b).any(|nal| nal[0] & 0x1F == NAL_IDR)
}

/// Convert an Annex B frame to a list of NAL units with 4-byte start codes,
/// which is the form `TrackLocalStaticSample` packetizes from, leaving out
/// NAL units of the types in `skip`.
pub fn normalize_start_codes(annex_b: &[u8], skip: &[u8]) -> Bytes {
    let mut out = BytesMut::with_capacity(annex_b.len() + 16);
    for nal in nal_units(annex_b).filter(|nal| !skip.contains(&(nal[0] & 0x1F))) {
        out.put_slice(START_CODE);
        out.put_slice(nal);
    }
    out.freeze()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_nal_units() {
        let stream = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4];
        let nals: Vec<_> = nal_units(&stream).collect();
        assert_eq!(nals, vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 4][..]]);
        assert!(is_keyframe(&stream));
        assert!(!is_keyframe(&[0, 0, 1, 0x41, 9]));
    }

    #[test]
    fn normalizes_three_byte_start_codes() {
        let out = normalize_start_codes(&[0, 0, 1, 0x67, 1, 0, 0, 1, 0x65, 2], &[]);
        assert_eq!(&out[..], &[0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x65, 2]);
    }

    #[test]
    fn leaves_out_skipped_nal_types() {
        // AUD, SPS, IDR -> SPS, IDR
        let out = normalize_start_codes(&[0, 0, 0, 1, 0x09, 0xF0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x65, 2], &[9]);
        assert_eq!(&out[..], &[0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x65, 2]);
    }
}
