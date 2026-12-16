//! Minimal SBC encoder (Bluetooth A2DP specification, SBC appendix) for the DualShock 4:
//! 32 kHz, joint stereo, 16 blocks, 8 subbands, SNR allocation, bitpool 48.
//! Every frame takes 128 stereo PCM frames and is exactly [`FRAME_BYTES`] long.

pub const SUBBANDS: usize = 8;
pub const BLOCKS: usize = 16;
pub const CHANNELS: usize = 2;
pub const BITPOOL: usize = 48;
/// PCM frames (per channel) encoded into one SBC frame.
pub const FRAME_SAMPLES: usize = SUBBANDS * BLOCKS;
/// 4 header bytes + 8 join bits + 2 × 8 × 4 scale-factor bits + 16 × 48 sample bits.
pub const FRAME_BYTES: usize = 109;

const SYNC: u8 = 0x9C;
/// 32 kHz (01) · 16 blocks (11) · joint stereo (11) · SNR (1) · 8 subbands (1).
const CONFIG_32K: u8 = 0x7F;

/// Analysis window C[i] for 8 subbands (spec table, signs folded in).
#[rustfmt::skip]
#[allow(clippy::excessive_precision)] // the specification's digits
const PROTO_8: [f32; 80] = [
    0.00000000E+00,  1.56575398E-04,  3.43256425E-04,  5.54620202E-04,
    8.23919506E-04,  1.13992507E-03,  1.47640169E-03,  1.78371725E-03,
    2.01182542E-03,  2.10371989E-03,  1.99454554E-03,  1.61656283E-03,
    9.02154502E-04, -1.78805361E-04, -1.64973098E-03, -3.49717454E-03,
    5.65949473E-03,  8.02941163E-03,  1.04584443E-02,  1.27472335E-02,
    1.46525263E-02,  1.59045603E-02,  1.62208471E-02,  1.53184106E-02,
    1.29371806E-02,  8.85757540E-03,  2.92408442E-03, -4.91578024E-03,
   -1.46404076E-02, -2.61098752E-02, -3.90751381E-02, -5.31873032E-02,
    6.79989431E-02,  8.29847578E-02,  9.75753918E-02,  1.11196689E-01,
    1.23264548E-01,  1.33264415E-01,  1.40753505E-01,  1.45389847E-01,
    1.46955068E-01,  1.45389847E-01,  1.40753505E-01,  1.33264415E-01,
    1.23264548E-01,  1.11196689E-01,  9.75753918E-02,  8.29847578E-02,
   -6.79989431E-02, -5.31873032E-02, -3.90751381E-02, -2.61098752E-02,
   -1.46404076E-02, -4.91578024E-03,  2.92408442E-03,  8.85757540E-03,
    1.29371806E-02,  1.53184106E-02,  1.62208471E-02,  1.59045603E-02,
    1.46525263E-02,  1.27472335E-02,  1.04584443E-02,  8.02941163E-03,
   -5.65949473E-03, -3.49717454E-03, -1.64973098E-03, -1.78805361E-04,
    9.02154502E-04,  1.61656283E-03,  1.99454554E-03,  2.10371989E-03,
    2.01182542E-03,  1.78371725E-03,  1.47640169E-03,  1.13992507E-03,
    8.23919506E-04,  5.54620202E-04,  3.43256425E-04,  1.56575398E-04,
];

