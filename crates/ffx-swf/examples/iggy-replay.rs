//! Replays an Iggy call log (`FFX_IGGY_LOG`, `crates/ffx-hook/src/iggy_log.rs`)
//! into Ruffle and writes what Ruffle shows at each of the log's
//! screenshots:
//!
//! ```text
//! iggy-replay <log> <out dir> [--vbf <FFX_Data.vbf>] [--no-pace] [--smooth]
//!     [--quality <q>] [--ss <k>] [--force-smooth] [--mipmaps] [--virtual-clock]
//!     [--no-font] [--float-bounds] [--filter-phase] [--gdraw]
//!     [--slow <ms>] [--draw-all] [--single-layer]
//! ```
//!
//! `--slow <ms>` prints each log event that took that long or longer
//! (`slow: tick b261510 (init false) at Some(1234): 52.0 ms`): where a
//! movie's time goes, its first tick and draw included. `--draw-all`
//! renders and reads back every draw, not only the screenshots' (a draw's
//! real cost).
//! `--single-layer` saves the recorded layer at its display size. Each
//! screenshot in the log must contain exactly one Iggy layer.
//!
//! `--dump <name part>` writes the image of every draw of the movies whose
//! name contains it (`<out>/dump/<movie>-<draw n>-u<update>.png`, straight
//! alpha): how a movie's animation looks frame by frame.
//!
//! `--vector-aa` draws each movie without a bitmap with 8 samples
//! (`Render::gdraw_for`, what `ffx-host` plays with), the others as
//! `--gdraw` does.
//!
//! `--gdraw` is what `ffx-host` plays with (`stage::gdraw_like`,
//! `Render::gdraw`): every switch below and stage quality `low`; put
//! `--quality` after it to override.
//!
//! Each Iggy player of the log becomes a Ruffle player of the same movie
//! (matched by size and hash among the `.swf` files of the player's
//! `FFX_Data.vbf`, `FFX_GAME_DIR/data/FFX_Data.vbf` by default); the game's
//! AS3 calls, the ticks and the display size are replayed in log order, the
//! movie's external calls are answered with the game's recorded answers.
//! At each draw of an update a screenshot was taken of, the movie's image
//! is kept; at the screenshot the kept images are put over each other in
//! draw order into `<out>/<shot>-ruffle.png` (straight alpha, transparent
//! where nothing is drawn). `<out>/replay.txt` lists the movies, the calls
//! Ruffle did not know, and the external calls Ruffle made against the
//! recorded ones.
//!
//! `--quality` sets Ruffle's stage quality; `--ss k` draws at k times the
//! size and box-filters down (`ffx_swf::stage::Render`); `--force-smooth`
//! draws every bitmap smoothed, `--mipmaps` mipmaps them and `--virtual-clock` puts `getTimer` on the
//! player's clock (both need the Ruffle fork build; the latter replaces
//! pacing). `--smooth` marks every bitmap fill smoothed before Ruffle loads the movie
//! (`ffx_swf::patch`), as Iggy draws them.
//!
//! Ruffle's `getTimer` reads the wall clock, so the replay is paced to the
//! game's time (the update count at 30 a second, the game's update rate) unless `--no-pace`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ffx_swf::log::{Event, shot_name};
use ffx_swf::stage::{GameFont, Gpu, Render, Stage};
use image::RgbaImage;

