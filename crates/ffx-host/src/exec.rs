//! The mixed executor (docs/host.md, "Rust and Unicorn"): Rust ports from
//! the function table, everything else from `FFX.exe`'s `.text` (and the
//! player's C runtime DLLs) in Unicorn, on one arena.
//!
//! Unicorn shares the arena's host memory (`mem_map_ptr`). Every ported
//! address and every import stub holds an `int3` in the arena's copy of
//! the code; the interrupt stops the emulator and the executor runs the
//! port or the import in Rust, then resumes at a small return stub
//! (`ret n`, or `fld qword [cell]; ret n` for a float) so the caller sees
//! the original's convention. A port that calls an address goes through
//! [`Exec::call`]: the port when there is one, else Unicorn, its arguments
//! pushed below the current `esp` and a sentinel as the return address.
//! Nothing runs inside a Unicorn hook except bookkeeping, so the calls nest
//! as plain Rust recursion.
//!
//! Threads (docs/host.md, "Threads"): [`Shared`] is what every game thread
//! sees (the arena, the image, the table, the imports, the heap, the
//! files, the synchronisation objects); each game thread is one host
//! thread with its own [`Exec`]: its own Unicorn instance over the same
//! arena regions, its own stack, thread block and return stubs.
//!
//! Development only: the release runs no `FFX.exe` code (rewrite-plan, M5).
//! Without the `dev-unicorn` feature there is no emulator ([`cpu`]): the
//! table, the imports' Rust sides, the traps (the overlays' ports, COM
//! methods) and the one-instruction leaves run as above, and a call to
//! any other address is a hard stop, [`Error::Unported`], naming the
//! address, its `ffx.sym` name and the host entries it was called from
//! (docs/host.md, "Without Unicorn").

mod cpu;
#[cfg(all(test, not(feature = "dev-unicorn")))]
pub(crate) mod fastpath_tests;
mod hits;
pub mod seh;
pub mod spot;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use ffx_bridge::Mem as _;
#[cfg(feature = "dev-unicorn")]
use unicorn_engine::{Arch, HookType, MemType, Mode, Prot, Unicorn};

use cpu::Cpu;
pub(crate) use cpu::RegisterX86;
pub use hits::{ImportHits, ImportNames};

use crate::arena::{Arena, ArenaMem, PAGE};
use crate::dll::Dll;
use crate::image::Image;
use crate::imports::{Heap, ImportFn, Imports, ThreadCrt};
use crate::sync::Objects;
use crate::table::{Args, Conv, Entry, Link, Port, Ret, Table};
use crate::{Error, Result};
use ffx_fpu::x87::Op;

/// `int3`.
const INT3: u8 = 0xcc;
/// The x87 control word Windows starts threads with (53-bit precision, all
/// exceptions masked), as the game thread runs (docs/porting.md).
pub const FPU_CONTROL: u16 = 0x027f;
/// Each emulator's translation buffer (`Exec::on_thread`).
#[cfg(feature = "dev-unicorn")]
const TCG_BUFFER: u32 = 64 << 20;
/// The main thread's stack.
const STACK_SIZE: u32 = 0x0020_0000;
/// Every other thread's stack (the game asks for less; the emulated code
/// never sees the difference, and some threads nest ports deeply).
const THREAD_STACK_SIZE: u32 = 0x0010_0000;
/// The shared stub page: import stubs and data cells.
const STUB_SIZE: u32 = 0x0001_0000;
/// Where the trampolines start in the stub page (32 bytes each).
#[cfg(feature = "dev-unicorn")]
const TRAMPOLINES: u32 = 0xc000;
/// Where the executor's own regions start looking for room (above the
/// image).
const REGION_HINT: u32 = 0x0300_0000;
/// The `ret n` stubs: `n` stack words from 0 to this.
const MAX_RET_WORDS: u32 = 64;
/// The main thread's id (`GetCurrentThreadId`).
pub const MAIN_THREAD: u32 = 0x1004;
/// How often the watchdog looks at the stop flag and the budget.
const WATCH: Duration = Duration::from_millis(20);

// Unicorn's own stop request, which (unlike the rest of the API) may be
// called from another thread: its timeout thread does the same.
#[cfg(feature = "dev-unicorn")]
unsafe extern "C" {
    fn uc_emu_stop(uc: *mut std::ffi::c_void) -> i32;
}
/// A thread block: GDT, TEB, PEB, its return stubs page.
const THREAD_BLOCK: u32 = 4 * PAGE;
/// The TEB's TLS slots (`TlsGetValue`): `TlsSlots` at `0xe10`, 64 of them.
pub const TEB_TLS: u32 = 0xe10;

/// What stopped the emulator.
#[cfg(feature = "dev-unicorn")]
#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    /// An `int3` at this address (a port, an import stub or the sentinel).
    Int3(u32),
    /// Another interrupt.
    Interrupt(u32, u32),
    /// An access to unmapped memory.
    BadAccess(u32, bool),
}

/// Unicorn's side of the state (what the hooks touch).
#[derive(Debug, Default)]
struct State {
    #[cfg(feature = "dev-unicorn")]
    event: Option<Event>,
    /// The last basic blocks run (`FFX_HOST_TRACE=n`), oldest first.
    recent: std::collections::VecDeque<u32>,
    #[cfg(feature = "dev-unicorn")]
    recent_cap: usize,
    /// Instructions run (when counting is on).
    instructions: u64,
    /// x87 instructions computed by `ffx_fpu` instead of the emulator.
    x87: u64,
}

/// Where emulated time went: basic blocks run, how often, and the clock
/// samples that landed in each (one per millisecond tick of
/// [`Exec::cover`]'s ticker, so a sample is about a millisecond).
#[derive(Debug, Default, Clone)]
pub struct Profile {
    /// Executions per basic block.
    pub blocks: HashMap<u32, u64>,
    /// Clock samples per basic block.
    pub samples: HashMap<u32, u64>,
    /// Calls from Rust into Unicorn by target (a port or import calling an
    /// original): where emulated code starts, so what to port next
    /// (`report::entries_tsv`).
    pub entries: HashMap<u32, u64>,
}

impl Profile {
    /// Adds `other` in.
    pub fn merge(&mut self, other: &Self) {
        for (k, v) in &other.blocks {
            *self.blocks.entry(*k).or_default() += v;
        }
        for (k, v) in &other.samples {
            *self.samples.entry(*k).or_default() += v;
        }
        for (k, v) in &other.entries {
            *self.entries.entry(*k).or_default() += v;
        }
    }
}

/// What the executor saw on the way, for the report.
#[derive(Debug, Default, Clone)]
pub struct Stats {
    /// Port entries by address (from Unicorn or from Rust; counted at
    /// every call, so a fast map: sort for a listing).
    pub ports: crate::table::PortHits,
    /// Import calls by name.
    pub imports: ImportHits,
    /// Unstubbed imports, in the order first called.
    pub missing_imports: Vec<String>,
    /// Calls from Rust into Unicorn.
    pub unicorn_calls: u64,
    /// Calls from Rust to a one-instruction function run in Rust instead
    /// (`crate::leaf`).
    pub leaf_calls: u64,
    /// Emulator starts (each resume counts).
    pub starts: u64,
    /// Time spent inside the emulator.
    pub emulated: Duration,
    /// Message boxes the game showed (caption: text).
    pub messages: Vec<String>,
    /// Milestones reached (import names), in order.
    pub milestones: Vec<String>,
    /// Instructions emulated (with [`Exec::count_instructions`]).
    pub instructions: u64,
    /// x87 instructions (`fsin`, `fpatan`, `fprem`, ...) computed exactly
    /// by `ffx_fpu` instead of Unicorn's own x87.
    pub x87: u64,
    /// Exceptions dispatched through the SEH chain ([`seh`]).
    pub exceptions: u64,
    /// Addresses called with no Rust side, without the emulator (the
    /// first is the thread's hard stop): the address and the rest of the
    /// stop's text (its name, the callers), in the order first called.
    pub unported: Vec<(u32, String)>,
}

impl Stats {
    /// Adds `other` in.
    pub fn merge(&mut self, o: &Self) {
        for (k, v) in &o.ports {
            self.ports.add(*k, *v);
        }
        for (k, v) in &o.imports {
            self.imports.add(k, *v);
        }
        for m in &o.missing_imports {
            if !self.missing_imports.contains(m) {
                self.missing_imports.push(m.clone());
            }
        }
        self.unicorn_calls += o.unicorn_calls;
        self.leaf_calls += o.leaf_calls;
        self.starts += o.starts;
        self.emulated += o.emulated;
        self.messages.extend(o.messages.iter().cloned());
        self.milestones.extend(o.milestones.iter().cloned());
        self.instructions += o.instructions;
        self.x87 += o.x87;
        self.exceptions += o.exceptions;
        for u in &o.unported {
            if !self.unported.iter().any(|(a, _)| *a == u.0) {
                self.unported.push(u.clone());
            }
        }
    }
}

/// Why a run ended without an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// The called function returned.
    Returned,
    /// A milestone asked to stop ([`Exec::stop_at`]).
    Milestone(String),
    /// The wall-clock budget ran out at this `eip`.
    Budget(u32),
    /// An error (an unstubbed import, a fault) at this `eip`.
    Failed(String, u32),
    /// This thread called `ExitThread` (ends only this thread).
    ThreadExit(u32),
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Returned => write!(f, "returned"),
            Self::Milestone(m) => write!(f, "milestone: {m}"),
            Self::Budget(eip) => write!(f, "time budget used up at {eip:#010x}"),
            Self::Failed(why, eip) => write!(f, "{why} (eip {eip:#010x})"),
            Self::ThreadExit(code) => write!(f, "ExitThread({code:#x})"),
        }
    }
}

/// A game thread, as the report lists it.
#[derive(Debug, Clone)]
pub struct ThreadInfo {
    /// Its id.
    pub id: u32,
    /// Its handle.
    pub handle: u32,
    /// The thread routine.
    pub entry: u32,
    /// Its parameter.
    pub param: u32,
    /// Who started it (`CreateThread`, the thread pool).
    pub via: &'static str,
    /// Whether it ran yet (`CREATE_SUSPENDED` threads wait for
    /// `ResumeThread`).
    pub started: bool,
    /// How it ended (`None`: still running at the report).
    pub outcome: Option<String>,
    /// When it started, from the run's start.
    pub at: Duration,
    /// Its emulated time, starts and imports.
    pub stats: Option<Stats>,
    /// Its return addresses when it failed.
    pub trace: Vec<u32>,
}

/// Which side an import of `FFX.exe` or a DLL went to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// A Rust stand-in.
    Rust,
    /// The player's DLL, run in Unicorn.
    Dll,
    /// Nothing yet: stops the run when called.
    Missing,
}

/// A trap's Rust side: the executor, the trap's tag, the arguments.
pub type TrapFn = fn(&mut Exec, u32, &Args) -> Ret;

/// An `int3` the host placed at run time (a COM method's vtable slot,
/// `crate::com`): what runs there and how it returns.
#[derive(Debug, Clone, Copy)]
pub struct Trap {
    /// The Rust side.
    pub run: TrapFn,
    /// Handed to `run` (which method of which class).
    pub tag: u32,
    /// The convention.
    pub conv: Conv,
    /// Stack words.
    pub words: usize,
}

/// Whether import `name` (`DLL!name`) is the C runtime's `memcpy`,
/// `memmove` or `memset`.
fn is_mem_import(name: &str) -> bool {
    matches!(
        name.rsplit('!').next(),
        Some("memcpy" | "memmove" | "memset")
    )
}

/// What the call path needs of one bound import ([`Shared::import_fast`]).
#[derive(Debug, Clone, Copy)]
struct ImportFast {
    /// Its Rust side, `None` when unstubbed.
    run: Option<ImportFn>,
    /// `RaiseException`: the call starts a dispatch.
    raise: bool,
    /// `memcpy`, `memmove` or `memset` of the C runtime (its third word
    /// is a byte count; [`crate::import_prof`]).
    mem: bool,
    /// Which block function it is, when it is one with a Rust side.
    block: Option<crate::imports::BlockOp>,
    /// Where its calls are counted ([`ImportNames::first`]: an import of
    /// the same name at an earlier index counts there).
    count: usize,
}

/// Where a call to an address that is no port's goes
/// ([`Exec::resolved`]).
#[derive(Debug, Clone, Copy)]
enum Resolved {
    /// A port's address, behind thunks (`to`).
    Port { to: u32, entry: Entry, id: u32 },
    /// An import's stub (`to`), index `i`.
    Import { to: u32, i: usize },
}

/// What every game thread shares.
pub struct Shared {
    arena: Arc<Arena>,
    image: Image,
    /// The player's C runtime DLLs, in load order.
    pub dlls: Vec<Dll>,
    pub(crate) table: Table,
    /// The table's dense port numbers, for each thread's call counts.
    port_ids: Arc<crate::table::PortIds>,
    imports: Imports,
    /// What a call of each import needs, by import index (the call path
    /// reads this, not [`Imports::bound`]'s hash map and the name).
    import_fast: Vec<ImportFast>,
    /// The C runtime's `memcpy`, `memmove` and `memset` by the address a
    /// port calls them at (the import thunks and the stubs), with the
    /// import's index: [`Router::call_direct`] runs these on the words
    /// themselves when [`Shared::fast_imports`] is on. Built once at boot
    /// (the table and the thunks are fixed by then).
    fast_block: crate::table::AddrMap<(crate::imports::BlockOp, usize)>,
    /// Whether [`Router::call_direct`] serves [`Shared::fast_block`]'s calls:
    /// `FFX_HOST_FAST_IMPORTS=1` at start-up, or [`crate::Options::fast_imports`]
    /// (off by default).
    fast_imports: AtomicBool,
    /// The imports' names by index, for each thread's call counts.
    import_names: Arc<ImportNames>,
    /// Import stub address → index into `imports`' bound list.
    stubs: crate::table::AddrMap<usize>,
    /// Every import of `FFX.exe` and the DLLs: `DLL!name` (`(from X)` for a
    /// DLL's), and where it went.
    pub routes: Vec<(String, Route)>,
    /// The C runtime's heap (also `HeapAlloc`'s).
    pub heap: Mutex<Heap>,
    /// Open files.
    pub files: Mutex<crate::files::Files>,
    /// Events, semaphores, mutexes, thread handles, critical sections.
    pub sync: Objects,
    /// `_onexit` / `atexit` functions, in registration order.
    pub at_exit: Mutex<Vec<u32>>,
    /// The command line (`GetCommandLineA`, `_acmdln`), an arena address.
    pub cmdline: u32,
    stop: Mutex<Option<Stop>>,
    stop_at: RwLock<BTreeSet<String>>,
    /// Some milestone was asked for ([`Exec::stop_at`]): imports look
    /// them up only then.
    any_stop_at: AtomicBool,
    deadline: Mutex<Option<Instant>>,
    lenient: AtomicBool,
    /// Whether a `ported!` port's call of another `ported!` port skips the
    /// generic router path (`FFX_HOST_DIRECT_CALLS=1`;
    /// [`Exec::call_port_direct`]). Off by default.
    direct_calls: AtomicBool,
    cover: AtomicBool,
    count: AtomicBool,
    handles: AtomicU32,
    thread_ids: AtomicU32,
    tls_next: AtomicU32,
    tick: Arc<AtomicU64>,
    pub(crate) started: Instant,
    /// Every game thread asked for.
    pub threads: Mutex<Vec<ThreadInfo>>,
    /// Every thread's profile (with [`Exec::cover`] on), kept after the
    /// thread ends; read while the threads run (the harness's `quit`).
    profiles: Mutex<Vec<Arc<Mutex<Profile>>>>,
    /// Every live emulator (thread id, Unicorn handle), for the watchdog.
    #[cfg(feature = "dev-unicorn")]
    emulators: Mutex<Vec<(u32, usize)>>,
    /// Every live thread's host entries, for the harness's `stacks`.
    pub spots: Mutex<Vec<Arc<spot::Spot>>>,
    /// Thread-pool work items: handle → (callback, context).
    pub pool_work: Mutex<HashMap<u32, (u32, u32)>>,
    running: AtomicU32,
    /// The x87 instructions `ffx_fpu` computes, at exact instruction
    /// starts (patched to `int3`; game addresses).
    x87: Arc<HashMap<u32, Op>>,
    /// Possible ones in modules of unknown builds (a code hook each).
    x87_watch: Vec<(u32, Op)>,
    /// Traps placed at run time ([`Shared::add_trap`]).
    traps: RwLock<crate::table::AddrMap<Trap>>,
    /// The D3D11 device and DXGI (`crate::gfx`), once created.
    pub gfx: crate::gfx::Slot,
    /// Trampolines to the originals that ports wrap: address → trampoline
    /// ([`Exec::call_original`]).
    #[cfg(feature = "dev-unicorn")]
    originals: HashMap<u32, u32>,
    /// `FFX.exe`'s import thunks (`jmp [IAT slot]`, `crt_memcpy_thunk`
    /// and 492 more): thunk → what its slot holds (an import's stub or a
    /// DLL export). Patched to `int3`; a call or jump to one goes straight
    /// to the import ([`Shared::thunk`]).
    thunks: crate::table::AddrMap<u32>,
    /// `FFX.exe`'s IAT slots, for the thunks [`Shared::thunk`] finds when
    /// a port calls one the scan left alone.
    iat: HashSet<u32>,
    /// The x87 intrinsics with a Rust side (`crate::crt_math::intrinsic`):
    /// `FFX.exe`'s import stub → the Rust side, its x87 operands and the
    /// DLL's export (for the arguments the Rust side hands on).
    x87_imports: HashMap<u32, (crate::crt_math::X87Fn, usize, Option<u32>)>,
    /// The player's `MSVCR110.dll` read as data (`crate::crt_math`): the
    /// maths' constant tables, with or without the DLL loaded.
    pub crt_data: Option<crate::crt_math::CrtData>,
    /// The SSE maths functions with a Rust side
    /// (`crate::crt_math::sse_function`): what their IAT slots hold (the
    /// DLL's export, or without it the import's stub) → the Rust side.
    sse_imports: HashMap<u32, crate::crt_math::SseFn>,
    /// The two-operand ones (`crate::crt_math::sse2_function`).
    sse2_imports: HashMap<u32, crate::crt_math::Sse2Fn>,
    /// The C runtime's process state without the DLLs (`crate::crt_os`).
    pub crt_state: Mutex<crate::crt_os::CrtState>,
    /// The virtual clock, the frame boundary and the turns
    /// (`crate::clock`).
    pub clock: crate::clock::Clock,
    /// FMOD's imports on the Rust mixer (`crate::audio`).
    pub audio: crate::audio::Audio,
    /// Iggy's imports on `ffx-swf` (`crate::iggy`).
    pub iggy: crate::iggy::Iggy,
    /// The game-state API's observers (`crate::observe`).
    pub observers: crate::observe::Observers,
    /// A frontend's requests (`crate::requests`).
    pub requests: crate::requests::Requests,
    /// The effect draws' capture (`crate::vfx`; off unless switched on).
    pub vfx: crate::vfx::Capture,
    /// The characters' cloth capture (`crate::cloth`; off unless switched
    /// on).
    pub cloth: crate::cloth::Capture,
    /// [`crate::devsave::load`] runs on this game: its
    /// `debugLoadForViewer` reads from the archive without the harness.
    pub(crate) devsave_loading: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("image", &self.image.base)
            .field("dlls", &self.dlls.len())
            .field("ports", &self.table.len())
            .finish_non_exhaustive()
    }
}

/// FFX.exe's `MSVCR110` imports that keep their Rust side when the
/// player's DLLs are loaded: start-up and exit (the run's own), the heap
/// (the DLL's `malloc` ends on the same heap through `HeapAlloc`), the
/// copies and `rand` (per thread, MSVC's sequence). Those `crate::crt_dll`
/// has a Rust side for keep it too. Everything else goes to the DLL
/// (docs/host.md, "The C runtime DLLs").
pub const RUST_WITH_DLLS: [&str; 26] = [
    "__set_app_type",
    "__setusermatherr",
    "__getmainargs",
    "_initterm",
    "_initterm_e",
    "_onexit",
    "__dllonexit",
    "__crtGetShowWindowMode",
    "_crt_debugger_hook",
    "__crtSetUnhandledExceptionFilter",
    "_amsg_exit",
    "exit",
    "_exit",
    "_cexit",
    "abort",
    "malloc",
    "calloc",
    "free",
    "_recalloc",
    "_calloc_crt",
    "memset",
    "memcpy",
    "memmove",
    "_strdup",
    "rand",
    "srand",
];

