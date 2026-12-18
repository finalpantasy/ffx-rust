//! The Rust engine's mix on the default output device (or the endpoint
//! selected by `FFX_RUST_AUDIO_DEVICE_ID`) through WASAPI shared mode,
//! when `FFX_RUST_AUDIO=1` and no `FFX_AUDIO_WAV` is set
//! (`docs/formats/audio-platform.md`, "Output").
//!
//! The game clock drives the mix: each `EventSystem::update` hands one
//! block to [`push`], which only appends it to a queue and never waits. An
//! output thread of its own feeds the device from the queue whenever the
//! device asks. So the device's clock never paces the game and nothing the
//! game sees depends on it:
//!
//! - **underrun** (the device wants frames the game has not mixed yet, e.g.
//!   during a load): silence is written and counted;
//! - **overrun** (the game mixes faster than real time, e.g. the harness's
//!   fast mode): the queue keeps at most [`MAX_QUEUE`] frames and drops the
//!   oldest, counted.
//!
//! Playback starts once [`PREFILL`] frames are queued (100 ms) and again
//! after each underrun. The thread logs the device, its format and every
//! 10 s the frames written, underruns and overruns to the hook log.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::log::log;

/// Frames queued before playback (re)starts: three FMOD ticks.
const PREFILL: usize = 4800;
/// Frames the queue keeps at most (0.5 s); older ones are dropped.
const MAX_QUEUE: usize = 24_000;
const RATE: u32 = 48_000;
const DEVICE_ID_ENV: &str = "FFX_RUST_AUDIO_DEVICE_ID";

/// Parses the optional environment value without conflating malformed values
/// with an unset variable. An explicit value must never fall back to default.
fn device_id_from_env(value: Option<&OsStr>) -> Result<Option<&str>, &'static str> {
    let Some(value) = value else {
        return Ok(None);
    };
    let id = value
        .to_str()
        .ok_or("FFX_RUST_AUDIO_DEVICE_ID is not valid Unicode")?;
    if id.trim().is_empty() {
        return Err("FFX_RUST_AUDIO_DEVICE_ID is empty");
    }
    Ok(Some(id))
}

static QUEUE: Mutex<VecDeque<f32>> = Mutex::new(VecDeque::new());
static ON: AtomicBool = AtomicBool::new(false);
static WRITTEN: AtomicU64 = AtomicU64::new(0);
static UNDERRUNS: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// The device output runs (the mix follows the game's real time then).
#[must_use]
pub fn on() -> bool {
    ON.load(Ordering::Acquire)
}

/// Frames queued for the device and not written to it yet (`ffx-host`'s
/// feeder keeps this above [`PREFILL`]).
#[must_use]
pub fn queued() -> usize {
    QUEUE.lock().map_or(0, |q| q.len() / 2)
}

/// Underruns so far.
#[must_use]
pub fn underruns() -> u64 {
    UNDERRUNS.load(Ordering::Relaxed)
}

/// Hands one mixed block (interleaved stereo) to the device. Never waits
/// for the device.
pub fn push(block: &[f32]) {
    if !ON.load(Ordering::Acquire) {
        return;
    }
    let Ok(mut q) = QUEUE.lock() else { return };
    q.extend(block.iter().copied());
    let over = q.len().saturating_sub(2 * MAX_QUEUE);
    if over > 0 {
        q.drain(..over);
        DROPPED.fetch_add(over as u64 / 2, Ordering::Relaxed);
    }
}

/// Starts the output thread (`FFX_RUST_AUDIO_OUT=0` keeps it off; harness
/// games on the virtual clock keep it off too, as FMOD's capture set-up
/// does, unless `FFX_RUST_AUDIO_OUT=1`).
pub fn start() {
    let env = |n: &str| std::env::var(n).unwrap_or_default();
    let lockstep = !env("FFX_HARNESS").is_empty()
        && env("FFX_HARNESS_FAST") == "1"
        && env("FFX_HARNESS_VIRTUAL_CLOCK") == "1";
    match env("FFX_RUST_AUDIO_OUT").as_str() {
        "0" => return,
        "1" => {}
        _ if lockstep => return,
        _ => {}
    }
    ON.store(true, Ordering::Release);
    let spawned = std::thread::Builder::new()
        .name("ffx-rust-audio-out".into())
        .spawn(|| {
            if let Err(e) = run() {
                log(&format!("  rust audio out: stopped: {e}"));
            }
            ON.store(false, Ordering::Release);
        });
    if let Err(e) = spawned {
        log(&format!("  rust audio out: no thread: {e}"));
        ON.store(false, Ordering::Release);
    }
}

