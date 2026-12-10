use iced_x86::{FlowControl, OpKind};
use re32::*;
fn main() {
    let (a, idx) = parse_args();
    if a.len() < 2 {
        eprintln!("usage: callers32 [--index F] EXE ADDR...   (hex)");
        std::process::exit(2);
    }
    let (img, ix) = open(&a[0], idx).unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(1) });
    let targets: Vec<u32> = a[1..].iter().map(|s| parse_hex(s).unwrap()).collect();
    let mut hits: Vec<(u32, u32, &'static str)> = Vec::new();
    for_each_insn(&img, &ix, |i| {
        let k = match i.flow_control() {
            FlowControl::Call => "call",
            FlowControl::UnconditionalBranch => "jmp",
            FlowControl::ConditionalBranch => "jcc",
            _ => return,
        };
        if i.op0_kind() == OpKind::NearBranch32 {
            let t = i.near_branch32();
            if targets.contains(&t) { hits.push((t, i.ip() as u32, k)); }
        }
    });
    hits.sort();
    for t in &targets {
        println!("# {:08x} {}", t, ix.name(*t).unwrap_or("?"));
        for (_, site, k) in hits.iter().filter(|h| h.0 == *t) {
            println!("{:08x}\t{}\t{}", site, k, ix.describe(*site));
        }
    }
}