impl Shared {
    /// Lays out the shared stub page, binds every import of `image` and
    /// `dlls`, and marks the ports in `.text`.
    ///
    /// # Errors
    /// When a mapping fails.
    pub fn new(
        arena: Arc<Arena>,
        image: Image,
        dlls: Vec<Dll>,
        table: Table,
        files: crate::files::Files,
    ) -> Result<Arc<Self>> {
        let stubs_at = arena.map_anywhere(REGION_HINT, STUB_SIZE, "import stubs")?;
        let heap = Heap::new(&arena)?;
        let crt_data = crate::crt_math::CrtData::load(files.root());
        let mut s = Self {
            arena,
            image,
            dlls,
            port_ids: table.port_ids(),
            table,
            imports: Imports::new(),
            import_fast: Vec::new(),
            fast_block: crate::table::AddrMap::default(),
            fast_imports: AtomicBool::new(
                std::env::var_os("FFX_HOST_FAST_IMPORTS").is_some_and(|v| v == "1"),
            ),
            import_names: Arc::default(),
            stubs: crate::table::AddrMap::default(),
            routes: Vec::new(),
            heap: Mutex::new(heap),
            files: Mutex::new(files),
            sync: Objects::default(),
            at_exit: Mutex::new(Vec::new()),
            cmdline: 0,
            stop: Mutex::new(None),
            stop_at: RwLock::new(BTreeSet::new()),
            any_stop_at: AtomicBool::new(false),
            deadline: Mutex::new(None),
            lenient: AtomicBool::new(false),
            direct_calls: AtomicBool::new(direct_calls_env()),
            cover: AtomicBool::new(false),
            count: AtomicBool::new(false),
            handles: AtomicU32::new(0x100),
            thread_ids: AtomicU32::new(MAIN_THREAD),
            tls_next: AtomicU32::new(0),
            tick: Arc::new(AtomicU64::new(0)),
            started: Instant::now(),
            threads: Mutex::new(Vec::new()),
            profiles: Mutex::new(Vec::new()),
            #[cfg(feature = "dev-unicorn")]
            emulators: Mutex::new(Vec::new()),
            spots: Mutex::new(Vec::new()),
            pool_work: Mutex::new(HashMap::new()),
            running: AtomicU32::new(0),
            x87: Arc::new(HashMap::new()),
            x87_watch: Vec::new(),
            traps: RwLock::new(crate::table::AddrMap::default()),
            gfx: crate::gfx::Slot::default(),
            #[cfg(feature = "dev-unicorn")]
            originals: HashMap::new(),
            thunks: crate::table::AddrMap::default(),
            iat: HashSet::new(),
            x87_imports: HashMap::new(),
            crt_data,
            sse_imports: HashMap::new(),
            sse2_imports: HashMap::new(),
            crt_state: Mutex::new(crate::crt_os::CrtState::default()),
            clock: crate::clock::Clock::default(),
            audio: crate::audio::Audio::default(),
            iggy: crate::iggy::Iggy::default(),
            observers: crate::observe::Observers::default(),
            requests: crate::requests::Requests::default(),
            vfx: crate::vfx::Capture::default(),
            cloth: crate::cloth::Capture::default(),
            devsave_loading: std::sync::atomic::AtomicBool::new(false),
        };
        s.bind_imports(stubs_at);
        s.find_thunks();
        s.trap_dll_copies();
        #[cfg(feature = "dev-unicorn")]
        s.build_trampolines(stubs_at + TRAMPOLINES);
        for addr in s.table.addresses().collect::<Vec<_>>() {
            if s.image.is_code(addr) {
                s.arena.fill(addr, &[INT3]);
            }
        }
        s.mark_x87();
        s.index_imports();
        let s = Arc::new(s);
        let weak = Arc::downgrade(&s);
        std::thread::Builder::new()
            .name("ffx-host watchdog".into())
            .spawn(move || watchdog(&weak))
            .map_err(Error::Io)?;
        Ok(s)
    }

    /// [`Shared::import_fast`] and [`Shared::import_names`] from what
    /// is bound.
    fn index_imports(&mut self) {
        let n = self.stubs.values().map(|&i| i + 1).max().unwrap_or(0);
        let bound: Vec<_> = (0..n).map(|i| self.imports.bound(i)).collect();
        let names = Arc::new(ImportNames::new(
            bound
                .iter()
                .map(|b| b.map(|b| b.name.clone()).unwrap_or_default())
                .collect(),
        ));
        self.import_fast = bound
            .iter()
            .enumerate()
            .map(|(i, b)| ImportFast {
                run: b.and_then(|b| b.run),
                raise: b.is_some_and(|b| b.name.ends_with("!RaiseException")),
                mem: b.is_some_and(|b| is_mem_import(&b.name)),
                block: b
                    .filter(|b| b.run.is_some())
                    .and_then(|b| crate::imports::BlockOp::of_name(&b.name)),
                count: names.first(i),
            })
            .collect();
        self.import_names = names;
        self.index_block_imports();
    }

    /// [`Shared::fast_block`]: every address a call to one of the block
    /// functions' imports ends at without a port in the way: the stubs
    /// and the thunks that lead to them. Built once, at boot, whether or not
    /// [`Shared::fast_imports`] is on; a port installed afterwards is not seen
    /// (the table is fixed when the host boots).
    fn index_block_imports(&mut self) {
        self.fast_block.clear();
        let found: Vec<(u32, crate::imports::BlockOp, usize)> = self
            .stubs
            .iter()
            .filter_map(|(&stub, &i)| Some((stub, self.import_fast.get(i)?.block?, i)))
            .collect();
        let mut entries = found.clone();
        // (the thunks `find_thunks` patched: what their slot holds is the
        // stub; the same walk as a call from Rust makes)
        for &at in self.thunks.keys() {
            let to = self.resolve_call(at);
            if let Some(&(_, op, i)) = found.iter().find(|&&(stub, ..)| stub == to) {
                entries.push((at, op, i));
            }
        }
        for (at, op, i) in entries {
            // a port at the address wins, as in `Exec::call_in`
            if self.table.get(at).is_none() {
                self.fast_block.insert(at, (op, i));
            }
        }
    }

    /// Turns [`Router::call_direct`]'s native `memcpy`/`memmove`/`memset`
    /// on or off (`FFX_HOST_FAST_IMPORTS` sets it at start-up).
    pub fn set_fast_imports(&self, on: bool) {
        self.fast_imports.store(on, Ordering::Relaxed);
    }

    /// Copies each wrapped original's prologue (`Table::wrap`) into a
    /// trampoline that jumps on into the original's body, before the
    /// original's entry gets its `int3`. A prologue that doesn't match the
    /// image leaves that original without a trampoline (its wrapper's
    /// [`Exec::call_original`] fails).
    #[cfg(feature = "dev-unicorn")]
    fn build_trampolines(&mut self, mut at: u32) {
        let mem = ArenaMem {
            arena: Arc::clone(&self.arena),
        };
        for (addr, prologue) in self.table.wrapped().collect::<Vec<_>>() {
            let mut now = vec![0u8; prologue.len()];
            ffx_bridge::Mem::read_bytes(&mem, addr, &mut now);
            if now != prologue || prologue.len() > 24 {
                crate::log::note(&format!(
                    "no trampoline for {addr:#010x}: its code is {now:02x?}, not {prologue:02x?}"
                ));
                continue;
            }
            let mut code = prologue.to_vec();
            let len = u32::try_from(prologue.len()).unwrap_or(0);
            let from = at + len + 5;
            code.push(0xe9);
            code.extend_from_slice(&(addr + len).wrapping_sub(from).to_le_bytes());
            self.arena.fill(at, &code);
            self.originals.insert(addr, at);
            at += 32;
        }
    }

    /// Finds `FFX.exe`'s import thunks: `ff 25 <slot>` (`jmp [slot]`) in
    /// `.text` for an IAT slot of the image, at an instruction start: after
    /// an `int3` pad, at a 16-byte boundary, or right after another thunk
    /// (the linker's runs of them). Each gets an `int3`, and the executor
    /// dispatches it as its import, so neither Unicorn code nor a port
    /// calling one (`crt_memcpy_thunk`, `crt_memset_thunk`: 95 M and 3 M
    /// calls in gate run 1, almost all from ports) emulates the `jmp`.
    /// A `jmp [slot]` inside a function (a tail jump) is left alone: its
    /// start can't be told from the bytes.
    fn find_thunks(&mut self) {
        let Some(text) = self.image.text().cloned() else {
            return;
        };
        let slots: HashSet<u32> = self.image.imports.iter().map(|i| i.slot).collect();
        self.iat.clone_from(&slots);
        let mem = ArenaMem {
            arena: Arc::clone(&self.arena),
        };
        let mut code = vec![0u8; text.size as usize];
        ffx_bridge::Mem::read_bytes(&mem, text.start, &mut code);
        let mut last = None;
        for i in 0..code.len().saturating_sub(6) {
            if code[i] != 0xff || code[i + 1] != 0x25 {
                continue;
            }
            let slot = u32::from_le_bytes([code[i + 2], code[i + 3], code[i + 4], code[i + 5]]);
            if !slots.contains(&slot) {
                continue;
            }
            let at = text.start + u32::try_from(i).unwrap_or(u32::MAX);
            let start = (i > 0 && code[i - 1] == INT3) || at % 16 == 0 || last == Some(at - 6);
            if !start {
                continue;
            }
            last = Some(at);
            if self.table.get(at).is_some() {
                continue;
            }
            let target: u32 = ffx_bridge::Mem::read(&mem, slot);
            self.thunks.insert(at, target);
        }
        for &at in self.thunks.keys() {
            self.arena.fill(at, &[INT3]);
        }
    }

    /// Where the import thunk at `addr` goes (its IAT slot's value), or
    /// `None` when `addr` is no thunk: one [`Shared::find_thunks`] patched,
    /// or a `jmp [slot]` the scan left alone (a run after a `jmp`, as
    /// `alloca_probe_8`'s neighbours), which a call from Rust names as a
    /// function start.
    #[must_use]
    pub fn thunk(&self, addr: u32) -> Option<u32> {
        if let Some(&to) = self.thunks.get(&addr) {
            return Some(to);
        }
        if !self.image.is_code(addr) {
            return None;
        }
        let mut b = [0u8; 6];
        self.arena.read_bytes(addr, &mut b);
        let slot = u32::from_le_bytes([b[2], b[3], b[4], b[5]]);
        (b[..2] == [0xff, 0x25] && self.iat.contains(&slot)).then(|| {
            let mut w = [0u8; 4];
            self.arena.read_bytes(slot, &mut w);
            u32::from_le_bytes(w)
        })
    }

    /// Where a call to `addr` from Rust goes: through import thunks
    /// ([`Shared::thunk`]) and through jump thunks, a `jmp rel32` as the
    /// first instruction of a function with no table entry of its own
    /// (`0x0069fe40`, `jmp ChrShaderRender_ShadowEnd_0069fdc0`: the target
    /// gets the caller's stack and registers, as the jump gives them;
    /// m5-wp5e). At most 8 steps.
    #[must_use]
    pub fn resolve_call(&self, addr: u32) -> u32 {
        // (no `ArenaMem`: its `Arc` clone on every call was a cache line
        // all the game threads fought over; m5-perf1)
        let mut at = addr;
        for _ in 0..8 {
            if self.table.get(at).is_some() {
                break;
            }
            if let Some(to) = self.thunk(at) {
                at = to;
                continue;
            }
            if !self.image.is_code(at) {
                break;
            }
            let mut b = [0u8; 5];
            self.arena.read_bytes(at, &mut b);
            if b[0] != 0xe9 {
                break;
            }
            let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]);
            at = at.wrapping_add(5).wrapping_add_signed(rel);
        }
        at
    }

    /// Whether `addr` is an import thunk patched to `int3`
    /// ([`Shared::find_thunks`]).
    #[must_use]
    pub fn is_patched_thunk(&self, addr: u32) -> bool {
        self.thunks.contains_key(&addr)
    }

    /// Finds the x87 instructions `ffx_fpu` computes in `FFX.exe` and the
    /// DLLs: exact sites get an `int3` (the interrupt hook computes them),
    /// a module of an unknown build a code hook on every possible one
    /// (docs/host.md, "x87").
    fn mark_x87(&mut self) {
        let mut exact = HashMap::new();
        let modules = std::iter::once((self.image.base, &self.image.x87))
            .chain(self.dlls.iter().map(|d| (d.base, &d.x87)));
        for (base, sites) in modules {
            for &(rva, op) in &sites.at {
                if sites.exact() {
                    exact.insert(base + rva, op);
                } else {
                    self.x87_watch.push((base + rva, op));
                }
            }
        }
        for &at in exact.keys() {
            self.arena.fill(at, &[INT3]);
        }
        self.x87 = Arc::new(exact);
    }

    /// Whether the run is ending or out of time.
    pub(crate) fn overdue(&self) -> bool {
        self.sync.stopping()
            || self
                .deadline
                .lock()
                .ok()
                .and_then(|d| *d)
                .is_some_and(|d| Instant::now() >= d)
    }

    /// Places a trap at `at`, which must hold an `int3` in a region the
    /// caller mapped: emulated code reaching it (or [`Exec::call`]) runs
    /// `trap.run`.
    pub fn add_trap(&self, at: u32, trap: Trap) {
        if let Ok(mut t) = self.traps.write() {
            t.insert(at, trap);
        }
    }

    /// Every thread's profile so far, running or ended (empty without
    /// [`Exec::cover`]). Safe from any thread: each thread's blocks go
    /// into its own entry, which this only reads.
    #[must_use]
    pub fn profile(&self) -> Profile {
        let live: Vec<Arc<Mutex<Profile>>> =
            self.profiles.lock().map(|l| l.clone()).unwrap_or_default();
        let mut p = Profile::default();
        for t in live {
            if let Ok(t) = t.lock() {
                p.merge(&t);
            }
        }
        p
    }

    /// The function table.
    #[must_use]
    pub fn table(&self) -> &Table {
        &self.table
    }

    /// `MSVCR110`'s own `memcpy` and `memmove` entries as traps
    /// ([`crate::crt_dll::DLL_COPIES`]): the DLL's code calls them
    /// directly (`fread`'s buffer copies, the `_s` functions), which the
    /// import routes never see.
    fn trap_dll_copies(&mut self) {
        let Some(d) = self.dll("MSVCR110.dll") else {
            return;
        };
        let at: Vec<u32> = crate::crt_dll::DLL_COPIES
            .iter()
            .filter_map(|n| d.exports.get(*n).copied())
            .collect();
        for a in at {
            self.arena.fill(a, &[INT3]);
            self.add_trap(
                a,
                Trap {
                    run: crate::crt_dll::dll_copy,
                    tag: 0,
                    conv: Conv::Cdecl,
                    words: 3,
                },
            );
        }
    }

    /// The trap at `at`.
    #[must_use]
    pub fn trap(&self, at: u32) -> Option<Trap> {
        self.traps.read().ok().and_then(|t| t.get(&at).copied())
    }

    /// The loaded DLL called `name` (any case).
    #[must_use]
    pub fn dll(&self, name: &str) -> Option<&Dll> {
        self.dlls.iter().find(|d| d.name.eq_ignore_ascii_case(name))
    }

    /// Records the Rust side of the SSE maths import `full` (`DLL!name`)
    /// for what its IAT slot holds (`target`: the DLL's export or the
    /// stub).
    fn note_sse(&mut self, full: &str, target: u32) {
        if let Some(f) = crate::crt_math::sse_function(full) {
            self.sse_imports.insert(target, f);
        }
        if let Some(f) = crate::crt_math::sse2_function(full) {
            self.sse2_imports.insert(target, f);
        }
    }

    /// Points every IAT slot of `FFX.exe` and the DLLs at its own `int3`
    /// stub (the Rust side), at a DLL's export, or (data imports) at a cell.
    fn bind_imports(&mut self, stubs_at: u32) {
        let mut at = stubs_at;
        let mut cells = stubs_at + 0x8000;
        let mut mem = ArenaMem {
            arena: Arc::clone(&self.arena),
        };
        let cmdline = cells;
        mem.write_bytes(cmdline, b"FFX.exe\0");
        cells += 0x10;
        self.cmdline = cmdline;
        let mut index = 0usize;
        let exe = self.image.imports.clone();
        for imp in &exe {
            let full = format!("{}!{}", imp.dll, imp.name);
            let dll = self.dll(&imp.dll).cloned();
            // MSVCP110's objects without the DLL: built in the arena
            if dll.is_none() && crate::crt_cpp::DATA.contains(&full.as_str()) {
                let at = crate::crt_cpp::build_data(self, &mut mem, &full, cells);
                cells += 0x80;
                ffx_bridge::Mem::write(&mut mem, imp.slot, at);
                self.routes.push((full, Route::Rust));
                continue;
            }
            // a data import: the DLL's own variable, else a cell
            if let Some(&(_, v)) = crate::imports::DATA.iter().find(|(n, _)| *n == full) {
                let target = if let Some(x) = dll.as_ref().and_then(|d| d.exports.get(&imp.name)) {
                    self.routes.push((full, Route::Dll));
                    *x
                } else {
                    let v = if imp.name == "_acmdln" { cmdline } else { v };
                    ffx_bridge::Mem::write(&mut mem, cells, v);
                    if imp.name == "_HUGE" {
                        ffx_bridge::Mem::write(&mut mem, cells + 4, 0x7ff0_0000u32);
                    }
                    self.routes.push((full, Route::Rust));
                    cells += 0x10;
                    cells - 0x10
                };
                ffx_bridge::Mem::write(&mut mem, imp.slot, target);
                continue;
            }
            if let Some(d) = &dll
                && !RUST_WITH_DLLS.contains(&imp.name.as_str())
                && !crate::crt_dll::keeps(&imp.name)
                && let Some(&x) = d.exports.get(&imp.name)
            {
                ffx_bridge::Mem::write(&mut mem, imp.slot, x);
                self.note_sse(&full, x);
                self.routes.push((full, Route::Dll));
                continue;
            }
            self.note_sse(&full, at);
            self.imports.bind(index, &imp.dll, &imp.name, None);
            let route = if self.imports.bound(index).is_some_and(|b| b.run.is_some()) {
                Route::Rust
            } else {
                Route::Missing
            };
            if let Some(f) = crate::crt_math::intrinsic(&full) {
                let export = dll.as_ref().and_then(|d| d.exports.get(&imp.name).copied());
                let n = crate::crt_math::operands(&full);
                self.x87_imports.insert(at, (f, n, export));
            }
            self.routes.push((full, route));
            self.arena.fill(at, &[INT3]);
            self.arena.fill(imp.slot, &at.to_le_bytes());
            self.stubs.insert(at, index);
            index += 1;
            at += 4;
        }
        let dlls = self.dlls.clone();
        for d in &dlls {
            for imp in &d.imports {
                let full = format!("{}!{} (from {})", imp.dll, imp.name, d.name);
                if let Some(x) = self
                    .dll(&imp.dll)
                    .and_then(|t| t.exports.get(&imp.name).copied())
                {
                    ffx_bridge::Mem::write(&mut mem, imp.slot, x);
                    self.routes.push((full, Route::Dll));
                    continue;
                }
                self.imports.bind(index, &imp.dll, &imp.name, Some(&d.name));
                let route = if self.imports.bound(index).is_some_and(|b| b.run.is_some()) {
                    Route::Rust
                } else {
                    Route::Missing
                };
                self.routes.push((full, route));
                self.arena.fill(at, &[INT3]);
                self.arena.fill(imp.slot, &at.to_le_bytes());
                self.stubs.insert(at, index);
                index += 1;
                at += 4;
            }
        }
    }

    /// Ends the whole run: every thread unwinds with [`Error::Stopped`].
    pub fn stop_all(&self, why: Stop) {
        if let Ok(mut s) = self.stop.lock()
            && s.is_none()
        {
            *s = Some(why);
        }
        self.sync.stop();
    }

    /// `TerminateThread(handle, code)` from game thread `me`: `Some(code)`
    /// when `handle` is `me`'s own (the caller ends itself, as
    /// `ExitThread`); else the target is ended here and `None`. A thread
    /// that never started (`CREATE_SUSPENDED`) is marked ended and never
    /// runs; a running one has its waits ended and its emulator stopped,
    /// and unwinds at its next block or call ([`Exec::halted`]); one that
    /// ended already is left alone. False when `handle` is no thread.
    pub fn terminate(&self, me: u32, handle: u32, code: u32) -> (bool, Option<u32>) {
        // GetCurrentThread's pseudo handle
        if handle == 0xffff_fffe {
            return (true, Some(code));
        }
        let Some((id, done)) = self.sync.thread_of(handle) else {
            return (false, None);
        };
        if id == me {
            return (true, Some(code));
        }
        if done {
            return (true, None);
        }
        let waiting = self.threads.lock().is_ok_and(|mut t| {
            t.iter_mut()
                .find(|i| i.handle == handle && !i.started && i.outcome.is_none())
                .map(|i| i.outcome = Some(format!("TerminateThread({code:#x}) before it started")))
                .is_some()
        });
        if waiting {
            self.sync.thread_done(handle, code);
            return (true, None);
        }
        // where it stands, in the log at once: a section it holds is never
        // left (docs/host.md, "Hangs")
        let at = self
            .spots
            .lock()
            .ok()
            .and_then(|l| l.iter().find(|p| p.id == id).map(|p| self.spot_chain(p)))
            .unwrap_or_else(|| "an unknown place".into());
        let line = format!("thread {me:#x} terminates thread {id:#x} ({code:#x}) in {at}");
        eprintln!("ffx-host: {line}");
        crate::log::note(&line);
        // its waits end now; its emulator, if it spins, at the watchdog's
        // next look (`stop_killed`)
        self.sync.kill(id, code);
        (true, None)
    }

    /// Stops the emulator of every terminated thread that is emulating
    /// now (the watchdog, every [`WATCH`]: a request that falls between
    /// two `emu_start`s is lost, so it repeats until the thread is gone).
    /// Only inside `emu_start`: an instance still being set up must not
    /// be touched from another thread (Unicorn initialises it lazily).
    #[cfg(feature = "dev-unicorn")]
    fn stop_killed(&self) {
        if !self.sync.any_killed() {
            return;
        }
        let ids: Vec<u32> = self.spots.lock().map_or_else(
            |_| Vec::new(),
            |l| {
                l.iter()
                    .filter(|s| s.emulating.load(Ordering::Acquire))
                    .filter(|s| self.sync.killed(s.id).is_some())
                    .map(|s| s.id)
                    .collect()
            },
        );
        if ids.is_empty() {
            return;
        }
        if let Ok(list) = self.emulators.lock() {
            for &(t, h) in list.iter() {
                if ids.contains(&t) {
                    // SAFETY: a live handle (an `Exec` removes its own under
                    // this lock before its emulator closes), set up (it was
                    // inside `emu_start` just now); Unicorn's stop request
                    // may come from another thread.
                    unsafe {
                        uc_emu_stop(h as *mut std::ffi::c_void);
                    }
                }
            }
        }
    }

    /// Why the whole run ended, if it did.
    #[must_use]
    pub fn stopped(&self) -> Option<Stop> {
        self.stop.lock().ok().and_then(|s| s.clone())
    }

    /// A fresh handle value.
    pub fn handle(&self) -> u32 {
        self.handles.fetch_add(4, Ordering::Relaxed) + 4
    }

    /// `TlsAlloc`: the next slot (64 of them).
    pub fn tls_alloc(&self) -> Option<u32> {
        let i = self.tls_next.fetch_add(1, Ordering::Relaxed);
        (i < 64).then_some(i)
    }

    /// Game threads still running.
    #[must_use]
    pub fn running_threads(&self) -> u32 {
        self.running.load(Ordering::Acquire)
    }

    /// The image.
    #[must_use]
    pub fn image(&self) -> &Image {
        &self.image
    }

    /// The arena.
    #[must_use]
    pub fn arena(&self) -> &Arc<Arena> {
        &self.arena
    }

    /// The name of bound import `i` (`DLL!name`).
    #[must_use]
    pub fn import_name(&self, i: usize) -> Option<&str> {
        self.imports.bound(i).map(|b| b.name.as_str())
    }

    /// Turns the direct port-to-port calls on or off
    /// (`FFX_HOST_DIRECT_CALLS=1` at start; [`Exec::call_port_direct`]).
    pub fn set_direct_calls(&self, on: bool) {
        self.direct_calls.store(on, Ordering::Relaxed);
    }

    /// Whether the direct port-to-port calls are on.
    #[must_use]
    pub fn direct_calls(&self) -> bool {
        self.direct_calls.load(Ordering::Relaxed)
    }

    /// The function-table entry's name at `at`.
    #[must_use]
    pub fn port_name(&self, at: u32) -> Option<&'static str> {
        self.table.get(at).map(|e| e.name)
    }

    /// Every live thread's call and memory counters ([`spot::Count`]) as
    /// `name value` pairs for the harness's `calls`: `main.` for the main
    /// thread's, `t<id>.` for another's, whose `t<id>.start` names its
    /// outermost host entry (the render thread's is its thread function).
    #[must_use]
    pub fn calls(&self) -> String {
        use std::fmt::Write as _;
        let spots = self.spots.lock().map(|s| s.clone()).unwrap_or_default();
        let mut out = format!("threads {}", spots.len());
        for s in spots {
            let who = if s.id == MAIN_THREAD {
                "main".to_string()
            } else {
                format!("t{:x}", s.id)
            };
            if s.id != MAIN_THREAD {
                let start = s.frames().0.first().map_or_else(
                    || "-".to_string(),
                    |f| match f.kind {
                        spot::Kind::Port => self
                            .port_name(f.what)
                            .map_or_else(|| format!("{:#x}", f.what), str::to_string),
                        spot::Kind::Import => format!("import{}", f.what),
                        spot::Kind::Trap => format!("trap{:#x}", f.what),
                    },
                );
                let _ = write!(out, " {who}.start {start}");
            }
            for ((_, name), n) in spot::Count::ALL.iter().zip(s.counts()) {
                let _ = write!(out, " {who}.{name} {n}");
            }
        }
        out
    }

    /// The host entries a thread is in (its spot), innermost first, by
    /// name (ports and traps by `ffx.sym`/the overlay, imports by
    /// `DLL!name`): the caller chain of an unported address, or where a
    /// hung thread stands.
    #[must_use]
    pub fn spot_chain(&self, spot: &spot::Spot) -> String {
        let syms = crate::report::symbols();
        let (frames, more) = spot.frames();
        let mut out: Vec<String> = frames
            .iter()
            .rev()
            .map(|f| match f.kind {
                spot::Kind::Port => match self.port_name(f.what) {
                    Some(n) => format!("{n} ({:#010x})", f.what),
                    None => syms.describe(f.what),
                },
                spot::Kind::Import => self
                    .import_name(f.what as usize)
                    .unwrap_or("an import")
                    .to_string(),
                spot::Kind::Trap => crate::library::describe(f.what)
                    .unwrap_or_else(|| format!("trap {:#010x}", f.what)),
            })
            .collect();
        // the spot keeps the outermost entries: the innermost are lost
        if more > 0 {
            out.insert(0, format!("({more} inner entries not kept)"));
        }
        if out.is_empty() {
            return format!("the thread's start (thread {:#x})", spot.id);
        }
        out.join(" <- ")
    }

    /// The watchdog's hang check, once a [`HANG_POLL`] (docs/host.md,
    /// "Hangs"; a hang must name its cause). The main thread's progress is
    /// the frame boundaries it enters (updates); time the harness holds it
    /// at one (lockstep, the script's jobs) does not count.
    ///
    /// - An update that runs for [`SLOW_UPDATE`] is reported (then every
    ///   [`SLOW_AGAIN`]): where every game thread stands and what it waits
    ///   for, in the log at once, so even a run killed from outside says
    ///   where it was.
    /// - The run ends after [`HANG_AFTER_FAILURE`] without progress once a
    ///   game thread stopped on a failure, or after the hang limit
    ///   (`FFX_HOST_HANG_SECS`; under the harness [`HANG_HARNESS`] by
    ///   default, else off) after the first boundary: the outcome is the
    ///   failure, if any, then where the main thread stands.
    fn check_hang(&self, watch: &mut HangWatch) {
        let frame = self.clock.frame();
        let now = Instant::now();
        if frame != watch.frame || crate::harness::holding() {
            watch.frame = frame;
            watch.since = now;
            watch.reported = None;
            return;
        }
        let failure = self.sync.first_failure();
        // the time counts from the failure, or from the last boundary
        // after it
        if failure.is_some() && !watch.failure_seen {
            watch.failure_seen = true;
            watch.since = now;
        }
        let still = now.duration_since(watch.since);
        let limit = if failure.is_some() {
            Some(HANG_AFTER_FAILURE)
        } else if frame > 0 {
            hang_limit()
        } else {
            None
        };
        if limit.is_none_or(|l| still < l) {
            let due = match watch.reported {
                None => frame > 0 && still >= SLOW_UPDATE,
                Some(t) => now.duration_since(t) >= SLOW_AGAIN,
            };
            if due {
                watch.reported = Some(now);
                let (chain, _, blocked) = self.main_place();
                eprintln!(
                    "ffx-host: slow: update {frame} has run for {} s; the main thread is in \
                     {chain}{blocked}",
                    still.as_secs()
                );
                self.report_threads("slow");
            }
            return;
        }
        let (chain, at, blocked) = self.main_place();
        let hang = format!(
            "the main thread entered no frame boundary for {} s (after update {frame}); it is \
             in {chain}{blocked}",
            still.as_secs()
        );
        // the outcome is the failure, when there is one (the cause), then
        // the hang it led to
        let stop = match failure {
            Some(f) => Stop::Failed(
                format!("{} on thread {:#x}; {hang}", f.why, f.thread),
                f.eip,
            ),
            None => Stop::Failed(format!("hang: {hang}; no game thread failed"), at),
        };
        eprintln!("ffx-host: {stop}");
        crate::log::note(&stop.to_string());
        self.report_threads("at the hang");
        self.stop_all(stop);
    }

    /// The hitch check's samples, once a [`WATCH`]: where the main thread
    /// stands in an update, and the render thread in a flip, that has run
    /// for half the limit (`crate::hitch`).
    fn sample_hitches(&self) {
        use crate::hitch::{Kind, due, sample};
        if due(Kind::Update) {
            let (chain, _, blocked) = self.main_place();
            // a section another thread holds: where that one is (the
            // menu lock the render thread holds while it draws a movie)
            let holder = self
                .sync
                .section_holder(MAIN_THREAD)
                .and_then(|t| Some((t, self.thread_place(t)?)))
                .map_or_else(String::new, |(t, place)| {
                    format!("; thread {t:#x} holding it is in {place}")
                });
            sample(Kind::Update, format!("{chain}{blocked}{holder}"));
        }
        if due(Kind::Flip) {
            let render = self.clock.roles().0;
            if let Some(place) = self.thread_place(render) {
                sample(Kind::Flip, place);
            }
        }
    }

    /// Where a game thread stands: its host entries and what it waits
    /// for (`None` for a thread with no spot).
    fn thread_place(&self, id: u32) -> Option<String> {
        let chain = self
            .spots
            .lock()
            .ok()?
            .iter()
            .find(|p| p.id == id)
            .map(|p| self.spot_chain(p))?;
        let blocked = self
            .sync
            .blocked(id)
            .map_or_else(String::new, |b| format!("; it {b}"));
        Some(format!("{chain}{blocked}"))
    }

    /// Where the main thread stands: its host entries, the innermost
    /// one's address, and what it waits for ("; it waits for …" or "").
    fn main_place(&self) -> (String, u32, String) {
        let (chain, at) = self
            .spots
            .lock()
            .ok()
            .and_then(|l| {
                l.iter().find(|p| p.id == MAIN_THREAD).map(|p| {
                    let at = p.frames().0.last().map_or(0, |f| f.what);
                    (self.spot_chain(p), at)
                })
            })
            .unwrap_or_else(|| ("an unknown place".into(), 0));
        let blocked = self
            .sync
            .blocked(MAIN_THREAD)
            .map_or_else(String::new, |b| format!("; it {b}"));
        (chain, at, blocked)
    }

    /// Every other game thread's place, to stderr: whom the main thread
    /// waits for may wait in turn.
    fn report_threads(&self, when: &str) {
        if let Ok(l) = self.spots.lock() {
            for p in l.iter().filter(|p| p.id != MAIN_THREAD) {
                let blocked = self
                    .sync
                    .blocked(p.id)
                    .map_or_else(String::new, |b| format!("; it {b}"));
                eprintln!(
                    "ffx-host: {when}, thread {:#x} is in {}{blocked}",
                    p.id,
                    self.spot_chain(p)
                );
            }
        }
    }
}

