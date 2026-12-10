//! Prints a movie's `Rt::snapshot()` after `OnEnable` and some ticks, and its SWF's tags.
use ffx_ui_rt::Rt;
fn main() -> anyhow::Result<()> {
    let name = std::env::args().nth(1).unwrap_or_else(|| "speed_2.swf".into());
    let def = ffx_ui_native::movie(&name).ok_or_else(|| anyhow::anyhow!("no {name}"))?;
    let mut rt = Rt::new(def);
    rt.tick();
    rt.call("OnEnable", &[]);
    for _ in 0..2 {
        rt.tick();
    }
    for n in rt.snapshot() {
        println!("{} id {} d {} vis {} m {:?}", n.path, n.id, n.depth, n.visible, n.matrix);
    }
    let data = ffx_ui_draw::movie_bytes(&name)?;
    let buf = swf::decompress_swf(&data[..])?;
    let m = swf::parse_swf(&buf)?;
    for t in &m.tags {
        match t {
            swf::Tag::DefineShape(s) => println!("shape {} fills {:?}", s.id, s.styles.fill_styles),
            swf::Tag::DefineBitsLossless(b) => println!("bits {} {}x{} v{} {:?}", b.id, b.width, b.height, b.version, b.format),
            swf::Tag::PlaceObject(p) => println!("place {:?} {:?} {:?}", p.action, p.matrix, p.depth),
            _ => {}
        }
    }
    Ok(())
}
