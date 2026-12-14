//! Checksummed framing shared by the write-ahead log and the hint logs.
//!
//! Each frame is `len: u32 LE | crc32(payload): u32 LE | payload`. A frame cut short by a
//! crash (a "torn write") or with a wrong checksum marks the end of the valid log.

use tidedb_types::Record;

const HEADER: usize = 8;
/// Upper bound on a frame, to reject garbage lengths quickly.
pub const MAX_FRAME: usize = 64 * 1024 * 1024;

/// Appends one frame holding `payload` to `out`.
pub fn encode_frame(payload: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(payload).to_le_bytes());
    out.extend_from_slice(payload);
}

/// Encodes a record with postcard and frames it.
pub fn record_frame(record: &Record) -> Vec<u8> {
    let payload = postcard::to_allocvec(record).expect("records always serialize");
    let mut out = Vec::with_capacity(payload.len() + HEADER);
    encode_frame(&payload, &mut out);
    out
}

/// How a sequence of frames ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameEnd {
    /// The data ended exactly on a frame boundary.
    Clean,
    /// The last frame was cut short, typically by a crash during the write.
    Torn,
    /// A frame failed its checksum or had an impossible length.
    Corrupt,
}

/// Splits `data` into frame payloads, stopping at the first torn or corrupt frame.
pub fn decode_frames(data: &[u8]) -> (Vec<&[u8]>, FrameEnd) {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        let rest = &data[pos..];
        if rest.is_empty() {
            return (out, FrameEnd::Clean);
        }
        if rest.len() < HEADER {
            return (out, FrameEnd::Torn);
        }
        let len = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        let crc = u32::from_le_bytes(rest[4..8].try_into().unwrap());
        if len > MAX_FRAME {
            return (out, FrameEnd::Corrupt);
        }
        if rest.len() < HEADER + len {
            return (out, FrameEnd::Torn);
        }
        let payload = &rest[HEADER..HEADER + len];
        if crc32fast::hash(payload) != crc {
            return (out, FrameEnd::Corrupt);
        }
        out.push(payload);
        pos += HEADER + len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_torn_tail() {
        let mut buf = Vec::new();
        encode_frame(b"one", &mut buf);
        encode_frame(b"two", &mut buf);
        let (frames, end) = decode_frames(&buf);
        assert_eq!(frames, vec![&b"one"[..], &b"two"[..]]);
        assert_eq!(end, FrameEnd::Clean);

        let (frames, end) = decode_frames(&buf[..buf.len() - 1]);
        assert_eq!(frames, vec![&b"one"[..]]);
        assert_eq!(end, FrameEnd::Torn);

        let (frames, end) = decode_frames(&buf[..13]);
        assert_eq!(frames.len(), 1);
        assert_eq!(end, FrameEnd::Torn);
    }

    #[test]
    fn corrupt_frame_stops_decoding() {
        let mut buf = Vec::new();
        encode_frame(b"one", &mut buf);
        encode_frame(b"two", &mut buf);
        let last = buf.len() - 1;
        buf[last] ^= 0xff;
        let (frames, end) = decode_frames(&buf);
        assert_eq!(frames, vec![&b"one"[..]]);
        assert_eq!(end, FrameEnd::Corrupt);
    }
}