/// The watchdog's view of the main thread's progress ([`Shared::check_hang`]).
struct HangWatch {
    frame: u32,
    since: Instant,
    last_poll: Instant,
    failure_seen: bool,
    /// When this update was last reported slow.
    reported: Option<Instant>,
}

impl HangWatch {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            frame: 0,
            since: now,
            last_poll: now,
            failure_seen: false,
            reported: None,
        }
    }

    /// Whether the hang check is due (every [`HANG_POLL`]).
    fn due(&mut self) -> bool {
        let now = Instant::now();
        if now.duration_since(self.last_poll) < HANG_POLL {
            return false;
        }
        self.last_poll = now;
        true
    }
}

/// An update that runs this long is reported.
const SLOW_UPDATE: Duration = Duration::from_secs(10);
/// And again after this long, while it lasts.
const SLOW_AGAIN: Duration = Duration::from_secs(30);
/// How often the watchdog checks for a hang.
const HANG_POLL: Duration = Duration::from_secs(1);
/// No frame boundary for this long after a game thread failed: a hang.
const HANG_AFTER_FAILURE: Duration = Duration::from_secs(30);
/// Under the harness, no frame boundary for this long: a hang (one update
/// with every function in Rust takes well under a second; emulated ones,
/// a map load's included, can take minutes).
#[cfg(not(feature = "dev-unicorn"))]
const HANG_HARNESS: Duration = Duration::from_secs(60);
#[cfg(feature = "dev-unicorn")]
const HANG_HARNESS: Duration = Duration::from_secs(300);

/// The hang limit without a failed thread: `FFX_HOST_HANG_SECS` (0: off),
/// else [`HANG_HARNESS`] under the harness, else none.
fn hang_limit() -> Option<Duration> {
    static LIMIT: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        match std::env::var("FFX_HOST_HANG_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            Some(0) => None,
            Some(s) => Some(Duration::from_secs(s)),
            None => crate::harness::enabled().then_some(HANG_HARNESS),
        }
    })
}

/// Stops every emulator (at its next block) when the run ends or runs out
/// of time, so the threads see it; they resume or unwind themselves. A
/// run whose threads stay in Rust (ports calling ports, no emulator to
/// stop) is ended as without the emulator once it is [`GRACE`] overdue:
/// the boot test without the DLLs ran on for 30 minutes past its minute
/// once the ports reached that far (m5-perf1).
#[cfg(feature = "dev-unicorn")]
fn watchdog(shared: &std::sync::Weak<Shared>) {
    let mut late: Option<Instant> = None;
    let mut hang = HangWatch::new();
    loop {
        std::thread::sleep(WATCH);
        let Some(s) = shared.upgrade() else { return };
        s.stop_killed();
        if !s.sync.stopping() {
            s.sample_hitches();
            if hang.due() {
                s.check_hang(&mut hang);
            }
        }
        if s.overdue()
            && let Ok(list) = s.emulators.lock()
        {
            for &(_, h) in list.iter() {
                // SAFETY: a live handle: an `Exec` removes its own under this
                // lock before its emulator closes.
                unsafe {
                    uc_emu_stop(h as *mut std::ffi::c_void);
                }
            }
        }
        if s.overdue() && !s.sync.stopping() {
            let since = *late.get_or_insert_with(Instant::now);
            if since.elapsed() >= GRACE {
                budget_stop(&s);
            }
        } else {
            late = None;
        }
    }
}

/// How long past its budget a run with the emulator may take to see it
/// itself (at the emulator's next block, with the exact `eip`).
#[cfg(feature = "dev-unicorn")]
const GRACE: Duration = Duration::from_secs(2);

/// Ends the run for its budget at the main thread's innermost host entry
/// (every thread sees it at its next call, [`Exec::halted`]).
fn budget_stop(s: &Shared) {
    let at = s
        .spots
        .lock()
        .ok()
        .and_then(|l| {
            l.iter()
                .find(|p| p.id == MAIN_THREAD)
                .and_then(|p| p.frames().0.last().map(|f| f.what))
        })
        .unwrap_or(0);
    s.stop_all(Stop::Budget(at));
}

/// Ends the run when it runs out of time (without the emulator nothing
/// polls the budget between calls): the run stops as for the budget, at
/// the main thread's innermost host entry, and every thread sees it at
/// its next call ([`Exec::halted`]).
#[cfg(not(feature = "dev-unicorn"))]
fn watchdog(shared: &std::sync::Weak<Shared>) {
    let mut hang = HangWatch::new();
    loop {
        std::thread::sleep(WATCH);
        let Some(s) = shared.upgrade() else { return };
        if !s.sync.stopping() {
            s.sample_hitches();
            if hang.due() {
                s.check_hang(&mut hang);
            }
        }
        if s.overdue() && !s.sync.stopping() {
            budget_stop(&s);
        }
    }
}

/// The rest of a hook chain (docs/mods.md, "How it works"): a hook calls
/// it to go on to the hooks added before it and, after them, the entry
/// they replaced.
#[derive(Debug, Clone, Copy)]
#[repr(C)] // inside the mods' `CallFrame` (crate::mods::dotnet)
pub struct Next {
    chain: u32,
    /// The hooks still to run: `links[left - 1]` next, the end at 0.
    left: usize,
}

impl Next {
    /// The next hook with `args`, or the replaced entry when none is left;
    /// its result.
    pub fn call(self, e: &mut Exec, args: &Args) -> Ret {
        let Some(chain) = e.shared.table.chain_at(self.chain) else {
            return Ret::VOID;
        };
        let after = Self {
            left: self.left.saturating_sub(1),
            ..self
        };
        match self.left.checked_sub(1).map(|i| chain.links[i]) {
            Some(Link::Rust(f)) => f(e, args, after),
            Some(Link::Managed(id)) => crate::mods::dotnet::run_hook(e, id, args, after),
            None => {
                let end = chain.end;
                if args.slots == 0 && matches!(end.port, Port::Routed(_)) {
                    e.run_port_from_rust(end, args).unwrap_or(Ret::VOID)
                } else {
                    e.run_port(end, args)
                }
            }
        }
    }

    /// The address the chain hooks.
    #[must_use]
    pub fn addr(self, e: &Exec) -> u32 {
        e.shared.table.chain_at(self.chain).map_or(0, |c| c.addr)
    }
}

/// One game thread's executor.
pub struct Exec {
    /// The emulator (`dev-unicorn`), else a register file ([`cpu`]).
    uc: Cpu,
    shared: Arc<Shared>,
    /// The game thread's id.
    pub id: u32,
    stack: (u32, u32),
    sentinel: u32,
    ret_stubs: u32,
    ret_float_stubs: u32,
    float_cell: u32,
    /// The thread environment block.
    pub teb: u32,
    #[cfg(feature = "dev-unicorn")]
    generation: u64,
    #[cfg(feature = "dev-unicorn")]
    mapped: std::collections::BTreeMap<u32, u32>,
    stopped: Option<Stop>,
    /// The counters.
    pub stats: Stats,
    /// Return addresses on the stack when this thread failed (innermost
    /// first), for the report.
    pub trace: Vec<u32>,
    /// The last basic blocks run before this thread failed, oldest first
    /// (with `FFX_HOST_TRACE=n`).
    pub recent: Vec<u32>,
    /// The C runtime's per-thread state (`errno`'s cousin `GetLastError`,
    /// `rand`).
    pub crt: ThreadCrt,
    /// Exceptions in flight ([`seh`]).
    seh: seh::State,
    /// The thread's scratch blocks in the arena (`ffx_bridge::route::Scratch`),
    /// allocated on first use.
    scratch: [u32; 4],
    /// The ports' stack frames (`StackFrame`) on the game stack: each
    /// frame's address and the `esp` below which it was carved.
    frames: Vec<(u32, u32)>,
    /// Why [`ffx_bridge::route::Router::with_slots`] could not put a
    /// shim's words on the game stack (the shim did not run): the error of
    /// the call that entered it ([`Exec::run_port_from_rust`]).
    slots_error: Option<Error>,
    /// Word buffers kept from earlier [`Exec::on_game_stack`] calls, for
    /// the copy of the arguments that carries `slots` (no allocation per
    /// call).
    spare_words: Vec<Vec<u32>>,
    /// Where the calls to addresses behind thunks went, once resolved
    /// ([`Exec::call_in`]): the same answer every time, as the table,
    /// the thunks and the import stubs are fixed once the run starts.
    resolved: crate::table::AddrMap<Resolved>,
    /// The call path as it was before the fast paths (`fastpath_tests`
    /// run both and compare).
    #[cfg(test)]
    pub(crate) reference: bool,
    /// Nesting of [`ffx_bridge::route::Router::call_x87`] (its stubs).
    #[cfg(feature = "dev-unicorn")]
    x87_depth: u32,
    /// How the trap that runs now returns, when its [`Trap`]'s convention
    /// can't say (an overlay port's pops or tail jump: [`TrapExit`]).
    pub(crate) trap_exit: Option<TrapExit>,
    /// How many of [`crate::library`]'s overlay counting hooks this
    /// thread's emulator has.
    #[cfg(feature = "dev-unicorn")]
    pub(crate) overlay_hooks: usize,
    /// Its host entries, for the harness's `stacks`.
    spot: Arc<spot::Spot>,
    /// The profile clock's tick when the emulator last started: the
    /// block hook charges a sample to a block only for ticks after it, so
    /// the time Rust spent between two emulator runs (a port, an import)
    /// is not charged to the first block after it (`crt_memcpy_thunk`'s
    /// 35 minutes in gate run 1 were its callers' Rust time).
    #[cfg(feature = "dev-unicorn")]
    resumed: Arc<AtomicU64>,
    /// This thread's live profile (with [`Exec::cover`]), for the entries
    /// from Rust.
    #[cfg(feature = "dev-unicorn")]
    profile: Option<Arc<Mutex<Profile>>>,
}

/// A trap's own return ([`Exec::trap_exit`], set by its Rust side): the
/// argument words it popped, or a tail jump (the caller's stack as it was
/// at the entry, `eax` the target).
#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(feature = "dev-unicorn"), allow(dead_code))] // read by the emulator's return (`enter_trap`)
pub(crate) struct TrapExit {
    pub pops: u32,
    pub jump: Option<u32>,
}

impl Drop for Exec {
    fn drop(&mut self) {
        let id = self.id;
        #[cfg(feature = "dev-unicorn")]
        if let Ok(mut l) = self.shared.emulators.lock() {
            l.retain(|&(t, _)| t != id);
        }
        if let Ok(mut l) = self.shared.spots.lock() {
            l.retain(|s| s.id != id);
        }
    }
}

