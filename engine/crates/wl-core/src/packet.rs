//! The `/audio` packet (CORE-API section 6): one binary WebSocket frame per packet, all integers little-endian.
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 1 | version = 1 |
//! | 1 | 1 | flags: bit0 silence (no PCM follows), bit1 fade active, bit2 discontinuity |
//! | 2 | 2 | frames, u16 (128) |
//! | 4 | 4 | sequence number, u32, +1 per packet, wraps |
//! | 8 | 8 | capture time, u64, microseconds on the server's monotonic clock |
//! | 16 | frames x 4 | PCM s16, stereo interleaved; absent when bit0 is set |
//!
//! Flag bits 3-7 are reserved: kept as they are on decode and encode, never interpreted.

/// The only packet version.
pub const VERSION: u8 = 1;
/// Header bytes before the PCM.
pub const HEADER_LEN: usize = 16;
/// bit0: silence, no PCM follows.
pub const FLAG_SILENCE: u8 = 0b001;
/// bit1: a fade is active (the UI shows it).
pub const FLAG_FADE: u8 = 0b010;
/// bit2: discontinuity (a device restart or a resync): the phone drops its buffered audio and refills.
pub const FLAG_DISCONTINUITY: u8 = 0b100;
/// PCM is stereo interleaved.
pub const CHANNELS: usize = 2;
/// Bytes per stereo frame of s16 PCM.
pub const BYTES_PER_FRAME: usize = 4;

/// A packet header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub flags: u8,
    pub frames: u16,
    pub seq: u32,
    pub capture_us: u64,
}

impl Header {
    pub fn silence(&self) -> bool {
        self.flags & FLAG_SILENCE != 0
    }

    pub fn fade_active(&self) -> bool {
        self.flags & FLAG_FADE != 0
    }

    pub fn discontinuity(&self) -> bool {
        self.flags & FLAG_DISCONTINUITY != 0
    }

    /// PCM bytes that follow this header: 0 for silence, else frames x 4.
    pub fn pcm_len(&self) -> usize {
        if self.silence() { 0 } else { self.frames as usize * BYTES_PER_FRAME }
    }

    /// Whole packet length: 16 + pcm_len (528 for 128 frames, 16 when silent).
    pub fn packet_len(&self) -> usize {
        HEADER_LEN + self.pcm_len()
    }

    /// The 16 header bytes.
    pub fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut b = [0u8; HEADER_LEN];
        b[0] = VERSION;
        b[1] = self.flags;
        b[2..4].copy_from_slice(&self.frames.to_le_bytes());
        b[4..8].copy_from_slice(&self.seq.to_le_bytes());
        b[8..16].copy_from_slice(&self.capture_us.to_le_bytes());
        b
    }
}

/// Why bytes are not a valid packet.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PacketError {
    #[error("packet is {len} bytes; the header alone is 16")]
    TooShort { len: usize },
    #[error("version {0} is not supported (only 1)")]
    Version(u8),
    #[error("packet is {actual} bytes; its header says {expected}")]
    Length { expected: usize, actual: usize },
}

/// Decodes one packet: its header and its PCM bytes (empty for silence). Rejects a version other than 1 and any
/// length that does not match the header exactly (a silence packet is exactly 16 bytes).
pub fn decode(bytes: &[u8]) -> Result<(Header, &[u8]), PacketError> {
    if bytes.len() < HEADER_LEN {
        return Err(PacketError::TooShort { len: bytes.len() });
    }
    if bytes[0] != VERSION {
        return Err(PacketError::Version(bytes[0]));
    }
    let header = Header {
        flags: bytes[1],
        frames: u16::from_le_bytes([bytes[2], bytes[3]]),
        seq: u32::from_le_bytes(bytes[4..8].try_into().expect("4 bytes")),
        capture_us: u64::from_le_bytes(bytes[8..16].try_into().expect("8 bytes")),
    };
    if bytes.len() != header.packet_len() {
        return Err(PacketError::Length { expected: header.packet_len(), actual: bytes.len() });
    }
    Ok((header, &bytes[HEADER_LEN..]))
}

/// Writes one packet into `out` (cleared first, capacity reused). `pcm` must be exactly `header.pcm_len()` bytes.
pub fn encode_into(header: &Header, pcm: &[u8], out: &mut Vec<u8>) -> Result<(), PacketError> {
    if pcm.len() != header.pcm_len() {
        return Err(PacketError::Length { expected: header.packet_len(), actual: HEADER_LEN + pcm.len() });
    }
    out.clear();
    out.extend_from_slice(&header.to_bytes());
    out.extend_from_slice(pcm);
    Ok(())
}

/// One packet as a new buffer; see `encode_into`.
pub fn encode(header: &Header, pcm: &[u8]) -> Result<Vec<u8>, PacketError> {
    let mut out = Vec::with_capacity(header.packet_len());
    encode_into(header, pcm, &mut out)?;
    Ok(out)
}

/// A float sample to s16: clamped to -1..1 first (never wraps), NaN gives 0, scale 32767, rounded.
pub fn f32_to_s16(x: f32) -> i16 {
    if x.is_nan() {
        return 0;
    }
    (x.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// An s16 sample to float: divided by 32768 (the Web Audio convention), so the result is in -1..1.
pub fn s16_to_f32(x: i16) -> f32 {
    x as f32 / 32768.0
}

/// Interleaved float samples to little-endian s16 PCM. Panics unless `out.len() == samples.len() * 2`.
pub fn write_pcm(samples: &[f32], out: &mut [u8]) {
    assert_eq!(out.len(), samples.len() * 2, "PCM buffer must hold 2 bytes per sample");
    for (x, b) in samples.iter().zip(out.chunks_exact_mut(2)) {
        b.copy_from_slice(&f32_to_s16(*x).to_le_bytes());
    }
}

/// Little-endian s16 PCM to interleaved float samples. Panics unless `pcm.len() == out.len() * 2`.
pub fn read_pcm(pcm: &[u8], out: &mut [f32]) {
    assert_eq!(pcm.len(), out.len() * 2, "PCM buffer must hold 2 bytes per sample");
    for (b, x) in pcm.chunks_exact(2).zip(out.iter_mut()) {
        *x = s16_to_f32(i16::from_le_bytes([b[0], b[1]]));
    }
}
