use re32::*;
fn cstr(img: &Image, va: u32) -> Option<String> {
    let b = img.bytes_at(va, 200)?;
    let n = b.iter().position(|&c| c == 0)?;
    Some(String::from_utf8_lossy(&b[..n]).into())
}
fn main() {
    let (a, idx) = parse_args();
    if a.is_empty() {
        eprintln!("usage: vtab32 [--index F] EXE [NAME-SUBSTRING]   (MSVC RTTI: one line per vtable: vtable VA, slots, offset, class; slots follow)");
        std::process::exit(2);
    }
    let filt = a.get(1).cloned();
    let (img, ix) = open(&a[0], idx).unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(1) });
    let mut n = 0;
    for s in img.sections.iter().filter(|s| !s.exec) {
        let mut off = 0;
        while off + 4 <= s.data.len() {
            let at = s.va + off as u32;
            let v = u32::from_le_bytes(s.data[off..off + 4].try_into().unwrap());
            // v = pointer to a complete object locator: sig 0, offset, cdOffset, pTypeDescriptor, pClassDescriptor
            if img.in_image(v) && !img.is_exec(v) && v != 0 {
                if let (Some(sig), Some(td)) = (img.u32_at(v), img.u32_at(v + 12)) {
                    if sig == 0 && img.in_image(td) {
                        if let Some(name) = cstr(&img, td + 8).filter(|n| n.starts_with(".?A")) {
                            let vt = at + 4;
                            let mut slots = Vec::new();
                            let mut p = vt;
                            while let Some(f) = img.u32_at(p) {
                                if !img.is_exec(f) { break; }
                                slots.push(f);
                                p += 4;
                            }
                            if filt.as_ref().is_none_or(|f| name.contains(f.as_str())) {
                                let moff = img.u32_at(v + 4).unwrap_or(0);
                                println!("{:08x}\t{}\t{}\t{}", vt, slots.len(), moff, name);
                                for (i, f) in slots.iter().enumerate() {
                                    println!("  [{i}] {:08x} {}", f, ix.name(*f).map(String::from).unwrap_or_else(|| ix.describe(*f)));
                                }
                                n += 1;
                            }
                        }
                    }
                }
            }
            off += 4;
        }
    }
    eprintln!("{n} vtables");
}