impl std::fmt::Debug for Exec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Exec")
            .field("thread", &self.id)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl Exec {
    /// The main thread's executor over `shared`.
    ///
    /// # Errors
    /// When a mapping fails.
    pub fn new(shared: Arc<Shared>) -> Result<Self> {
        Self::on_thread(shared, MAIN_THREAD, STACK_SIZE)
    }

    /// An executor for game thread `id`: its own Unicorn instance over the
    /// arena, its own stack, thread block and return stubs.
    ///
    /// # Errors
    /// When a mapping fails.
    pub fn on_thread(shared: Arc<Shared>, id: u32, stack_size: u32) -> Result<Self> {
        let arena = Arc::clone(&shared.arena);
        let stack_base = arena.map_anywhere(REGION_HINT, stack_size, &format!("stack {id:#x}"))?;
        let block = arena.map_anywhere(REGION_HINT, THREAD_BLOCK, &format!("thread {id:#x}"))?;
        let stubs_at = block + 3 * PAGE;

        #[cfg(feature = "dev-unicorn")]
        let uc = Self::emulator()?;
        #[cfg(not(feature = "dev-unicorn"))]
        let uc = Cpu::new(State::default());

        let port_ids = Arc::clone(&shared.port_ids);
        let import_names = Arc::clone(&shared.import_names);
        let mut exec = Self {
            uc,
            shared,
            id,
            stack: (stack_base, stack_base + stack_size),
            sentinel: stubs_at,
            ret_stubs: stubs_at + 0x10,
            ret_float_stubs: stubs_at + 0x10 + 4 * (MAX_RET_WORDS + 1),
            float_cell: stubs_at + 0xf00,
            teb: block + PAGE,
            #[cfg(feature = "dev-unicorn")]
            generation: u64::MAX,
            #[cfg(feature = "dev-unicorn")]
            mapped: std::collections::BTreeMap::new(),
            stopped: None,
            stats: Stats {
                ports: crate::table::PortHits::new(port_ids),
                imports: ImportHits::new(import_names),
                ..Stats::default()
            },
            trace: Vec::new(),
            recent: Vec::new(),
            crt: ThreadCrt::default(),
            seh: seh::State::default(),
            scratch: [0; 4],
            frames: Vec::new(),
            slots_error: None,
            spare_words: Vec::new(),
            resolved: crate::table::AddrMap::default(),
            #[cfg(test)]
            reference: false,
            #[cfg(feature = "dev-unicorn")]
            x87_depth: 0,
            trap_exit: None,
            #[cfg(feature = "dev-unicorn")]
            overlay_hooks: 0,
            spot: Arc::new(spot::Spot::new(id, (stack_base, stack_base + stack_size))),
            #[cfg(feature = "dev-unicorn")]
            resumed: Arc::new(AtomicU64::new(0)),
            #[cfg(feature = "dev-unicorn")]
            profile: None,
        };
        #[cfg(feature = "dev-unicorn")]
        if let Ok(mut l) = exec.shared.emulators.lock() {
            l.push((id, exec.uc.get_handle() as usize));
        }
        if let Ok(mut l) = exec.shared.spots.lock() {
            l.push(Arc::clone(&exec.spot));
        }
        exec.write_stubs(stubs_at);
        exec.sync_regions()?;
        exec.thread_block(block)?;
        #[cfg(feature = "dev-unicorn")]
        exec.emulator_hooks()?;
        let top = exec.stack.1 - 0x100;
        exec.uc.reg_write(RegisterX86::ESP, u64::from(top))?;
        exec.uc
            .reg_write(RegisterX86::FPCW, u64::from(FPU_CONTROL))?;
        Ok(exec)
    }

    /// A fresh Unicorn instance for a game thread.
    #[cfg(feature = "dev-unicorn")]
    fn emulator() -> Result<Cpu> {
        // Windows: the translation buffers commit through our handler
        // (crate::tcg_commit)
        #[cfg(windows)]
        crate::tcg_commit::install();
        let mut uc = Unicorn::new_with_data(Arch::X86, Mode::MODE_32, State::default())?;
        // The translation buffer: QEMU's default is 1 GB per instance on a
        // 64-bit host, one instance per game thread (33 on the way to the
        // opening screen); on Windows an endpoint-security hook crashed
        // reserving them (docs/host.md, "Windows"). 64 MB each.
        // SAFETY: a plain control call on our own fresh instance, before
        // anything initialises it.
        unsafe {
            unicorn_engine::uc_ctl(
                uc.get_handle(),
                unicorn_engine::ControlType(
                    unicorn_engine::ControlType::TCG_BUFFER_SIZE.0
                        | unicorn_engine::ControlType::IO_WRITE.0,
                ),
                TCG_BUFFER,
            )
        }
        .and(Ok(()))?;
        // A Core 2: no SSE4.2, whose string instructions Unicorn gets wrong
        // (ffx-oracle, the same choice).
        uc.ctl_set_cpu_model(2)?;
        Ok(uc)
    }

    /// The emulator's hooks: interrupts, faults, the x87 sites, and the
    /// profile, the instruction count and `FFX_HOST_TRACE` when on.
    #[cfg(feature = "dev-unicorn")]
    fn emulator_hooks(&mut self) -> Result<()> {
        self.add_hooks()?;
        if self.shared.cover.load(Ordering::Relaxed) {
            self.add_profile_hook()?;
        }
        if self.shared.count.load(Ordering::Relaxed) {
            self.add_count_hook()?;
        }
        let recent = std::env::var("FFX_HOST_TRACE")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        if recent > 0 {
            self.uc.get_data_mut().recent_cap = recent;
            self.uc.add_block_hook(1, 0, |uc, addr, _| {
                let d = uc.get_data_mut();
                if d.recent.len() == d.recent_cap {
                    d.recent.pop_front();
                }
                #[allow(clippy::cast_possible_truncation)] // a 32-bit address
                d.recent.push_back(addr as u32);
            })?;
        }
        Ok(())
    }

    /// What every thread shares.
    #[must_use]
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Whether this is the main thread.
    #[must_use]
    pub fn is_main(&self) -> bool {
        self.id == MAIN_THREAD
    }

    /// The arena.
    #[must_use]
    pub fn arena(&self) -> &Arc<Arena> {
        &self.shared.arena
    }

    /// The arena as [`ffx_bridge::Mem`].
    #[must_use]
    pub fn mem(&self) -> crate::arena::ArenaRef<'_> {
        crate::arena::ArenaRef(&self.shared.arena)
    }

    /// The game's memory as an owned [`ArenaMem`] (an `Arc` clone: for a
    /// holder that outlives a borrow of the executor).
    #[must_use]
    pub fn mem_owned(&self) -> ArenaMem {
        ArenaMem {
            arena: Arc::clone(&self.shared.arena),
        }
    }

    /// The image.
    #[must_use]
    pub fn image(&self) -> &Image {
        &self.shared.image
    }

    /// The function table.
    #[must_use]
    pub fn table(&self) -> &Table {
        &self.shared.table
    }

    /// The open files.
    pub fn files(&self) -> MutexGuard<'_, crate::files::Files> {
        self.shared
            .files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `malloc` on the shared heap: a 16-byte aligned block, or 0.
    #[must_use]
    pub fn alloc(&self, size: u32) -> u32 {
        let mut mem = self.mem();
        self.heap().alloc(&mut mem, size)
    }

    /// `free` on the shared heap.
    pub fn release(&self, p: u32) {
        let mem = self.mem();
        self.heap().release(&mem, p);
    }

    /// A heap block's usable size.
    #[must_use]
    pub fn size_of(&self, p: u32) -> u32 {
        let mem = self.mem();
        self.heap().size_of(&mem, p)
    }

    fn heap(&self) -> MutexGuard<'_, Heap> {
        self.shared
            .heap
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A fresh handle value.
    #[must_use]
    pub fn new_handle(&self) -> u32 {
        self.shared.handle()
    }

    /// Every thread's profile so far, running or ended
    /// ([`Shared::profile`]).
    #[must_use]
    pub fn all_profile(&self) -> Profile {
        self.shared.profile()
    }

    /// Profiles every basic block run, by count and clock samples (slower;
    /// threads started later profile too). Without `dev-unicorn` nothing
    /// is emulated, so the profile stays empty.
    ///
    /// # Errors
    /// When Unicorn refuses the hook.
    pub fn cover(&mut self) -> Result<()> {
        if !self.shared.cover.swap(true, Ordering::Relaxed) {
            let tick = Arc::downgrade(&self.shared.tick);
            std::thread::Builder::new()
                .name("ffx-host ticker".into())
                .spawn(move || {
                    while let Some(t) = tick.upgrade() {
                        t.fetch_add(1, Ordering::Relaxed);
                        drop(t);
                        std::thread::sleep(Duration::from_millis(1));
                    }
                })
                .map_err(Error::Io)?;
        }
        #[cfg(feature = "dev-unicorn")]
        self.add_profile_hook()?;
        Ok(())
    }

    #[cfg(feature = "dev-unicorn")]
    fn add_profile_hook(&mut self) -> Result<()> {
        let tick = Arc::clone(&self.shared.tick);
        // this thread's own profile, uncontended but for a reader's
        // snapshot (`Shared::profile`)
        let live = Arc::new(Mutex::new(Profile::default()));
        if let Ok(mut l) = self.shared.profiles.lock() {
            l.push(Arc::clone(&live));
        }
        self.profile = Some(Arc::clone(&live));
        let resumed = Arc::clone(&self.resumed);
        let mut last_tick = 0;
        self.uc.add_block_hook(1, 0, move |_, addr, _| {
            let t = tick.load(Ordering::Relaxed);
            #[allow(clippy::cast_possible_truncation)] // a 32-bit address
            let addr = addr as u32;
            let Ok(mut p) = live.lock() else { return };
            *p.blocks.entry(addr).or_default() += 1;
            // a tick that passed while Rust ran (before this emulator run)
            // is nobody's here
            last_tick = last_tick.max(resumed.load(Ordering::Relaxed));
            if t != last_tick {
                last_tick = t;
                *p.samples.entry(addr).or_default() += 1;
            }
        })?;
        Ok(())
    }

    /// Counts every emulated instruction (much slower; for measuring the
    /// executor's speed against a run without it).
    ///
    /// # Errors
    /// When Unicorn refuses the hook.
    pub fn count_instructions(&mut self) -> Result<()> {
        self.shared.count.store(true, Ordering::Relaxed);
        #[cfg(feature = "dev-unicorn")]
        self.add_count_hook()?;
        Ok(())
    }

    #[cfg(feature = "dev-unicorn")]
    fn add_count_hook(&mut self) -> Result<()> {
        self.uc.add_code_hook(1, 0, |uc, _, _| {
            uc.get_data_mut().instructions += 1;
        })?;
        Ok(())
    }

    /// Instructions emulated so far on this thread (with
    /// [`Exec::count_instructions`]).
    #[must_use]
    pub fn instructions(&self) -> u64 {
        self.uc.get_data().instructions
    }

    /// Stops the run when the import `name` (`USER32.dll!CreateWindowExW`)
    /// is first called: a milestone.
    pub fn stop_at(&mut self, name: &str) {
        self.shared.any_stop_at.store(true, Ordering::Release);
        if let Ok(mut s) = self.shared.stop_at.write() {
            s.insert(name.to_string());
        }
    }

    /// Ends the run after `budget` of wall-clock time.
    pub fn set_budget(&mut self, budget: Duration) {
        if let Ok(mut d) = self.shared.deadline.lock() {
            *d = Some(Instant::now() + budget);
        }
    }

    /// Lets unstubbed C runtime imports return 0 instead of stopping
    /// (they are still listed as missing).
    pub fn set_lenient(&mut self, on: bool) {
        self.shared.lenient.store(on, Ordering::Relaxed);
    }

    /// Ends the run (from a port or an import): every level of this thread
    /// unwinds with [`Error::Stopped`]. On the main thread, and for a
    /// milestone, an exit or the budget on any thread, the whole run ends.
    pub fn end(&mut self, why: Stop) {
        if self.stopped.is_none() {
            if let Stop::Milestone(m) = &why {
                self.stats.milestones.push(m.clone());
            }
            if matches!(why, Stop::Failed(..)) || (self.is_main() && matches!(why, Stop::Budget(_)))
            {
                self.trace = self.backtrace();
                self.recent = self.uc.get_data().recent.iter().copied().collect();
            }
            // a failed game thread ends alone and the run goes on: noted
            // now (the harness's `notes`), not only in the final report
            if matches!(why, Stop::Failed(..)) {
                let calls: Vec<String> = self
                    .trace
                    .iter()
                    .take(8)
                    .map(|a| format!("{a:#010x}"))
                    .collect();
                let line = format!(
                    "thread {:#x} failed: {why}; returns {}",
                    self.id,
                    calls.join(" ")
                );
                crate::log::note(&line);
                // and in the log at once (stderr is unbuffered; ffx-rust's
                // log is its stdout and stderr): a run that hangs later is
                // killed before its report (docs/host.md, "Hangs")
                if !self.is_main()
                    && let Stop::Failed(text, eip) = &why
                {
                    eprintln!("ffx-host: {line}");
                    // a player's run: a report of it (no box; the run goes on)
                    crate::hardstop::thread_failed(self, text, *eip);
                    self.shared.sync.thread_failed(crate::sync::Failure {
                        thread: self.id,
                        why: text.clone(),
                        eip: *eip,
                    });
                }
            }
            let global = self.is_main() || matches!(why, Stop::Milestone(_) | Stop::Budget(_));
            if global {
                self.shared.stop_all(why.clone());
            }
            self.stopped = Some(why);
        }
    }

    /// Return addresses on this thread's stack, innermost first: words
    /// that point into `FFX.exe`'s or a DLL's code just after a `call`.
    #[must_use]
    pub fn backtrace(&self) -> Vec<u32> {
        let Ok(esp) = self.reg(RegisterX86::ESP) else {
            return Vec::new();
        };
        let mem = self.mem();
        let code =
            |a: u32| self.shared.image.is_code(a) || self.shared.dlls.iter().any(|d| d.contains(a));
        let after_call = |a: u32| {
            let b = |k: u32| mem.read::<u8>(a.wrapping_sub(k));
            b(5) == 0xe8
                || (b(2) == 0xff && (b(1) & 0x38) == 0x10)
                || (b(3) == 0xff && (b(2) & 0x38) == 0x10)
                || (b(6) == 0xff && (b(5) & 0x38) == 0x10)
        };
        let mut out = Vec::new();
        let mut p = esp;
        while p < self.stack.1 && out.len() < 24 {
            let w: u32 = mem.read(p);
            if code(w) && after_call(w) {
                out.push(w);
            }
            p += 4;
        }
        out
    }

    /// Whether this thread is to unwind (its own stop, or the run's).
    #[inline]
    fn halted(&mut self) -> bool {
        // (four loads when nothing is wrong, which is nearly always)
        if self.stopped.is_none()
            && self.seh.unwinding.is_none()
            && !self.shared.sync.any_killed()
            && !self.shared.sync.stopping()
        {
            return false;
        }
        self.halted_slow()
    }

    /// [`Exec::halted`] when something may be wrong.
    #[cold]
    #[inline(never)]
    fn halted_slow(&mut self) -> bool {
        if self.stopped.is_some() || self.seh.unwinding.is_some() {
            return true;
        }
        // another thread's TerminateThread: ends this thread as ExitThread
        if let Some(code) = self.shared.sync.killed(self.id) {
            self.end(Stop::ThreadExit(code));
            return true;
        }
        if self.shared.sync.stopping() {
            self.stopped = Some(self.shared.stopped().unwrap_or(Stop::Returned));
            // where the main thread was when another thread ended the run
            // (the budget while it waited: the report says on what)
            if self.is_main() && self.trace.is_empty() {
                self.trace = self.backtrace();
            }
            return true;
        }
        false
    }

    /// Why this thread stopped early, if it did.
    #[must_use]
    pub fn stopped(&self) -> Option<&Stop> {
        self.stopped.as_ref()
    }

    /// Calls the function at `addr` the way a port calls an original: the
    /// port when the table has one, the import's Rust side for an import
    /// stub, a trap, a one-instruction leaf, else the original in Unicorn
    /// (without `dev-unicorn`: [`Error::Unported`], a hard stop).
    ///
    /// # Errors
    /// A fault in the emulated code, an unstubbed import, an unported
    /// address, or a stop ([`Exec::stopped`]) while it ran.
    pub fn call(&mut self, addr: u32, conv: Conv, args: &Args) -> Result<Ret> {
        self.call_in(addr, conv, args, false)
    }

    /// [`Exec::call`] for a caller that knows whether the thread's
    /// router is this executor already (`in_router`): the call came
    /// through [`ffx_bridge::route`] (`Router::call`), which found this
    /// executor set as the router with its memory view, so a routed port
    /// it runs need not set both again.
    fn call_in(&mut self, addr: u32, conv: Conv, args: &Args, in_router: bool) -> Result<Ret> {
        if self.halted() {
            return Err(Error::Stopped);
        }
        self.spot.count(spot::Count::Call, 1);
        // a port's address first: one lookup for the common case (m5-perf1)
        let (addr, port, stub) = match self.shared.table.get_numbered(addr) {
            Some((&e, id)) => (addr, Some((e, id)), None),
            None => self.resolve(addr),
        };
        let esp_read = self.reg(RegisterX86::ESP);
        let esp = esp_read.as_ref().copied().unwrap_or(0);
        let r = if let Some((entry, id)) = port {
            self.stats.ports.hit(id, addr);
            self.spot.count(port_count(entry.port), 1);
            self.spot.enter(spot::Kind::Port, addr, esp);
            // (this `esp` is the one the port's run would read again)
            let ret = if args.slots == 0 && matches!(entry.port, Port::Routed(_)) {
                self.run_port_from_rust_at(entry, args, esp_read.ok(), in_router)
            } else {
                Ok(self.run_port_at(entry, args, esp_read.ok(), in_router))
            };
            self.spot.leave();
            let ret = ret?;
            if self.halted() {
                Err(Error::Stopped)
            } else {
                Ok(ret)
            }
        } else if let Some(i) = stub {
            let raise = self.shared.import_fast.get(i).is_some_and(|f| f.raise);
            self.spot.count(spot::Count::Import, 1);
            self.spot.enter(
                spot::Kind::Import,
                u32::try_from(i).unwrap_or(u32::MAX),
                esp,
            );
            let r = if raise {
                self.raise(i, addr, conv, args)
            } else if args.slots == 0 && !args.stack.is_empty() {
                // from Rust: the words on the game stack too, for the
                // imports that read past their declared words through
                // `slots` (`wsprintfW`'s varargs: a port's save file name
                // came out "000")
                self.on_game_stack(args, |e, a| e.run_import(i, a))
                    .and_then(|r| r)
            } else {
                self.run_import(i, args)
            };
            self.spot.leave();
            r
        } else if let Some(t) = self.shared.trap(addr) {
            self.spot.count(spot::Count::Trap, 1);
            self.spot.enter(spot::Kind::Trap, addr, esp);
            let ret = (t.run)(self, t.tag, args);
            self.spot.leave();
            if self.halted() {
                Err(Error::Stopped)
            } else {
                Ok(ret)
            }
        } else if let Some(leaf) = self
            .shared
            .image
            .is_code(addr)
            .then(|| crate::leaf::decode(&self.mem(), addr))
            .flatten()
        {
            self.stats.leaf_calls += 1;
            self.spot.count(spot::Count::Leaf, 1);
            let first = args.stack.first().copied().unwrap_or(0);
            Ok(crate::leaf::run(&self.mem(), leaf, args.ecx, first))
        } else if let Some(target) = self
            .shared
            .image
            .is_code(addr)
            .then(|| crate::leaf::store_wrapper(&self.mem(), addr))
            .flatten()
        {
            // `*out = target(a)`: the call, then the store (m5-wp5e)
            self.stats.leaf_calls += 1;
            self.spot.count(spot::Count::Leaf, 1);
            let a = args.stack.first().copied().unwrap_or(0);
            let out = args.stack.get(1).copied().unwrap_or(0);
            let inner = Args {
                stack: vec![a],
                ..Args::default()
            };
            self.call(target, Conv::Cdecl, &inner).map(|r| {
                ffx_bridge::Mem::write(&mut self.mem(), out, r.eax);
                Ret::eax(r.eax)
            })
        } else {
            self.call_code(addr, conv, args)
        };
        // A failure anywhere ends the thread (the main thread: the run):
        // callers (ports, `_initterm`) can't all carry a `Result`, so every
        // level unwinds with `Stopped`.
        match r {
            Err(e) => Err(self.fail_call(&e)),
            r => r,
        }
    }

    /// Ends the thread for the failure `e` of a call (a stop that is
    /// already in place stays); what the call returns: [`Error::Stopped`].
    #[cold]
    #[inline(never)]
    fn fail_call(&mut self, e: &Error) -> Error {
        if !matches!(e, Error::Stopped) {
            let eip = match e {
                Error::Unported { addr, .. } => *addr,
                _ => self.reg(RegisterX86::EIP).unwrap_or(0),
            };
            self.end(Stop::Failed(e.to_string(), eip));
        }
        Error::Stopped
    }

    /// The common call in one piece: `addr` is a `ported!` port, called
    /// through the router (`Router::call`: the thread's router and view
    /// are this executor's already) with its words in `args` (no slots).
    /// What [`Exec::call_in`] does for that case, without the cases the
    /// rest of it serves. `None` when it is another case (nothing was
    /// done: `call_in` takes it). A call that fails or finds the thread
    /// halted unwinds the caller ([`halted`]), as `Router::call` does for
    /// `call_in`'s `Err`.
    #[inline]
    fn call_routed(&mut self, addr: u32, args: &Args) -> Option<Ret> {
        #[cfg(test)]
        if self.reference {
            return None;
        }
        if args.slots != 0 || !watch_list().is_empty() {
            return None;
        }
        let (entry, id) = self.shared.table.get_numbered(addr)?;
        let (port, name) = (entry.port, entry.name);
        let Port::Routed(f) = port else {
            return None;
        };
        if self.halted() {
            return None;
        }
        self.spot.count(spot::Count::Call, 1);
        self.spot.count(spot::Count::PortRouted, 1);
        self.stats.ports.hit(id, addr);
        let esp = self.reg(RegisterX86::ESP).ok();
        self.spot.enter(spot::Kind::Port, addr, esp.unwrap_or(0));
        let frames = self.frames.len();
        let ret = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(args))) {
            Ok(ret) => ret,
            Err(p) => self.routed_unwound(name, &*p, esp),
        };
        if self.frames.len() > frames {
            self.frames.truncate(frames);
            if let Some(esp) = esp {
                let _ = self.uc.reg_write(RegisterX86::ESP, u64::from(esp));
            }
        }
        let failed = self.slots_error.take();
        self.spot.leave();
        if failed.is_some() {
            // (as `call_in`'s `ret?` leaves it: the call fails, the thread
            // is not stopped, and the caller unwinds)
            halted()
        }
        if self.halted() {
            halted()
        }
        Some(ret)
    }

    /// Where a call to `addr` (no port's address) goes: the address after
    /// its thunks, the port there and its number, or the import stub's
    /// index. The first call of an address works it out
    /// ([`Shared::resolve_call`], the table and the stubs); the later ones
    /// read it back.
    fn resolve(&mut self, addr: u32) -> (u32, Option<(Entry, u32)>, Option<usize>) {
        #[cfg(test)]
        let cached = !self.reference;
        #[cfg(not(test))]
        let cached = true;
        if cached && let Some(&r) = self.resolved.get(&addr) {
            return match r {
                Resolved::Port { to, entry, id } => (to, Some((entry, id)), None),
                Resolved::Import { to, i } => (to, None, Some(i)),
            };
        }
        let to = self.shared.resolve_call(addr);
        let port = self.shared.table.get_numbered(to).map(|(&e, id)| (e, id));
        let stub = if port.is_some() {
            None
        } else {
            self.shared.stubs.get(&to).copied()
        };
        // (only these two are fixed: a trap is placed later, a leaf is
        // read from memory)
        let found = match (port, stub) {
            (Some((entry, id)), _) => Some(Resolved::Port { to, entry, id }),
            (None, Some(i)) => Some(Resolved::Import { to, i }),
            _ => None,
        };
        if cached && let Some(r) = found {
            self.resolved.insert(addr, r);
        }
        (to, port, stub)
    }

    /// Calls the original a wrapping port replaced (`Table::wrap`): the
    /// port the wrapper displaced when there was one (a `ported!` entry),
    /// else the original in Unicorn, through its trampoline (without
    /// `dev-unicorn`: a hard stop naming the original, as [`Exec::call`]).
    ///
    /// # Errors
    /// As [`Exec::call`]; an original without a trampoline stops the
    /// thread.
    pub fn call_original(&mut self, addr: u32, conv: Conv, args: &Args) -> Result<Ret> {
        if let Some(entry) = self.shared.table.wrapped_port(addr).copied() {
            self.stats.ports.enter(addr);
            self.spot.count(spot::Count::Call, 1);
            self.spot.count(port_count(entry.port), 1);
            let esp = self.reg(RegisterX86::ESP).unwrap_or(0);
            self.spot.enter(spot::Kind::Port, addr, esp);
            let ret = if args.slots == 0 && matches!(entry.port, Port::Routed(_)) {
                self.run_port_from_rust(entry, args)
            } else {
                Ok(self.run_port(entry, args))
            };
            self.spot.leave();
            let ret = ret?;
            return if self.halted() {
                Err(Error::Stopped)
            } else {
                Ok(ret)
            };
        }
        self.call_trampoline(addr, conv, args)
    }

    /// The original `addr` through its trampoline.
    #[cfg(feature = "dev-unicorn")]
    fn call_trampoline(&mut self, addr: u32, conv: Conv, args: &Args) -> Result<Ret> {
        let Some(&t) = self.shared.originals.get(&addr) else {
            self.end(Stop::Failed(
                format!("no trampoline for {addr:#010x}"),
                addr,
            ));
            return Err(Error::Stopped);
        };
        self.call(t, conv, args)
    }

    /// Without the emulator the original can't run: a hard stop naming it.
    #[cfg(not(feature = "dev-unicorn"))]
    fn call_trampoline(&mut self, addr: u32, _: Conv, _: &Args) -> Result<Ret> {
        self.stop_unported(addr);
        Err(Error::Stopped)
    }

    /// Ends this thread at unported `addr` (unless it ended already), as
    /// [`Exec::call`] does for a failure.
    #[cfg(not(feature = "dev-unicorn"))]
    fn stop_unported(&mut self, addr: u32) {
        if !self.halted() {
            let e = self.unported(addr);
            self.end(Stop::Failed(e.to_string(), addr));
        }
    }

    /// Code with no Rust side: in Unicorn.
    #[cfg(feature = "dev-unicorn")]
    fn call_code(&mut self, addr: u32, conv: Conv, args: &Args) -> Result<Ret> {
        self.call_unicorn(addr, conv, args)
    }

    /// Code with no Rust side, without the emulator: the hard stop.
    #[cfg(not(feature = "dev-unicorn"))]
    fn call_code(&mut self, addr: u32, _: Conv, _: &Args) -> Result<Ret> {
        Err(self.unported(addr))
    }

    /// `RaiseException` (import `i`, its stub `addr`) called from Rust: the
    /// dispatch runs in the executor's loop.
    #[cfg(feature = "dev-unicorn")]
    fn raise(&mut self, _: usize, addr: u32, conv: Conv, args: &Args) -> Result<Ret> {
        self.call_unicorn(addr, conv, args)
    }

    /// `RaiseException` without the emulator: the exception is noted, but
    /// its handlers are `FFX.exe`/C runtime code, which can't run; the
    /// thread stops, naming the exception and its callers.
    #[cfg(not(feature = "dev-unicorn"))]
    fn raise(&mut self, i: usize, _: u32, _: Conv, args: &Args) -> Result<Ret> {
        self.run_import(i, args)?;
        let what = match self.seh.pending.take() {
            Some(r) => format!("exception {:#010x}", r.code),
            None => "an exception".to_string(),
        };
        Err(Error::Image(format!(
            "RaiseException: {what} with no emulator to run its handlers, raised from {}",
            self.chain()
        )))
    }

    /// The hard stop for a call to `addr`, which has no Rust side, in a
    /// build without the emulator: the error naming it (its `ffx.sym`
    /// name, or the overlay and offset) and the host entries it was called
    /// from, innermost first; the address is noted in [`Stats::unported`].
    #[cfg(not(feature = "dev-unicorn"))]
    fn unported(&mut self, addr: u32) -> Error {
        let import = self
            .shared
            .stubs
            .get(&addr)
            .and_then(|&i| self.shared.import_name(i))
            .map(|n| format!("{n}, an import"));
        let name = import
            .or_else(|| crate::library::describe(addr))
            .unwrap_or_else(|| match crate::report::symbols().containing(addr) {
                Some((a, n)) if a == addr => n.to_string(),
                Some((a, n)) => {
                    format!("no ffx.sym function starts here; after {n}+{:#x}", addr - a)
                }
                None => "not in ffx.sym".to_string(),
            });
        let what = format!(" ({name}) called from {}", self.chain());
        if !self.stats.unported.iter().any(|(a, _)| *a == addr) {
            self.stats.unported.push((addr, what.clone()));
        }
        Error::Unported { addr, what }
    }

    /// The host entries this thread is in, innermost first, by name
    /// (ports and traps by `ffx.sym`/the overlay, imports by `DLL!name`):
    /// the caller chain of an unported address.
    #[cfg(not(feature = "dev-unicorn"))]
    fn chain(&self) -> String {
        self.shared.spot_chain(&self.spot)
    }

    /// `words` as call arguments, in a buffer kept from an earlier call
    /// (a `to_vec` was an allocation and a release at every call).
    fn word_args(&mut self, words: &[u32]) -> Args {
        #[cfg(test)]
        if self.reference {
            return Args {
                stack: words.to_vec(),
                ..Args::default()
            };
        }
        let mut stack = self.spare_words.pop().unwrap_or_default();
        stack.clear();
        stack.extend_from_slice(words);
        Args {
            stack,
            ..Args::default()
        }
    }

    /// Keeps `args`' buffer for [`Exec::word_args`].
    fn keep_words(&mut self, args: Args) {
        if self.spare_words.len() < SPARE_WORDS {
            self.spare_words.push(args.stack);
        }
    }

    /// [`Exec::call`] for a cdecl function of word arguments, returning
    /// `eax`.
    ///
    /// # Errors
    /// As [`Exec::call`].
    pub fn call_cdecl(&mut self, addr: u32, words: &[u32]) -> Result<u32> {
        let args = self.word_args(words);
        let ret = self.call(addr, Conv::Cdecl, &args);
        self.keep_words(args);
        Ok(ret?.eax)
    }

    /// [`Exec::call`] for a stdcall function of word arguments, returning
    /// `eax`.
    ///
    /// # Errors
    /// As [`Exec::call`].
    pub fn call_stdcall(&mut self, addr: u32, words: &[u32]) -> Result<u32> {
        let args = self.word_args(words);
        let ret = self.call(addr, Conv::Stdcall, &args);
        self.keep_words(args);
        Ok(ret?.eax)
    }

    #[cfg(feature = "dev-unicorn")]
    fn call_unicorn(&mut self, addr: u32, conv: Conv, args: &Args) -> Result<Ret> {
        self.stats.unicorn_calls += 1;
        if let Some(p) = &self.profile
            && let Ok(mut p) = p.lock()
        {
            *p.entries.entry(addr).or_default() += 1;
        }
        let saved = self.save_regs()?;
        // below the current frame (a port runs between an original's call
        // and its return; its caller's words sit above esp)
        let esp = u32::try_from(self.uc.reg_read(RegisterX86::ESP)?).unwrap_or(0);
        let mut sp = (esp - 0x40) & !0xf;
        if sp < self.stack.0 + 0x1000 {
            return Err(Error::StackOverflow(addr));
        }
        let mut mem = self.mem();
        for &w in args.stack.iter().rev() {
            sp -= 4;
            ffx_bridge::Mem::write(&mut mem, sp, w);
        }
        sp -= 4;
        ffx_bridge::Mem::write(&mut mem, sp, self.sentinel);
        self.uc.reg_write(RegisterX86::ESP, u64::from(sp))?;
        if conv.register_args() >= 1 {
            self.uc.reg_write(RegisterX86::ECX, u64::from(args.ecx))?;
        }
        if conv.register_args() >= 2 {
            self.uc.reg_write(RegisterX86::EDX, u64::from(args.edx))?;
        }
        // the x87 stack is empty at a call
        let sw = self.uc.reg_read(RegisterX86::FPSW)?;
        self.uc.reg_write(RegisterX86::FPSW, sw & !0x3800)?;
        self.uc.reg_write(RegisterX86::FPTAG, 0xffff)?;
        // the esp the sentinel return leaves
        let pops = if conv.callee_pops() {
            4 * u32::try_from(args.stack.len()).unwrap_or(0)
        } else {
            0
        };
        let expect = sp + 4 + pops;
        self.seh.levels.push(expect);
        let run = self.run(addr, expect);
        self.seh.levels.pop();
        let ret = Ret {
            eax: self.reg(RegisterX86::EAX)?,
            edx: Some(self.reg(RegisterX86::EDX)?),
            st0: self.st0()?,
            sets_eax: true,
        };
        self.restore_regs(&saved)?;
        run?;
        Ok(ret)
    }

    /// Runs the game from its entry point (the CRT start-up, the static
    /// initialisers, `WinMain`) until it returns or stops; then ends every
    /// other thread.
    ///
    /// # Errors
    /// As [`Exec::call`].
    pub fn run_entry(&mut self) -> Result<Stop> {
        let entry = self.shared.image.entry;
        let r = match self.call(entry, Conv::Stdcall, &Args::default()) {
            Ok(_) => Ok(Stop::Returned),
            Err(Error::Stopped) => Ok(self.stopped.clone().unwrap_or(Stop::Returned)),
            Err(e) => Err(e),
        };
        // a frontend's requests are not served any more (`crate::requests`)
        self.shared.requests.close();
        if let Ok(stop) = &r {
            self.shared.stop_all(stop.clone());
        }
        r
    }

    /// `DllMain(base, reason, 0)` of every loaded DLL, in load order
    /// (`DLL_PROCESS_ATTACH` 1 on the main thread, `DLL_THREAD_ATTACH` 2 on
    /// a new one).
    ///
    /// # Errors
    /// As [`Exec::call`]; a `DllMain` returning FALSE stops the run.
    pub fn attach_dlls(&mut self, reason: u32) -> Result<()> {
        let dlls: Vec<(String, u32, u32)> = self
            .shared
            .dlls
            .iter()
            .map(|d| (d.name.clone(), d.base, d.entry))
            .collect();
        for (name, base, entry) in dlls {
            let ok = self.call_stdcall(entry, &[base, reason, 0])?;
            if ok == 0 && reason == 1 {
                self.end(Stop::Failed(
                    format!("{name}: DllMain returned FALSE"),
                    entry,
                ));
                return Err(Error::Stopped);
            }
        }
        Ok(())
    }

    /// Waits up to `limit` for the game threads to end (after the run
    /// stopped, they unwind within a slice).
    pub fn join_threads(&self, limit: Duration) {
        let until = Instant::now() + limit;
        while self.shared.running_threads() > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Emulates from `pc` until the sentinel returns with `esp` at
    /// `expect`, taking ports, imports and exceptions on the way.
    ///
    /// A sentinel return at an outer level's `esp` (a C++ catch continued
    /// in a frame older than a Rust port, [`seh`]) unwinds every Rust
    /// level to that one, which then returns as if its own call had.
    #[cfg(feature = "dev-unicorn")]
    fn run(&mut self, mut pc: u32, expect: u32) -> Result<()> {
        loop {
            if self.halted() {
                return Err(Error::Stopped);
            }
            self.sync_regions()?;
            self.uc.get_data_mut().event = None;
            if self.shared.overdue() {
                if !self.shared.sync.stopping() {
                    self.end(Stop::Budget(pc));
                }
                self.halted();
                return Err(Error::Stopped);
            }
            self.stats.starts += 1;
            self.resumed
                .store(self.shared.tick.load(Ordering::Relaxed), Ordering::Relaxed);
            let t = Instant::now();
            self.spot.emulating.store(true, Ordering::Release);
            let r = self.uc.emu_start(u64::from(pc), 0, 0, 0);
            self.spot.emulating.store(false, Ordering::Release);
            self.stats.emulated += t.elapsed();
            let event = self.uc.get_data_mut().event.take();
            match event {
                Some(Event::Int3(at)) if at == self.sentinel => {
                    let esp = self.reg(RegisterX86::ESP)?;
                    if self.outer_level(esp, expect) {
                        self.start_unwinding(esp)?;
                        return Err(Error::Stopped);
                    }
                    return Ok(());
                }
                Some(Event::Int3(at)) if at == self.sentinel + seh::STUB_RETURN => {
                    pc = self.handler_returned()?;
                }
                Some(Event::Int3(at)) => {
                    let next = if let Some(&(f, n, export)) = self.shared.x87_imports.get(&at) {
                        self.enter_x87_import(f, n, export)
                    } else if let Some(&i) = self.shared.stubs.get(&at) {
                        self.enter_import(i, at)
                    } else if let Some(&to) = self.shared.thunks.get(&at) {
                        // an import thunk: its jmp, the stack as it is
                        match (self.shared.x87_imports.get(&to), self.shared.stubs.get(&to)) {
                            (Some(&(f, n, export)), _) => self.enter_x87_import(f, n, export),
                            (None, Some(&i)) => self.enter_import(i, to),
                            (None, None) => Ok(to),
                        }
                    } else if self.shared.table.get(at).is_some() {
                        self.enter_port(at)
                    } else if let Some(t) = self.shared.trap(at) {
                        self.enter_trap(t, at)
                    } else {
                        // a stray int3: EXCEPTION_BREAKPOINT at it
                        self.uc.reg_write(RegisterX86::EIP, u64::from(at))?;
                        self.raise_fault(seh::BREAKPOINT, at, &[0])
                    };
                    pc = match next {
                        Ok(pc) => pc,
                        Err(Error::Stopped) if self.unwound_to(expect)? => return Ok(()),
                        Err(e) => return Err(e),
                    };
                }
                Some(Event::Interrupt(n, at)) => {
                    let code = match n {
                        0 => seh::DIVIDE_BY_ZERO,
                        6 => seh::ILLEGAL_INSTRUCTION,
                        _ => return Err(Error::Interrupt(n, at)),
                    };
                    pc = self.raise_fault(code, at, &[])?;
                }
                Some(Event::BadAccess(at, write)) => {
                    let eip = self.reg(RegisterX86::EIP)?;
                    let kind = if write {
                        1
                    } else if at == eip {
                        8
                    } else {
                        0
                    };
                    pc = self.raise_fault(seh::ACCESS_VIOLATION, eip, &[kind, at])?;
                }
                None => {
                    r?;
                    let eip = self.reg(RegisterX86::EIP)?;
                    if self.shared.overdue() || self.shared.sync.killed(self.id).is_some() {
                        // the watchdog stopped it (the run's end, or a
                        // TerminateThread): the loop's check ends it
                        pc = eip;
                        continue;
                    }
                    return Err(Error::Ended(eip));
                }
            }
        }
    }

    /// Without the emulator there is nothing to map: the ports reach the
    /// arena directly.
    #[cfg(not(feature = "dev-unicorn"))]
    #[allow(clippy::unnecessary_wraps, clippy::unused_self)] // the emulator's signature
    pub(crate) fn sync_regions(&mut self) -> Result<()> {
        Ok(())
    }

    /// Maps into this thread's emulator every arena region it hasn't seen
    /// (another thread's `VirtualAlloc`, stack or DLL).
    #[cfg(feature = "dev-unicorn")]
    pub(crate) fn sync_regions(&mut self) -> Result<()> {
        crate::library::sync_hooks(self)?;
        let g = self.shared.arena.generation();
        if g == self.generation {
            return Ok(());
        }
        let regions = self.shared.arena.regions();
        // regions released since (`VirtualFree`): their range may be
        // mapped again, at another size
        let gone: Vec<(u32, u32)> = self
            .mapped
            .iter()
            .filter(|&(&start, &size)| {
                regions
                    .binary_search_by_key(&start, |r| r.start)
                    .map_or(true, |i| regions[i].size != size)
            })
            .map(|(&start, &size)| (start, size))
            .collect();
        for (start, size) in gone {
            self.uc.mem_unmap(u64::from(start), u64::from(size))?;
            self.mapped.remove(&start);
        }
        for r in regions {
            if self.mapped.contains_key(&r.start) {
                continue;
            }
            // SAFETY: the region is committed host memory owned by the
            // arena, which outlives the emulator (the `Shared` this `Exec`
            // holds keeps the arena; the emulator is dropped first).
            unsafe {
                self.uc.mem_map_ptr(
                    u64::from(r.start),
                    u64::from(r.size),
                    Prot::ALL,
                    self.shared.arena.ptr(r.start).cast(),
                )?;
            }
            self.mapped.insert(r.start, r.size);
        }
        self.generation = g;
        Ok(())
    }

    /// The caller's arguments at an entry from Unicorn: `esp` at the
    /// return address.
    #[cfg(feature = "dev-unicorn")]
    fn entry_args(&mut self, words: usize) -> Result<Args> {
        let esp = self.reg(RegisterX86::ESP)?;
        let mem = self.mem();
        let stack = (0..u32::try_from(words).unwrap_or(0))
            .map(|i| ffx_bridge::Mem::read::<u32>(&mem, esp + 4 + 4 * i))
            .collect();
        Ok(Args {
            ecx: self.reg(RegisterX86::ECX)?,
            edx: self.reg(RegisterX86::EDX)?,
            stack,
            slots: esp + 4,
        })
    }

    /// Runs the port at `at` for Unicorn code that called it; returns where
    /// to resume (a return stub).
    #[cfg(feature = "dev-unicorn")]
    fn enter_port(&mut self, at: u32) -> Result<u32> {
        let entry = *self.shared.table.get(at).ok_or(Error::Interrupt(3, at))?;
        self.stats.ports.enter(at);
        let args = self.entry_args(entry.words)?;
        let saved = self.save_regs()?;
        self.spot.enter(spot::Kind::Port, at, args.slots - 4);
        let ret = self.run_port(entry, &args);
        self.spot.leave();
        self.restore_regs(&saved)?;
        if self.halted() {
            return Err(Error::Stopped);
        }
        let pops = if entry.conv.callee_pops() {
            entry.words
        } else {
            0
        };
        self.finish(ret, pops)
    }

    /// Runs a port: a routed one (`ffx-host-ports`) with this executor as
    /// the thread's `ffx_bridge::route` router, so its calls into the game
    /// and its memory come here. Frames it left on the game stack are
    /// released.
    ///
    /// A routed port can't see a stop: its calls into the game just return
    /// 0, and one that polls (a wait loop around a call) would spin
    /// forever. So once the thread is halted the router unwinds the port
    /// ([`Halted`]), which ends here; the caller then sees the stop as for
    /// any other call.
    fn run_port(&mut self, entry: Entry, args: &Args) -> Ret {
        let esp = self.reg(RegisterX86::ESP).ok();
        self.run_port_at(entry, args, esp, false)
    }

    /// [`Exec::run_port`] for a caller that has read `esp` already (the
    /// emulator's now, `None` when it could not be read).
    ///
    /// `in_router`: the thread's router is this executor already, with
    /// its view ([`Exec::call_in`]).
    fn run_port_at(&mut self, entry: Entry, args: &Args, esp: Option<u32>, in_router: bool) -> Ret {
        let watched = watched(entry.name);
        if watched {
            self.watch_note(entry.name, "enter");
        }
        let ret = self.run_port_inner(entry, args, esp, in_router);
        if watched {
            self.watch_note(entry.name, "leave");
        }
        ret
    }

    /// A `FFX_HOST_WATCH` note: the port, the thread, the clock's frame
    /// and the host time since the first note.
    fn watch_note(&self, name: &str, what: &str) {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        static NOTES: AtomicU32 = AtomicU32::new(0);
        if NOTES.fetch_add(1, Ordering::Relaxed) >= WATCH_NOTES {
            return;
        }
        let t = START.get_or_init(Instant::now).elapsed();
        crate::log::note(&format!(
            "watch {:.3} ms thread {:#x} frame {} {what} {name}",
            t.as_secs_f64() * 1000.0,
            self.id,
            self.shared.clock.frame()
        ));
    }

    fn run_port_inner(
        &mut self,
        entry: Entry,
        args: &Args,
        esp: Option<u32>,
        in_router: bool,
    ) -> Ret {
        #[cfg(test)]
        let in_router = in_router && !self.reference;
        let frames = self.frames.len();
        let ret = match entry.port {
            Port::Exec(f) => f(self, args),
            Port::Chain(i) => {
                let links = self.shared.table.chain_at(i).map_or(0, |c| c.links.len());
                Next {
                    chain: i,
                    left: links,
                }
                .call(self, args)
            }
            Port::Routed(f) => {
                // (the arena in place for the port's scalar reads and
                // writes; the rest still come through the router)
                // (not again when the call came through the router: the
                // thread's router and view are this executor's already)
                let router = (!in_router).then(|| {
                    let view = Some(self.shared.arena.view());
                    let me: &mut dyn ffx_bridge::route::Router = self;
                    // SAFETY: the executor outlives the guard, and while it
                    // is set the port reaches the executor only through it.
                    unsafe { ffx_bridge::route::enter_viewed(std::ptr::NonNull::from(me), view) }
                });
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(args)));
                drop(router);
                match r {
                    Ok(ret) => ret,
                    Err(p) => self.routed_unwound(entry.name, &*p, esp),
                }
            }
        };
        if self.frames.len() > frames {
            self.frames.truncate(frames);
            if let Some(esp) = esp {
                let _ = self.uc.reg_write(RegisterX86::ESP, u64::from(esp));
            }
        }
        ret
    }

    /// What a routed port that unwound leaves: `esp` back where the call
    /// found it (a shim that had its words on the game stack,
    /// `with_slots`, left it below them), and the stop when it panicked
    /// (the unwind of a halted thread, [`Halted`], is no panic).
    #[cold]
    #[inline(never)]
    fn routed_unwound(
        &mut self,
        name: &str,
        p: &(dyn std::any::Any + Send),
        esp: Option<u32>,
    ) -> Ret {
        if let Some(esp) = esp {
            let _ = self.uc.reg_write(RegisterX86::ESP, u64::from(esp));
        }
        if p.is::<Halted>() {
            return Ret::VOID;
        }
        let why = p
            .downcast_ref::<&str>()
            .map(ToString::to_string)
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let at = self.reg(RegisterX86::EIP).unwrap_or(0);
        self.end(Stop::Failed(format!("port {name} panicked: {why}"), at));
        Ret::VOID
    }

    /// [`Exec::run_port`] of a `ported!` port for a call from Rust
    /// (`args.slots` 0). A shim that reads its caller's argument slots (a
    /// varargs `printf` reads its `va_list` there) must find the words in
    /// the arena, as a caller in the game would have pushed them: such a
    /// shim (`ported!`'s `; slots`) asks for them itself
    /// ([`ffx_bridge::route::Router::with_slots`], which is
    /// [`Exec::on_game_stack`]), so the other ports, which can't see the
    /// game stack, run on the words as they are. Before, every port got
    /// them written there at every call.
    ///
    /// # Errors
    /// When the words don't fit the game stack (the shim did not run).
    fn run_port_from_rust(&mut self, entry: Entry, args: &Args) -> Result<Ret> {
        let esp = self.reg(RegisterX86::ESP).ok();
        self.run_port_from_rust_at(entry, args, esp, false)
    }

    /// [`Exec::run_port_from_rust`] with `esp` read already.
    fn run_port_from_rust_at(
        &mut self,
        entry: Entry,
        args: &Args,
        esp: Option<u32>,
        in_router: bool,
    ) -> Result<Ret> {
        #[cfg(test)]
        if self.reference {
            return self.on_game_stack(args, |e, a| e.run_port(entry, a));
        }
        let ret = self.run_port_at(entry, args, esp, in_router);
        self.slots_error.take().map_or(Ok(ret), Err)
    }

    /// Runs `run` with `args`' words on the game stack below the current
    /// frame, a return-address word under them, and `slots` pointing at
    /// them, as a call from the game would leave them; `esp` is restored
    /// after. For callees that read their words through `slots` when Rust
    /// calls them (a port's varargs, `wsprintfW`'s).
    pub(crate) fn on_game_stack<R>(
        &mut self,
        args: &Args,
        run: impl FnOnce(&mut Self, &Args) -> R,
    ) -> Result<R> {
        let esp = self.reg(RegisterX86::ESP)?;
        let words = u32::try_from(args.stack.len()).unwrap_or(u32::MAX);
        let top = (esp - 0x40) & !0xf;
        let Some(base) = top.checked_sub(4 * words) else {
            return Err(Error::StackOverflow(0));
        };
        if base < self.stack.0 + 0x1000 {
            return Err(Error::StackOverflow(base));
        }
        self.spot.count(spot::Count::OnStack, 1);
        self.spot.count(spot::Count::StackWords, u64::from(words));
        #[cfg(test)]
        if self.reference {
            return self.on_game_stack_reference(args, esp, base, run);
        }
        // one mapped check for all the words; a stack that isn't mapped
        // there gets them word by word, each bad access counted
        if !self.shared.arena.write_words(base, &args.stack) {
            let mut mem = self.mem();
            for (i, &w) in (0u32..).zip(&args.stack) {
                ffx_bridge::Mem::write(&mut mem, base + 4 * i, w);
            }
        }
        // the return address's word, as for a call from the game
        ffx_bridge::Mem::write(&mut self.mem(), base - 4, self.sentinel);
        self.uc.reg_write(RegisterX86::ESP, u64::from(base - 4))?;
        // the arguments with `slots`, their words in a kept buffer (a
        // clone here was an allocation and a release at every call)
        let mut stack = self.spare_words.pop().unwrap_or_default();
        stack.clear();
        stack.extend_from_slice(&args.stack);
        let on_stack = Args {
            ecx: args.ecx,
            edx: args.edx,
            stack,
            slots: base,
        };
        let ret = run(self, &on_stack);
        if self.spare_words.len() < SPARE_WORDS {
            self.spare_words.push(on_stack.stack);
        }
        self.uc.reg_write(RegisterX86::ESP, u64::from(esp))?;
        Ok(ret)
    }

    /// [`Exec::on_game_stack`]'s writes and call as they were before the
    /// fast path: each word its own checked write, the arguments cloned.
    #[cfg(test)]
    fn on_game_stack_reference<R>(
        &mut self,
        args: &Args,
        esp: u32,
        base: u32,
        run: impl FnOnce(&mut Self, &Args) -> R,
    ) -> Result<R> {
        let mut mem = self.mem();
        for (i, &w) in (0u32..).zip(&args.stack) {
            ffx_bridge::Mem::write(&mut mem, base + 4 * i, w);
        }
        // the return address's word, as for a call from the game
        ffx_bridge::Mem::write(&mut mem, base - 4, self.sentinel);
        self.uc.reg_write(RegisterX86::ESP, u64::from(base - 4))?;
        let mut on_stack = args.clone();
        on_stack.slots = base;
        let ret = run(self, &on_stack);
        self.uc.reg_write(RegisterX86::ESP, u64::from(esp))?;
        Ok(ret)
    }

    /// Pops `ST0` off Unicorn's x87 stack (what the caller's `fstp` does
    /// with a float result).
    #[cfg(feature = "dev-unicorn")]
    pub(crate) fn pop_st0(&mut self) -> Result<()> {
        let sw = self.uc.reg_read(RegisterX86::FPSW)?;
        let top = (sw >> 11) & 7;
        let tag = self.uc.reg_read(RegisterX86::FPTAG)?;
        self.uc
            .reg_write(RegisterX86::FPTAG, tag | (3 << (2 * top)))?;
        let sw = (sw & !0x3800) | (((top + 1) & 7) << 11);
        self.uc.reg_write(RegisterX86::FPSW, sw)?;
        Ok(())
    }

    /// Runs trap `t` for Unicorn code that called it.
    #[cfg(feature = "dev-unicorn")]
    fn enter_trap(&mut self, t: Trap, at: u32) -> Result<u32> {
        let args = self.entry_args(t.words)?;
        let saved = self.save_regs()?;
        self.trap_exit = None;
        self.spot.enter(spot::Kind::Trap, at, args.slots - 4);
        let ret = (t.run)(self, t.tag, &args);
        self.spot.leave();
        let exit = self.trap_exit.take();
        self.restore_regs(&saved)?;
        if self.halted() {
            return Err(Error::Stopped);
        }
        let pops = match exit {
            Some(TrapExit {
                jump: Some(target), ..
            }) => {
                // `jmp target` with the caller's stack as at the entry
                self.finish(ret, 0)?;
                return Ok(target);
            }
            Some(x) => (x.pops / 4) as usize,
            None if t.conv.callee_pops() => t.words,
            None => 0,
        };
        self.finish(ret, pops)
    }

    /// Counts the basic blocks this thread's emulator starts at the
    /// addresses `counts` holds, inside `begin..end` (an overlay's code:
    /// its entries that run in Unicorn, [`crate::library`]).
    #[cfg(feature = "dev-unicorn")]
    pub(crate) fn add_entry_counter(
        &mut self,
        begin: u32,
        end: u32,
        counts: Arc<HashMap<u32, AtomicU64>>,
    ) -> Result<()> {
        self.uc
            .add_block_hook(u64::from(begin), u64::from(end) - 1, move |_, addr, _| {
                #[allow(clippy::cast_possible_truncation)] // a 32-bit address
                if let Some(c) = counts.get(&(addr as u32)) {
                    c.fetch_add(1, Ordering::Relaxed);
                }
            })?;
        Ok(())
    }

    /// Whether `addr` is an import's stub (its Rust side or DLL runs).
    #[cfg(feature = "dev-unicorn")]
    pub(crate) fn is_import_stub(&self, addr: u32) -> bool {
        self.shared.stubs.contains_key(&addr)
    }

    /// `esp` of the emulator now.
    pub(crate) fn esp(&self) -> Result<u32> {
        self.reg(RegisterX86::ESP)
    }

    /// Sets the emulator's `esp`.
    pub(crate) fn set_esp(&mut self, esp: u32) -> Result<()> {
        self.uc.reg_write(RegisterX86::ESP, u64::from(esp))?;
        Ok(())
    }

    /// The bottom of this thread's stack (a frame must stay above it, with
    /// a page to spare).
    pub(crate) fn stack_floor(&self) -> u32 {
        self.stack.0 + 0x1000
    }

    /// Sets the low 64 bits of `xmm0` (an overlay port's SSE result).
    pub(crate) fn set_xmm0(&mut self, low: u64) -> Result<()> {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&low.to_le_bytes());
        self.uc.reg_write_long(RegisterX86::XMM0, &b)?;
        Ok(())
    }

    /// The Rust side of the SSE maths function at `addr` (an IAT slot's
    /// value or a thunk to one) for `x`, if it has one and covers `x`.
    fn sse_rust(&mut self, addr: u32, x: f64) -> Option<f64> {
        let target = self.shared.thunk(addr).unwrap_or(addr);
        let f = *self.shared.sse_imports.get(&target)?;
        let v = f(self, x)?;
        self.stats.leaf_calls += 1;
        Some(v)
    }

    /// Calls `addr` (a two-operand SSE maths function: `pow`, `xmm0` and
    /// `xmm1` in, `xmm0` out): its Rust side, else (with the emulator) the
    /// DLL's code, else the thread stops there; NaN when it fails.
    pub fn call_sse2(&mut self, addr: u32, x: f64, y: f64) -> f64 {
        let target = self.shared.thunk(addr).unwrap_or(addr);
        if let Some(&f) = self.shared.sse2_imports.get(&target)
            && let Some(v) = f(self, x, y)
        {
            self.stats.leaf_calls += 1;
            return v;
        }
        #[cfg(feature = "dev-unicorn")]
        {
            self.call_sse2_emulated(addr, x, y)
        }
        #[cfg(not(feature = "dev-unicorn"))]
        {
            self.stop_unported(addr);
            f64::NAN
        }
    }

    /// [`Exec::call_sse2`] in Unicorn only (the DLL's own code, for the
    /// parity tests).
    #[cfg(feature = "dev-unicorn")]
    pub fn call_sse2_emulated(&mut self, addr: u32, x: f64, y: f64) -> f64 {
        use ffx_bridge::Mem as _;
        if self.x87_depth >= X87_LEVELS {
            return f64::NAN;
        }
        // movsd xmm0, [cell]; movsd xmm1, [cell + 8]; mov eax, addr;
        // call eax; movsd [cell], xmm0; ret
        let at = self.sentinel + X87_STUBS + X87_STUB * self.x87_depth;
        let cell = at + 0x40;
        let mut mem = self.mem_owned();
        mem.write(cell, x);
        mem.write(cell + 8, y);
        let mut code = vec![0xf2, 0x0f, 0x10, 0x05];
        code.extend_from_slice(&cell.to_le_bytes());
        code.extend_from_slice(&[0xf2, 0x0f, 0x10, 0x0d]);
        code.extend_from_slice(&(cell + 8).to_le_bytes());
        code.push(0xb8);
        code.extend_from_slice(&addr.to_le_bytes());
        code.extend_from_slice(&[0xff, 0xd0, 0xf2, 0x0f, 0x11, 0x05]);
        code.extend_from_slice(&cell.to_le_bytes());
        code.push(0xc3);
        self.write_code(at, &code);
        self.x87_depth += 1;
        let r = Exec::call(self, at, Conv::Cdecl, &Args::default());
        self.x87_depth -= 1;
        if r.is_err() {
            return f64::NAN;
        }
        mem.read::<f64>(cell)
    }

    /// [`Exec::call_sse`] without the emulator: the Rust side
    /// (`crate::crt_math`), or (a case it doesn't cover, a function without
    /// one) the thread stops there, naming the import; NaN.
    #[cfg(not(feature = "dev-unicorn"))]
    pub fn call_sse(&mut self, addr: u32, x: f64) -> f64 {
        if let Some(v) = self.sse_rust(addr, x) {
            return v;
        }
        self.stop_unported(addr);
        f64::NAN
    }

    /// Calls `addr` (an SSE maths function: `MSVCR110`'s
    /// `_libm_sse2_*_precise`, `xmm0` in and out) with `x` in `xmm0`;
    /// its `xmm0` result. NaN when the call fails or nests too deep.
    #[cfg(feature = "dev-unicorn")]
    pub fn call_sse(&mut self, addr: u32, x: f64) -> f64 {
        if let Some(v) = self.sse_rust(addr, x) {
            return v;
        }
        self.call_sse_emulated(addr, x)
    }

    /// [`Exec::call_sse`] in Unicorn only (the DLL's own code, for the
    /// parity tests).
    #[cfg(feature = "dev-unicorn")]
    pub fn call_sse_emulated(&mut self, addr: u32, x: f64) -> f64 {
        use ffx_bridge::Mem as _;
        if self.x87_depth >= X87_LEVELS {
            return f64::NAN;
        }
        // movsd xmm0, [cell]; mov eax, addr; call eax; movsd [cell], xmm0; ret
        let at = self.sentinel + X87_STUBS + X87_STUB * self.x87_depth;
        let cell = at + 0x40;
        let mut mem = self.mem_owned();
        mem.write(cell, x);
        let mut code = vec![0xf2, 0x0f, 0x10, 0x05];
        code.extend_from_slice(&cell.to_le_bytes());
        code.push(0xb8);
        code.extend_from_slice(&addr.to_le_bytes());
        code.extend_from_slice(&[0xff, 0xd0, 0xf2, 0x0f, 0x11, 0x05]);
        code.extend_from_slice(&cell.to_le_bytes());
        code.push(0xc3);
        self.write_code(at, &code);
        self.x87_depth += 1;
        let r = Exec::call(self, at, Conv::Cdecl, &Args::default());
        self.x87_depth -= 1;
        if r.is_err() {
            return f64::NAN;
        }
        mem.read::<f64>(cell)
    }

    /// Runs an x87 intrinsic (`_CIcos`, ...) for Unicorn code that called
    /// it, its `n` operands on the x87 stack (the last in `ST0`): the Rust
    /// side replaces them with the result, or the DLL's export runs (a
    /// jump: the stack and the x87 registers as the caller left them) for
    /// the arguments the Rust side hands on, and for a result a double
    /// can't carry (the float cell's `fld qword` would round it).
    #[cfg(feature = "dev-unicorn")]
    fn enter_x87_import(
        &mut self,
        f: crate::crt_math::X87Fn,
        n: usize,
        export: Option<u32>,
    ) -> Result<u32> {
        let mut st = Vec::with_capacity(n);
        for i in (0..n).rev() {
            st.push(self.st_n(i)?);
        }
        let st: Option<Vec<f64>> = st.into_iter().collect();
        let r = st
            .and_then(|st| f(self, &st))
            .filter(|&r| crate::crt_math::is_double(r));
        if let Some(r) = r {
            let v = crate::crt_math::ext_to_f64(r);
            self.stats.leaf_calls += 1;
            for _ in 0..n {
                self.pop_st0()?;
            }
            return self.finish(
                Ret {
                    st0: Some(v),
                    ..Ret::VOID
                },
                0,
            );
        }
        export.ok_or_else(|| {
            Error::UnstubbedImport(
                "an x87 intrinsic the Rust side hands on, without its DLL".into(),
            )
        })
    }

    /// The emulator's `MXCSR`.
    pub(crate) fn mxcsr(&self) -> u32 {
        self.reg(RegisterX86::MXCSR).unwrap_or(0x1f80)
    }

    /// The emulator's x87 control word.
    pub(crate) fn fpu_control(&self) -> u32 {
        self.reg(RegisterX86::FPCW).unwrap_or(0x027f)
    }

    /// Runs import `i` (its stub at `stub`) for Unicorn code that called
    /// it.
    #[cfg(feature = "dev-unicorn")]
    fn enter_import(&mut self, i: usize, stub: u32) -> Result<u32> {
        let words = self.shared.imports.bound(i).map_or(0, |b| b.words);
        let args = self.entry_args(words)?;
        let saved = self.save_regs()?;
        self.spot.enter(
            spot::Kind::Import,
            u32::try_from(i).unwrap_or(u32::MAX),
            args.slots - 4,
        );
        let ret = self.run_import(i, &args);
        self.spot.leave();
        self.restore_regs(&saved)?;
        let ret = ret?;
        if self.seh.pending.is_some() {
            // RaiseException: the dispatch goes on from here
            return self.raise_pending(stub);
        }
        let pops = match self.shared.imports.bound(i) {
            Some(b) if b.conv.callee_pops() => b.words,
            _ => 0,
        };
        self.finish(ret, pops)
    }

    fn run_import(&mut self, i: usize, args: &Args) -> Result<Ret> {
        // (no clone of the binding, no name and no hash lookup per call:
        // the C runtime's memcpy alone is called millions of times;
        // m5-perf1)
        #[cfg(test)]
        if self.reference {
            return self.run_import_reference(i, args);
        }
        let Some(fast) = self.shared.import_fast.get(i) else {
            return Err(Error::Interrupt(3, 0));
        };
        let (run, count) = (fast.run, fast.count);
        self.stats.imports.hit(count);
        if crate::import_prof::on() {
            let bytes = if fast.mem {
                args.stack.get(2).copied().unwrap_or(0)
            } else {
                0
            };
            crate::import_prof::hit(count, bytes);
        }
        if self.shared.any_stop_at.load(Ordering::Acquire)
            && let Some(b) = self.shared.imports.bound(i)
            && self
                .shared
                .stop_at
                .read()
                .is_ok_and(|s| s.contains(&b.name))
        {
            let name = b.name.clone();
            self.end(Stop::Milestone(name));
            return Err(Error::Stopped);
        }
        self.run_bound(i, run, args)
    }

    /// [`Exec::run_import`] as it was before the call path's tables: the
    /// binding from the hash map, the count by name.
    #[cfg(test)]
    fn run_import_reference(&mut self, i: usize, args: &Args) -> Result<Ret> {
        let Some(b) = self.shared.imports.bound(i) else {
            return Err(Error::Interrupt(3, 0));
        };
        let run = b.run;
        self.stats.imports.add(&b.name, 1);
        if self.shared.any_stop_at.load(Ordering::Acquire)
            && self
                .shared
                .stop_at
                .read()
                .is_ok_and(|s| s.contains(&b.name))
        {
            let name = b.name.clone();
            self.end(Stop::Milestone(name));
            return Err(Error::Stopped);
        }
        self.run_bound(i, run, args)
    }

    /// Runs import `i`'s Rust side `run` (`None`: it has none).
    fn run_bound(&mut self, i: usize, run: Option<ImportFn>, args: &Args) -> Result<Ret> {
        match run {
            Some(f) => {
                let ret = f(self, args);
                if self.halted() {
                    return Err(Error::Stopped);
                }
                Ok(ret)
            }
            None => {
                let Some(b) = self.shared.imports.bound(i).cloned() else {
                    return Err(Error::Interrupt(3, 0));
                };
                let shown = match &b.from {
                    Some(d) => format!("{} (from {d})", b.name),
                    None => b.name.clone(),
                };
                if !self.stats.missing_imports.contains(&shown) {
                    self.stats.missing_imports.push(shown.clone());
                }
                // lenient: a C runtime function (cdecl, so nothing to pop)
                // returns 0 and the run goes on, to see further
                let cdecl = b.name.starts_with("MSVCR110.dll!")
                    && !b.name.contains('?')
                    && !b.name.contains("_CI");
                if self.shared.lenient.load(Ordering::Relaxed) && cdecl {
                    return Ok(Ret::eax(0));
                }
                let caller = if args.slots == 0 {
                    0
                } else {
                    self.mem().read::<u32>(args.slots - 4)
                };
                Err(Error::UnstubbedImport(format!(
                    "{shown} (called from {caller:#010x})"
                )))
            }
        }
    }

    /// Applies a port's or import's result and returns the stub that pops
    /// `pops` words (and loads `ST0` for a float).
    #[cfg(feature = "dev-unicorn")]
    fn finish(&mut self, ret: Ret, pops: usize) -> Result<u32> {
        if ret.sets_eax {
            self.uc.reg_write(RegisterX86::EAX, u64::from(ret.eax))?;
        }
        if let Some(edx) = ret.edx {
            self.uc.reg_write(RegisterX86::EDX, u64::from(edx))?;
        }
        let n = u32::try_from(pops).unwrap_or(u32::MAX).min(MAX_RET_WORDS);
        Ok(match ret.st0 {
            Some(v) => {
                let mut mem = self.mem();
                ffx_bridge::Mem::write(&mut mem, self.float_cell, v);
                self.ret_float_stubs + 12 * n
            }
            None => self.ret_stubs + 4 * n,
        })
    }

    pub(crate) fn reg(&self, r: RegisterX86) -> Result<u32> {
        #[allow(clippy::cast_possible_truncation)] // 32-bit registers
        Ok(self.uc.reg_read(r)? as u32)
    }

    #[cfg(feature = "dev-unicorn")]
    fn save_regs(&self) -> Result<[u64; 8]> {
        let mut out = [0; 8];
        for (o, r) in out.iter_mut().zip(SAVED_REGS) {
            *o = self.uc.reg_read(r)?;
        }
        Ok(out)
    }

    #[cfg(feature = "dev-unicorn")]
    fn restore_regs(&mut self, saved: &[u64; 8]) -> Result<()> {
        for (&v, r) in saved.iter().zip(SAVED_REGS) {
            self.uc.reg_write(r, v)?;
        }
        Ok(())
    }

    /// `ST(i)` as a double, if that register holds one exactly.
    #[cfg(feature = "dev-unicorn")]
    pub(crate) fn st_n(&self, i: usize) -> Result<Option<f64>> {
        const ST: [RegisterX86; 8] = [
            RegisterX86::ST0,
            RegisterX86::ST1,
            RegisterX86::ST2,
            RegisterX86::ST3,
            RegisterX86::ST4,
            RegisterX86::ST5,
            RegisterX86::ST6,
            RegisterX86::ST7,
        ];
        let tag = self.uc.reg_read(RegisterX86::FPTAG)?;
        let sw = self.uc.reg_read(RegisterX86::FPSW)?;
        let phys = (((sw >> 11) & 7) + (i as u64 & 7)) & 7;
        if (tag >> (2 * phys)) & 3 == 3 {
            return Ok(None);
        }
        let raw = self.uc.reg_read_long(ST[i & 7])?;
        let b: [u8; 10] = raw[..10].try_into().unwrap_or([0; 10]);
        // only a value a double holds exactly (NaN payloads included):
        // the Rust sides take doubles
        let x = ffx_fpu::x87::Ext::from_bytes(&b);
        Ok(crate::crt_math::is_double(x).then(|| crate::crt_math::ext_to_f64(x)))
    }

    /// `ST0` as a double, if the x87 stack holds anything.
    #[cfg(feature = "dev-unicorn")]
    pub(crate) fn st0(&self) -> Result<Option<f64>> {
        let tag = self.uc.reg_read(RegisterX86::FPTAG)?;
        let sw = self.uc.reg_read(RegisterX86::FPSW)?;
        let top = (sw >> 11) & 7;
        if (tag >> (2 * top)) & 3 == 3 {
            return Ok(None);
        }
        let raw = self.uc.reg_read_long(RegisterX86::ST0)?;
        Ok(Some(f80_to_f64(&raw[..10])))
    }

    /// The sentinel, the `ret n` and `fld; ret n` stubs (this thread's own:
    /// the float cell is per thread).
    fn write_stubs(&mut self, at: u32) {
        let arena = Arc::clone(&self.shared.arena);
        arena.fill(at, &[INT3]);
        for n in 0..=MAX_RET_WORDS {
            let mut code = [0x90u8; 4];
            if n == 0 {
                code[0] = 0xc3;
            } else {
                code[0] = 0xc2;
                #[allow(clippy::cast_possible_truncation)] // at most 256
                code[1..3].copy_from_slice(&((4 * n) as u16).to_le_bytes());
            }
            arena.fill(self.ret_stubs + 4 * n, &code);
            // fld qword ptr [cell]; ret n
            let mut f = [0x90u8; 12];
            f[0] = 0xdd;
            f[1] = 0x05;
            f[2..6].copy_from_slice(&self.float_cell.to_le_bytes());
            f[6..10].copy_from_slice(&code);
            arena.fill(self.ret_float_stubs + 12 * n, &f);
        }
        self.write_seh_stubs();
    }

    /// The thread's TEB at `at + PAGE` (fs), a GDT at `at`, an empty PEB
    /// at `at + 2 * PAGE`: what MSVC's start-up code and SEH frames read
    /// (`fs:[0]`, the stack limits, `fs:[0x18]`, `fs:[0x30]`), and the TLS
    /// slots at `TEB + 0xe10`.
    fn thread_block(&mut self, at: u32) -> Result<()> {
        let teb = at + PAGE;
        let peb = at + 2 * PAGE;
        let mut mem = self.mem_owned();
        let w = |m: &mut ArenaMem, a: u32, v: u32| ffx_bridge::Mem::write(m, a, v);
        w(&mut mem, teb, u32::MAX);
        w(&mut mem, teb + 4, self.stack.1);
        w(&mut mem, teb + 8, self.stack.0);
        w(&mut mem, teb + 0x18, teb);
        w(&mut mem, teb + 0x20, 0x1000); // ClientId: process
        w(&mut mem, teb + 0x24, self.id);
        w(&mut mem, teb + 0x30, peb);
        let descriptor = |base: u64, limit: u64, access: u64, flags: u64| -> u64 {
            (limit & 0xffff)
                | ((base & 0xff_ffff) << 16)
                | (access << 40)
                | (((limit >> 16) & 0xf) << 48)
                | (flags << 52)
                | ((base >> 24) << 56)
        };
        let table = [
            0,
            descriptor(u64::from(teb), 0xfff, 0xf3, 0x4),
            descriptor(0, 0xf_ffff, 0x9b, 0xc),
            descriptor(0, 0xf_ffff, 0x93, 0xc),
        ];
        for (i, d) in (0u32..).zip(table) {
            ffx_bridge::Mem::write(&mut mem, at + 8 * i, d);
        }
        let mut gdtr = [0u8; 24];
        gdtr[8..16].copy_from_slice(&u64::from(at).to_le_bytes());
        gdtr[16..20].copy_from_slice(&0x1fu32.to_le_bytes());
        self.uc.reg_write_long(RegisterX86::GDTR, &gdtr)?;
        let cr0 = self.uc.reg_read(RegisterX86::CR0)?;
        self.uc.reg_write(RegisterX86::CR0, cr0 | 1)?;
        let cr4 = self.uc.reg_read(RegisterX86::CR4)?;
        self.uc.reg_write(RegisterX86::CR4, cr4 | 0x600)?;
        self.uc.reg_write(RegisterX86::MXCSR, 0x1f80)?;
        self.uc.reg_write(RegisterX86::CS, 0x10)?;
        for seg in [RegisterX86::SS, RegisterX86::DS, RegisterX86::ES] {
            self.uc.reg_write(seg, 0x18)?;
        }
        self.uc.reg_write(RegisterX86::FS, 0x0b)?;
        Ok(())
    }

    #[cfg(feature = "dev-unicorn")]
    fn add_hooks(&mut self) -> Result<()> {
        let x87 = Arc::clone(&self.shared.x87);
        self.uc.add_intr_hook(move |uc, intno| {
            #[allow(clippy::cast_possible_truncation)] // 32-bit eip
            let eip = uc.reg_read(RegisterX86::EIP).unwrap_or(0) as u32;
            // an x87 instruction `ffx_fpu` computes: done here, the
            // emulator goes on after it
            if intno == 3
                && let Some(&op) = x87.get(&eip.wrapping_sub(1))
                && ffx_fpu::unicorn::step(uc, u64::from(eip) - 1, op).is_ok()
            {
                uc.get_data_mut().x87 += 1;
                return;
            }
            let ev = if intno == 3 {
                Event::Int3(eip.wrapping_sub(1))
            } else {
                Event::Interrupt(intno, eip)
            };
            uc.get_data_mut().event = Some(ev);
            let _ = uc.emu_stop();
        })?;
        self.uc.add_mem_hook(
            HookType::MEM_INVALID,
            0,
            u64::MAX,
            |uc, kind: MemType, addr, _, _| {
                let write = matches!(kind, MemType::WRITE_UNMAPPED | MemType::WRITE_PROT);
                #[allow(clippy::cast_possible_truncation)] // 32-bit address
                let ev = Event::BadAccess(addr as u32, write);
                uc.get_data_mut().event = Some(ev);
                false
            },
        )?;
        for &(at, op) in &self.shared.x87_watch {
            let at = u64::from(at);
            self.uc.add_code_hook(at, at, move |uc, addr, _| {
                if ffx_fpu::unicorn::step(uc, addr, op).is_ok() {
                    uc.get_data_mut().x87 += 1;
                }
            })?;
        }
        Ok(())
    }

    /// x87 instructions computed by `ffx_fpu` on this thread so far.
    #[must_use]
    pub fn x87_steps(&self) -> u64 {
        self.uc.get_data().x87
    }

    /// Maps a region the game asked for at run time (`VirtualAlloc`) into
    /// the arena; every thread's emulator maps it before it next runs.
    ///
    /// # Errors
    /// When the arena or Unicorn refuse it.
    pub fn map_region(&mut self, size: u32, name: &str) -> Result<u32> {
        let at = self.shared.arena.map_anywhere(REGION_HINT, size, name)?;
        self.sync_regions()?;
        Ok(at)
    }

    /// A heap block holding `code`, runnable by Unicorn (tests and
    /// trampolines).
    ///
    /// # Errors
    /// When the heap is full.
    pub fn alloc_code(&mut self, code: &[u8]) -> Result<u32> {
        let len = u32::try_from(code.len()).unwrap_or(u32::MAX);
        let at = self.alloc(len);
        if at == 0 {
            return Err(Error::Map(0, len, "heap full".into()));
        }
        self.write_code(at, code);
        Ok(at)
    }

    /// Writes `code` at `at` and drops Unicorn's translations of it.
    pub fn write_code(&mut self, at: u32, code: &[u8]) {
        let mut mem = self.mem();
        mem.write_bytes(at, code);
        #[cfg(feature = "dev-unicorn")]
        {
            let end = u64::from(at) + code.len() as u64;
            let _ = self.uc.ctl_remove_cache(u64::from(at), end);
        }
    }

    /// The import table (for the report).
    #[must_use]
    pub fn imports(&self) -> &Imports {
        &self.shared.imports
    }

    /// Runs an import's Rust side directly (tests).
    ///
    /// # Errors
    /// As [`Exec::call`].
    pub fn call_import(&mut self, f: ImportFn, args: &Args) -> Result<Ret> {
        Ok(f(self, args))
    }

    /// Starts game thread `entry(param)` on its own host thread
    /// (`CreateThread`, `_beginthreadex` through the DLL, the thread
    /// pool); with `suspended` it waits for [`Exec::resume_thread`].
    /// Returns the handle and the id.
    pub fn spawn_thread(
        &mut self,
        entry: u32,
        param: u32,
        suspended: bool,
        via: &'static str,
    ) -> (u32, u32) {
        let shared = Arc::clone(&self.shared);
        let handle = shared.handle();
        let id = shared.thread_ids.fetch_add(4, Ordering::Relaxed) + 4;
        shared.sync.insert(
            handle,
            crate::sync::Obj::Thread {
                id,
                code: crate::sync::STILL_ACTIVE,
                done: false,
            },
        );
        if let Ok(mut t) = shared.threads.lock() {
            t.push(ThreadInfo {
                id,
                handle,
                entry,
                param,
                via,
                started: false,
                outcome: None,
                at: shared.started.elapsed(),
                stats: None,
                trace: Vec::new(),
            });
        }
        if !suspended {
            start_thread(&shared, handle);
        }
        (handle, id)
    }

    /// `ResumeThread`: starts a thread created suspended; the previous
    /// suspend count (1 if it was waiting, else 0).
    pub fn resume_thread(&mut self, handle: u32) -> u32 {
        let waiting = self
            .shared
            .threads
            .lock()
            .is_ok_and(|t| waits_for_resume(&t, handle));
        if waiting {
            start_thread(&self.shared, handle);
            1
        } else {
            0
        }
    }

    /// The thread pool's `SubmitThreadpoolWork(work)`: runs the work's
    /// callback `(instance, context, work)` on a thread of its own, whose
    /// routine is a trap (no emulator to run a trampoline).
    #[cfg(not(feature = "dev-unicorn"))]
    pub fn submit_work(&mut self, work: u32) {
        let known = self
            .shared
            .pool_work
            .lock()
            .is_ok_and(|w| w.contains_key(&work));
        if known && let Ok(at) = self.alloc_code(&[INT3]) {
            self.shared.add_trap(
                at,
                Trap {
                    run: pool_work_trap,
                    tag: work,
                    conv: Conv::Stdcall,
                    words: 1,
                },
            );
            self.spawn_thread(at, 0, false, "SubmitThreadpoolWork");
        }
    }

    /// The thread pool's `SubmitThreadpoolWork(work)`: runs the work's
    /// callback `(instance, context, work)` on a thread of its own.
    #[cfg(feature = "dev-unicorn")]
    pub fn submit_work(&mut self, work: u32) {
        let item = self
            .shared
            .pool_work
            .lock()
            .ok()
            .and_then(|w| w.get(&work).copied());
        if let Some((callback, context)) = item {
            // a trampoline: callback(0, context, work); ret 4
            let code = pool_trampoline(callback, context, work);
            if let Ok(at) = self.alloc_code(&code) {
                self.spawn_thread(at, 0, false, "SubmitThreadpoolWork");
            }
        }
    }
}