pub struct Encoder {
    /// Analysis history X[0..80] per channel, newest sample first.
    history: [[f32; 80]; CHANNELS],
    /// M[k][i] = cos((k + 0.5)(i - 4)π / 8).
    matrix: [[f32; 16]; SUBBANDS],
    samples: [[[f32; SUBBANDS]; BLOCKS]; CHANNELS],
    scale: [[u8; SUBBANDS]; CHANNELS],
    bits: [[u8; SUBBANDS]; CHANNELS],
    joined: [bool; SUBBANDS],
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Encoder {
    pub fn new() -> Self {
        let mut matrix = [[0.0; 16]; SUBBANDS];
        for (k, row) in matrix.iter_mut().enumerate() {
            for (i, m) in row.iter_mut().enumerate() {
                *m = ((k as f64 + 0.5) * (i as f64 - 4.0) * std::f64::consts::PI / 8.0).cos() as f32;
            }
        }
        Self {
            history: [[0.0; 80]; CHANNELS],
            matrix,
            samples: [[[0.0; SUBBANDS]; BLOCKS]; CHANNELS],
            scale: [[0; SUBBANDS]; CHANNELS],
            bits: [[0; SUBBANDS]; CHANNELS],
            joined: [false; SUBBANDS],
        }
    }


    pub fn reset(&mut self) {
        self.history.fill([0.0; 80]);
    }

    /// Encodes 128 interleaved stereo frames (`pcm`, 256 samples in the ±1.0 range).
    pub fn encode(&mut self, pcm: &[f32], out: &mut [u8; FRAME_BYTES]) {
        debug_assert_eq!(pcm.len(), FRAME_SAMPLES * CHANNELS);
        self.analyze(pcm);
        self.select_joint();
        self.scale_factors();
        self.allocate();
        self.write(out);
    }

    fn analyze(&mut self, pcm: &[f32]) {
        for ch in 0..CHANNELS {
            let x = &mut self.history[ch];
            for block in 0..BLOCKS {
                x.copy_within(0..80 - SUBBANDS, SUBBANDS);
                for i in 0..SUBBANDS {
                    let frame = block * SUBBANDS + i;
                    x[SUBBANDS - 1 - i] = (pcm[frame * CHANNELS + ch] * 32767.0).clamp(-32768.0, 32767.0);
                }
                let mut y = [0.0f32; 16];
                for (i, yi) in y.iter_mut().enumerate() {
                    *yi = (0..5).map(|j| x[i + 16 * j] * PROTO_8[i + 16 * j]).sum();
                }
                for k in 0..SUBBANDS {
                    self.samples[ch][block][k] = self.matrix[k].iter().zip(&y).map(|(m, y)| m * y).sum();
                }
            }
        }
    }

    fn select_joint(&mut self) {
        self.joined = [false; SUBBANDS];
        for sb in 0..SUBBANDS - 1 {
            let (mut l, mut r, mut m, mut s) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            for block in 0..BLOCKS {
                let a = self.samples[0][block][sb];
                let b = self.samples[1][block][sb];
                l = l.max(a.abs());
                r = r.max(b.abs());
                m = m.max(((a + b) * 0.5).abs());
                s = s.max(((a - b) * 0.5).abs());
            }
            if scale_factor(m) + scale_factor(s) < scale_factor(l) + scale_factor(r) {
                self.joined[sb] = true;
                for block in 0..BLOCKS {
                    let a = self.samples[0][block][sb];
                    let b = self.samples[1][block][sb];
                    self.samples[0][block][sb] = (a + b) * 0.5;
                    self.samples[1][block][sb] = (a - b) * 0.5;
                }
            }
        }
    }

    fn scale_factors(&mut self) {
        for ch in 0..CHANNELS {
            for sb in 0..SUBBANDS {
                let peak = (0..BLOCKS).map(|b| self.samples[ch][b][sb].abs()).fold(0.0, f32::max);
                self.scale[ch][sb] = scale_factor(peak);
            }
        }
    }

    /// SNR bit allocation for stereo / joint stereo (both channels share the bitpool).
    fn allocate(&mut self) {
        let need = self.scale.map(|row| row.map(i32::from));
        let max_need = need.iter().flatten().copied().max().unwrap_or(0);
        let pool = BITPOOL as i32;

        let mut bitcount = 0;
        let mut slicecount = 0;
        let mut bitslice = max_need + 1;
        loop {
            bitslice -= 1;
            bitcount += slicecount;
            slicecount = 0;
            for &n in need.iter().flatten() {
                if n > bitslice + 1 && n < bitslice + 16 {
                    slicecount += 1;
                } else if n == bitslice + 1 {
                    slicecount += 2;
                }
            }
            if bitcount + slicecount >= pool {
                break;
            }
        }
        if bitcount + slicecount == pool {
            bitcount += slicecount;
            bitslice -= 1;
        }

        let mut bits = [[0i32; SUBBANDS]; CHANNELS];
        for ch in 0..CHANNELS {
            for sb in 0..SUBBANDS {
                let n = need[ch][sb];
                bits[ch][sb] = if n < bitslice + 2 { 0 } else { (n - bitslice).min(16) };
            }
        }

        let (mut ch, mut sb) = (0, 0);
        while bitcount < pool && sb < SUBBANDS {
            if bits[ch][sb] >= 2 && bits[ch][sb] < 16 {
                bits[ch][sb] += 1;
                bitcount += 1;
            } else if need[ch][sb] == bitslice + 1 && pool > bitcount + 1 {
                bits[ch][sb] = 2;
                bitcount += 2;
            }
            if ch == 1 {
                ch = 0;
                sb += 1;
            } else {
                ch = 1;
            }
        }
        let (mut ch, mut sb) = (0, 0);
        while bitcount < pool && sb < SUBBANDS {
            if bits[ch][sb] < 16 {
                bits[ch][sb] += 1;
                bitcount += 1;
            }
            if ch == 1 {
                ch = 0;
                sb += 1;
            } else {
                ch = 1;
            }
        }
        self.bits = bits.map(|row| row.map(|b| b as u8));
    }

    fn write(&self, out: &mut [u8; FRAME_BYTES]) {
        out.fill(0);
        let mut w = BitWriter { buf: out, pos: 0 };
        w.put(SYNC as u32, 8);
        w.put(CONFIG_32K as u32, 8);
        w.put(BITPOOL as u32, 8);
        w.put(0, 8); // CRC, filled below
        for sb in 0..SUBBANDS {
            w.put(self.joined[sb] as u32, 1);
        }
        for ch in 0..CHANNELS {
            for sb in 0..SUBBANDS {
                w.put(self.scale[ch][sb] as u32, 4);
            }
        }
        for block in 0..BLOCKS {
            for ch in 0..CHANNELS {
                for sb in 0..SUBBANDS {
                    let bits = self.bits[ch][sb] as u32;
                    if bits == 0 {
                        continue;
                    }
                    let levels = ((1u32 << bits) - 1) as f32;
                    let limit = (1u32 << (self.scale[ch][sb] + 1)) as f32;
                    let q = ((self.samples[ch][block][sb] / limit + 1.0) * levels * 0.5).floor();
                    w.put(q.clamp(0.0, levels - 1.0) as u32, bits);
                }
            }
        }
        debug_assert!(w.pos <= FRAME_BYTES * 8);
        out[3] = frame_crc(out);
    }
}

/// Smallest `sf` (0..15) with |peak| < 2^(sf + 1).
fn scale_factor(peak: f32) -> u8 {
    let mut sf = 0u8;
    while sf < 15 && (1u32 << (sf + 1)) as f32 <= peak {
        sf += 1;
    }
    sf
}

/// CRC-8 (poly 0x1D, init 0x0F) over header bytes 1-2 and the join + scale-factor bits.
fn frame_crc(frame: &[u8]) -> u8 {
    let mut crc = 0x0Fu8;
    let header_bits = SUBBANDS + CHANNELS * SUBBANDS * 4; // 72 bits = 9 bytes
    for &byte in [frame[1], frame[2]].iter().chain(&frame[4..4 + header_bits / 8]) {
        for shift in (0..8).rev() {
            let high = ((byte >> shift) & 1) ^ (crc >> 7);
            crc <<= 1;
            if high != 0 {
                crc ^= 0x1D;
            }
        }
    }
    crc
}

struct BitWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl BitWriter<'_> {
    fn put(&mut self, value: u32, bits: u32) {
        for shift in (0..bits).rev() {
            if (value >> shift) & 1 != 0 {
                self.buf[self.pos / 8] |= 0x80 >> (self.pos % 8);
            }
            self.pos += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_have_fixed_size_and_header() {
        let mut enc = Encoder::new();
        let mut out = [0u8; FRAME_BYTES];
        for n in 0..10 {
            let pcm: Vec<f32> = (0..FRAME_SAMPLES * CHANNELS)
                .map(|i| ((i + n * 256) as f32 * 0.03).sin() * if n % 3 == 0 { 0.0 } else { 0.8 })
                .collect();
            enc.encode(&pcm, &mut out);
            assert_eq!(&out[..3], &[0x9C, 0x7F, 48]);
        }
        // The allocation always spends exactly the bitpool.
        let total: u32 = enc.bits.iter().flatten().map(|&b| b as u32).sum();
        assert_eq!(total, BITPOOL as u32);
    }

    /// Reference decoder straight from the specification (synthesis filter bank), used to
    /// check that the encoder's bitstream decodes back to the input.
    struct Decoder {
        v: [[f32; 160]; CHANNELS],
        alloc: Encoder,
    }

    impl Decoder {
        fn new() -> Self {
            Self { v: [[0.0; 160]; CHANNELS], alloc: Encoder::new() }
        }

        fn decode(&mut self, frame: &[u8; FRAME_BYTES], pcm: &mut Vec<f32>) {
            assert_eq!(&frame[..3], &[SYNC, CONFIG_32K, BITPOOL as u8]);
            assert_eq!(frame[3], frame_crc(frame), "frame CRC");
            let mut pos = 32;
            let mut get = |bits: u32| {
                let mut value = 0u32;
                for _ in 0..bits {
                    value = (value << 1) | ((frame[pos / 8] >> (7 - pos % 8)) & 1) as u32;
                    pos += 1;
                }
                value
            };
            let joined: Vec<bool> = (0..SUBBANDS).map(|_| get(1) != 0).collect();
            for ch in 0..CHANNELS {
                for sb in 0..SUBBANDS {
                    self.alloc.scale[ch][sb] = get(4) as u8;
                }
            }
            self.alloc.allocate();
            let mut s = [[[0.0f32; SUBBANDS]; BLOCKS]; CHANNELS];
            for block in 0..BLOCKS {
                for ch in 0..CHANNELS {
                    for sb in 0..SUBBANDS {
                        let bits = self.alloc.bits[ch][sb] as u32;
                        if bits == 0 {
                            continue;
                        }
                        let levels = ((1u32 << bits) - 1) as f32;
                        let scale = (1u32 << (self.alloc.scale[ch][sb] + 1)) as f32;
                        s[ch][block][sb] = scale * ((get(bits) as f32 * 2.0 + 1.0) / levels - 1.0);
                    }
                }
            }
            for block in 0..BLOCKS {
                for sb in 0..SUBBANDS {
                    if joined[sb] {
                        let (m, d) = (s[0][block][sb], s[1][block][sb]);
                        s[0][block][sb] = m + d;
                        s[1][block][sb] = m - d;
                    }
                }
            }
            let mut out = vec![[0.0f32; CHANNELS]; FRAME_SAMPLES];
            for ch in 0..CHANNELS {
                let v = &mut self.v[ch];
                for block in 0..BLOCKS {
                    v.copy_within(0..160 - 16, 16);
                    for k in 0..16 {
                        v[k] = (0..SUBBANDS)
                            .map(|i| {
                                let n = ((i as f64 + 0.5) * (k as f64 + 4.0) * std::f64::consts::PI / 8.0).cos();
                                n as f32 * s[ch][block][i]
                            })
                            .sum();
                    }
                    let mut u = [0.0f32; 80];
                    for i in 0..5 {
                        for j in 0..8 {
                            u[i * 16 + j] = v[i * 32 + j];
                            u[i * 16 + 8 + j] = v[i * 32 + 24 + j];
                        }
                    }
                    for j in 0..SUBBANDS {
                        let x: f32 = (0..10).map(|i| u[j + 8 * i] * PROTO_8[j + 8 * i] * -8.0).sum();
                        out[block * SUBBANDS + j][ch] = x / 32767.0;
                    }
                }
            }
            pcm.extend(out.iter().flatten());
        }
    }

    #[test]
    fn round_trip_through_reference_decoder() {
        let frames = 60;
        let n = FRAME_SAMPLES * frames;
        let tone = |t: usize, f: f32| (t as f32 * f * std::f32::consts::TAU / 32_000.0).sin();
        let input: Vec<f32> = (0..n)
            .flat_map(|t| [0.5 * tone(t, 1000.0), 0.3 * tone(t, 440.0) + 0.2 * tone(t, 3100.0)])
            .collect();

        let mut enc = Encoder::new();
        let mut dec = Decoder::new();
        let mut output = Vec::new();
        let mut frame = [0u8; FRAME_BYTES];
        for pcm in input.chunks_exact(FRAME_SAMPLES * CHANNELS) {
            enc.encode(pcm, &mut frame);
            dec.decode(&frame, &mut output);
        }

        // Find the filter-bank delay, then require a clean reconstruction at unit gain.
        let skip = FRAME_SAMPLES * 4;
        let span = n - skip - 200;
        let error_at = |lag: usize| -> (f32, f32) {
            let (mut signal, mut noise) = (0.0, 0.0);
            for t in skip..skip + span {
                for ch in 0..CHANNELS {
                    let a = input[t * CHANNELS + ch];
                    let b = output[(t + lag) * CHANNELS + ch];
                    signal += a * a;
                    noise += (a - b) * (a - b);
                }
            }
            (signal, noise)
        };
        let (lag, (signal, noise)) = (0..200)
            .map(|lag| (lag, error_at(lag)))
            .min_by(|a, b| a.1 .1.total_cmp(&b.1 .1))
            .unwrap();
        let snr = 10.0 * (signal / noise).log10();
        assert!(snr > 30.0, "SNR {snr:.1} dB at lag {lag}");
    }

    #[test]
    fn crc_covers_scale_factors() {
        let mut frame = [0u8; FRAME_BYTES];
        frame[1] = CONFIG_32K;
        frame[2] = BITPOOL as u8;
        let a = frame_crc(&frame);
        frame[5] = 1;
        assert_ne!(a, frame_crc(&frame));
    }
}
