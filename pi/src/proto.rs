//! Network format shared by the PC app and the Raspberry Pi. Both sides keep a
//! copy of this file; change them together.
//!
//! Everything travels over plain UDP. On a home LAN bandwidth is cheap and the
//! enemy is *latency*, so the design choices are:
//!
//! * **Audio** is raw 16-bit PCM (no codec = no codec delay, no CPU cost), sent
//!   in tiny packets (5 ms by default). Each packet also carries a copy of the
//!   *previous* packet, so a single lost packet (common on Wi-Fi) is recovered
//!   for free without any retransmission round trip.
//! * **Video** is JPEG frames (usually passed straight through from the webcam,
//!   which already produces MJPEG), split into MTU-sized chunks. The Pi asks for
//!   missing chunks again; if they don't come in time, the frame is dropped and
//!   the next one is ~33 ms away.
//! * **Discovery**: the PC broadcasts a small "where are you?" packet and the Pi
//!   answers, so you don't have to type IP addresses.
//!
//! Nothing is encrypted or authenticated: use it only on a network you trust.

/// Marks a packet as ours. Arbitrary, but both sides must agree.
pub const MAGIC: [u8; 2] = *b"RL";
pub const VERSION: u8 = 1;

pub const AUDIO_PORT: u16 = 47_000;
pub const VIDEO_PORT: u16 = 47_001;
pub const DISCOVERY_PORT: u16 = 47_002;

/// Payload bytes per video chunk. Keeps every datagram under a 1500-byte MTU so
/// the IP layer never fragments (fragment loss would kill the whole datagram).
pub const VIDEO_CHUNK: usize = 1400;

pub const KIND_AUDIO: u8 = 1;
pub const KIND_VIDEO: u8 = 2;
pub const KIND_DISCOVER: u8 = 3;
pub const KIND_DISCOVER_REPLY: u8 = 4;
/// Pi -> PC, on the audio port, once a second: "I'm here, send me the stream".
/// Finds the PC even when its own broadcasts don't reach the Pi.
pub const KIND_SUBSCRIBE: u8 = 5;

/// Pi -> PC, on the video port: "send me these pieces of this frame again".
pub const KIND_RESEND: u8 = 6;

/// Pi -> PC, on the audio port: whether the computer is using the webcam and mic
/// right now. Sent once a second and the moment it changes.
pub const KIND_IN_USE: u8 = 7;

/// Common 4-byte prefix: magic, version, kind.
const PREFIX: usize = 4;

fn prefix(kind: u8, out: &mut Vec<u8>) {
    out.extend_from_slice(&MAGIC);
    out.push(VERSION);
    out.push(kind);
}

/// Returns the packet kind if the prefix is valid.
pub fn kind_of(buf: &[u8]) -> Option<u8> {
    if buf.len() >= PREFIX && buf[0..2] == MAGIC && buf[2] == VERSION {
        Some(buf[3])
    } else {
        None
    }
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

// ---------------------------------------------------------------- audio ----

/// Audio packet layout (little endian):
///
/// ```text
/// prefix(4) session u32 | seq u32 | sample_rate u32 | frames u16 | prev_frames u16
/// | frames * i16 (current block) | prev_frames * i16 (copy of block seq-1)
/// ```
/// Audio is always mono on the wire (a mic is mono anyway).
pub const AUDIO_HEADER: usize = PREFIX + 4 + 4 + 4 + 2 + 2;

#[derive(Debug, Clone, PartialEq)]
pub struct AudioPacket<'a> {
    pub session: u32,
    pub seq: u32,
    pub sample_rate: u32,
    /// Raw little-endian i16 samples for block `seq`.
    pub current: &'a [u8],
    /// Raw little-endian i16 samples for block `seq - 1` (may be empty).
    pub previous: &'a [u8],
}

