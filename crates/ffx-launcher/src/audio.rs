//! The menu's sound (`MainForm.InitializeFmodResources`): its music
//! (`metamenu.ogg`, looped from 5.487 s to 117.308 s) on one channel and a
//! sound effect at a time on another (`metaMenu_SFX_Move.VAG` when the
//! mouse enters an entry, `metaMenu_SFX_Comfirme.VAG` on a click). The
//! music plays at `MusicVolume` × master, the effects at `SFXVolume` ×
//! master; master is `MasterVolume`, or 0 when `Mute` is not `Off`.
//!
//! The original plays them through FMOD; here they are decoded (Ogg
//! Vorbis by lewton, the VAGs' PS-ADPCM below) and mixed into the
//! selected system output (cpal). Without a usable output device, the
//! menu is silent.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// The music's loop (`Sound.setLoopPoints(5487, MS, 117308, MS)`).
pub const LOOP_START_MS: u64 = 5487;
pub const LOOP_END_MS: u64 = 117_308;

/// Decoded sound: interleaved samples in -1..1.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pcm {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

impl Pcm {
    fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels.max(1))
    }

    /// Frame `i` as stereo.
    fn stereo(&self, i: usize) -> (f32, f32) {
        let c = usize::from(self.channels.max(1));
        let l = self.samples.get(i * c).copied().unwrap_or(0.0);
        let r = if c > 1 {
            self.samples.get(i * c + 1).copied().unwrap_or(0.0)
        } else {
            l
        };
        (l, r)
    }
}

/// A VAG file (Sony's PS-ADPCM, mono): a 48-byte header (`VAGp`, then
/// big-endian version, reserved word, data size and sample rate, and a
/// name) and 16-byte blocks of 28 samples. Each block: a byte with the
/// predictor (high nibble) and shift (low nibble), a flag byte (bit 0: the
/// end), 14 bytes of 4-bit samples, low nibble first. A sample is the
/// nibble sign-extended to 16 bits, shifted right by `shift`, plus the
/// predictor's weights of the two previous samples (/64).
#[must_use]
pub fn decode_vag(b: &[u8]) -> Option<Pcm> {
    const WEIGHTS: [(i32, i32); 5] = [(0, 0), (60, 0), (115, -52), (98, -55), (122, -60)];
    if b.get(..4)? != b"VAGp" {
        return None;
    }
    let be =
        |i: usize| -> Option<u32> { Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?)) };
    let size = usize::try_from(be(0x0c)?).ok()?;
    let rate = be(0x10)?;
    let data = b.get(0x30..)?;
    let data = &data[..size.min(data.len())];
    let (mut s1, mut s2) = (0i32, 0i32);
    let mut samples = Vec::with_capacity(data.len() / 16 * 28);
    for block in data.as_chunks::<16>().0 {
        let predictor = usize::from(block[0] >> 4).min(4);
        let shift = u32::from(block[0] & 0x0f);
        let flags = block[1];
        if flags == 7 {
            break;
        }
        let (w0, w1) = WEIGHTS[predictor];
        for &byte in &block[2..] {
            for nibble in [byte & 0x0f, byte >> 4] {
                let raw = i32::from(i16::from_le_bytes([0, nibble << 4]));
                let s = (raw >> shift.min(12)) + ((s1 * w0 + s2 * w1) >> 6);
                let s = s.clamp(-32768, 32767);
                s2 = s1;
                s1 = s;
                #[allow(clippy::cast_precision_loss)] // 16 bits
                samples.push(s as f32 / 32768.0);
            }
        }
        if flags & 1 != 0 {
            break;
        }
    }
    Some(Pcm {
        rate,
        channels: 1,
        samples,
    })
}

/// An Ogg Vorbis file, decoded whole.
#[must_use]
pub fn decode_ogg(b: &[u8]) -> Option<Pcm> {
    let mut r = lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(b)).ok()?;
    let rate = r.ident_hdr.audio_sample_rate;
    let channels = u16::from(r.ident_hdr.audio_channels);
    let mut samples = Vec::new();
    while let Ok(Some(p)) = r.read_dec_packet_itl() {
        samples.extend(p.iter().map(|&s| f32::from(s) / 32768.0));
    }
    Some(Pcm {
        rate,
        channels,
        samples,
    })
}

