//! Lists, per worker of every shipped event script, the voice natives
//! (`0x00d5` standby, `0x00d6` start, `0x00d7` stop, `0x00d8` is-playing,
//! `0x00d9` sound-wait) with the integer constants and immediates around
//! them: `FFX_GAME_DIR=... cargo run -p ffx-script --example voice_waits
//! [path filter]`. Used to read which native waits on each voice.
use std::path::PathBuf;

use ffx_script::opcode::{OPCODES, Operand};

fn main() {
    let filter = std::env::args().nth(1).unwrap_or_default();
    let dir = PathBuf::from(std::env::var_os("FFX_GAME_DIR").expect("FFX_GAME_DIR"));
    let archive = ffx_vbf::Archive::open(dir.join("data/FFX_Data.vbf")).unwrap();
    for e in archive.entries() {
        let p = &e.path;
        if !p.ends_with(".ebp") || !p.contains(&filter) {
            continue;
        }
        let bytes = archive.read(archive.find(p).unwrap()).unwrap();
        let Ok(file) = ffx_script::Container::parse(bytes) else {
            continue;
        };
        let script = &file.script;
        for (wi, w) in script.workers().iter().enumerate() {
            let Ok(code) = script.decode(w.range.clone()) else {
                continue;
            };
            let voice = |i: &ffx_script::Instr| {
                matches!(i.opcode, 0x35 | 0x58) && matches!(i.operand, Some(0xd5..=0xd9 | 0xc010))
            };
            if !code.iter().any(voice) {
                continue;
            }
            println!("== {p} worker {wi}");
            let mut line = String::new();
            for i in &code {
                let op = &OPCODES[usize::from(i.opcode)];
                let tok = match (op.operand, i.operand) {
                    (Operand::Int, Some(c)) => format!(
                        "c{}",
                        script
                            .int_const(wi, c)
                            .map_or("?".into(), |v| v.to_string())
                    ),
                    (Operand::Imm, Some(v)) => format!("i{}", v.cast_signed()),
                    (Operand::Func, Some(f)) => format!("{}:F{f:#x}", op.name),
                    (Operand::Label, Some(l)) => format!("{}:L{l}", op.name),
                    (_, Some(v)) => format!("{}:{v:#x}", op.name),
                    (_, None) => op.name.to_string(),
                };
                line.push_str(&tok);
                line.push(' ');
                if voice(i) {
                    println!("  {:#06x} {line}", i.offset);
                    line.clear();
                }
            }
        }
    }
}
