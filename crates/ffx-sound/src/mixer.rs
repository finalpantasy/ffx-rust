//! The software mixer that replaces FMOD Ex's (M5 stage 2; measured
//! behaviour in `docs/formats/audio-platform.md`, "FMOD Ex's mixer").
//!
//! Output: 48,000 Hz stereo `f32`, one block of 1,600 frames per FMOD tick
//! (what the game's FMOD writes under the harness's capture). Each voice is
//! one playing wave: 16-bit PCM from [`crate::ima`] times 1/32768,
//! resampled to the output rate by linear interpolation (`a + (b - a) *
//! frac`, the fraction of a 32.32 fixed-point position starting at 0); its
//! left and right gains move to a new value by a linear ramp over the
//! block's first [`RAMP`] frames (from 0 at the start), added after each
//! frame, and only for a change of at least [`CHANGE`]; below [`SILENT`] a
//! voice falls silent at once. Under the capture (FMOD's raw speaker mode)
//! the pan is ignored and mono waves play on the left only; on a stereo
//! device ([`Voice::stereo`]) the pan applies as FMOD's stereo speaker mode
//! does ([`Voice::pan_gains`]). Loops run on whole IMA blocks. All measured against FMOD's
//! own mix and with `examples/fmod-probe.rs`; what is still off (float
//! rounding) is listed in `audio-platform.md`.

use std::sync::Arc;

/// Output rate.
pub const RATE: u32 = 48_000;
/// Frames per block (one FMOD tick, 33.333 ms).
pub const BLOCK: usize = 1600;
/// Frames of the gain ramp at a voice's start (measured: frame k of a new
/// voice has gain k/64 of its volume).
pub const RAMP: u32 = 64;
/// The smallest change of a voice's levels (left plus right) that FMOD
/// applies: 0.00064 (one ramp step of 1e-5).
pub const CHANGE: f32 = 0.000_64;
/// Below this volume FMOD mixes a voice silent (between the measured
/// 1.704e-5, silent, and 2.32e-5, not).
pub const SILENT: f32 = 2.0e-5;
/// 16-bit PCM to float.
const SCALE: f32 = 1.0 / 32768.0;

/// A decoded wave, shared by its voices.
#[derive(Debug)]
pub struct Wave {
    /// Interleaved 16-bit PCM.
    pub pcm: Vec<i16>,
    pub channels: u16,
    pub rate: u32,
    pub frames: u32,
    /// Loop start and end frame (inclusive), from the FSB loop chunk.
    pub looped: Option<(u32, u32)>,
}

impl Wave {
    fn frame(&self, i: u64) -> (f32, f32) {
        let Ok(i) = usize::try_from(i) else {
            return (0.0, 0.0);
        };
        if self.channels == 2 {
            match self.pcm.get(2 * i..2 * i + 2) {
                Some(s) => (f32::from(s[0]), f32::from(s[1])),
                None => (0.0, 0.0),
            }
        } else {
            let s = self.pcm.get(i).map_or(0.0, |&s| f32::from(s));
            (s, s)
        }
    }
}

/// One playing wave.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)] // four independent states of a voice
pub struct Voice {
    pub wave: Arc<Wave>,
    /// Loops between the wave's loop points; false plays it once.
    pub looping: bool,
    /// Position in source frames, 32.32 fixed point.
    pub pos: u64,
    /// Source frames per output frame, 32.32.
    pub step: u64,
    /// Linear gain (event volume x the game's volume).
    pub volume: f32,
    /// -1..1 (`Channel::setPan`).
    pub pan: f32,
    /// `Channel::setPan` was called (a mono wave never panned plays at
    /// full gain on both sides in the stereo speaker mode, panned at 0 at
    /// 0.707).
    pub panned: bool,
    /// FMOD's stereo speaker mode (a real stereo device), not the raw one
    /// the capture runs in ([`Voice::pan_gains`]).
    pub stereo: bool,
    pub paused: bool,
    /// Output frames mixed so far.
    pub age: u32,
    /// The left and right gain the last frame used (0 at the start: the
    /// first block ramps up from silence).
    pub gain: [f32; 2],
    /// Past its first loop end (later passes are a whole number of blocks).
    pub wrapped: bool,
    /// Blocks mixed.
    pub blocks: u32,
    /// Ended: past its last frame.
    pub ended: bool,
}

