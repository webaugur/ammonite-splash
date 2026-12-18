//! Minimal RIFF/WAVE parser (16-bit PCM, incl. WAVE_FORMAT_EXTENSIBLE).
#[derive(Debug, Clone)]
pub struct Wav {
    pub channels: u16,
    pub rate: u32,
    /// Interleaved signed 16-bit samples.
    pub samples: Vec<i16>,
}

impl Wav {
    pub fn frames(&self) -> usize { self.samples.len() / self.channels.max(1) as usize }
    pub fn duration_secs(&self) -> f32 { self.frames() as f32 / self.rate.max(1) as f32 }
}

fn u16le(b: &[u8], o: usize) -> u16 { u16::from_le_bytes([b[o], b[o + 1]]) }
fn u32le(b: &[u8], o: usize) -> u32 { u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) }

pub fn parse(b: &[u8]) -> Result<Wav, String> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }
    let mut pos = 12;
    let mut fmt: Option<(u16, u32, u16)> = None;
    while pos + 8 <= b.len() {
        let id = &b[pos..pos + 4];
        let size = u32le(b, pos + 4) as usize;
        let body = pos + 8;
        let end = body.saturating_add(size).min(b.len());
        match id {
            b"fmt " => {
                if end - body < 16 { return Err("short fmt chunk".into()); }
                let mut tag = u16le(b, body);
                if tag == 0xFFFE {
                    if end - body < 26 { return Err("short extensible fmt chunk".into()); }
                    tag = u16le(b, body + 24);
                }
                if tag != 1 { return Err(format!("unsupported WAV encoding {tag} (need PCM)")); }
                let ch = u16le(b, body + 2);
                let rate = u32le(b, body + 4);
                let bits = u16le(b, body + 14);
                if bits != 16 { return Err(format!("{bits}-bit WAV unsupported (need 16-bit)")); }
                if ch == 0 || ch > 8 || rate == 0 { return Err("bad channel count / rate".into()); }
                fmt = Some((ch, rate, bits));
            }
            b"data" => {
                let (channels, rate, _) = fmt.ok_or("data chunk before fmt chunk")?;
                let data = &b[body..end];
                let n = data.len() / 2 / channels as usize * channels as usize;
                let samples = (0..n).map(|i| i16::from_le_bytes([data[i * 2], data[i * 2 + 1]])).collect();
                return Ok(Wav { channels, rate, samples });
            }
            _ => {}
        }
        pos = body.saturating_add(size).saturating_add(size & 1);
    }
    Err("no data chunk".into())
}

pub fn load(p: &std::path::Path) -> Result<Wav, String> {
    parse(&std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?)
}

/// Build a canonical 16-bit PCM WAV (used by tests and tools).
pub fn encode(channels: u16, rate: u32, samples: &[i16]) -> Vec<u8> {
    let data_len = samples.len() as u32 * 2;
    let mut v = Vec::with_capacity(44 + data_len as usize);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&channels.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
    v.extend_from_slice(&(channels * 2).to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    for s in samples { v.extend_from_slice(&s.to_le_bytes()); }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip_stereo_48k() {
        let s: Vec<i16> = (0..9600).map(|i| (i as i16).wrapping_mul(7)).collect();
        let w = parse(&encode(2, 48000, &s)).unwrap();
        assert_eq!((w.channels, w.rate, w.frames()), (2, 48000, 4800));
        assert_eq!(w.samples, s);
        assert!((w.duration_secs() - 0.1).abs() < 1e-6);
    }
    #[test]
    fn skips_odd_list_chunk_and_extensible() {
        let base = encode(1, 44100, &[1, -2, 3]);
        // splice an odd-sized LIST chunk (padded) between fmt and data
        let mut v = base[..36].to_vec();
        v.extend_from_slice(b"LIST");
        v.extend_from_slice(&3u32.to_le_bytes());
        v.extend_from_slice(&[9, 9, 9, 0]);
        v.extend_from_slice(&base[36..]);
        assert_eq!(parse(&v).unwrap().samples, vec![1, -2, 3]);
        // WAVE_FORMAT_EXTENSIBLE with PCM subformat
        let mut e = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        e.extend_from_slice(&40u32.to_le_bytes());
        e.extend_from_slice(&0xFFFEu16.to_le_bytes());
        e.extend_from_slice(&2u16.to_le_bytes());
        e.extend_from_slice(&48000u32.to_le_bytes());
        e.extend_from_slice(&192000u32.to_le_bytes());
        e.extend_from_slice(&4u16.to_le_bytes());
        e.extend_from_slice(&16u16.to_le_bytes());
        e.extend_from_slice(&22u16.to_le_bytes());
        e.extend_from_slice(&16u16.to_le_bytes());
        e.extend_from_slice(&3u32.to_le_bytes());
        e.extend_from_slice(&1u16.to_le_bytes());
        e.extend_from_slice(&[0u8; 14]);
        e.extend_from_slice(b"data");
        e.extend_from_slice(&8u32.to_le_bytes());
        e.extend_from_slice(&[1, 0, 2, 0, 3, 0, 4, 0]);
        let w = parse(&e).unwrap();
        assert_eq!((w.channels, w.rate, w.samples.clone()), (2, 48000, vec![1, 2, 3, 4]));
    }
    #[test]
    fn rejects_bad() {
        assert!(parse(b"nope").is_err());
        let mut v = encode(2, 48000, &[0; 4]);
        v[34] = 8; // bits per sample
        assert!(parse(&v).unwrap_err().contains("8-bit"));
        let mut v = encode(2, 48000, &[0; 4]);
        v[20] = 3; // float
        assert!(parse(&v).is_err());
        assert!(parse(&encode(2, 48000, &[])[..36]).unwrap_err().contains("no data"));
    }
}