fn volume_bits(v: f32) -> u32 {
    v.clamp(0.0, 1.0).to_bits()
}

/// What the mixer plays, shared with the output callback.
#[derive(Default)]
struct Mix {
    music: Option<Arc<Pcm>>,
    /// position in the music, in its frames (fractional: resampled)
    music_pos: f64,
    effect: Option<Arc<Pcm>>,
    effect_pos: f64,
}

/// The menu's two channels.
pub struct Sound {
    mix: Arc<Mutex<Mix>>,
    music_volume: Arc<AtomicU32>,
    effect_volume: Arc<AtomicU32>,
    effect_playing: Arc<AtomicBool>,
    stream: Option<cpal::Stream>,
}

fn output_enabled(output: &str, harness: bool) -> bool {
    output != "0" && (!harness || output == "1")
}

#[cfg(windows)]
fn windows_device_id(
    raw: Option<&std::ffi::OsStr>,
) -> Result<Option<cpal::DeviceId>, &'static str> {
    raw.map(|raw| {
        let id = raw
            .to_str()
            .ok_or("FFX_RUST_AUDIO_DEVICE_ID is not Unicode")?;
        if id.is_empty() {
            return Err("FFX_RUST_AUDIO_DEVICE_ID is empty");
        }
        Ok(cpal::DeviceId::new(cpal::HostId::Wasapi, id))
    })
    .transpose()
}

impl Sound {
    /// The selected output stream, disabled by `FFX_RUST_AUDIO_OUT=0` or
    /// by the harness unless it explicitly asks for output.
    #[must_use]
    pub fn new() -> Self {
        let mix = Arc::new(Mutex::new(Mix::default()));
        let music_volume = Arc::new(AtomicU32::new(volume_bits(1.0)));
        let effect_volume = Arc::new(AtomicU32::new(volume_bits(1.0)));
        let effect_playing = Arc::new(AtomicBool::new(false));
        let output = std::env::var("FFX_RUST_AUDIO_OUT").unwrap_or_default();
        let harness = std::env::var_os("FFX_HARNESS").is_some_and(|port| !port.is_empty());
        let stream = if output_enabled(&output, harness) {
            open(
                mix.clone(),
                music_volume.clone(),
                effect_volume.clone(),
                effect_playing.clone(),
            )
            .map_err(|e| eprintln!("ffx-rust-launcher: no sound: {e}"))
            .ok()
        } else {
            None
        };
        Self {
            mix,
            music_volume,
            effect_volume,
            effect_playing,
            stream,
        }
    }

    /// Starts the music from its beginning (it loops for ever).
    pub fn play_music(&self, pcm: Arc<Pcm>) {
        if let Ok(mut m) = self.mix.lock() {
            m.music = Some(pcm);
            m.music_pos = 0.0;
        }
    }

    /// Plays an effect on the effect channel, cutting the one before
    /// (`CHANNELINDEX.REUSE` on channel 1).
    pub fn play_effect(&self, pcm: Arc<Pcm>) {
        if let Ok(mut m) = self.mix.lock() {
            m.effect = Some(pcm);
            m.effect_pos = 0.0;
            self.effect_playing.store(true, Ordering::Release);
        }
    }

    /// Whether an effect still plays (`Channel.isPlaying`); false without
    /// an output device.
    #[must_use]
    pub fn effect_playing(&self) -> bool {
        self.stream.is_some() && self.effect_playing.load(Ordering::Acquire)
    }

    /// The two channels' volumes, 0..1.
    pub fn set_volumes(&self, music: f32, effect: f32) {
        self.music_volume
            .store(volume_bits(music), Ordering::Relaxed);
        self.effect_volume
            .store(volume_bits(effect), Ordering::Relaxed);
    }
}

impl Default for Sound {
    fn default() -> Self {
        Self::new()
    }
}