pub fn encode_audio(
    out: &mut Vec<u8>,
    session: u32,
    seq: u32,
    sample_rate: u32,
    current: &[i16],
    previous: &[i16],
) {
    out.clear();
    prefix(KIND_AUDIO, out);
    out.extend_from_slice(&session.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(current.len() as u16).to_le_bytes());
    out.extend_from_slice(&(previous.len() as u16).to_le_bytes());
    for s in current.iter().chain(previous) {
        out.extend_from_slice(&s.to_le_bytes());
    }
}

pub fn decode_audio(buf: &[u8]) -> Option<AudioPacket<'_>> {
    if kind_of(buf)? != KIND_AUDIO || buf.len() < AUDIO_HEADER {
        return None;
    }
    let session = u32_at(buf, 4);
    let seq = u32_at(buf, 8);
    let sample_rate = u32_at(buf, 12);
    let n = u16_at(buf, 16) as usize * 2;
    let p = u16_at(buf, 18) as usize * 2;
    if buf.len() != AUDIO_HEADER + n + p || sample_rate == 0 {
        return None;
    }
    Some(AudioPacket {
        session,
        seq,
        sample_rate,
        current: &buf[AUDIO_HEADER..AUDIO_HEADER + n],
        previous: &buf[AUDIO_HEADER + n..],
    })
}

/// Converts raw little-endian i16 bytes into f32 samples in [-1, 1].
pub fn pcm_bytes_to_f32(bytes: &[u8], out: &mut Vec<f32>) {
    out.extend(
        bytes
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0),
    );
}

// ---------------------------------------------------------------- video ----

/// Video chunk layout:
///
/// ```text
/// prefix(4) session u32 | frame_id u32 | chunk_index u16 | chunk_count u16 | data
/// ```
pub const VIDEO_HEADER: usize = PREFIX + 4 + 4 + 2 + 2;

#[derive(Debug, Clone, PartialEq)]
pub struct VideoChunk<'a> {
    pub session: u32,
    pub frame_id: u32,
    pub index: u16,
    pub count: u16,
    pub data: &'a [u8],
}

/// Splits one JPEG frame into datagrams and hands each to `send`.
pub fn for_each_video_chunk(
    session: u32,
    frame_id: u32,
    jpeg: &[u8],
    scratch: &mut Vec<u8>,
    mut send: impl FnMut(&[u8]),
) {
    let mut i = 0;
    while encode_video_chunk(scratch, session, frame_id, jpeg, i) {
        send(scratch);
        i += 1;
    }
}

/// Builds piece `index` of a frame. False if there is no such piece.
pub fn encode_video_chunk(out: &mut Vec<u8>, session: u32, frame_id: u32, jpeg: &[u8], index: u16) -> bool {
    let count = jpeg.len().div_ceil(VIDEO_CHUNK);
    let Some(data) = jpeg.chunks(VIDEO_CHUNK).nth(index as usize) else { return false };
    if count > u16::MAX as usize {
        return false;
    }
    out.clear();
    prefix(KIND_VIDEO, out);
    out.extend_from_slice(&session.to_le_bytes());
    out.extend_from_slice(&frame_id.to_le_bytes());
    out.extend_from_slice(&index.to_le_bytes());
    out.extend_from_slice(&(count as u16).to_le_bytes());
    out.extend_from_slice(data);
    true
}

pub fn encode_in_use(out: &mut Vec<u8>, camera: bool, mic: bool) {
    out.clear();
    prefix(KIND_IN_USE, out);
    out.push(camera as u8 | (mic as u8) << 1);
}

/// (camera, mic)
pub fn decode_in_use(buf: &[u8]) -> Option<(bool, bool)> {
    let flags = (kind_of(buf)? == KIND_IN_USE).then(|| buf.get(PREFIX))??;
    Some((flags & 1 != 0, flags & 2 != 0))
}

pub fn encode_resend(out: &mut Vec<u8>, session: u32, frame_id: u32, missing: &[u16]) {
    out.clear();
    prefix(KIND_RESEND, out);
    out.extend_from_slice(&session.to_le_bytes());
    out.extend_from_slice(&frame_id.to_le_bytes());
    for i in missing.iter().take(600) {
        out.extend_from_slice(&i.to_le_bytes());
    }
}