fn fnv(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// An event for `--slow`'s lines: what, which player, which update.
fn event_label(e: &Event) -> String {
    match e {
        Event::Create { player, size, .. } => format!("create {player:x} ({size} bytes)"),
        Event::Destroy { player } => format!("destroy {player:x}"),
        Event::DisplaySize { player, .. } => format!("size {player:x}"),
        Event::Tick {
            player,
            init,
            update,
        } => format!("tick {player:x} (init {init}) at {update:?}"),
        Event::Draw { player, update } => format!("draw {player:x} at {update:?}"),
        Event::Call { player, name, .. } => format!("call {player:x} {name}"),
        Event::MouseMove { player, .. } => format!("mouse {player:x}"),
        Event::Callback { player, name, .. } => format!("callback {player:x} {name}"),
        Event::Shot { update, .. } => format!("shot at {update:?}"),
    }
}

#[allow(clippy::too_many_lines)]
fn main() -> Result<()> {
    if std::env::var_os("FFX_SWF_TRACE").is_some() {
        // Ruffle's warnings and the movies' uncaught AS3 errors, on stderr
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .init();
    }
    let mut args = std::env::args().skip(1);
    let log_path = PathBuf::from(
        args.next()
            .context("usage: iggy-replay <log> <out dir> [--vbf F] [--no-pace]")?,
    );
    let out = PathBuf::from(args.next().context("out dir")?);
    let mut vbf =
        std::env::var_os("FFX_GAME_DIR").map(|d| PathBuf::from(d).join("data/FFX_Data.vbf"));
    let mut pace = true;
    let mut smooth = false;
    let mut no_font = false;
    let mut slow_ms: Option<f64> = None;
    let mut draw_all = false;
    let mut dump: Option<String> = None;
    let mut vector_aa = false;
    let mut single_layer = false;
    let mut render = ffx_swf::stage::Render::default();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--vbf" => vbf = args.next().map(PathBuf::from),
            "--no-pace" => pace = false,
            "--smooth" => smooth = true,
            "--force-smooth" => ffx_swf::stage::force_bitmap_smoothing(true),
            "--no-font" => no_font = true,
            "--mipmaps" => ffx_swf::stage::gdraw_mipmaps(true),
            "--float-bounds" => ffx_swf::stage::iggy_float_bounds(true),
            "--filter-phase" => ffx_swf::stage::iggy_filter_phase(true),
            "--gdraw" => {
                ffx_swf::stage::gdraw_like();
                render = ffx_swf::stage::Render::gdraw();
                pace = false;
            }
            "--virtual-clock" => {
                ffx_swf::stage::deterministic_get_timer(true);
                pace = false;
            }
            "--slow" => slow_ms = args.next().and_then(|v| v.parse().ok()),
            "--draw-all" => draw_all = true,
            "--dump" => dump = args.next(),
            "--vector-aa" => vector_aa = true,
            "--single-layer" => single_layer = true,
            "--quality" => render.quality = args.next(),
            "--ss" => render.ss = args.next().and_then(|v| v.parse().ok()).unwrap_or(1),
            _ => bail!("unknown argument {a}"),
        }
    }
    let vbf = vbf.context("no FFX_Data.vbf (set FFX_GAME_DIR or pass --vbf)")?;
    std::fs::create_dir_all(&out)?;
    let movies = ffx_swf::flash_movies(&vbf)?;
    let font = movies
        .iter()
        .filter(|_| !no_font)
        .find(|(n, _)| n == "box.swf")
        .map(|(_, d)| GameFont::from_swf(d))
        .transpose()?;
    let events = ffx_swf::log::parse(&std::fs::read_to_string(&log_path)?)?;
    let shots: HashSet<u32> = events
        .iter()
        .filter_map(|e| match e {
            Event::Shot { update, .. } => *update,
            _ => None,
        })
        .collect();
    // the game's answers per player and name, in order
    let mut answers: HashMap<u32, HashMap<String, VecDeque<Option<String>>>> = HashMap::new();
    let mut recorded: HashMap<u32, Vec<String>> = HashMap::new();
    for e in &events {
        if let Event::Callback {
            player,
            name,
            answer,
            ..
        } = e
        {
            answers
                .entry(*player)
                .or_default()
                .entry(name.clone())
                .or_default()
                .push_back(answer.clone());
            recorded.entry(*player).or_default().push(name.clone());
        }
    }
    let gpu = Gpu::new()?;
    let mut report = String::new();
    let mut stages: HashMap<u32, (String, Stage)> = HashMap::new();
    let mut finished: Vec<(u32, String, Stage)> = Vec::new();
    let mut kept: HashMap<u32, Vec<(u32, RgbaImage)>> = HashMap::new();
    let mut unknown: Vec<String> = Vec::new();
    let start = Instant::now();
    let mut n_dump = 0u32;
    let mut first_update: Option<u32> = None;
    for e in &events {
        let t0 = Instant::now();
        let what = slow_ms.map(|_| event_label(e));
        match e {
            Event::Create { player, size, hash } => {
                let Some((name, data)) = movies
                    .iter()
                    .find(|(_, d)| d.len() == *size as usize && fnv(d) == *hash)
                else {
                    let _ = writeln!(report, "player {player:x}: no movie of {size} bytes");
                    continue;
                };
                // The start-up logos: the harness skips them (docs/harness.md).
                if name == "openingscreen.swf" {
                    let _ = writeln!(
                        report,
                        "player {player:x}: {name} (skipped, the start-up logos)"
                    );
                    continue;
                }
                let patched;
                let data = if smooth {
                    let (d, n) = ffx_swf::patch::smooth_bitmap_fills(data)?;
                    let _ = writeln!(report, "{name}: {n} bitmap fills marked smoothed");
                    patched = d;
                    &patched
                } else {
                    data
                };
                let stage = Stage::new(
                    &gpu,
                    data,
                    &format!("file:///{name}"),
                    (1280, 720),
                    font.as_ref(),
                    &if vector_aa {
                        Render::gdraw_for(data)
                    } else {
                        render.clone()
                    },
                )?;
                if let Some(a) = answers.remove(player) {
                    stage.answers.borrow_mut().queued = a;
                }
                let _ = writeln!(report, "player {player:x}: {name}");
                stages.insert(*player, (name.clone(), stage));
            }
            Event::Destroy { player } => {
                if let Some((name, s)) = stages.remove(player) {
                    finished.push((*player, name, s));
                }
            }
            Event::DisplaySize { player, w, h } => {
                if let Some((_, s)) = stages.get_mut(player) {
                    s.set_size(*w, *h);
                }
            }
            Event::Tick { player, update, .. } => {
                if pace && let Some(u) = update {
                    let first = *first_update.get_or_insert(*u);
                    let due = start + Duration::from_secs_f64(f64::from(u - first.min(*u)) / 30.0);
                    if let Some(wait) = due.checked_duration_since(Instant::now()) {
                        std::thread::sleep(wait);
                    }
                }
                if let Some((_, s)) = stages.get_mut(player) {
                    s.tick();
                }
            }
            Event::Draw { player, update } => {
                if draw_all && let Some((_, s)) = stages.get_mut(player) {
                    s.capture_premultiplied()?;
                }
                if let Some(d) = &dump
                    && let Some((name, s)) = stages.get_mut(player)
                    && name.contains(d.as_str())
                {
                    let img = s.capture()?;
                    let dir = out.join("dump");
                    std::fs::create_dir_all(&dir)?;
                    n_dump += 1;
                    img.save(dir.join(format!(
                        "{name}-{n_dump:04}-u{}.png",
                        update.map_or(-1, i64::from)
                    )))?;
                }
                if let Some(u) = update
                    && shots.contains(u)
                    && let Some((_, s)) = stages.get_mut(player)
                {
                    let img = s.capture()?;
                    let list = kept.entry(*u).or_default();
                    list.retain(|(p, _)| p != player);
                    list.push((*player, img));
                }
            }
            Event::Call {
                player, name, args, ..
            } => {
                if let Some((movie, s)) = stages.get_mut(player) {
                    let r = s.call(name, args);
                    if r == ruffle_core::external::Value::Null && !unknown.iter().any(|u| u == name)
                    {
                        // Ruffle answers Null for a name with no callback (and
                        // logs "Calling unknown internal interface").
                        unknown.push(format!("{name} ({movie})"));
                    }
                }
            }
            Event::MouseMove { player, x, y } => {
                if let Some((_, s)) = stages.get_mut(player) {
                    s.mouse_move(*x, *y);
                }
            }
            Event::Callback { .. } => {}
            Event::Shot { path, update } => {
                let name = shot_name(path);
                let path = out.join(format!("{name}-ruffle.png"));
                let layers = update
                    .and_then(|u| kept.get(&u))
                    .map_or(&[][..], Vec::as_slice);
                if single_layer {
                    let [(_, layer)] = layers else {
                        bail!(
                            "{name}: expected one recorded Iggy layer, found {}",
                            layers.len()
                        );
                    };
                    layer.save(path)?;
                } else {
                    let mut img = RgbaImage::new(1280, 720);
                    for (_, layer) in layers {
                        if layer.dimensions() == img.dimensions() {
                            ffx_swf::compose::over(&mut img, layer);
                        }
                    }
                    img.save(path)?;
                }
                eprintln!("{name}: update {update:?}, {} layers", layers.len());
            }
        }
        if let (Some(limit), Some(what)) = (slow_ms, what) {
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            if ms >= limit {
                eprintln!("slow: {what}: {ms:.1} ms");
            }
        }
    }
    let _ = writeln!(
        report,
        "calls Ruffle answered with null (no callback, or one returning null): {unknown:?}"
    );
    for (player, name, s) in finished
        .iter()
        .map(|(p, n, s)| (p, n, s))
        .chain(stages.iter().map(|(p, (n, s))| (p, n, s)))
    {
        let asked: Vec<String> = s
            .answers
            .borrow()
            .asked
            .iter()
            .map(|c| c.name.clone())
            .collect();
        let rec = recorded.get(player).cloned().unwrap_or_default();
        let _ = writeln!(
            report,
            "{name} ({player:x}): {} ticks; external calls: Ruffle {} / Iggy {}{}",
            s.ticks,
            asked.len(),
            rec.len(),
            if asked == rec {
                " (same names, same order)"
            } else {
                ""
            }
        );
        if asked != rec {
            let _ = writeln!(report, "  Ruffle: {asked:?}");
            let _ = writeln!(report, "  Iggy:   {rec:?}");
        }
    }
    std::fs::write(out.join("replay.txt"), &report)?;
    print!("{report}");
    Ok(())
}
