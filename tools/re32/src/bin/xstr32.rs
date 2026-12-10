use iced_x86::{Instruction, OpKind};
use re32::*;
use std::collections::BTreeMap;

const USAGE: &str = "usage: xstr32 [--index F] [-i] [--hex] EXE TEXT\n  TEXT: substring of an ASCII or UTF-16LE string in the non-code sections\n  -i    ASCII case-insensitive\n  --hex TEXT is raw bytes as hex pairs (for Shift-JIS or UTF-8 text), matched byte-exact\nReferences listed: code operands/immediates anywhere inside the string, and 32-bit pointers in data (pointer tables).";

fn lower(b: u8) -> u8 { b.to_ascii_lowercase() }

fn main() {
    let (mut a, idx) = parse_args();
    let ci = take(&mut a, "-i");
    let hex = take(&mut a, "--hex");
    if a.len() != 2 {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    let (img, ix) = open(&a[0], idx).unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(1) });
    let (needle, wide): (Vec<u8>, Vec<u8>) = if hex {
        let h: String = a[1].chars().filter(|c| !c.is_whitespace()).collect();
        let b: Vec<u8> = (0..h.len() / 2).filter_map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()).collect();
        (b, Vec::new())
    } else {
        (a[1].as_bytes().to_vec(), a[1].encode_utf16().flat_map(|c| c.to_le_bytes()).collect())
    };
    let eq = |x: &[u8], p: &[u8], w: usize| -> bool {
        if !ci { return x == p; }
        // case-insensitive on the ASCII byte of each character (UTF-16: low byte, high byte must match)
        x.iter().zip(p).enumerate().all(|(k, (&u, &v))| if w == 2 && k % 2 == 1 { u == v } else { lower(u) == lower(v) })
    };
    // string VA -> (end VA, text); each match extended to the NUL-delimited string.
    let mut strs: BTreeMap<u32, (u32, String)> = BTreeMap::new();
    for s in img.sections.iter().filter(|s| !s.exec) {
        for (pat, w) in [(&needle[..], 1usize), (&wide[..], 2)] {
            if pat.is_empty() { continue; }
            let mut i = 0;
            while i + pat.len() <= s.data.len() {
                if eq(&s.data[i..i + pat.len()], pat, w) {
                    let mut st = i;
                    while st >= w && s.data[st - w..st].iter().any(|&b| b != 0) && (i - st) < 512 { st -= w; }
                    if s.data[st..st + w].iter().all(|&b| b == 0) { st += w; }
                    let mut en = i + pat.len();
                    while en + w <= s.data.len() && s.data[en..en + w].iter().any(|&b| b != 0) && (en - i) < 512 { en += w; }
                    let txt: String = if w == 1 { String::from_utf8_lossy(&s.data[st..en]).into() } else {
                        String::from_utf16_lossy(&s.data[st..en].chunks(2).map(|c| u16::from_le_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect::<Vec<_>>()) };
                    strs.insert(s.va + st as u32, (s.va + en as u32, txt));
                    i = en;
                } else { i += 1; }
            }
        }
    }
    if strs.is_empty() { eprintln!("no string match"); return; }
    // reference value -> owning string start (a reference may point into the middle: suffix sharing)
    let owner = |v: u32| -> Option<u32> {
        let (&st, &(en, _)) = strs.range(..=v).next_back()?;
        (v < en).then_some(st)
    };
    let mut code: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for_each_insn(&img, &ix, |i: &Instruction| {
        for n in 0..i.op_count() {
            let v = match i.op_kind(n) { OpKind::Memory => i.memory_displacement32(), OpKind::Immediate32 => i.immediate32(), _ => continue };
            if let Some(st) = owner(v) { code.entry(st).or_default().push(i.ip() as u32); }
        }
    });
    // pointers stored in non-code sections (string tables, structs): any byte offset
    let mut data: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for s in img.sections.iter().filter(|s| !s.exec) {
        for (k, w) in s.data.windows(4).enumerate() {
            let v = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
            if v < img.base { continue; }
            if let Some(st) = owner(v) {
                let at = s.va + k as u32;
                if owner(at).is_none() { data.entry(st).or_default().push(at); }
            }
        }
    }
    for (va, (_, txt)) in &strs {
        println!("# {:08x} {:?}", va, txt);
        for site in code.get(va).into_iter().flatten() { println!("{:08x}\t{}", site, ix.describe(*site)); }
        for at in data.get(va).into_iter().flatten() { println!("{:08x}\tdata pointer", at); }
    }
}

fn take(a: &mut Vec<String>, flag: &str) -> bool {
    let n = a.len();
    a.retain(|x| x != flag);
    a.len() != n
}