/// A thread-pool work item's thread routine without the emulator (`tag`
/// the work): its callback `(0, context, work)`, then 0.
#[cfg(not(feature = "dev-unicorn"))]
fn pool_work_trap(e: &mut Exec, work: u32, _: &Args) -> Ret {
    let item = e
        .shared
        .pool_work
        .lock()
        .ok()
        .and_then(|w| w.get(&work).copied());
    if let Some((callback, context)) = item {
        let _ = e.call_stdcall(callback, &[0, context, work]);
    }
    Ret::eax(0)
}

/// `push work; push context; push 0; call callback; ret 4`: a thread
/// routine (stdcall, one parameter) that runs a thread-pool callback.
#[cfg(feature = "dev-unicorn")]
fn pool_trampoline(callback: u32, context: u32, work: u32) -> Vec<u8> {
    let mut c = Vec::new();
    for v in [work, context, 0] {
        c.push(0x68);
        c.extend_from_slice(&v.to_le_bytes());
    }
    // mov eax, callback; call eax; ret 4
    c.push(0xb8);
    c.extend_from_slice(&callback.to_le_bytes());
    c.extend_from_slice(&[0xff, 0xd0, 0xc2, 0x04, 0x00]);
    c
}

/// Runs the thread behind `handle` on a new host thread.
fn start_thread(shared: &Arc<Shared>, handle: u32) {
    let Some((id, entry, param)) = shared.threads.lock().ok().and_then(|mut t| {
        let i = t.iter_mut().find(|i| i.handle == handle)?;
        i.started = true;
        i.at = shared.started.elapsed();
        Some((i.id, i.entry, i.param))
    }) else {
        return;
    };
    let shared2 = Arc::clone(shared);
    shared.running.fetch_add(1, Ordering::AcqRel);
    let spawned = std::thread::Builder::new()
        .name(format!("game thread {id:#x}"))
        .stack_size(64 << 20)
        .spawn(move || thread_main(&shared2, handle, id, entry, param));
    if spawned.is_err() {
        shared.running.fetch_sub(1, Ordering::AcqRel);
        finish_thread(shared, handle, "host thread refused".into(), None);
        shared.sync.thread_done(handle, 0);
    }
}

