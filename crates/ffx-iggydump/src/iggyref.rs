//! `iggyref`: Iggy as the parity reference for the native UI runtime.
//!
//! ```text
//! FFX_GAME_DIR=<game dir> ffx-iggydump iggyref <movie.swf> <dir>
//! ```
//!
//! Reads `<dir>/script.txt` (one host action per line: `tick`, `goto <n>`,
//! `call <name> [<kind>:<arg>]...` with kinds `n` number, `s` string, `b`
//! bool) and `<dir>/paths.txt` (instance paths, `/`-joined names from the
//! root, as the native runtime's snapshot spells them). Plays the movie
//! through the real `iggy_w32.dll` and, after creation and after every line,
//! reads each path's `x`, `y`, `scaleX`, `scaleY`, `rotation`, `alpha`,
//! `visible`, `currentFrame` and `numChildren` through Iggy's public value
//! API (`IggyPlayerRootPath`, `IggyValuePathMakeNameRef`,
//! `IggyValueGet*RS`: the AS3 properties of a named display object).
//! Output `<dir>/iggy.jsonl`, one line per step:
//! `{"i":N,"op":"..","nodes":{"root/a":[x,y,sx,sy,rot,alpha,vis,frame,nch]}}`
//! (a path that does not resolve is absent; a property that does not exist
//! on the object, such as `currentFrame` on a text field, is `null`).

use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt::Write as _;

use anyhow::{Context, Result, bail};

use super::{
    API, AddVectoredExceptionHandler, Api, GetProcAddress, LoadLibraryExW, SetDllDirectoryW, State,
    ST, W, allocator, on_as3, on_crash, on_trace, on_warning, table, wide, with,
};

type PathFn = unsafe extern "system" fn(W, W, *const u8, *mut f64) -> W;

struct Reader {
    root: unsafe extern "system" fn(W) -> W,
    make_name: unsafe extern "system" fn(*mut W, W, *const u8) -> W,
    get_f64: PathFn,
    get_bool: unsafe extern "system" fn(W, W, *const u8, *mut i32) -> W,
    /// Path structs by spelled path; boxes so the parent pointers stay put.
    paths: HashMap<String, Box<[W; 8]>>,
    player: W,
}

impl Reader {
    unsafe fn load(m: *mut c_void, player: W) -> Result<Self> {
        macro_rules! sym {
            ($n:literal) => {{
                // SAFETY: a live module handle and a NUL-terminated name.
                let p = unsafe { GetProcAddress(m, concat!($n, "\0").as_ptr()) };
                if p.is_null() {
                    bail!("iggy_w32.dll has no {}", $n);
                }
                // SAFETY: the export's stdcall signature.
                unsafe { std::mem::transmute(p) }
            }};
        }
        Ok(Self {
            root: sym!("_IggyPlayerRootPath@4"),
            make_name: sym!("_IggyValuePathMakeNameRef@12"),
            get_f64: sym!("_IggyValueGetF64RS@16"),
            get_bool: sym!("_IggyValueGetBooleanRS@16"),
            paths: HashMap::new(),
            player,
        })
    }

    /// The path struct address for `root/a/b` (made on first use).
    unsafe fn path(&mut self, spelled: &str) -> W {
        if spelled == "root" {
            // SAFETY: the live player.
            return unsafe { (self.root)(self.player) };
        }
        if let Some(b) = self.paths.get(spelled) {
            return b.as_ptr() as W;
        }
        let (parent, name) = spelled.rsplit_once('/').expect("path");
        // SAFETY: as above; the parent's box outlives the child's use.
        let pp = unsafe { self.path(parent) };
        let mut b = Box::new([0 as W; 8]);
        let n = format!("{name}\0");
        // SAFETY: a 32-byte buffer for Iggy's 24-byte path.
        unsafe { (self.make_name)(b.as_mut_ptr(), pp, n.as_ptr()) };
        let a = b.as_ptr() as W;
        self.paths.insert(spelled.to_owned(), b);
        a
    }

    unsafe fn num(&mut self, spelled: &str, prop: &str) -> Option<f64> {
        // SAFETY: path structs from `path`, property names NUL-terminated.
        unsafe {
            let p = self.path(spelled);
            let n = format!("{prop}\0");
            let mut v = 0f64;
            ((self.get_f64)(p, 0, n.as_ptr(), &raw mut v) == 0).then_some(v)
        }
    }

    unsafe fn flag(&mut self, spelled: &str, prop: &str) -> Option<bool> {
        // SAFETY: as `num`.
        unsafe {
            let p = self.path(spelled);
            let n = format!("{prop}\0");
            let mut v = 0i32;
            ((self.get_bool)(p, 0, n.as_ptr(), &raw mut v) == 0).then_some(v & 0xff != 0)
        }
    }

