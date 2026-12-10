use iced_x86::{Decoder, DecoderOptions, Formatter, FlowControl, IntelFormatter, Instruction};
use re32::*;
fn main() {
    let (a, idx) = parse_args();
    if a.len() != 3 {
        eprintln!("usage: dis32 [--index F] EXE VA LEN   (VA, LEN hex)");
        std::process::exit(2);
    }
    let (img, ix) = open(&a[0], idx).unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(1) });
    let va = parse_hex(&a[1]).unwrap();
    let len = parse_hex(&a[2]).unwrap() as usize;
    let Some(b) = img.bytes_at(va, len) else { eprintln!("VA not in image"); std::process::exit(1) };
    let mut d = Decoder::with_ip(32, b, va as u64, DecoderOptions::NONE);
    let mut fm = IntelFormatter::new();
    fm.options_mut().set_first_operand_char_index(8);
    fm.options_mut().set_hex_prefix("0x");
    fm.options_mut().set_hex_suffix("");
    let mut ins = Instruction::default();
    let mut s = String::new();
    let mut last_fn = 0u32;
    while d.can_decode() {
        d.decode_out(&mut ins);
        let ip = ins.ip() as u32;
        if let Some(f) = ix.containing(ip) {
            if f.addr != last_fn && f.addr == ip { println!("; {} ({:08x})", f.name, f.addr); }
            last_fn = f.addr;
        }
        s.clear();
        fm.format(&ins, &mut s);
        let off = ip - va;
        let raw: String = b[off as usize..(off as usize + ins.len())].iter().map(|x| format!("{x:02x}")).collect();
        let mut note = String::new();
        if matches!(ins.flow_control(), FlowControl::Call | FlowControl::UnconditionalBranch | FlowControl::ConditionalBranch) && ins.op0_kind() == iced_x86::OpKind::NearBranch32 {
            let t = ins.near_branch32();
            if let Some(n) = ix.name(t) { note = format!("  ; {n}"); } else if ix.containing(t).is_some() { note = format!("  ; {}", ix.describe(t)); }
        } else if ins.is_ip_rel_memory_operand() { }
        println!("{:08x}  {:<20}{}{}", ip, raw, s, note);
    }
}
