//! Voice timing audit (docs/voice-timing.md). Needs `FFX_GAME_DIR`.
//!
//! - `voice-audit audit`: every event of the voice FEVs (US and JP, field and
//!   battle): the FEV wave length against the FSB sample's real length.
//! - `voice-audit sync`: the `SyncVoiceList` countdowns (the frames
//!   `VoiceTable_find` 0x006fb410 returns) against the EN and JP sample
//!   lengths of the voice they belong to.
//! - `voice-audit ls <substr>` / `dump <path>` / `pcm <event> <jp|us> <out>`:
//!   archive helpers (`pcm` writes one sample as 16-bit PCM).
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;

use ffx_sound::fev::{Group, Project};
use ffx_sound::fsb::Bank;

type Archive = ffx_vbf::Archive;

struct Row {
    fev: String,
    group: String,
    event: String,
    bank: String,
    rate: u32,
    frames: u32,
    fev_ms: u32,
    /// The sample's real length in microseconds-free ms (rounded down).
    real_ms: u64,
    /// Waves the event holds over all its layers; only the first is audited.
    waves: usize,
}

fn walk(g: &Group, path: &str, out: &mut Vec<(String, ffx_sound::fev::Event)>) {
    for ev in &g.events {
        out.push((path.to_string(), ev.clone()));
    }
    for s in &g.groups {
        walk(s, &format!("{path}/{}", s.name), out);
    }
}

fn rows(a: &Archive) -> Vec<Row> {
    let voice: Vec<_> = a
        .entries()
        .iter()
        .filter(|e| {
            let p = e.path.to_lowercase();
            p.contains("voice") && (p.ends_with(".fev") || p.ends_with(".fsb"))
        })
        .collect();
    let by_path: HashMap<String, _> = voice.iter().map(|e| (e.path.to_lowercase(), *e)).collect();
    let mut fevs: Vec<_> = voice
        .iter()
        .filter(|e| e.path.to_lowercase().ends_with(".fev"))
        .collect();
    fevs.sort_by(|x, y| x.path.cmp(&y.path));
    let mut out = Vec::new();
    for e in fevs {
        let bytes = a.read(e).unwrap();
        let Ok(p) = Project::parse(&bytes) else {
            continue;
        };
        let dir = e.path.rsplit_once('/').map_or("", |x| x.0).to_string();
        let mut banks: HashMap<u32, Option<Bank>> = HashMap::new();
        let mut evs = Vec::new();
        for g in &p.groups {
            walk(g, &g.name, &mut evs);
        }
        for (gp, ev) in evs {
            let Some((w, _once)) = p.wave(&ev) else {
                continue;
            };
            let waves = ev
                .layers
                .iter()
                .filter_map(|l| p.sound_defs.get(usize::from(l.sound_def)))
                .map(|d| d.waves.len())
                .sum();
            let bname = p.banks[w.bank as usize].name.clone();
            let bank = banks.entry(w.bank).or_insert_with(|| {
                let path = format!("{dir}/{bname}.fsb").to_lowercase();
                let ent = by_path.get(&path)?;
                Bank::parse(&a.read(ent).unwrap()).ok()
            });
            let Some(s) = bank.as_ref().and_then(|b| b.samples.get(w.index as usize)) else {
                out.push(Row {
                    fev: e.path.clone(),
                    group: gp,
                    event: ev.name.clone(),
                    bank: bname,
                    rate: 0,
                    frames: 0,
                    fev_ms: w.length_ms,
                    real_ms: 0,
                    waves,
                });
                continue;
            };
            let real = match s.looped {
                Some((0, end)) if end < s.frames && end + 64 >= s.frames => end + 1,
                _ => s.frames,
            };
            out.push(Row {
                fev: e.path.clone(),
                group: gp,
                event: ev.name.clone(),
                bank: bname,
                rate: s.rate,
                frames: s.frames,
                fev_ms: w.length_ms,
                real_ms: u64::from(real) * 1000 / u64::from(s.rate),
                waves,
            });
        }
    }
    out
}

fn find<'a>(a: &'a Archive, suffix: &str) -> Vec<&'a ffx_vbf::Entry> {
    a.entries()
        .iter()
        .filter(|e| e.path.to_lowercase().ends_with(&suffix.to_lowercase()))
        .collect()
}

fn u32s(b: &[u8]) -> Vec<u32> {
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect()
}

/// `ML` mapper: key -> string.
fn mapper(b: &[u8]) -> HashMap<u32, String> {
    let w = u32s(b);
    let n = w[1] as usize;
    (0..n)
        .map(|i| {
            let (k, off) = (w[2 + 2 * i], w[3 + 2 * i] as usize);
            let end = b[off..].iter().position(|&c| c == 0).unwrap() + off;
            (k, String::from_utf8_lossy(&b[off..end]).into_owned())
        })
        .collect()
}