    unsafe fn observe(&mut self, paths: &[String]) -> String {
        let mut s = String::from("{");
        let mut first = true;
        // SAFETY: as below.
        let (sw, sh) = unsafe {
            (
                self.num("root/stage", "stageWidth"),
                self.num("root/stage", "stageHeight"),
            )
        };
        if let (Some(w), Some(h)) = (sw, sh) {
            let _ = write!(s, "\"@stage\":[{w:?},{h:?}]");
            first = false;
        }
        for p in paths {
            // SAFETY: as above.
            unsafe {
                let Some(x) = self.num(p, "x") else { continue };
                let g = |r: &mut Self, k: &str| r.num(p, k);
                let (y, sx, sy, rot, al) = (
                    g(self, "y"),
                    g(self, "scaleX"),
                    g(self, "scaleY"),
                    g(self, "rotation"),
                    g(self, "alpha"),
                );
                let vis = self.flag(p, "visible");
                let fr = g(self, "currentFrame");
                let nc = g(self, "numChildren");
                let (wd, tw) = (g(self, "width"), g(self, "textWidth"));
                if !first {
                    s.push(',');
                }
                first = false;
                let f = |v: Option<f64>| v.map_or("null".to_owned(), |v| format!("{v:?}"));
                let _ = write!(
                    s,
                    "{p:?}:[{x:?},{},{},{},{},{},{},{},{},{},{}]",
                    f(y),
                    f(sx),
                    f(sy),
                    f(rot),
                    f(al),
                    vis.map_or("null", |b| if b { "1" } else { "0" }),
                    f(fr),
                    f(nc),
                    f(wd),
                    f(tw),
                );
            }
        }
        s.push('}');
        s
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let name = args.first().context("movie name")?;
    let dir = std::path::PathBuf::from(args.get(1).context("dir")?);
    let script = std::fs::read_to_string(dir.join("script.txt"))?;
    let paths: Vec<String> = std::fs::read_to_string(dir.join("paths.txt"))?
        .lines()
        .map(str::to_owned)
        .filter(|l| !l.is_empty())
        .collect();
    let game = std::path::PathBuf::from(std::env::var_os("FFX_GAME_DIR").context("set FFX_GAME_DIR")?);
    *ST.lock().unwrap() = Some(State::default());
    let suffix = if name.contains("_kr") {
        "_kr"
    } else if name.contains("_ch") {
        "_ch"
    } else {
        "_s"
    };
    with(|s| {
        s.dir.clone_from(&dir);
        s.suffix = suffix;
    });
    // SAFETY: loading the game's DLL; the same set-up order as the dump.
    let (m, api) = unsafe {
        AddVectoredExceptionHandler(1, on_crash as usize);
        SetDllDirectoryW(wide(&game).as_ptr());
        let m = LoadLibraryExW(wide(&game.join("iggy_w32.dll")).as_ptr(), std::ptr::null_mut(), 8);
        if m.is_null() {
            bail!("LoadLibrary iggy_w32.dll failed");
        }
        (m, Api::load(m)?)
    };
    let api = API.get_or_init(|| api);
    let table: &'static [usize] = Vec::leak(table());
    if let Ok(l) = std::fs::read_to_string(dir.join("loc.txt")) {
        // SAFETY: single-threaded set-up before Iggy runs.
        unsafe { std::env::set_var("IGGYREF_LOC", l) };
    }
    let data = crate::movie(name)?;
    let (w, h) = if name == "openingscreen.swf" { (1920, 1080) } else { (1280, 720) };
    let mut out = String::new();
    // SAFETY: Iggy calls in the game's order, as `dump::main`.
    unsafe {
        (api.init)(allocator().as_ptr().cast());
        (api.set_warning)(on_warning as usize, 0);
        (api.set_trace)(on_trace as usize, 0);
        (api.set_gdraw)(table.as_ptr());
        (api.set_as3)(on_as3 as usize, 0);
        let p = (api.create)(data.as_ptr(), data.len() as W, 0);
        if p == 0 {
            bail!("IggyPlayerCreateFromMemory({name}) failed");
        }
        (api.init_tick)(p);
        (api.play)(p);
        (api.set_display)(p, w, h);
        let mut r = Reader::load(m, p)?;
        let mut i = 0;
        let _ = writeln!(out, "{{\"i\":{i},\"op\":\"init\",\"nodes\":{}}}", r.observe(&paths));
        for line in script.lines().filter(|l| !l.trim().is_empty()) {
            i += 1;
            let mut it = line.split_whitespace();
            let op = it.next().unwrap_or_default();
            let mut ready = 0;
            match op {
                "tick" => {
                    (api.set_display)(p, w, h);
                    ready = (api.ready)(p);
                    (api.tick)(p);
                    (api.draw)(p);
                }
                "goto" => {
                    let n: i32 = it.next().context("frame")?.parse()?;
                    (api.goto)(p, n, 0);
                }
                "call" => {
                    let f = it.next().context("name")?;
                    let args: Vec<super::A> = it
                        .map(|a| {
                            let (k, v) = a.split_once(':').unwrap_or(("s", a));
                            let v = v.replace('\u{1}', " ");
                            match k {
                                "n" => super::A::N(v.parse().unwrap_or(0.0)),
                                "b" => super::A::B(v == "1"),
                                _ => super::A::S(Box::leak(v.into_boxed_str())),
                            }
                        })
                        .collect();
                    super::call_args(api, p, f, &args);
                }
                other => bail!("script op {other}"),
            }
            let _ = writeln!(
                out,
                "{{\"i\":{i},\"op\":\"{op}\",\"ready\":{ready},\"nodes\":{}}}",
                r.observe(&paths)
            );
        }
        let _ = (api.destroy)(p);
    }
    let lines: Vec<String> = with(|s| std::mem::take(&mut s.lines));
    std::fs::write(dir.join("iggy.jsonl"), out)?;
    std::fs::write(dir.join("iggy-log.jsonl"), lines.join("\n"))?;
    println!("{name}: wrote {}", dir.join("iggy.jsonl").display());
    Ok(())
}
