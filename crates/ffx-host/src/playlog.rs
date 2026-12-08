//! The play log: what a tester's `ffx-rust.log` needs to place a report.
//! A header at the start (build, system, game files) and, while the game
//! runs, one line per map change, event change, battle start and end, and
//! a speed line about every minute. Lines go to stderr (the player's
//! `ffx-rust.log`) and to the run's notes (`crate::log`, so a hard-stop
//! report's last lines show them too).
//!
//! On in a player's run; `FFX_HOST_PLAYLOG=0` turns it off, `=1` on in
//! any run. Reading the world each update is a
//! handful of arena reads ([`ffx_state::read_world`]).

use std::sync::Mutex;
use std::time::Instant;

use crate::exec::Exec;

/// What the last update saw.
struct Seen {
    started: Instant,
    map: u16,
    entrance: u8,
    story: u16,
    event: String,
    battle: bool,
    battle_from: Option<(Instant, u32)>,
    /// The last speed line: time and update.
    speed_at: (Instant, u32),
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

/// On in a player's run (`crate::hardstop::armed`), or with
/// `FFX_HOST_PLAYLOG=1`; off with `FFX_HOST_PLAYLOG=0`. Harness runs and
/// replays leave it off unless asked.
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("FFX_HOST_PLAYLOG").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => crate::hardstop::armed(),
    })
}

fn line(s: &str) {
    eprintln!("{s}");
    crate::log::note(s);
}

/// A path with the home folder replaced by `~` (a log a tester posts
/// should not carry their account name).
#[must_use]
pub fn private_path(p: &std::path::Path) -> String {
    let s = p.display().to_string();
    for var in ["USERPROFILE", "HOME"] {
        if let Some(home) = std::env::var_os(var) {
            let home = home.to_string_lossy().into_owned();
            if !home.is_empty()
                && let (Some(head), Some(tail)) = (s.get(..home.len()), s.get(home.len()..))
                && head.eq_ignore_ascii_case(&home)
            {
                return format!("~{tail}");
            }
        }
    }
    s
}

/// The header: build, system, game files, options. `game` is the game
/// folder, `args` the command line after the program.
pub fn header(game: &std::path::Path, args: &[String]) {
    if !on() {
        return;
    }
    let env = crate::hardstop::Env::current();
    line(&format!(
        "playlog: ffx-rust {} ({}, {}, features [{}]) started {} UTC",
        env.version,
        env.commit,
        env.profile,
        env.features.join(" "),
        env.time
    ));
    let cpus = std::thread::available_parallelism().map_or(0, std::num::NonZero::get);
    line(&format!(
        "playlog: system {} with {cpus} logical CPUs",
        env.os
    ));
    let exe = game.join("FFX.exe");
    let size = std::fs::metadata(&exe).map_or(0, |m| m.len());
    line(&format!(
        "playlog: game folder {} (FFX.exe {size} bytes)",
        private_path(game)
    ));
    if !args.is_empty() {
        line(&format!("playlog: arguments {}", args.join(" ")));
    }
    let mut vars: Vec<String> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let k = k.to_string_lossy().into_owned();
            k.starts_with("FFX_")
                .then(|| format!("{k}={}", private_path(std::path::Path::new(&v))))
        })
        .collect();
    vars.sort();
    if !vars.is_empty() {
        line(&format!("playlog: environment {}", vars.join(" ")));
    }
}

/// The boundary before update `frame` (the main thread, `crate::clock`).
pub(crate) fn boundary(e: &Exec, frame: u32) {
    if !on() {
        return;
    }
    let arena = e.shared().arena();
    let reader = |at: u32, out: &mut [u8]| {
        if !arena.is_mapped(at, out.len()) {
            return false;
        }
        arena.read_bytes(at, out);
        true
    };
    let world = ffx_state::read_world(&reader);
    let Ok(mut seen) = SEEN.lock() else {
        return;
    };
    let now = Instant::now();
    let last = seen.get_or_insert_with(|| Seen {
        started: now,
        map: u16::MAX,
        entrance: u8::MAX,
        story: u16::MAX,
        event: String::new(),
        battle: false,
        battle_from: None,
        speed_at: (now, frame),
    });
    let secs_in = now.duration_since(last.started).as_secs_f64();
    let at = format!("playlog: t={secs_in:.1}s update {frame}:");
    if world.map != last.map || world.entrance != last.entrance || world.event != last.event {
        line(&format!(
            "{at} map {} entrance {} story {} event {} level {}",
            world.map,
            world.entrance,
            world.story,
            if world.event.is_empty() {
                "-"
            } else {
                &world.event
            },
            if world.level.is_empty() {
                "-"
            } else {
                &world.level
            },
        ));
        last.map = world.map;
        last.entrance = world.entrance;
        last.event.clone_from(&world.event);
        last.story = world.story;
    } else if world.story != last.story {
        line(&format!("{at} story {} -> {}", last.story, world.story));
        last.story = world.story;
    }
    if world.battle != last.battle {
        if world.battle {
            line(&format!("{at} battle starts on map {}", world.map));
            last.battle_from = Some((now, frame));
        } else {
            let took = last
                .battle_from
                .take()
                .map_or(String::new(), |(began, from)| {
                    format!(
                        " after {:.1}s ({} updates)",
                        now.duration_since(began).as_secs_f64(),
                        frame.saturating_sub(from)
                    )
                });
            line(&format!("{at} battle ends{took}"));
        }
        last.battle = world.battle;
    }
    let (since, from) = last.speed_at;
    let secs = now.duration_since(since).as_secs_f64();
    if secs >= 60.0 {
        let n = frame.saturating_sub(from);
        line(&format!(
            "{at} {:.1} updates/s over the last {secs:.0}s",
            f64::from(n) / secs
        ));
        last.speed_at = (now, frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_under_home_loses_the_account_name() {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
        if let Some(h) = home {
            let p = std::path::Path::new(&h).join("games").join("FFX");
            let s = private_path(&p);
            assert!(s.starts_with('~'), "{s}");
        }
        assert_eq!(private_path(std::path::Path::new("Z:/x/y")), "Z:/x/y");
    }
}