#[allow(clippy::too_many_lines, clippy::cast_possible_wrap)] // a throwaway report tool
fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    let dir = std::env::var_os("FFX_GAME_DIR").expect("FFX_GAME_DIR");
    let a = Archive::open(PathBuf::from(dir).join("data/FFX_Data.vbf")).unwrap();
    match mode.as_str() {
        "ls" => {
            let pat = std::env::args().nth(2).unwrap_or_default().to_lowercase();
            for e in a
                .entries()
                .iter()
                .filter(|e| e.path.to_lowercase().contains(&pat))
            {
                println!("{}", e.path);
            }
        }
        "dump" => {
            let pat = std::env::args().nth(2).unwrap_or_default();
            let e = a.entries().iter().find(|e| e.path == pat).expect("path");
            std::io::stdout().write_all(&a.read(e).unwrap()).unwrap();
        }
        "pcm" => {
            // pcm <event> <jp|us> <out>: the sample's PCM as 16-bit LE, prints rate and channels
            let ev = std::env::args().nth(2).unwrap();
            let lang = format!("/{}/", std::env::args().nth(3).unwrap());
            let out = std::env::args().nth(4).unwrap();
            for e in a.entries() {
                let p = e.path.to_lowercase();
                if !(p.contains("voice") && p.contains(&lang) && p.ends_with(".fsb")) {
                    continue;
                }
                let bytes = a.read(e).unwrap();
                let Ok(b) = Bank::parse(&bytes) else { continue };
                if let Some(s) = b.samples.iter().find(|s| s.name == ev) {
                    let pcm = ffx_sound::ima::decode(&bytes[s.data.clone()], s.channels, s.frames);
                    let raw: Vec<u8> = pcm.iter().flat_map(|v| v.to_le_bytes()).collect();
                    std::fs::write(&out, raw).unwrap();
                    println!(
                        "{} rate {} channels {} frames {}",
                        e.path, s.rate, s.channels, s.frames
                    );
                    return;
                }
            }
            eprintln!("not found");
        }
        "audit" => {
            println!("fev\tgroup\tevent\tbank\trate\tframes\tfev_ms\treal_ms\tdiff_ms");
            let all = rows(&a);
            let multi = all.iter().filter(|r| r.waves > 1).count();
            eprintln!(
                "{} events, {multi} with more than one wave (only the first is audited)",
                all.len()
            );
            for r in all {
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    r.fev,
                    r.group,
                    r.event,
                    r.bank,
                    r.rate,
                    r.frames,
                    r.fev_ms,
                    r.real_ms,
                    i64::from(r.fev_ms) - r.real_ms as i64
                );
            }
        }
        "sync" => {
            let all = rows(&a);
            // event name -> language -> (fev_ms, real_ms), first project wins
            let mut by: HashMap<(String, bool), (u32, u64, String)> = HashMap::new();
            for r in &all {
                let jp =
                    r.fev.to_lowercase().contains("/jp/") || r.fev.to_lowercase().contains("_jp_");
                by.entry((r.event.clone(), jp))
                    .or_insert((r.fev_ms, r.real_ms, r.fev.clone()));
            }
            let idmap = mapper(&a.read(find(&a, "voiceidmapper.txt")[0]).unwrap());
            let list = a.read(find(&a, "syncdata/syncvoicelist.txt")[0]).unwrap();
            let w = u32s(&list);
            println!(
                "event\tk\tvoice_id\tframes\tframes_ms\tname\ten_fev\ten_real\tjp_fev\tjp_real"
            );
            for rec in w[2..2 + 4 * w[1] as usize].as_chunks::<4>().0 {
                let [k, ev, vid, frames] = *rec;
                let name = idmap.get(&vid).cloned().unwrap_or_else(|| "?".into());
                let g = |jp: bool| {
                    by.get(&(name.clone(), jp))
                        .map_or(("-".to_string(), "-".to_string()), |x| {
                            (x.0.to_string(), x.1.to_string())
                        })
                };
                let (ef, er) = g(false);
                let (jf, jr) = g(true);
                println!(
                    "{ev}\t{k}\t{vid:#x}\t{frames}\t{}\t{name}\t{ef}\t{er}\t{jf}\t{jr}",
                    u64::from(frames) * 1000 / 30
                );
            }
        }
        _ => eprintln!("audit | sync | ls <substr> | dump <path> | pcm <event> <jp|us> <out>"),
    }
}
