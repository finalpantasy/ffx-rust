//! Plays a back-end trace (`FFX_HOST_GFX_TRACE`, `ffx_host::gfx::trace`)
//! into a back end and saves the back buffer at chosen `Present`s, for
//! pixel parity between back ends on one GPU (docs/host.md, "The wgpu back
//! end"; `tools/m6/host-parity.py`).
//!
//! ```text
//! gfx-replay <trace> <d3d11|wgpu|null> <out dir> [--every N] [--at N,N,...] [--stop N] [--async 1] [--skip LO-HI]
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

#[allow(clippy::too_many_lines)] // one arm per option
fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!(
            "usage: gfx-replay <trace> <d3d11|wgpu|null> <out dir> [--every N] [--at N,N,...] [--stop N] [--async 1] [--skip LO-HI]"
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
    let mut skip: Option<(u32, u32)> = None;
    let mut i = 3;
    while i < args.len() {
        let v = args.get(i + 1).cloned().unwrap_or_default();
        match args[i].as_str() {
            "--every" => every = v.parse().unwrap_or(0),
            "--at" => at = v.split(',').filter_map(|x| x.parse().ok()).collect(),
            "--stop" => stop = v.parse().ok(),
            "--skip" => {
                let (a, b) = v.split_once('-').unwrap_or((&v, &v));
                skip = Some((a.parse().unwrap_or(0), b.parse().unwrap_or(0)));
            }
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
    if let Some((lo, hi)) = skip {
        backend = Box::new(Skip {
            inner: backend,
            lo,
            hi,
            n: 0,
        });
    }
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

/// Leaves out the draws numbered `lo..hi` (counted from 0 after each
/// `Present`) of every frame: which draw makes a pixel (`--skip LO-HI`).
struct Skip {
    inner: Box<dyn ffx_host::gfx::Backend>,
    lo: u32,
    hi: u32,
    n: u32,
}

impl ffx_host::gfx::Backend for Skip {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn create_device(&mut self, desc: &ffx_host::gfx::SwapChainDesc, flags: u32) -> u32 {
        self.inner.create_device(desc, flags)
    }
    fn back_buffer(&mut self, id: u32) -> u32 {
        self.inner.back_buffer(id)
    }
    fn resize_buffers(&mut self, id: u32, w: u32, h: u32, f: u32) -> Option<(u32, u32)> {
        self.inner.resize_buffers(id, w, h, f)
    }
    fn window_association(&mut self, w: u32, f: u32) -> u32 {
        self.inner.window_association(w, f)
    }
    fn create(&mut self, id: u32, what: &ffx_host::gfx::Create<'_>) -> u32 {
        self.inner.create(id, what)
    }
    fn release(&mut self, id: u32) {
        self.inner.release(id);
    }
    fn op(&mut self, op: &ffx_host::gfx::Op<'_>) {
        if let ffx_host::gfx::Op::Draw(..) = op {
            let n = self.n;
            self.n += 1;
            if (self.lo..self.hi).contains(&n) {
                return;
            }
        }
        self.inner.op(op);
    }
    fn read(&mut self, id: u32, sub: u32, row: u32, out: &mut [u8]) -> bool {
        self.inner.read(id, sub, row, out)
    }
    fn query_data(&mut self, id: u32, out: &mut [u8]) -> u32 {
        self.inner.query_data(id, out)
    }
    fn present(&mut self, sync: u32, flags: u32) -> u32 {
        self.n = 0;
        self.inner.present(sync, flags)
    }
    fn back_buffer_size(&self) -> Option<(u32, u32)> {
        self.inner.back_buffer_size()
    }
    fn preserves_present_aspect(&self) -> bool {
        self.inner.preserves_present_aspect()
    }
    fn back_buffer_image(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        self.inner.back_buffer_image()
    }
    fn read_texture(&mut self, id: u32, desc: &[u32; 11]) -> Option<Vec<ffx_gfx::Subresource>> {
        self.inner.read_texture(id, desc)
    }
    fn object(&self, id: u32) -> Option<usize> {
        self.inner.object(id)
    }
}
