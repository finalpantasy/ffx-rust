use iced_x86::{Instruction, OpKind};
use re32::*;
fn operand_vals(i: &Instruction) -> Vec<(u32, &'static str)> {
    let mut v = Vec::new();
    for n in 0..i.op_count() {
        match i.op_kind(n) {
            OpKind::Memory => {
                let d = i.memory_displacement32();
                let kind = if i.memory_base() == iced_x86::Register::None && i.memory_index() == iced_x86::Register::None { "abs" } else { "disp" };
                v.push((d, kind));
            }
            OpKind::Immediate32 => v.push((i.immediate32(), "imm")),
            _ => {}
        }
    }
    v
}
pub fn scan(img: &Image, ix: &Index, lo: u32, hi: u32) -> Vec<(u32, u32, &'static str, String)> {
    let mut out = Vec::new();
    let mut fm = iced_x86::IntelFormatter::new();
    for_each_insn(img, ix, |i| {
        for (v, k) in operand_vals(i) {
            if v >= lo && v <= hi && v >= 0x1000 {
                use iced_x86::Formatter;
                let mut s = String::new();
                fm.format(i, &mut s);
                out.push((i.ip() as u32, v, k, s));
                break;
            }
        }
    });
    out
}
fn main() {
    let (a, idx) = parse_args();
    if a.len() != 3 {
        eprintln!("usage: xref32 [--index F] EXE LO HI   (hex, inclusive; matches absolute memory operands, displacements and 32-bit immediates)");
        std::process::exit(2);
    }
    let (img, ix) = open(&a[0], idx).unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(1) });
    let (lo, hi) = (parse_hex(&a[1]).unwrap(), parse_hex(&a[2]).unwrap());
    for (site, v, k, s) in scan(&img, &ix, lo, hi) {
        println!("{:08x}\t{:08x}\t{}\t{}\t{}", site, v, k, ix.describe(site), s);
    }
}
