//! Plays a back-end trace (`FFX_HOST_GFX_TRACE`, `ffx_host::gfx::trace`)
//! into a back end and saves the back buffer at chosen `Present`s, for
//! pixel parity between back ends on one GPU (docs/host.md, "The wgpu back
//! end"; `tools/m6/host-parity.py`).
//!
//! ```text
//! gfx-replay <trace> <d3d11|wgpu|null> <out dir> [--every N] [--at N,N,...] [--stop N] [--async 1]
//! ```
//!
//! `wgpu` takes `FFX_HOST_WGPU_BACKEND` (vulkan, dx12, metal, gl) and
//! `FFX_HOST_WGPU_ADAPTER` (a part of the adapter's name). No window is
//! made: both back ends draw offscreen. The back end's problems (wgpu) go
//! to `<out dir>/problems.txt`.

use std::path::PathBuf;
use std::process::ExitCode;

/// Clears the back buffer to a colour and reads it back: whether the back
/// end's offscreen device draws and reads at all.
fn selftest(b: &mut dyn ffx_host::gfx::Backend) -> ExitCode {
    use ffx_host::gfx::{Create, Op, SwapChainDesc};
    let mut desc = [0u32; 15];
    desc[0] = 64;
    desc[1] = 32;
    desc[4] = 28;
    desc[7] = 1;
    desc[9] = 0x20;
    desc[10] = 1;
    desc[12] = 1;
    println!("device {:#x}", b.create_device(&SwapChainDesc(desc), 0));
    println!("back buffer {:#x}", b.back_buffer(1));
    let view = Create::View {
        class: ffx_host::com_methods::class::RTV,
        resource: 1,
        desc: None,
    };
    println!("view {:#x}", b.create(2, &view));
    b.op(&Op::ClearTarget(2, [1.0, 0.5, 0.0, 1.0]));
    match b.back_buffer_image() {
        Some((w, h, px)) => println!("{w}x{h}, first pixel BGRA {:?}", &px[..4]),
        None => println!("no image"),
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!(
            "usage: gfx-replay <trace> <d3d11|wgpu|null> <out dir> [--every N] [--at N,N,...] [--stop N] [--async 1]"
        );
        return ExitCode::FAILURE;
    }
    let (trace, name, out) = (
        PathBuf::from(&args[0]),
        args[1].as_str(),
        PathBuf::from(&args[2]),
    );
    let mut every = 0u32;
    let mut at: Vec<u32> = Vec::new();
    let mut stop = None;
    let mut use_async = false;
    let mut i = 3;
    while i < args.len() {
        let v = args.get(i + 1).cloned().unwrap_or_default();
        match args[i].as_str() {
            "--every" => every = v.parse().unwrap_or(0),
            "--at" => at = v.split(',').filter_map(|x| x.parse().ok()).collect(),
            "--stop" => stop = v.parse().ok(),
            // the back end on a render worker thread (the game's default,
            // FFX_HOST_ASYNC_BACKEND); off here unless asked
            "--async" => {
                use_async = v != "0";
            }
            other => {
                eprintln!("gfx-replay: unknown option {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 2;
    }
    let mut backend: Box<dyn ffx_host::gfx::Backend> = match name {
        "null" => Box::new(ffx_host::gfx::Null::default()),
        #[cfg(windows)]
        "d3d11" => Box::new(ffx_host::d3d11::D3d11::default()),
        "wgpu" => ffx_host::gfx::wgpu_backend(None),
        other => {
            eprintln!("gfx-replay: no back end {other} here");
            return ExitCode::FAILURE;
        }
    };
    if use_async {
        backend = Box::new(ffx_host::gfx::async_backend::AsyncBackend::detached(
            backend,
        ));
    }
    if args[0] == "--selftest" {
        return selftest(backend.as_mut());
    }
    let bytes = match ffx_host::gfx::trace::read_file(&trace) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{}: {e}", trace.display());
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&out) {
        eprintln!("{}: {e}", out.display());
        return ExitCode::FAILURE;
    }
    let shot = |n: u32| (every > 0 && n.is_multiple_of(every)) || at.contains(&n);
    let t = std::time::Instant::now();
    let r = ffx_host::gfx::trace::replay(&bytes, backend.as_mut(), &out, &shot, stop);
    let notes = ffx_host::log::notes().join("\n");
    let _ = std::fs::write(out.join("problems.txt"), format!("{notes}\n"));
    match r {
        Ok(r) => {
            println!(
                "device {:#x}; {} objects refused",
                r.device, r.refused_count
            );
            for (hr, what) in &r.refused {
                println!("  {hr:#x} {what}");
            }
            println!(
                "{}: {} calls, {} presents, {} shots in {:.1} s",
                backend.name(),
                r.calls,
                r.presents,
                r.shots.len(),
                t.elapsed().as_secs_f64()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("gfx-replay: {e}");
            ExitCode::FAILURE
        }
    }
}