/// (session, frame, wanted pieces)
pub fn decode_resend(buf: &[u8]) -> Option<(u32, u32, impl Iterator<Item = u16> + '_)> {
    if kind_of(buf)? != KIND_RESEND || buf.len() < 12 {
        return None;
    }
    let wanted = buf[12..].chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    Some((u32_at(buf, 4), u32_at(buf, 8), wanted))
}

pub fn decode_video(buf: &[u8]) -> Option<VideoChunk<'_>> {
    if kind_of(buf)? != KIND_VIDEO || buf.len() < VIDEO_HEADER {
        return None;
    }
    let c = VideoChunk {
        session: u32_at(buf, 4),
        frame_id: u32_at(buf, 8),
        index: u16_at(buf, 12),
        count: u16_at(buf, 14),
        data: &buf[VIDEO_HEADER..],
    };
    (c.count > 0 && c.index < c.count).then_some(c)
}

/// Reassembles chunks into whole frames. Only the newest frame is kept in
/// flight: as soon as a chunk of a newer frame shows up, an unfinished older
/// frame is abandoned (waiting for it would only add latency).
#[derive(Default)]
pub struct FrameAssembler {
    session: u32,
    frame_id: u32,
    count: u16,
    received: u16,
    have: Vec<bool>,
    parts: Vec<Vec<u8>>,
    active: bool,
    started: bool,
    pub dropped: u64,
    pub completed: u64,
}

impl FrameAssembler {
    /// The unfinished frame and the pieces it still lacks: (session, frame, pieces).
    pub fn missing(&self) -> Option<(u32, u32, Vec<u16>)> {
        let lost = (0..self.count).filter(|&i| !self.have[i as usize]).collect();
        self.active.then_some((self.session, self.frame_id, lost))
    }

    /// Feed one chunk. Returns the complete JPEG when a frame finishes.
    pub fn push(&mut self, c: &VideoChunk) -> Option<Vec<u8>> {
        let newer = !self.started
            || c.session != self.session
            || c.frame_id.wrapping_sub(self.frame_id) as i32 > 0;
        if newer {
            self.started = true;
            if self.active && self.received < self.count {
                self.dropped += 1;
            }
            self.session = c.session;
            self.frame_id = c.frame_id;
            self.count = c.count;
            self.received = 0;
            self.have.clear();
            self.have.resize(c.count as usize, false);
            self.parts.resize_with(c.count as usize, Vec::new);
            self.active = true;
        } else if !self.active || c.frame_id != self.frame_id || c.count != self.count {
            return None; // late chunk of an old (or already finished) frame
        }
        let i = c.index as usize;
        if self.have[i] {
            return None;
        }
        self.have[i] = true;
        self.parts[i].clear();
        self.parts[i].extend_from_slice(c.data);
        self.received += 1;
        if self.received == self.count {
            self.active = false;
            self.completed += 1;
            let total = self.parts[..self.count as usize].iter().map(Vec::len).sum();
            let mut out = Vec::with_capacity(total);
            for p in &self.parts[..self.count as usize] {
                out.extend_from_slice(p);
            }
            return Some(out);
        }
        None
    }
}

// ------------------------------------------------------------ discovery ----

/// Discovery request (PC -> broadcast) and reply (Pi -> PC): just the prefix,
/// plus the Pi's name in the reply.
pub fn encode_discover(out: &mut Vec<u8>) {
    out.clear();
    prefix(KIND_DISCOVER, out);
}

pub fn encode_discover_reply(out: &mut Vec<u8>, name: &str) {
    out.clear();
    prefix(KIND_DISCOVER_REPLY, out);
    out.extend_from_slice(&name.as_bytes()[..name.len().min(200)]);
}

pub fn decode_discover_reply(buf: &[u8]) -> Option<String> {
    (kind_of(buf)? == KIND_DISCOVER_REPLY).then(|| String::from_utf8_lossy(&buf[PREFIX..]).into())
}