fn thread_main(shared: &Arc<Shared>, handle: u32, id: u32, entry: u32, param: u32) {
    crate::sample::thread_started(id);
    crate::perf::thread_started(id);
    let mut ex = match Exec::on_thread(Arc::clone(shared), id, THREAD_STACK_SIZE) {
        Ok(e) => e,
        Err(e) => {
            finish_thread(shared, handle, format!("no executor: {e}"), None);
            shared.sync.thread_done(handle, 0);
            shared.running.fetch_sub(1, Ordering::AcqRel);
            return;
        }
    };
    let _ = ex.attach_dlls(2);
    let r = ex.call_stdcall(entry, &[param]);
    let (code, outcome) = match (r, ex.stopped()) {
        (Ok(code), _) => (code, format!("returned {code:#x}")),
        (Err(_), Some(Stop::ThreadExit(code))) => (*code, format!("ExitThread({code:#x})")),
        (Err(_), Some(s)) => (0, s.to_string()),
        (Err(e), None) => (0, e.to_string()),
    };
    if let Some(t) = crate::sample::thread_cpu() {
        let name = shared.port_name(entry).unwrap_or("?");
        eprintln!(
            "sample: thread {id:#x} ({name}) used {:.2} s of CPU",
            t.as_secs_f64()
        );
    }
    ex.stats.instructions = ex.instructions();
    ex.stats.x87 = ex.x87_steps();
    ex.stats.exceptions = ex.exceptions_raised();
    let stats = ex.stats.clone();
    let trace = std::mem::take(&mut ex.trace);
    drop(ex);
    // the record first: a waiter on the handle reads it as soon as the
    // handle is signalled
    if let Ok(mut t) = shared.threads.lock()
        && let Some(i) = t.iter_mut().find(|i| i.handle == handle)
    {
        i.trace = trace;
    }
    finish_thread(shared, handle, outcome, Some(stats));
    shared.sync.thread_done(handle, code);
    shared.running.fetch_sub(1, Ordering::AcqRel);
}

