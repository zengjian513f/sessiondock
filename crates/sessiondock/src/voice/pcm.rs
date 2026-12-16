pub(super) const MAX_PREROLL_SAMPLES_16K: usize = 16_000 * 20;

pub(super) fn decode_pcm16le(bytes: &[u8]) -> Vec<i16> {
    let (pairs, _) = bytes.as_chunks::<2>();
    let mut out = Vec::with_capacity(pairs.len());
    for &[lo, hi] in pairs {
        out.push(i16::from_le_bytes([lo, hi]));
    }
    out
}

pub(super) fn encode_pcm16le(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

pub(super) fn resample_pcm16(samples: &[i16], in_rate: u32, out_rate: u32) -> Vec<i16> {
    if samples.is_empty() || in_rate == 0 || out_rate == 0 || in_rate == out_rate {
        return samples.to_vec();
    }
    let out_len = ((samples.len() as u64) * (out_rate as u64)).div_ceil(in_rate as u64) as usize;
    let mut out = Vec::with_capacity(out_len);
    let ratio = (in_rate as f64) / (out_rate as f64);
    for i in 0..out_len {
        let pos = (i as f64) * ratio;
        let idx = (pos.floor() as usize).min(samples.len() - 1);
        let next = (idx + 1).min(samples.len() - 1);
        let frac = pos - (idx as f64);
        let val = (samples[idx] as f64) * (1.0 - frac) + (samples[next] as f64) * frac;
        out.push(val.round().clamp(i16::MIN as f64, i16::MAX as f64) as i16);
    }
    out
}