#[cfg(windows)]
struct AudioScheduling(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl AudioScheduling {
    fn register() -> Option<Self> {
        use windows_sys::Win32::System::Threading::AvSetMmThreadCharacteristicsW;

        let task: Vec<u16> = "Audio\0".encode_utf16().collect();
        let mut index = 0;
        // SAFETY: task is a NUL-terminated wide string and index is writable.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index) };
        if handle.is_null() {
            log(&format!(
                "  rust audio out: Windows audio scheduling unavailable: {}",
                std::io::Error::last_os_error()
            ));
            None
        } else {
            log("  rust audio out: registered Windows Audio scheduling");
            Some(Self(handle))
        }
    }
}

#[cfg(windows)]
impl Drop for AudioScheduling {
    fn drop(&mut self) {
        // SAFETY: this handle was registered by this same render thread.
        unsafe { windows_sys::Win32::System::Threading::AvRevertMmThreadCharacteristics(self.0) };
    }
}

#[cfg(windows)]
fn run() -> Result<(), String> {
    use wasapi::{Direction, SampleType, StreamMode, WaveFormat};
    let e = |x: wasapi::WasapiError| x.to_string();
    let configured_id = std::env::var_os(DEVICE_ID_ENV);
    let requested_id =
        device_id_from_env(configured_id.as_deref()).map_err(|error| error.to_owned())?;
    let _ = wasapi::initialize_mta();
    let enumerator = wasapi::DeviceEnumerator::new().map_err(e)?;
    let (device, explicitly_selected_id) = match requested_id {
        None => (
            enumerator
                .get_default_device(&Direction::Render)
                .map_err(e)?,
            None,
        ),
        Some(requested_id) => {
            let device = enumerator.get_device(requested_id).map_err(|error| {
                format!("{DEVICE_ID_ENV} endpoint {requested_id:?} is unavailable: {error}")
            })?;
            let direction = device.get_direction();
            let actual_id = device.get_id().map_err(|error| {
                format!("could not read the selected WASAPI endpoint ID: {error}")
            })?;
            if direction != Direction::Render {
                return Err(format!(
                    "{DEVICE_ID_ENV} endpoint {actual_id:?} has direction {direction}; expected Render"
                ));
            }
            (device, Some(actual_id))
        }
    };
    let name = device.get_friendlyname().unwrap_or_default();
    let mut client = device.get_iaudioclient().map_err(e)?;
    let format = WaveFormat::new(32, 32, &SampleType::Float, RATE as usize, 2, None);
    let (period, _) = client.get_device_period().map_err(e)?;
    client
        .initialize_client(
            &format,
            &Direction::Render,
            &StreamMode::EventsShared {
                autoconvert: true,
                buffer_duration_hns: period,
            },
        )
        .map_err(e)?;
    let event = client.set_get_eventhandle().map_err(e)?;
    let render = client.get_audiorenderclient().map_err(e)?;
    let size = client.get_buffer_size().map_err(e)?;
    log(&format!(
        "  rust audio out: device \"{name}\" opened, 48000 Hz stereo float (shared, converted by Windows), buffer {size} frames, period {period} x 100 ns"
    ));
    // A full mixer queue cannot cover a missed WASAPI wake. Give this thread
    // the Windows audio scheduling class so it can refill the device on time.
    let _scheduling = AudioScheduling::register();
    // Prime the negotiated WASAPI buffer before Start. These silent frames
    // do not consume the game's queue or count as mixed audio/underruns.
    let preroll_frames = size as usize;
    let preroll_bytes = preroll_frames
        .checked_mul(format.get_blockalign() as usize)
        .filter(|&bytes| bytes != 0)
        .ok_or("audio preroll: invalid buffer size")?;
    let mut preroll = Vec::new();
    preroll
        .try_reserve_exact(preroll_bytes)
        .map_err(|e| format!("audio preroll: cannot allocate buffer: {e}"))?;
    preroll.resize(preroll_bytes, 0u8);
    render
        .write_to_device(
            preroll_frames,
            &preroll,
            Some(wasapi::BufferFlags {
                silent: true,
                ..wasapi::BufferFlags::none()
            }),
        )
        .map_err(e)?;
    if let Some(id) = explicitly_selected_id {
        log(&format!(
            "  rust audio out: selected explicit WASAPI render endpoint id {id:?}"
        ));
    }
    client.start_stream().map_err(e)?;
    let mut playing = false;
    let mut report = Instant::now();
    loop {
        let _ = event.wait_for_event(100);
        let space = client.get_available_space_in_frames().map_err(e)? as usize;
        let mut data = vec![0f32; space * 2];
        if let Ok(mut q) = QUEUE.lock() {
            if !playing && q.len() >= PREFILL * 2 {
                playing = true;
            }
            if playing {
                let n = (q.len() / 2).min(space);
                for (d, s) in data.iter_mut().zip(q.drain(..n * 2)) {
                    *d = s;
                }
                if n < space {
                    // underrun: silence for the rest, refill before playing on
                    UNDERRUNS.fetch_add(1, Ordering::Relaxed);
                    playing = false;
                }
                WRITTEN.fetch_add(n as u64, Ordering::Relaxed);
            }
        }
        let bytes: Vec<u8> = data.iter().flat_map(|x| x.to_le_bytes()).collect();
        render.write_to_device(space, &bytes, None).map_err(e)?;
        if report.elapsed() >= Duration::from_secs(10) {
            report = Instant::now();
            log(&format!(
                "  rust audio out: {} frames written, {} underruns, {} frames dropped",
                WRITTEN.load(Ordering::Relaxed),
                UNDERRUNS.load(Ordering::Relaxed),
                DROPPED.load(Ordering::Relaxed)
            ));
        }
        if !ON.load(Ordering::Acquire) {
            let _ = client.stop_stream();
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::device_id_from_env;
    use std::ffi::{OsStr, OsString};

    #[test]
    fn absent_device_id_selects_default() {
        assert_eq!(device_id_from_env(None), Ok(None));
    }

    #[test]
    fn explicit_device_id_is_preserved_exactly() {
        assert_eq!(
            device_id_from_env(Some(OsStr::new(" endpoint-id "))),
            Ok(Some(" endpoint-id "))
        );
    }

    #[test]
    fn whitespace_only_device_id_fails_closed() {
        assert_eq!(
            device_id_from_env(Some(OsStr::new(" \t\r\n "))),
            Err("FFX_RUST_AUDIO_DEVICE_ID is empty")
        );
    }

    #[test]
    fn empty_device_id_fails_closed() {
        assert_eq!(
            device_id_from_env(Some(OsStr::new(""))),
            Err("FFX_RUST_AUDIO_DEVICE_ID is empty")
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_device_id_fails_closed() {
        use std::os::unix::ffi::OsStringExt;
        let value = OsString::from_vec(vec![0xff]);
        assert_eq!(
            device_id_from_env(Some(&value)),
            Err("FFX_RUST_AUDIO_DEVICE_ID is not valid Unicode")
        );
    }

    #[cfg(windows)]
    #[test]
    fn non_unicode_device_id_fails_closed() {
        use std::os::windows::ffi::OsStringExt;
        let value = OsString::from_wide(&[0xd800]);
        assert_eq!(
            device_id_from_env(Some(&value)),
            Err("FFX_RUST_AUDIO_DEVICE_ID is not valid Unicode")
        );
    }
}

#[cfg(not(windows))]
fn run() -> Result<(), String> {
    Err("no output device off Windows".into())
}