fn finish_thread(shared: &Shared, handle: u32, outcome: String, stats: Option<Stats>) {
    if let Ok(mut t) = shared.threads.lock()
        && let Some(i) = t.iter_mut().find(|i| i.handle == handle)
    {
        i.outcome = Some(outcome);
        i.stats = stats;
    }
}

/// The registers a port's caller keeps across the call (the hook's thunk
/// keeps `eax`, `ecx` and `edx` too, unless the result goes there).
#[cfg(feature = "dev-unicorn")]
const SAVED_REGS: [RegisterX86; 8] = [
    RegisterX86::EAX,
    RegisterX86::ECX,
    RegisterX86::EDX,
    RegisterX86::EBX,
    RegisterX86::ESI,
    RegisterX86::EDI,
    RegisterX86::EBP,
    RegisterX86::ESP,
];

/// An 80-bit x87 value as a double (rounded to nearest even; the game runs
/// at 53 bits, so its values are exact).
#[must_use]
pub fn f80_to_f64(b: &[u8]) -> f64 {
    let mant = u64::from_le_bytes(b[..8].try_into().unwrap_or([0; 8]));
    let se = u16::from_le_bytes([b[8], b[9]]);
    let sign = if se & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from(se & 0x7fff);
    if exp == 0x7fff {
        return if mant << 1 == 0 {
            sign * f64::INFINITY
        } else {
            f64::NAN
        };
    }
    if mant == 0 {
        return sign * 0.0;
    }
    // mant · 2^(exp − 16383 − 63), rounded once to the double's 53 bits
    // (or fewer, a subnormal), nearest even, as `fstp qword` does. The
    // scaling by powers of two can't be done in doubles: 2^-1060 alone
    // underflows (an 1e-300 in ST0 read as 0 until 2026-11-12).
    let lead = exp - 16383 - i32::try_from(mant.leading_zeros()).unwrap_or(0);
    let mant = mant << mant.leading_zeros();
    if lead > 1023 {
        return sign * f64::INFINITY;
    }
    // the bits that go: 11 for a normal double, more below 2^-1022
    let drop = 11 + u32::try_from((-1022 - lead).max(0)).unwrap_or(0);
    let kept = if drop >= 64 { 0 } else { mant >> drop };
    let rest = if drop >= 64 {
        u128::from(mant)
    } else {
        u128::from(mant & ((1u64 << drop) - 1))
    };
    let half = 1u128 << (drop.min(127) - 1);
    let up = rest > half || (rest == half && kept & 1 == 1);
    let kept = kept + u64::from(up);
    let bits = if lead >= -1022 {
        // kept is 1.xxx (53 bits) or rounded up to 2.0
        let e = u64::try_from(lead + 1023).unwrap_or(0);
        (e << 52) + (kept - (1 << 52))
    } else {
        // a subnormal (a carry into bit 52 makes it the smallest normal)
        kept
    };
    if bits >= 0x7ff0_0000_0000_0000 {
        return sign * f64::INFINITY;
    }
    sign * f64::from_bits(bits)
}

