//! Prints one method's ops and exception table:
//! `abc-dump saveload_jp.swf 3134` (needs `FFX_GAME_DIR`).
use swf::avm2::read::Reader;
use swf::extensions::ReadSwfExt;

fn main() -> anyhow::Result<()> {
    let game = std::env::var_os("FFX_GAME_DIR").ok_or_else(|| anyhow::anyhow!("FFX_GAME_DIR"))?;
    let vbf = std::path::PathBuf::from(game).join("data/FFX_Data.vbf");
    let a: Vec<String> = std::env::args().skip(1).collect();
    let want: u32 = a[1].parse()?;
    for (name, data) in ffx_ui_abc::flash_movies(&vbf)? {
        if name != a[0] {
            continue;
        }
        let buf = swf::decompress_swf(&data[..]).map_err(|e| anyhow::anyhow!("{e}"))?;
        let parsed = swf::parse_swf(&buf).map_err(|e| anyhow::anyhow!("{e}"))?;
        println!("version {}", parsed.header.version());
        for tag in &parsed.tags {
            let bytes = match tag {
                swf::Tag::DoAbc(b) => *b,
                swf::Tag::DoAbc2(d) => d.data,
                _ => continue,
            };
            let file = Reader::new(bytes).read().map_err(|e| anyhow::anyhow!("{e:?}"))?;
            let body = file.method_bodies.iter().find(|b| b.method.0 == want).unwrap();
            println!("{:?}", body.exceptions);
            let mut r = Reader::new(&body.code[..]);
            while !r.as_slice().is_empty() {
                let at = body.code.len() - r.as_slice().len();
                println!("{at:5} {:?}", r.read_op().map_err(|e| anyhow::anyhow!("{e:?}"))?);
            }
            for m in [&file.constant_pool.multinames] { let _ = m; }
        }
    }
    Ok(())
}
