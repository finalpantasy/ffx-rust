//! The audio coverage map: every FMOD Designer event of the game's
//! `FFX_Data.vbf` against the events the host's event traces started.
//!
//! `FFX_GAME_DIR=<game dir> cargo run --release -p ffx-sound --example
//! audio-coverage -- [--banks] [--unreached <file>] [log...]`
//!
//! Each `log` is a host log (`ffx-rust.log`) of a run with
//! `FFX_HOST_EVENT_TRACE=1`. `--banks` adds the per-bank table;
//! `--unreached <file>` writes the unreached keys (one per line) to a
//! local file; it is never committed (game data).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ffx_sound::coverage::{self, Kind};
use ffx_sound::fev::Project;

fn main() {
    let mut banks = false;
    let mut out = None;
    let mut logs = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--banks" => banks = true,
            "--unreached" => out = args.next(),
            _ => logs.push(a),
        }
    }
    let dir = std::env::var_os("FFX_GAME_DIR").expect("FFX_GAME_DIR");
    let archive = ffx_vbf::Archive::open(PathBuf::from(dir).join("data/FFX_Data.vbf")).unwrap();
    let mut hit = BTreeSet::new();
    for l in &logs {
        let text = std::fs::read(l).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap();
        let r = coverage::reached(&text);
        eprintln!("{l}: {} events started", r.len());
        hit.extend(r);
    }
    // language: US only for voice and SFX (JP holds the same events)
    let mut table: BTreeMap<Kind, [usize; 2]> = BTreeMap::new();
    let mut per_bank: BTreeMap<String, [usize; 2]> = BTreeMap::new();
    let mut unreached = Vec::new();
    let mut known = BTreeSet::new();
    for e in archive.entries().iter().filter(|e| e.path.ends_with(".fev")) {
        let lower = e.path.to_ascii_lowercase();
        if lower.contains("/jp/") || lower.contains("music_ps2") {
            continue;
        }
        let p = Project::parse(&archive.read(e).unwrap()).unwrap();
        for (group, name) in coverage::events(&p) {
            let Some(kind) = coverage::kind(&e.path, &group) else {
                continue;
            };
            let key = coverage::key(&p.name, &group, &name);
            let reached = hit.contains(&key);
            let t = table.entry(kind).or_default();
            t[0] += 1;
            t[1] += usize::from(reached);
            let b = per_bank.entry(p.name.clone()).or_default();
            b[0] += 1;
            b[1] += usize::from(reached);
            if !reached {
                unreached.push(key.clone());
            }
            known.insert(key);
        }
    }
    let (mut all, mut got) = (0, 0);
    println!("{:<28} {:>8} {:>8} {:>8}", "kind", "events", "reached", "banks");
    for (k, [n, r]) in &table {
        let banks_of_kind = per_bank.len();
        let _ = banks_of_kind;
        println!("{:<28} {n:>8} {r:>8}", k.label());
        all += n;
        got += r;
    }
    println!("{:<28} {all:>8} {got:>8}", "total");
    let stray = hit.iter().filter(|k| !known.contains(*k)).count();
    println!("started but not in the US/music list: {stray}");
    println!("projects: {}", per_bank.len());
    let touched = per_bank.values().filter(|b| b[1] > 0).count();
    println!("projects with at least one reached event: {touched}");
    if banks {
        for (n, [t, r]) in &per_bank {
            println!("{n} {t} {r}");
        }
    }
    if let Some(f) = out {
        std::fs::write(f, unreached.join("\n")).unwrap();
    }
}