/// Fills `out` (interleaved, `channels` per frame, at `rate`).
fn fill(
    m: &mut Mix,
    out: &mut [f32],
    channels: usize,
    rate: u32,
    music_v: f32,
    effect_v: f32,
) -> bool {
    out.fill(0.0);
    let channels = channels.max(1);
    let mut effect_on = m.effect.is_some();
    if let Some(music) = m.music.clone() {
        let step = f64::from(music.rate) / f64::from(rate);
        #[allow(clippy::cast_precision_loss)] // ms to frames
        let (start, end) = {
            let r = f64::from(music.rate) / 1000.0;
            let end = ((LOOP_END_MS as f64) * r).min(music.frames() as f64);
            ((LOOP_START_MS as f64) * r, end)
        };
        for frame in out.chunks_exact_mut(channels) {
            if m.music_pos >= end {
                m.music_pos = start + (m.music_pos - end);
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // positive, in range
            let (l, r) = music.stereo(m.music_pos as usize);
            put(frame, l * music_v, r * music_v);
            m.music_pos += step;
        }
    }
    if let Some(effect) = m.effect.clone() {
        let step = f64::from(effect.rate) / f64::from(rate);
        #[allow(clippy::cast_precision_loss)]
        let len = effect.frames() as f64;
        for frame in out.chunks_exact_mut(channels) {
            if m.effect_pos >= len {
                m.effect = None;
                effect_on = false;
                break;
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let (l, r) = effect.stereo(m.effect_pos as usize);
            put(frame, l * effect_v, r * effect_v);
            m.effect_pos += step;
        }
    }
    effect_on
}

fn put(frame: &mut [f32], l: f32, r: f32) {
    if frame.len() == 1 {
        frame[0] += f32::midpoint(l, r);
    } else {
        frame[0] += l;
        frame[1] += r;
    }
}

fn open(
    mix: Arc<Mutex<Mix>>,
    music_volume: Arc<AtomicU32>,
    effect_volume: Arc<AtomicU32>,
    effect_playing: Arc<AtomicBool>,
) -> Result<cpal::Stream, String> {
    use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
    let host = cpal::default_host();
    #[cfg(windows)]
    let endpoint = std::env::var_os("FFX_RUST_AUDIO_DEVICE_ID");
    #[cfg(windows)]
    let device = match windows_device_id(endpoint.as_deref())? {
        Some(id) => host
            .device_by_id(&id)
            .filter(cpal::traits::DeviceTrait::supports_output)
            .ok_or("FFX_RUST_AUDIO_DEVICE_ID does not name an available render endpoint")?,
        None => host.default_output_device().ok_or("no output device")?,
    };
    #[cfg(not(windows))]
    let device = host.default_output_device().ok_or("no output device")?;
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    let format = config.sample_format();
    let cfg: cpal::StreamConfig = config.into();
    let (rate, channels) = (cfg.sample_rate, usize::from(cfg.channels));
    let render = move |out: &mut [f32]| {
        let mv = f32::from_bits(music_volume.load(Ordering::Relaxed));
        let ev = f32::from_bits(effect_volume.load(Ordering::Relaxed));
        if let Ok(mut m) = mix.lock() {
            let on = fill(&mut m, out, channels, rate, mv, ev);
            effect_playing.store(on, Ordering::Release);
        } else {
            out.fill(0.0);
        }
    };
    let err = |e: cpal::Error| eprintln!("ffx-rust-launcher: sound: {e}");
    let stream = match format {
        cpal::SampleFormat::F32 => {
            device.build_output_stream(cfg, move |out: &mut [f32], _| render(out), err, None)
        }
        cpal::SampleFormat::I16 => {
            let mut buf = Vec::new();
            device.build_output_stream(
                cfg,
                move |out: &mut [i16], _| {
                    buf.resize(out.len(), 0.0);
                    render(&mut buf);
                    for (o, s) in out.iter_mut().zip(&buf) {
                        #[allow(clippy::cast_possible_truncation)] // clamped
                        {
                            *o = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                        }
                    }
                },
                err,
                None,
            )
        }
        other => return Err(format!("sample format {other:?}")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_audio_is_opt_in_for_the_harness() {
        assert!(output_enabled("", false));
        assert!(!output_enabled("0", false));
        assert!(!output_enabled("", true));
        assert!(!output_enabled("0", true));
        assert!(output_enabled("1", true));
    }

    #[cfg(windows)]
    #[test]
    fn windows_device_id_keeps_only_unset_on_the_default_path() {
        use std::ffi::{OsStr, OsString};
        use std::os::windows::ffi::OsStringExt as _;

        let raw_id = "{0.0.0.00000000}.{00000000-0000-0000-0000-000000000001}";
        let id = windows_device_id(Some(OsStr::new(raw_id)))
            .unwrap()
            .unwrap();
        assert_eq!(id.host(), cpal::HostId::Wasapi);
        assert_eq!(id.id(), raw_id);
        assert_eq!(windows_device_id(None), Ok(None));
        assert!(windows_device_id(Some(OsStr::new(""))).is_err());
        let invalid = OsString::from_wide(&[0xd800]);
        assert!(windows_device_id(Some(&invalid)).is_err());
    }

    fn vag(blocks: &[[u8; 16]]) -> Vec<u8> {
        let mut b = b"VAGp".to_vec();
        b.extend(6u32.to_be_bytes());
        b.extend(0u32.to_be_bytes());
        b.extend(u32::try_from(blocks.len() * 16).unwrap().to_be_bytes());
        b.extend(48_000u32.to_be_bytes());
        b.resize(0x30, 0);
        for bl in blocks {
            b.extend(bl);
        }
        b
    }

    #[test]
    fn vag_blocks() {
        // predictor 0, shift 12: nibble 1 is 1, nibble 0xf is -1
        let mut a = [0u8; 16];
        a[0] = 0x0c;
        a[2] = 0xf1;
        // predictor 1 (60/64 of the previous), shift 12, all zero nibbles,
        // the end flag
        let mut b = [0u8; 16];
        b[0] = 0x1c;
        b[1] = 1;
        let pcm = decode_vag(&vag(&[a, b, [0xff; 16]])).unwrap();
        assert_eq!((pcm.rate, pcm.channels, pcm.samples.len()), (48_000, 1, 56));
        #[allow(clippy::cast_possible_truncation)] // whole numbers
        let s: Vec<i32> = pcm.samples.iter().map(|&x| (x * 32768.0) as i32).collect();
        assert_eq!(&s[..3], &[1, -1, 0]);
        // decays from the last sample of block a (0): stays 0
        assert!(s[28..].iter().all(|&x| x == 0));
        assert_eq!(decode_vag(b"RIFF"), None);
    }

    #[test]
    fn mixer_loops_music_and_ends_effects() {
        let rate = 1000;
        let frames = usize::try_from(LOOP_END_MS + 10).unwrap();
        #[allow(clippy::cast_precision_loss)]
        let music = Arc::new(Pcm {
            rate,
            channels: 1,
            samples: (0..frames).map(|i| i as f32).collect(),
        });
        #[allow(clippy::cast_precision_loss)]
        let mut m = Mix {
            music: Some(music),
            music_pos: (LOOP_END_MS - 1) as f64,
            effect: Some(Arc::new(Pcm {
                rate,
                channels: 2,
                samples: vec![0.5; 4],
            })),
            effect_pos: 0.0,
        };
        let mut out = vec![0.0; 6];
        let on = fill(&mut m, &mut out, 2, rate, 1.0, 1.0);
        // the last frame before the loop's end, then its start
        #[allow(clippy::cast_precision_loss)]
        let (a, b) = ((LOOP_END_MS - 1) as f32, LOOP_START_MS as f32);
        assert_eq!(out, [a + 0.5, a + 0.5, b + 0.5, b + 0.5, b + 1.0, b + 1.0]);
        assert!(!on, "the effect ended");
        assert!(m.effect.is_none());
    }
}
