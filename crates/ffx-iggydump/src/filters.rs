//! `filters <movie>...`: the PlaceObject3 filter lists of a movie (sprites
//! included), one line per placement, and a tally per filter kind.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use swf::{Filter, Tag};

fn kind(f: &Filter) -> &'static str {
    match f {
        Filter::DropShadowFilter(_) => "DropShadow",
        Filter::BlurFilter(_) => "Blur",
        Filter::GlowFilter(_) => "Glow",
        Filter::BevelFilter(_) => "Bevel",
        Filter::GradientGlowFilter(_) => "GradientGlow",
        Filter::ConvolutionFilter(_) => "Convolution",
        Filter::ColorMatrixFilter(_) => "ColorMatrix",
        Filter::GradientBevelFilter(_) => "GradientBevel",
    }
}

fn walk(tags: &[Tag], scope: &str, tally: &mut BTreeMap<&'static str, u32>, verbose: bool) {
    for t in tags {
        match t {
            Tag::DefineSprite(s) => walk(&s.tags, &format!("sprite {}", s.id), tally, verbose),
            Tag::PlaceObject(p) => {
                let Some(fl) = p.filters.as_ref().filter(|f| !f.is_empty()) else {
                    continue;
                };
                let ks: Vec<&str> = fl.iter().map(kind).collect();
                for k in &ks {
                    *tally.entry(k).or_default() += 1;
                }
                println!(
                    "{scope}: place depth {} id {:?} filters {ks:?}",
                    p.depth, p.action
                );
                if verbose {
                    for f in fl {
                        println!("    {f:?}");
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn main(args: &[String]) -> Result<()> {
    let verbose = args.iter().any(|a| a == "-v");
    for name in args.iter().filter(|a| *a != "-v") {
        let data = crate::movie(name).with_context(|| name.clone())?;
        let buf = swf::decompress_swf(&data[..])?;
        let movie = swf::parse_swf(&buf)?;
        let mut tally = BTreeMap::new();
        println!("== {name}");
        walk(&movie.tags, "root", &mut tally, verbose);
        println!("tally {name}: {tally:?}");
    }
    Ok(())
}