/// Where [`ffx_bridge::route::Router::call_x87`] writes its stubs in the
/// thread's stub page (after the `fld; ret n` stubs, before the float cell
/// at 0xf00 and the SEH stubs), one per nesting level.
#[cfg(feature = "dev-unicorn")]
const X87_STUBS: u32 = 0x480;
/// Bytes per x87 stub.
#[cfg(feature = "dev-unicorn")]
const X87_STUB: u32 = 0x80;
/// Nesting levels of x87 stubs.
#[cfg(feature = "dev-unicorn")]
const X87_LEVELS: u32 = 8;

/// How many `FFX_HOST_WATCH` notes a run keeps.
const WATCH_NOTES: u32 = 20_000;

/// Whether `FFX_HOST_WATCH` (a comma list of `ffx.sym` names) names this
/// port: its entries and returns are noted with the thread, the frame and
/// the time ([`Exec::watch_note`]), to see which threads run what in
/// which order (the cloth jobs against the cloth copies, docs/host.md).
fn watched(name: &str) -> bool {
    let w = watch_list();
    !w.is_empty() && w.iter().any(|n| n == name)
}

/// Whether `FFX_HOST_DIRECT_CALLS=1` asks for the direct port-to-port calls.
fn direct_calls_env() -> bool {
    std::env::var("FFX_HOST_DIRECT_CALLS").is_ok_and(|v| v == "1")
}

/// The ports `FFX_HOST_WATCH` names (none: nearly always).
fn watch_list() -> &'static [String] {
    static WATCH: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    WATCH.get_or_init(|| {
        std::env::var("FFX_HOST_WATCH")
            .map(|v| v.split(',').map(|s| s.trim().to_string()).collect())
            .unwrap_or_default()
    })
}

/// Whether the thread with `handle` was created suspended and still
/// waits for [`Exec::resume_thread`]. Newest first: the list only grows,
/// and the thread a game resumes is the one it made last; handles are
/// unique.
fn waits_for_resume(threads: &[ThreadInfo], handle: u32) -> bool {
    threads
        .iter()
        .rev()
        .find(|i| i.handle == handle)
        .is_some_and(|i| !i.started && i.outcome.is_none())
}

/// Zeros for a frame to be cleared from ([`ffx_bridge::route::Router::frame_alloc`]).
static ZEROS: [u8; 4096] = [0; 4096];

/// How many word buffers an executor keeps ([`Exec::on_game_stack`]).
const SPARE_WORDS: usize = 32;

/// Which counter a call to a port of this kind adds to.
const fn port_count(port: Port) -> spot::Count {
    match port {
        Port::Routed(_) => spot::Count::PortRouted,
        Port::Exec(_) => spot::Count::PortExec,
        Port::Chain(_) => spot::Count::PortChain,
    }
}

/// The payload [`Exec::run_port`] catches: the thread was halted while a
/// routed port ran.
pub(crate) struct Halted;

/// Unwinds the routed port that called into a halted thread
/// ([`Exec::run_port`]).
pub(crate) fn halted() -> ! {
    std::panic::resume_unwind(Box::new(Halted))
}

/// A call's result as the registers the caller reads: `ST0` as `float`
/// stores it (NaN when the callee left none).
#[inline]
fn route_raw(float: ffx_bridge::route::Float, ret: Ret) -> ffx_bridge::route::Raw {
    use ffx_bridge::route::{Float, Raw};
    let st0 = match (float, ret.st0) {
        (Float::None, _) => 0.0,
        (_, None) => f64::NAN,
        (Float::F64, Some(v)) => v,
        #[allow(clippy::cast_possible_truncation)] // fstp dword
        (Float::F32, Some(v)) => f64::from(v as f32),
    };
    Raw {
        eax: ret.eax,
        edx: ret.edx.unwrap_or(0),
        st0,
    }
}

/// The executor serves the ported shims' calls and memory
/// (`ffx_bridge::route`): calls through [`Exec::call`] (the table, the
/// imports, Unicorn), memory from the arena, scratch and frames inside it.
impl ffx_bridge::route::Router for Exec {
    fn logical_client_point(&mut self, hwnd: u32, screen: (i32, i32)) -> Option<(i32, i32)> {
        crate::window::logical_client_point(hwnd, screen)
    }

    fn call(
        &mut self,
        addr: u32,
        conv: Conv,
        args: &Args,
        float: ffx_bridge::route::Float,
    ) -> ffx_bridge::route::Raw {
        #[cfg(feature = "dev-unicorn")]
        use ffx_bridge::route::Float;
        self.spot.count(spot::Count::Route, 1);
        if crate::edge_prof::on() {
            self.count_edge(addr);
        }
        // (Exec::call resolves thunks itself; the emulator's check below
        // needs the target)
        #[cfg(feature = "dev-unicorn")]
        let addr = self.shared.resolve_call(addr);
        #[cfg(feature = "dev-unicorn")]
        let emulated = self.shared.table.get(addr).is_none()
            && !self.shared.stubs.contains_key(&addr)
            && self.shared.trap(addr).is_none()
            && !(self.shared.image.is_code(addr)
                && (crate::leaf::decode(&self.mem(), addr).is_some()
                    || crate::leaf::store_wrapper(&self.mem(), addr).is_some()));
        // (a caller that did not come through the thread's router, a test
        // calling this directly, has the port enter it: `in_router` only
        // when this executor is the entered one)
        let in_router = ffx_bridge::route::is_entered(std::ptr::from_ref::<Self>(self).cast());
        let ret = match in_router.then(|| self.call_routed(addr, args)).flatten() {
            Some(ret) => ret,
            None => match Exec::call_in(self, addr, conv, args, in_router) {
                Ok(ret) => ret,
                Err(_) => halted(),
            },
        };
        #[cfg(feature = "dev-unicorn")]
        if emulated && float != Float::None && ret.st0.is_some() {
            // the original left it on Unicorn's x87 stack; the caller's
            // fstp pops it
            let _ = self.pop_st0();
        }
        route_raw(float, ret)
    }

    /// A call to a COM method of the D3D11 layer's immediate context
    /// (`AddRef` and `Release` too), the bulk of the calls a frame makes
    /// (10,000 to 15,000): the layer runs it on the words as they are
    /// ([`crate::gfx::direct`]). What [`Exec::call_in`] does for a trap
    /// (the stop checks and counters) is kept; the port lookup, the
    /// thunk walk, the register read and the executor's entry in the
    /// spot are not made for it.
    fn call_direct(
        &mut self,
        addr: u32,
        conv: Conv,
        ecx: u32,
        edx: u32,
        stack: &[u32],
        float: ffx_bridge::route::Float,
    ) -> Option<ffx_bridge::route::Raw> {
        #[cfg(test)]
        if self.reference {
            return None;
        }
        // (the C runtime's block functions: cdecl, nothing in a register;
        // opt-in, and the lookup is skipped while it is off; any other
        // cdecl call goes on to the direct port-to-port path below)
        if conv == Conv::Cdecl
            && self.shared.fast_imports.load(Ordering::Relaxed)
            && let Some(raw) = self.call_block(addr, stack, float)
        {
            return Some(raw);
        }
        // (a COM stub is stdcall; another convention may carry `ecx` or
        // `edx`, which that path does not pass)
        if conv != Conv::Stdcall {
            return self.call_port_direct(addr, ecx, edx, stack, float);
        }
        // (a caller that did not come through the thread's router, a test
        // calling this directly, takes the generic path)
        let Some(index) = crate::gfx::direct_slot(&self.shared.gfx, addr) else {
            return self.call_port_direct(addr, ecx, edx, stack, float);
        };
        if stack.is_empty() {
            return None;
        }
        if self.halted() {
            halted()
        }
        self.spot.count(spot::Count::Route, 1);
        self.spot.count(spot::Count::Call, 1);
        self.spot.count(spot::Count::Trap, 1);
        // (the spot sampler charges the D3D time to a Trap frame, as on the
        // trap path; the `esp` is the last one read, as this path reads none)
        self.spot
            .enter(spot::Kind::Trap, addr, self.spot.last_esp());
        let ret = crate::gfx::direct(self, index, stack);
        self.spot.leave();
        if self.halted() {
            halted()
        }
        Some(route_raw(float, ret))
    }

    fn call_x87(&mut self, addr: u32, st: &[f64], float: ffx_bridge::route::Float) -> f64 {
        use ffx_bridge::route::Float;
        self.spot.count(spot::Count::X87, 1);
        // an intrinsic with a Rust side (through its thunk or its slot's
        // stub): no emulator
        let target = self.shared.thunk(addr).unwrap_or(addr);
        if let Some(&(f, n, _)) = self.shared.x87_imports.get(&target)
            && n == st.len()
            && let Some(v) = f(self, st)
        {
            self.stats.leaf_calls += 1;
            // the caller's store rounds the 80-bit result once
            return match float {
                Float::F32 => f64::from(crate::crt_math::ext_to_f32(v)),
                Float::F64 | Float::None => crate::crt_math::ext_to_f64(v),
            };
        }
        self.x87_call(addr, target, st, float)
    }

    fn read_bytes(&mut self, addr: u32, out: &mut [u8]) {
        self.spot.count(spot::Count::Read, 1);
        self.spot.count(spot::Count::ReadBytes, out.len() as u64);
        self.shared.arena.read_bytes(addr, out);
    }

    fn write_bytes(&mut self, addr: u32, data: &[u8]) {
        self.spot.count(spot::Count::Write, 1);
        self.spot.count(spot::Count::WriteBytes, data.len() as u64);
        self.shared.arena.write_bytes(addr, data);
    }

    fn scratch(&mut self, slot: ffx_bridge::route::Scratch) -> u32 {
        let i = slot as usize;
        if self.scratch[i] == 0 {
            let at = self.alloc(ffx_bridge::SCRATCH_LEN);
            if at != 0 {
                let mut mem = self.mem();
                ffx_bridge::Mem::write_bytes(&mut mem, at, &[0; ffx_bridge::SCRATCH_LEN as usize]);
            }
            self.scratch[i] = at;
        }
        self.scratch[i]
    }

    fn frame_alloc(&mut self, bytes: u32) -> u32 {
        let Ok(esp) = self.reg(RegisterX86::ESP) else {
            return 0;
        };
        let at = esp.wrapping_sub(bytes) & !0xf;
        if at < self.stack.0 + 0x1000 || at > esp {
            return 0;
        }
        self.spot.count(spot::Count::Frame, 1);
        let len = (esp - at) as usize;
        // the zeros from a static block (a `vec![0; len]` was an
        // allocation and a release at every frame); a frame over the
        // block, which no port makes, as before
        #[cfg(test)]
        let in_place = !self.reference && len <= ZEROS.len();
        #[cfg(not(test))]
        let in_place = len <= ZEROS.len();
        if in_place {
            self.shared.arena.write_bytes(at, &ZEROS[..len]);
        } else {
            let mut mem = self.mem();
            ffx_bridge::Mem::write_bytes(&mut mem, at, &vec![0; len]);
        }
        if self.uc.reg_write(RegisterX86::ESP, u64::from(at)).is_err() {
            return 0;
        }
        self.frames.push((at, esp));
        at
    }

    fn frame_free(&mut self, at: u32) {
        if at == 0 {
            return;
        }
        while let Some((top, esp)) = self.frames.pop() {
            let _ = self.uc.reg_write(RegisterX86::ESP, u64::from(esp));
            if top == at {
                break;
            }
        }
    }

    fn with_slots(&mut self, args: &Args, run: fn(&Args) -> Ret) -> Option<Ret> {
        // the shim reaches the executor again through the router's
        // pointer (a call, a memory access): one made here from the borrow
        // `on_game_stack` lends, so no other `&mut` to the executor is
        // live under it; the guard restores the entering port's pointer
        // before `on_game_stack` goes on
        let on_stack = |e: &mut Self, on_stack: &Args| {
            let view = Some(e.shared.arena.view());
            let me: &mut dyn ffx_bridge::route::Router = e;
            // SAFETY: the executor outlives the guard, and while it is set
            // the shim reaches the executor only through it.
            let _router =
                unsafe { ffx_bridge::route::enter_viewed(std::ptr::NonNull::from(me), view) };
            run(on_stack)
        };
        match self.on_game_stack(args, on_stack) {
            Ok(ret) => Some(ret),
            // no room for the words: the shim does not run, and the call
            // that entered it fails (`Exec::run_port_from_rust`)
            Err(e) => {
                self.slots_error = Some(e);
                Some(Ret::VOID)
            }
        }
    }

    fn mem_view(&self) -> Option<ffx_bridge::route::MemView> {
        Some(self.shared.arena.view())
    }
}

impl Exec {
    /// A `ported!` port's call of another `ported!` port, served on the
    /// words as they are (`FFX_HOST_DIRECT_CALLS=1`): 35,000 calls a flip
    /// at slot 29. What [`Exec::call_routed`] does for the same call, minus
    /// what the generic route costs around it: the word buffer comes from
    /// the executor's own spare buffers (not the thread-local one of
    /// `ffx_bridge::route::call`), the router entry is not looked up again
    /// (this call came through it), and `Router::call`'s counter and
    /// router check are not made. The stop checks, the counters (the call,
    /// the port, its hits), the spot's entry, the frames and `esp` after a
    /// port, the unwind of a halted thread and of a panic are those of the
    /// generic call. `None` (nothing done) for any address that is not a
    /// plain `ported!` entry: a hand-written port, a hooked address (a mod's
    /// or the host's hook chain, [`Port::Chain`]) or a wrapper, an import, a
    /// trap, game code; while `FFX_HOST_WATCH` names ports; and with the
    /// switch off. The table is fixed once the run starts, so whether an
    /// address is a plain port is settled by the entry there: a hook added
    /// by a mod at start-up made it a chain, and its calls take the router.
    #[inline]
    fn call_port_direct(
        &mut self,
        addr: u32,
        ecx: u32,
        edx: u32,
        stack: &[u32],
        float: ffx_bridge::route::Float,
    ) -> Option<ffx_bridge::route::Raw> {
        if !self.shared.direct_calls.load(Ordering::Relaxed) {
            return None;
        }
        let (entry, id) = self.shared.table.get_numbered(addr)?;
        let (port, name) = (entry.port, entry.name);
        let Port::Routed(f) = port else {
            return None;
        };
        if !watch_list().is_empty() {
            return None;
        }
        if self.halted() {
            halted()
        }
        self.spot.count(spot::Count::Route, 1);
        self.spot.count(spot::Count::Call, 1);
        self.spot.count(spot::Count::PortRouted, 1);
        self.spot.count(spot::Count::Direct, 1);
        self.stats.ports.hit(id, addr);
        let esp = self.reg(RegisterX86::ESP).ok();
        self.spot.enter(spot::Kind::Port, addr, esp.unwrap_or(0));
        let mut words = self.spare_words.pop().unwrap_or_default();
        words.clear();
        words.extend_from_slice(stack);
        let args = Args {
            ecx,
            edx,
            stack: words,
            slots: 0,
        };
        let frames = self.frames.len();
        let ret = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&args))) {
            Ok(ret) => ret,
            Err(p) => self.routed_unwound(name, &*p, esp),
        };
        if self.spare_words.len() < SPARE_WORDS {
            self.spare_words.push(args.stack);
        }
        if self.frames.len() > frames {
            self.frames.truncate(frames);
            if let Some(esp) = esp {
                let _ = self.uc.reg_write(RegisterX86::ESP, u64::from(esp));
            }
        }
        let failed = self.slots_error.take();
        self.spot.leave();
        if failed.is_some() || self.halted() {
            halted()
        }
        Some(route_raw(float, ret))
    }

    /// Counts the call to `addr` as an edge from the innermost host entry
    /// ([`crate::edge_prof`]).
    #[cold]
    #[inline(never)]
    fn count_edge(&self, addr: u32) {
        use crate::edge_prof::{Callee, Edge};
        let (kind, caller) = match spot::innermost(1).first() {
            Some(&(spot::Kind::Port, w)) => (1, w),
            Some(&(spot::Kind::Import, w)) => (2, w),
            Some(&(spot::Kind::Trap, w)) => (3, w),
            None => (0, 0),
        };
        let class = match self.shared.table.get(addr).map(|e| e.port) {
            Some(Port::Routed(_)) => Callee::Routed,
            Some(_) => Callee::OtherPort,
            None => Callee::Other,
        };
        crate::edge_prof::hit(Edge {
            thread: self.id,
            kind,
            caller,
            callee: addr,
            class,
        });
    }

    /// A port's call of the C runtime's `memcpy`, `memmove` or `memset`
    /// (tens of thousands a frame): the bytes move in the arena on the
    /// words as they are, with no [`Args`], no lookups and no words
    /// written to the game stack (`Exec::on_game_stack`, which the import
    /// call from Rust makes at every call and which these imports do not
    /// read). The counters the import path keeps stay (the call, the
    /// import and its hit). `None` for any other call, and while a
    /// milestone is set on an import (`stop_at`): the generic path takes it.
    #[inline]
    fn call_block(
        &mut self,
        addr: u32,
        stack: &[u32],
        float: ffx_bridge::route::Float,
    ) -> Option<ffx_bridge::route::Raw> {
        let &(op, i) = self.shared.fast_block.get(&addr)?;
        // (a port's cdecl call carries twelve words, zeros past its arguments)
        let words: &[u32; 3] = stack.first_chunk()?;
        if self.shared.any_stop_at.load(Ordering::Acquire) {
            return None;
        }
        if self.halted() {
            halted()
        }
        self.spot.count(spot::Count::Route, 1);
        self.spot.count(spot::Count::Call, 1);
        self.spot.count(spot::Count::Import, 1);
        let count = self.shared.import_fast.get(i).map_or(i, |f| f.count);
        self.stats.imports.hit(count);
        if crate::import_prof::on() {
            crate::import_prof::hit(count, words[2]);
        }
        let ret = op.run(&self.shared.arena, words);
        if self.halted() {
            halted()
        }
        Some(route_raw(float, Ret::eax(ret)))
    }

    /// [`ffx_bridge::route::Router::call_x87`] without the emulator: an
    /// intrinsic case its Rust side hands on, or any other function, is
    /// unported (`target`, through a thunk resolved); the thread stops.
    #[cfg(not(feature = "dev-unicorn"))]
    fn x87_call(&mut self, _: u32, target: u32, _: &[f64], _: ffx_bridge::route::Float) -> f64 {
        self.stop_unported(target);
        halted()
    }

    /// [`ffx_bridge::route::Router::call_x87`] in Unicorn: `st` loaded on
    /// its x87 stack through a stub that calls `addr`.
    #[cfg(feature = "dev-unicorn")]
    fn x87_call(&mut self, addr: u32, _: u32, st: &[f64], float: ffx_bridge::route::Float) -> f64 {
        use ffx_bridge::Mem as _;
        use ffx_bridge::route::Float;
        if self.x87_depth >= X87_LEVELS || st.len() > 7 {
            return f64::NAN;
        }
        // fld qword [cell] for each operand; mov eax, addr; call eax;
        // fstp dword/qword [out]; ret
        let at = self.sentinel + X87_STUBS + X87_STUB * self.x87_depth;
        let cells = at + 0x40;
        let out = cells + 0x38;
        let mut code = Vec::new();
        let mut mem = self.mem_owned();
        for (i, &v) in (0u32..).zip(st) {
            mem.write(cells + 8 * i, v);
            code.extend_from_slice(&[0xdd, 0x05]);
            code.extend_from_slice(&(cells + 8 * i).to_le_bytes());
        }
        code.push(0xb8);
        code.extend_from_slice(&addr.to_le_bytes());
        code.extend_from_slice(&[0xff, 0xd0]);
        match float {
            Float::F32 => code.extend_from_slice(&[0xd9, 0x1d]),
            Float::F64 | Float::None => code.extend_from_slice(&[0xdd, 0x1d]),
        }
        code.extend_from_slice(&out.to_le_bytes());
        code.push(0xc3);
        self.write_code(at, &code);
        self.x87_depth += 1;
        let r = Exec::call(self, at, Conv::Cdecl, &Args::default());
        self.x87_depth -= 1;
        if r.is_err() {
            halted();
        }
        match float {
            Float::F32 => f64::from(mem.read::<f32>(out)),
            Float::F64 | Float::None => mem.read::<f64>(out),
        }
    }
}