pub fn encode_subscribe(out: &mut Vec<u8>, name: &str) {
    out.clear();
    prefix(KIND_SUBSCRIBE, out);
    out.extend_from_slice(&name.as_bytes()[..name.len().min(200)]);
}

pub fn decode_subscribe(buf: &[u8]) -> Option<String> {
    (kind_of(buf)? == KIND_SUBSCRIBE).then(|| String::from_utf8_lossy(&buf[PREFIX..]).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_roundtrip() {
        let mut buf = Vec::new();
        encode_audio(&mut buf, 7, 42, 48_000, &[1, -2, 3], &[4, 5, 6]);
        let p = decode_audio(&buf).unwrap();
        assert_eq!((p.session, p.seq, p.sample_rate), (7, 42, 48_000));
        let mut f = Vec::new();
        pcm_bytes_to_f32(p.current, &mut f);
        assert_eq!(f.len(), 3);
        assert!((f[1] - (-2.0 / 32768.0)).abs() < 1e-9);
        assert_eq!(p.previous.len(), 6);
        assert!(decode_audio(&buf[..buf.len() - 1]).is_none());
    }

    #[test]
    fn video_roundtrip_and_drop() {
        let jpeg: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        let mut pkts = Vec::new();
        let mut s = Vec::new();
        for_each_video_chunk(1, 10, &jpeg, &mut s, |p| pkts.push(p.to_vec()));
        assert_eq!(pkts.len(), 4);
        let mut a = FrameAssembler::default();
        // Out of order delivery still works.
        let mut got = None;
        for i in [2, 0, 3, 1] {
            got = got.or(a.push(&decode_video(&pkts[i]).unwrap()));
        }
        assert_eq!(got.unwrap(), jpeg);

        // Frame 11 loses a chunk, frame 12 arrives -> 11 is dropped, 12 is fine.
        let mut p11 = Vec::new();
        for_each_video_chunk(1, 11, &jpeg, &mut s, |p| p11.push(p.to_vec()));
        let mut p12 = Vec::new();
        for_each_video_chunk(1, 12, &jpeg, &mut s, |p| p12.push(p.to_vec()));
        for p in &p11[..3] {
            assert!(a.push(&decode_video(p).unwrap()).is_none());
        }
        let mut got = None;
        for p in &p12 {
            got = got.or(a.push(&decode_video(p).unwrap()));
        }
        assert_eq!(got.unwrap(), jpeg);
        assert_eq!(a.dropped, 1);
        // A straggler from frame 11 is ignored.
        assert!(a.push(&decode_video(&p11[3]).unwrap()).is_none());
    }

    #[test]
    fn lost_pieces_can_be_requested() {
        let jpeg: Vec<u8> = (0..9000u32).map(|i| (i * 7) as u8).collect();
        let (mut a, mut s, mut n) = (FrameAssembler::default(), Vec::new(), 0);
        for_each_video_chunk(3, 8, &jpeg, &mut s, |p| {
            if n != 1 && n != 4 {
                assert!(a.push(&decode_video(p).unwrap()).is_none());
            }
            n += 1;
        });
        let (session, frame, lost) = a.missing().unwrap();
        encode_resend(&mut s, session, frame, &lost);
        let (session, frame, wanted) = decode_resend(&s).unwrap();
        let (mut out, mut done) = (Vec::new(), None);
        for i in wanted {
            assert!(encode_video_chunk(&mut out, session, frame, &jpeg, i));
            done = a.push(&decode_video(&out).unwrap());
        }
        assert_eq!((lost, done), (vec![1, 4], Some(jpeg)));
        assert!(a.missing().is_none());
    }

    #[test]
    fn discovery() {
        let mut b = Vec::new();
        encode_discover(&mut b);
        assert_eq!(kind_of(&b), Some(KIND_DISCOVER));
        encode_in_use(&mut b, true, false);
        assert_eq!(decode_in_use(&b), Some((true, false)));
        assert_eq!(decode_in_use(&b[..4]), None);
        encode_discover_reply(&mut b, "MacBook");
        assert_eq!(decode_discover_reply(&b).as_deref(), Some("MacBook"));
    }
}
