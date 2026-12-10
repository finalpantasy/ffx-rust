use iced_x86::{Instruction, OpKind};
use re32::*;
use std::collections::BTreeMap;
fn main() {
    let (a, idx) = parse_args();
    if a.len() != 2 {
        eprintln!("usage: xstr32 [--index F] EXE TEXT   (substring of an ASCII or UTF-16 string in the data sections)");
        std::process::exit(2);
    }
    let (img, ix) = open(&a[0], idx).unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(1) });
    let needle = a[1].as_bytes();
    let wide: Vec<u8> = a[1].encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    // string start VA -> text; extend each match back/forward to the NUL-delimited string
    let mut strs: BTreeMap<u32, String> = BTreeMap::new();
    for s in img.sections.iter().filter(|s| !s.exec) {
        for (pat, w) in [(needle, 1usize), (&wide[..], 2)] {
            if pat.is_empty() { continue; }
            let mut i = 0;
            while i + pat.len() <= s.data.len() {
                if &s.data[i..i + pat.len()] == pat {
                    let mut st = i;
                    while st >= w && s.data[st - w..st].iter().any(|&b| b != 0) && (i - st) < 512 { st -= w; }
                    if st != i && st >= w { /* st now at NUL slot or limit */ }
                    // step forward past the NUL slot we may have stopped on
                    if s.data[st..st + w].iter().all(|&b| b == 0) { st += w; }
                    let mut en = i + pat.len();
                    while en + w <= s.data.len() && s.data[en..en + w].iter().any(|&b| b != 0) && (en - i) < 512 { en += w; }
                    let txt: String = if w == 1 { String::from_utf8_lossy(&s.data[st..en]).into() } else {
                        String::from_utf16_lossy(&s.data[st..en].chunks(2).map(|c| u16::from_le_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect::<Vec<_>>()) };
                    strs.insert(s.va + st as u32, txt);
                    i = en;
                } else { i += 1; }
            }
        }
    }
    if strs.is_empty() { eprintln!("no string match"); return; }
    let lo = *strs.keys().next().unwrap();
    let hi = *strs.keys().last().unwrap();
    let mut fm = iced_x86::IntelFormatter::new();
    let mut hits: BTreeMap<u32, Vec<(u32, u32)>> = BTreeMap::new(); // string -> (site)
    for_each_insn(&img, &ix, |i: &Instruction| {
        for n in 0..i.op_count() {
            let v = match i.op_kind(n) { OpKind::Memory => i.memory_displacement32(), OpKind::Immediate32 => i.immediate32(), _ => continue };
            if v >= lo && v <= hi && strs.contains_key(&v) { hits.entry(v).or_default().push((i.ip() as u32, v)); }
        }
    });
    let _ = &mut fm;
    for (va, txt) in &strs {
        println!("# {:08x} {:?}", va, txt);
        for (site, _) in hits.get(va).into_iter().flatten() {
            println!("{:08x}\t{}", site, ix.describe(*site));
        }
    }
}