impl Voice {
    #[must_use]
    pub fn new(wave: Arc<Wave>, looping: bool) -> Self {
        let step = (u64::from(wave.rate) << 32) / u64::from(RATE);
        Self {
            wave,
            looping,
            pos: 0,
            step,
            volume: 1.0,
            pan: 0.0,
            panned: false,
            stereo: false,
            paused: false,
            age: 0,
            gain: [0.0; 2],
            blocks: 0,
            wrapped: false,
            ended: false,
        }
    }

    /// Left and right gains for the pan, measured with fmod-probe
    /// (audio-platform.md, "Pan"):
    ///
    /// - the raw speaker mode (the capture's: FMOD's default with the WAV
    ///   writer): `Channel::setPan` changes nothing; a mono wave plays on
    ///   the left only, a stereo wave on both sides at full gain;
    /// - the stereo speaker mode (a stereo device, [`Voice::stereo`]): a
    ///   mono wave never panned plays at 1 on both sides; panned to `p`,
    ///   at `sqrt((1 - p) / 2)` and `sqrt((1 + p) / 2)` (0.707 each at 0);
    ///   a stereo wave keeps its sides, the pan a balance: `min(1, 1 - p)`
    ///   and `min(1, 1 + p)`.
    #[must_use]
    pub fn pan_gains(&self) -> (f32, f32) {
        let mono = self.wave.channels == 1;
        if !self.stereo {
            return if mono { (1.0, 0.0) } else { (1.0, 1.0) };
        }
        let p = if self.panned {
            self.pan.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        if mono && self.panned {
            // in this order, as measured (not `midpoint`)
            #[allow(clippy::manual_midpoint)]
            let gains = (((1.0 - p) * 0.5).sqrt(), ((1.0 + p) * 0.5).sqrt());
            gains
        } else if mono {
            (1.0, 1.0)
        } else {
            ((1.0 - p).min(1.0), (1.0 + p).min(1.0))
        }
    }

    /// Mixes one block into `out` (interleaved stereo).
    #[allow(clippy::many_single_char_names)] // a, b, l, r, w: the interpolation
    pub fn mix(&mut self, out: &mut [f32]) {
        if self.paused || self.ended {
            return;
        }
        let (pl, pr) = self.pan_gains();
        let mut target = [self.volume * pl, self.volume * pr];
        // measured with fmod-probe: a new gain is taken only when the
        // changes of the voice's levels (left plus right) come to at least
        // CHANGE; otherwise the old gain stays and the next block compares
        // again (mono 0.00063 a tick skips every other block, 0.00064 does
        // not; stereo 0.000315 and 0.00032 a side)
        let change = (target[0] - self.gain[0]).abs() + (target[1] - self.gain[1]).abs();
        if change < CHANGE {
            // measured with fmod-probe: a change too small to take, to a
            // volume below SILENT, silences the voice at once (no ramp;
            // 1.704e-5 silent, 2.32e-5 not); it keeps its place. A larger
            // change ramps as usual, to 0 too (battle-attack's music fade)
            if self.volume < SILENT {
                self.gain = [0.0; 2];
            }
            target = self.gain;
        }
        self.blocks = self.blocks.wrapping_add(1);
        let mut ramp_left = 0u32;
        let mut delta = [0.0f32; 2];
        #[allow(clippy::float_cmp)] // exact: a ramp only for a changed gain
        if target != self.gain {
            ramp_left = RAMP;
            #[allow(clippy::cast_precision_loss)] // 64
            let n = RAMP as f32;
            delta = [
                (target[0] - self.gain[0]) / n,
                (target[1] - self.gain[1]) / n,
            ];
        }
        let w = &*self.wave;
        let end = u64::from(w.frames);
        let mut loop_points = if self.looping {
            w.looped
                // measured with fmod-probe: FMOD loops on whole IMA blocks
                // (64 frames). The first pass ends at the end point rounded
                // up; every pass after it starts at the start point rounded
                // up and lasts the loop's length rounded up: 50027_0's
                // 119648..=737699 plays 0..737728, then 119680..737792
                .map(|(s, e)| {
                    let block = crate::ima::BLOCK_SAMPLES as u64;
                    let (s, e) = (u64::from(s), u64::from(e) + 1);
                    let start = s.div_ceil(block) * block;
                    let later = (start + (e - s).div_ceil(block) * block).min(end);
                    (start, e.div_ceil(block) * block, later)
                })
                .map(|(start, first, later)| (start, first.min(end), later))
                .or(Some((0, end, end)))
                .map(|(start, first, later)| {
                    (start, if self.wrapped { later } else { first }, later)
                })
        } else {
            None
        };
        for f in out.as_chunks_mut::<2>().0 {
            let i = self.pos >> 32;
            // measured bit for bit (fmod-probe, a 44.1 kHz stream alone): the
            // fraction is the top 31 bits converted to f32 (nearest, ties to
            // even), and the taps are weighted a x (1 - f) + b x f
            #[allow(clippy::cast_precision_loss)] // 31 fraction bits into f32, as measured
            let frac = ((self.pos & 0xffff_ffff) >> 1) as f32 / 2_147_483_648.0;
            let next = match loop_points {
                Some((ls, le, _)) if i + 1 >= le => ls,
                _ => i + 1,
            };
            let (a, b) = (w.frame(i), w.frame(next));
            let l = (a.0 * (1.0 - frac) + b.0 * frac) * SCALE;
            let r = (a.1 * (1.0 - frac) + b.1 * frac) * SCALE;
            // measured (fmod-probe, three voices): while the gain ramps, the
            // product is not rounded before it is added (the sum is rounded
            // to f32 once); at a steady gain both are f32 operations
            #[allow(clippy::cast_possible_truncation)] // the f32 mix buffer
            if ramp_left > 0 {
                f[0] = (f64::from(f[0]) + f64::from(l) * f64::from(self.gain[0])) as f32;
                f[1] = (f64::from(f[1]) + f64::from(r) * f64::from(self.gain[1])) as f32;
            } else {
                f[0] += l * self.gain[0];
                f[1] += r * self.gain[1];
            }
            if ramp_left > 0 {
                self.gain[0] += delta[0];
                self.gain[1] += delta[1];
                ramp_left -= 1;
                if ramp_left == 0 {
                    // a ramp to a volume below SILENT ends silent, not at the
                    // tiny target (measured on the title music's fade in
                    // menu-browse: its last block's 2.2e-9 gain is 0 after the
                    // ramp; 1,457 frames off by up to 1.2e-10 otherwise)
                    self.gain = if self.volume < SILENT {
                        [0.0; 2]
                    } else {
                        target
                    };
                }
            }
            self.age = self.age.saturating_add(1);
            self.pos += self.step;
            let i = self.pos >> 32;
            match loop_points {
                Some((ls, le, later)) if i >= le => {
                    self.pos -= (le - ls) << 32;
                    self.wrapped = true;
                    loop_points = Some((ls, later, later));
                }
                None if i >= end => {
                    self.ended = true;
                    break;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first frames FMOD mixed of `1_24_the_summoning` (44,100 Hz
    /// stereo, event volume 0.35481339, the game's 0.05) in menu-browse:
    /// its first non-zero samples are right 1 and left 5, both -1.
    #[test]
    fn start_ramp_and_interpolation_match_fmod() {
        let mut pcm = vec![0i16; 2 * 64];
        pcm[3] = -1; // frame 1, right
        pcm[10] = -1; // frame 5, left
        let wave = Arc::new(Wave {
            pcm,
            channels: 2,
            rate: 44_100,
            frames: 64,
            looped: None,
        });
        let mut v = Voice::new(wave, false);
        v.volume = 0.354_813_4 * 0.05;
        let mut out = vec![0.0f32; 2 * BLOCK];
        v.mix(&mut out);
        // (frame, channel, the capture's float)
        for (k, c, want) in [
            (1, 1, -7.772_083e-9f32),
            (2, 1, -2.749_309e-9),
            (5, 0, -2.511_387_5e-8),
            (6, 0, -2.474_377_5e-8),
        ] {
            assert_eq!(out[2 * k + c].to_bits(), want.to_bits(), "frame {k}");
        }
        assert_eq!(out[0].to_bits(), 0);
    }

    fn wave(channels: u16) -> Arc<Wave> {
        let frames = 4 * BLOCK;
        Arc::new(Wave {
            pcm: vec![16384; frames * usize::from(channels)],
            channels,
            rate: RATE,
            frames: u32::try_from(frames).unwrap(),
            looped: None,
        })
    }

    /// Gains measured with fmod-probe in FMOD's stereo speaker mode
    /// (2026-11-15, `PROBE_SPEAKERMODE=2`, bank 1110's mono 28110 and
    /// stereo 29110: audio-platform.md, "Pan"), and the raw mode's.
    #[test]
    fn pans_follow_fmods_speaker_mode() {
        let gains = |channels, stereo, pan: Option<f32>| {
            let mut v = Voice::new(wave(channels), false);
            v.stereo = stereo;
            v.panned = pan.is_some();
            v.pan = pan.unwrap_or(0.0);
            v.pan_gains()
        };
        // raw (the capture): mono left only, pans ignored
        assert_eq!(gains(1, false, None), (1.0, 0.0));
        assert_eq!(gains(1, false, Some(0.5)), (1.0, 0.0));
        assert_eq!(gains(2, false, Some(-1.0)), (1.0, 1.0));
        // stereo: mono centred, at 1 never panned, constant power panned
        assert_eq!(gains(1, true, None), (1.0, 1.0));
        assert_eq!(gains(1, true, Some(0.0)), (0.707_106_77, 0.707_106_77));
        assert_eq!(gains(1, true, Some(-1.0)), (1.0, 0.0));
        assert_eq!(gains(1, true, Some(1.0)), (0.0, 1.0));
        assert_eq!(gains(1, true, Some(0.5)), (0.5, 0.866_025_4));
        // stereo waves: a balance
        assert_eq!(gains(2, true, None), (1.0, 1.0));
        assert_eq!(gains(2, true, Some(0.5)), (0.5, 1.0));
        assert_eq!(gains(2, true, Some(-1.0)), (1.0, 0.0));
    }

    /// A mono sound effect on a stereo device lands centred in both
    /// channels, as FMOD plays it for the original (the user heard
    /// ffx-rust's on the left only).
    #[test]
    fn a_mono_voice_on_a_stereo_device_is_centred() {
        for pan in [None, Some(0.0)] {
            let mut v = Voice::new(wave(1), false);
            v.stereo = true;
            v.panned = pan.is_some();
            v.pan = pan.unwrap_or(0.0);
            let mut out = vec![0.0f32; 2 * BLOCK];
            v.mix(&mut out);
            // past the start ramp
            for f in &out.as_chunks::<2>().0[RAMP as usize..] {
                assert!(f[0] > 0.0, "{pan:?}");
                assert_eq!(f[0].to_bits(), f[1].to_bits(), "{pan:?}");
            }
        }
        // the capture's raw mode stays left only
        let mut v = Voice::new(wave(1), false);
        let mut out = vec![0.0f32; 2 * BLOCK];
        v.mix(&mut out);
        assert!(out.as_chunks::<2>().0.iter().all(|f| f[1] == 0.0));
        assert!(out[2 * BLOCK - 2] > 0.0);
    }

    /// A fade that ends in a volume below SILENT ramps down for 64 frames and
    /// is then silent, not left at the tiny target (menu-browse's title
    /// music: after its last block's ramp the original's gain is 0).
    #[test]
    fn a_ramp_to_a_volume_below_silent_ends_silent() {
        let mut v = Voice::new(wave(2), false);
        v.volume = 0.0008 * 4.0;
        let mut out = vec![0.0f32; 2 * BLOCK];
        v.mix(&mut out); // up to the steady gain
        v.volume = 2.2e-9;
        let mut out = vec![0.0f32; 2 * BLOCK];
        v.mix(&mut out);
        assert!(out[2 * (RAMP as usize - 1)] > 0.0, "still ramping");
        assert!(
            out.as_chunks::<2>().0[RAMP as usize..]
                .iter()
                .all(|f| *f == [0.0, 0.0])
        );
        assert_eq!(v.gain, [0.0; 2]);
    }

    /// A mono ramp wave (frame `i` holds `i`), mixed at a steady unit gain
    /// on the left (the raw mode's mono side), so an output frame is its
    /// source position's sample.
    fn ramp_voice(frames: usize, rate: u32, looped: Option<(u32, u32)>) -> Voice {
        let pcm = (0..frames).map(|i| i16::try_from(i).unwrap()).collect();
        let wave = Arc::new(Wave {
            pcm,
            channels: 1,
            rate,
            frames: u32::try_from(frames).unwrap(),
            looped,
        });
        let mut v = Voice::new(wave, looped.is_some());
        v.gain = [1.0, 0.0];
        v
    }

    /// The loop rule of audio-platform.md ("Loops", measured on `50027_0`
    /// and `35110_1`): the first pass ends at the end point rounded up to a
    /// block, every later pass starts at the start point rounded up and
    /// lasts the loop's length rounded up. Here 70..=200 (131 frames):
    /// the first pass plays 0..256, the next ones 128..320. No replay
    /// reaches a loop inside its window; this is the rule's arithmetic.
    #[test]
    fn a_loop_runs_on_whole_blocks() {
        let mut v = ramp_voice(512, RATE, Some((70, 200)));
        let mut out = vec![0.0f32; 2 * (256 + 2 * 192)];
        v.mix(&mut out);
        let got: Vec<u32> = out
            .as_chunks::<2>()
            .0
            .iter()
            .map(|f| (f[0] * 32768.0).round() as u32)
            .collect();
        let want: Vec<u32> = (0..256).chain(128..320).chain(128..320).collect();
        assert_eq!(got, want);
        assert!(!v.ended);
    }

    /// Points already on a block boundary play as they are (`35110_1`,
    /// 90176..=110143 in the data): 128..=255 loops 0..256, then 128..256.
    #[test]
    fn a_loop_on_block_boundaries_is_not_stretched() {
        let mut v = ramp_voice(512, RATE, Some((128, 255)));
        let mut out = vec![0.0f32; 2 * (256 + 128)];
        v.mix(&mut out);
        let got: Vec<u32> = out
            .as_chunks::<2>()
            .0
            .iter()
            .map(|f| (f[0] * 32768.0).round() as u32)
            .collect();
        let want: Vec<u32> = (0..256).chain(128..256).collect();
        assert_eq!(got, want);
    }

    /// A loop-less looping wave (a `loop` event whose sample has no loop
    /// chunk) wraps over the whole wave: 0..frames again and again.
    #[test]
    fn a_looping_wave_without_loop_points_wraps_whole() {
        let mut v = ramp_voice(128, RATE, None);
        v.looping = true;
        let mut out = vec![0.0f32; 2 * 300];
        v.mix(&mut out);
        let got: Vec<u32> = out
            .as_chunks::<2>()
            .0
            .iter()
            .map(|f| (f[0] * 32768.0).round() as u32)
            .collect();
        let want: Vec<u32> = (0..300).map(|i| i % 128).collect();
        assert_eq!(got, want);
    }

    /// Rates other than 48 kHz (the 44.1 kHz music, the 32 kHz shout
    /// bank): output frame `k` reads source position `k x rate / 48000`,
    /// linearly interpolated, so a ramp wave comes out as the position
    /// itself.
    #[test]
    fn other_rates_interpolate_linearly() {
        for rate in [32_000_u32, 44_100, 24_000] {
            let mut v = ramp_voice(2000, rate, None);
            let mut out = vec![0.0f32; 2 * 600];
            v.mix(&mut out);
            for (k, f) in out.as_chunks::<2>().0.iter().enumerate() {
                let want = k as f64 * f64::from(rate) / 48_000.0;
                let got = f64::from(f[0]) * 32768.0;
                assert!((got - want).abs() < 1e-3, "{rate} Hz frame {k}: {got} vs {want}");
                assert_eq!(f[1], 0.0, "mono waves play on the left only (raw mode)");
            }
        }
    }

    /// Many voices at once add (no limiter in the mixer): 40 voices of the
    /// same quarter-scale sample at a steady unit gain make 40 x the
    /// sample, past full scale (the output stage clamps).
    #[test]
    fn concurrent_voices_add_without_a_limiter() {
        let mut out = vec![0.0f32; 2 * 8];
        for _ in 0..40 {
            let mut v = Voice::new(wave(2), false);
            v.gain = [1.0, 1.0];
            v.mix(&mut out);
        }
        assert_eq!(out[0], 40.0 * 0.5);
        assert_eq!(out[1], 40.0 * 0.5);
    }
}
