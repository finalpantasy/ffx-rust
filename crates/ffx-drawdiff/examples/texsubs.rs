//! Per-subresource hashes of the textures in a capture whose content key
//! (the top mip only, `key::texture`) starts with a prefix:
//! `texsubs <capture> <key-prefix>`. Also lists `UpdateTexture`s of them.
//! Shows lower-mip differences the draw keys do not cover.
use ffx_drawdiff::key::{self, Fnv};
use ffx_gfx::Msg;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: texsubs <capture> <key-prefix>");
    let prefix = args.next().unwrap_or_default();
    let path = std::path::Path::new(&path);
    let path = if path.is_dir() {
        path.join("capture.ffxgfx")
    } else {
        path.to_owned()
    };
    let bytes = std::fs::read(&path).expect("read capture");
    let body = bytes
        .strip_prefix(ffx_gfx::CAPTURE_MAGIC)
        .expect("not a capture");
    let msgs = ffx_gfx::read_all(body).expect("decode");
    let mut ids = Vec::new();
    for m in &msgs {
        match m {
            Msg::Shader { bytecode, kind, .. } if prefix.starts_with("sh:") => {
                let k = format!("{:016x}", key::shader(bytecode));
                if k.starts_with(&prefix[3..]) {
                    let out = format!("{k}.{}s.dxbc", char::from(*kind));
                    std::fs::write(&out, bytecode).expect("write shader");
                    println!("wrote {out}");
                }
            }
            Msg::Texture {
                id,
                desc,
                subresources,
            } => {
                let k = format!("{:016x}", key::texture(desc, subresources));
                if !k.starts_with(&prefix) {
                    continue;
                }
                ids.push(*id);
                println!("texture id {id:#x} key {k} desc {desc:?}");
                for (i, s) in subresources.iter().enumerate() {
                    let mut h = Fnv::default();
                    h.bytes(&s.data);
                    let head: Vec<String> =
                        s.data.iter().take(16).map(|b| format!("{b:02x}")).collect();
                    println!(
                        "  sub {i:2} pitch {:5} len {:6} hash {:016x} head {}",
                        s.row_pitch,
                        s.data.len(),
                        h.finish(),
                        head.join("")
                    );
                }
            }
            Msg::UpdateTexture {
                id,
                subresource,
                row_pitch,
                data,
            } if ids.contains(id) => {
                let mut h = Fnv::default();
                h.bytes(data);
                println!(
                    "  update id {id:#x} sub {subresource} pitch {row_pitch} len {} hash {:016x}",
                    data.len(),
                    h.finish()
                );
            }
            _ => {}
        }
    }
}
