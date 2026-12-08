//! The call router (docs/host.md, "One source of truth"): every call from
//! Rust into the game's own code goes through here.
//!
//! - In the hooked game (`ffx-hook`, i686) no router is set, and a call is
//!   a native call of the address: exactly the words given, `ecx`/`edx` by
//!   the convention, the callee popping or not as its convention says, the
//!   result read from `eax`, `edx:eax` or `ST0` ([`native`]).
//! - In `ffx-host` the executor sets itself as the thread's [`Router`]
//!   while a port runs ([`enter`]), and a call goes to its function table:
//!   the port when there is one, the import's Rust side, else the original
//!   in Unicorn. The router also serves the game's memory to [`crate::RawMem`]
//!   on 64-bit hosts, and the scratch and stack frames that must live in
//!   the game's address space.
//!
//! The typed calls ([`cdecl`], [`stdcall`], [`thiscall`], [`fastcall`],
//! [`caller_pops`], [`x87`]) pass exactly the words given: a helper that
//! pads (the hook's `call_cdecl` passes twelve) pads before it calls.

#[cfg(not(target_pointer_width = "32"))]
use crate::Value;
use std::cell::Cell;
use std::ptr::NonNull;
use std::sync::atomic::AtomicU64;
#[cfg(not(target_pointer_width = "32"))]
use std::sync::atomic::Ordering;

/// How a function takes its arguments and who pops them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conv {
    /// Stack words; the caller pops.
    Cdecl,
    /// Stack words; the callee pops (`ret 4n`).
    Stdcall,
    /// `this` in `ecx`, stack words; the callee pops.
    Thiscall,
    /// `ecx`, `edx`, stack words; the callee pops.
    Fastcall,
    /// `ecx`, `edx`, stack words; the caller pops: the custom convention
    /// MSVC's link-time code generation made for some internal functions
    /// (docs/hooking.md, `fastcall-caller-pops`).
    FastcallCallerPops,
}

impl Conv {
    /// Whether the callee pops its stack words.
    #[must_use]
    pub const fn callee_pops(self) -> bool {
        matches!(self, Self::Stdcall | Self::Thiscall | Self::Fastcall)
    }

    /// How many leading arguments travel in registers (`ecx`, `edx`).
    #[must_use]
    pub const fn register_args(self) -> usize {
        match self {
            Self::Cdecl | Self::Stdcall => 0,
            Self::Thiscall => 1,
            Self::Fastcall | Self::FastcallCallerPops => 2,
        }
    }

    /// The `ported!` ABI string's convention.
    #[must_use]
    pub fn from_abi(abi: &str) -> Option<Self> {
        Some(match abi {
            "C" | "cdecl" => Self::Cdecl,
            "stdcall" => Self::Stdcall,
            "thiscall" => Self::Thiscall,
            "fastcall" => Self::Fastcall,
            "fastcall-caller-pops" => Self::FastcallCallerPops,
            _ => return None,
        })
    }
}

/// A call's arguments as the original's caller passed them: the register
/// arguments, then the stack words.
#[derive(Debug, Clone, Default)]
pub struct Args {
    /// `ecx`.
    pub ecx: u32,
    /// `edx`.
    pub edx: u32,
    /// The stack words, lowest address first.
    pub stack: Words,
    /// The game address of the first stack word (a port whose original
    /// writes its own argument slots writes them there); 0 when the
    /// caller is Rust.
    pub slots: u32,
}

/// The stack words of an [`Args`]: a slice that reads as `[u32]`, either
/// owned (from a `Vec`) or lent by the caller of a call ([`Words::lent`]),
/// which is every call a port makes into the router: the words stay where
/// the caller has them (a copy into a pooled `Vec` at every call was a
/// `memcpy` and two thread-local borrows).
pub struct Words {
    ptr: *const u32,
    len: usize,
    /// The words' storage when they are owned (empty when lent).
    // (the storage: `ptr` points into it)
    owned: Vec<u32>,
}

// SAFETY: a `Words` is a shared slice of `u32` (read-only); lending is
// `Words::lent`'s promise.
unsafe impl Send for Words {}
// SAFETY: as `Send`.
unsafe impl Sync for Words {}

impl Words {
    /// `words` as they are, without a copy.
    ///
    /// # Safety
    /// `words` outlives every use of the result and of the [`Args`] that
    /// holds it. The caller keeps the `Args` itself (it is lent to the
    /// callee as `&Args`, which cannot move it out); a `clone` is an owned
    /// copy, and so safe to keep.
    #[must_use]
    #[inline(always)]
    #[allow(clippy::inline_always)] // two stores
    pub unsafe fn lent(words: &[u32]) -> Self {
        Self {
            ptr: words.as_ptr(),
            len: words.len(),
            owned: Vec::new(),
        }
    }
}

impl Default for Words {
    /// No words (an empty slice still has a non-null pointer).
    #[inline]
    fn default() -> Self {
        Vec::new().into()
    }
}

impl From<Vec<u32>> for Words {
    #[inline]
    fn from(owned: Vec<u32>) -> Self {
        Self {
            ptr: owned.as_ptr(),
            len: owned.len(),
            owned,
        }
    }
}

impl FromIterator<u32> for Words {
    fn from_iter<I: IntoIterator<Item = u32>>(words: I) -> Self {
        words.into_iter().collect::<Vec<u32>>().into()
    }
}

impl From<&[u32]> for Words {
    fn from(words: &[u32]) -> Self {
        words.to_vec().into()
    }
}

impl<const N: usize> From<[u32; N]> for Words {
    fn from(words: [u32; N]) -> Self {
        Vec::from(words).into()
    }
}

impl std::ops::Deref for Words {
    type Target = [u32];
    #[inline(always)]
    #[allow(clippy::inline_always)] // a pointer and a length
    fn deref(&self) -> &[u32] {
        // SAFETY: `ptr` and `len` are a slice that is alive: the owned
        // storage (its heap block does not move with `self`) or the
        // caller's, by `Words::lent`'s promise.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl std::ops::DerefMut for Words {
    /// Writing to lent words copies them first: the lender's slice is never
    /// written.
    fn deref_mut(&mut self) -> &mut [u32] {
        if !std::ptr::eq(self.ptr, self.owned.as_ptr()) || self.len != self.owned.len() {
            *self = self.to_vec().into();
        }
        self.ptr = self.owned.as_mut_ptr();
        &mut self.owned
    }
}

impl Clone for Words {
    /// An owned copy, also of lent words.
    fn clone(&self) -> Self {
        self.to_vec().into()
    }
}

impl std::fmt::Debug for Words {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

impl PartialEq for Words {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl PartialEq<Vec<u32>> for Words {
    fn eq(&self, other: &Vec<u32>) -> bool {
        **self == **other
    }
}

impl PartialEq<[u32]> for Words {
    fn eq(&self, other: &[u32]) -> bool {
        **self == *other
    }
}

impl<const N: usize> PartialEq<[u32; N]> for Words {
    fn eq(&self, other: &[u32; N]) -> bool {
        **self == *other
    }
}

impl<'a> IntoIterator for &'a Words {
    type Item = &'a u32;
    type IntoIter = std::slice::Iter<'a, u32>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl Args {
    /// The `i`-th argument in the original's order: the register ones
    /// first (by `conv`), then the stack words; 0 past the end.
    #[must_use]
    pub fn arg(&self, conv: Conv, i: usize) -> u32 {
        let regs = conv.register_args();
        match (regs, i) {
            (1.., 0) => self.ecx,
            (2, 1) => self.edx,
            _ => self.stack.get(i - regs).copied().unwrap_or(0),
        }
    }
}

/// What a function returns, where the original's caller reads it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Ret {
    /// `eax`.
    pub eax: u32,
    /// `edx` (64-bit results), or `None` to leave the caller's.
    pub edx: Option<u32>,
    /// `ST0` (float results), or `None` for an empty x87 stack.
    pub st0: Option<f64>,
    /// Whether `eax` is a result (`false`: the caller's `eax` is kept, as
    /// the hook's thunk keeps it for a void shim).
    pub sets_eax: bool,
}

impl Ret {
    /// Nothing returned: every register the caller's.
    pub const VOID: Self = Self {
        eax: 0,
        edx: None,
        st0: None,
        sets_eax: false,
    };

    /// A result in `eax`.
    #[must_use]
    pub const fn eax(v: u32) -> Self {
        Self {
            eax: v,
            edx: None,
            st0: None,
            sets_eax: true,
        }
    }

    /// A result in `edx:eax`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)] // the two halves
    pub const fn u64(v: u64) -> Self {
        Self {
            eax: v as u32,
            edx: Some((v >> 32) as u32),
            st0: None,
            sets_eax: true,
        }
    }

    /// A result in `ST0`.
    #[must_use]
    pub const fn st0(v: f64) -> Self {
        Self {
            eax: 0,
            edx: None,
            st0: Some(v),
            sets_eax: false,
        }
    }
}

/// Whether and how a call's `ST0` result is popped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Float {
    /// No float result: the x87 stack is left alone.
    None,
    /// `fstp dword`: one rounding from the 80-bit register.
    F32,
    /// `fstp qword`.
    F64,
}

/// A call's registers after it returned.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Raw {
    /// `eax`.
    pub eax: u32,
    /// `edx`.
    pub edx: u32,
    /// `ST0` as stored by the [`Float`] asked for (`F32`: the `f32` widened).
    pub st0: f64,
}

/// What a router does for the ports of its thread.
pub trait Router {
    /// Calls `addr` with `args` by `conv`; `float` says whether it
    /// returns in `ST0`.
    fn call(&mut self, addr: u32, conv: Conv, args: &Args, float: Float) -> Raw;
    /// Serves a call to `addr` with the stack words `stack` itself when the
    /// router has a direct way to it, without the generic path's [`Args`]
    /// and lookups (the D3D11 layer's COM methods: tens of thousands a
    /// second; a `ported!` port called by another, `FFX_HOST_DIRECT_CALLS`).
    /// `None` when `addr` is another call: nothing was done, and
    /// [`Router::call`] takes it. `ecx` and `edx` are the call's register
    /// arguments as `conv` takes them (zero otherwise); a direct way that
    /// reads neither (a COM stub) declines (`None`) a `conv` that carries
    /// them.
    fn call_direct(
        &mut self,
        _addr: u32,
        _conv: Conv,
        _ecx: u32,
        _edx: u32,
        _stack: &[u32],
        _float: Float,
    ) -> Option<Raw> {
        None
    }
    /// Calls `addr` (a CRT intrinsic's import thunk) with `st` loaded on
    /// the x87 stack in order (the last in `ST0`); returns its `ST0`.
    fn call_x87(&mut self, addr: u32, st: &[f64], float: Float) -> f64;
    /// Fills `out` from game memory at `addr`.
    fn read_bytes(&mut self, addr: u32, out: &mut [u8]);
    /// Stores `data` in game memory at `addr`.
    fn write_bytes(&mut self, addr: u32, data: &[u8]);
    /// The thread's [`crate::SCRATCH_LEN`]-byte scratch number `slot` in
    /// game memory ([`Scratch`]: each host trait has its own, as each had
    /// its own thread-local buffer in the hooked game).
    fn scratch(&mut self, slot: Scratch) -> u32;

    /// A screen position mapped into the fixed game client, when enabled.
    fn logical_client_point(&mut self, _hwnd: u32, _screen: (i32, i32)) -> Option<(i32, i32)> {
        None
    }
    /// `bytes` zeroed bytes on the thread's game stack (a port's frame),
    /// 16-byte aligned; released by [`Router::frame_free`] in reverse order.
    fn frame_alloc(&mut self, bytes: u32) -> u32;
    /// Releases the frame at `at` and every one allocated after it.
    fn frame_free(&mut self, at: u32);
    /// Runs `run` on `args` with their stack words on the router's game
    /// stack and `slots` their address there, as a call from the game
    /// leaves them: for a shim that takes its caller's argument slots
    /// (`ported!`'s `; slots`) when Rust calls it (`args.slots` 0).
    /// `None` from a router without a game stack: the shim then runs on
    /// `args` as they are.
    fn with_slots(&mut self, _args: &Args, _run: fn(&Args) -> Ret) -> Option<Ret> {
        None
    }
    /// The router's game memory in place, when it has it so ([`MemView`]):
    /// [`crate::RawMem`] then reads and writes what lies in one mapped
    /// page without a call, and comes to [`Router::read_bytes`] and
    /// [`Router::write_bytes`] only for the rest.
    fn mem_view(&self) -> Option<MemView> {
        None
    }
}

/// `log2` of a game page (4 KB).
#[cfg(not(target_pointer_width = "32"))]
const PAGE_SHIFT: u32 = 12;

/// A router's game memory in place: the host address of game address 0
/// and the bitmap of the mapped 4 KB pages (bit `page % 64` of word
/// `page / 64`).
#[derive(Debug, Clone, Copy)]
#[cfg_attr(target_pointer_width = "32", allow(dead_code))] // read in place on 64-bit hosts only
pub struct MemView {
    base: *mut u8,
    pages: *const AtomicU64,
}

impl MemView {
    /// No view: every access goes to the router.
    const NONE: Self = Self {
        base: std::ptr::null_mut(),
        pages: std::ptr::null(),
    };

    /// The view of the 4 GB at `base` whose mapped pages `pages` marks.
    ///
    /// # Safety
    /// While any router that hands this view out is entered ([`enter`]):
    /// `base` is the start of 4 GB of reserved address space, `pages` has
    /// a bit for every 4 KB page of it (2^20 bits), and a page whose bit
    /// is set is readable and writable and stays so.
    #[must_use]
    pub const unsafe fn new(base: *mut u8, pages: *const AtomicU64) -> Self {
        Self { base, pages }
    }

    /// Where `addr..addr + len` is, when the bytes lie in one mapped page
    /// (what [`Router::read_bytes`] would copy from): `None` without a
    /// view, for no bytes, for bytes over a page's end and for an
    /// unmapped page, which are the router's to serve (it counts and
    /// reports the unmapped ones).
    #[cfg(not(target_pointer_width = "32"))]
    #[inline(always)]
    #[allow(clippy::inline_always)] // the checks fold into the access
    fn at(self, addr: u32, len: usize) -> Option<*mut u8> {
        if self.pages.is_null() || len == 0 {
            return None;
        }
        if (addr as usize & ((1 << PAGE_SHIFT) - 1)) + len > 1 << PAGE_SHIFT {
            return None;
        }
        let page = (addr >> PAGE_SHIFT) as usize;
        // SAFETY: `new`'s caller: a word for every page of the 4 GB.
        let word = unsafe { &*self.pages.add(page / 64) }.load(Ordering::Acquire);
        if word & (1 << (page % 64)) == 0 {
            return None;
        }
        // SAFETY: inside the 4 GB at `base`.
        Some(unsafe { self.base.add(addr as usize) })
    }
}

/// What this thread has entered: its router and the router's
/// [`Router::mem_view`] ([`MemView::NONE`] without one), side by side so
/// that entering, leaving and a call find both at one thread-local lookup.
struct Entry {
    router: Cell<Option<NonNull<dyn Router>>>,
    view: Cell<MemView>,
}

thread_local! {
    static ENTRY: Entry = const {
        Entry {
            router: Cell::new(None),
            view: Cell::new(MemView::NONE),
        }
    };
}

/// The previous router and its view, put back when dropped ([`enter`]).
#[derive(Debug)]
#[must_use = "the router is set until this is dropped"]
pub struct Entered {
    prev: Option<NonNull<dyn Router>>,
    prev_view: MemView,
}

impl Drop for Entered {
    fn drop(&mut self) {
        ENTRY.with(|e| {
            e.router.set(self.prev);
            e.view.set(self.prev_view);
        });
    }
}

/// Makes `router` this thread's router until the result is dropped.
///
/// # Safety
/// `router` stays valid, and is used by nothing else, until then (the
/// executor sets itself while a port runs, and the port's calls reach it
/// only through here).
pub unsafe fn enter(router: NonNull<dyn Router>) -> Entered {
    // SAFETY: valid, by the caller's promise.
    let view = unsafe { router.as_ref() }.mem_view();
    // SAFETY: the caller's promise; the view is the router's own.
    unsafe { enter_viewed(router, view) }
}

/// [`enter`] for a caller that has the router's [`Router::mem_view`] at
/// hand (the executor, at every port it runs).
///
/// # Safety
/// As [`enter`]; `view` is what `router.mem_view()` answers.
pub unsafe fn enter_viewed(router: NonNull<dyn Router>, view: Option<MemView>) -> Entered {
    ENTRY.with(|e| Entered {
        prev: e.router.replace(Some(router)),
        prev_view: e.view.replace(view.unwrap_or(MemView::NONE)),
    })
}

/// This thread's entered router's view ([`MemView::NONE`] without a
/// router or from one without a view): what [`crate::RawMem::new`] keeps,
/// the one thread-local read of a port's accesses.
#[must_use]
#[inline]
#[cfg(not(target_pointer_width = "32"))]
pub(crate) fn current_view() -> MemView {
    ENTRY.with(|e| e.view.get())
}

#[cfg(not(target_pointer_width = "32"))]
#[allow(clippy::inline_always)] // a value's access is a few instructions at the port
impl MemView {
    /// Fills `out` from game memory at `addr` in place, when this is a
    /// view and the bytes lie in one mapped page; false when the router
    /// has to serve the read.
    ///
    /// The word sizes are single volatile loads, as [`crate::RawMem`]'s in
    /// the 32-bit game: a port's wait loop on a word another thread writes
    /// must load it on every pass, which the call into the router used to
    /// force.
    #[inline]
    pub(crate) fn read_in_place(self, addr: u32, out: &mut [u8]) -> bool {
        let Some(src) = self.at(addr, out.len()) else {
            return false;
        };
        let src = src.cast_const();
        // SAFETY: `MemView::new`'s promise: the bytes are in one readable page
        // of the entered router's memory; `[u8; N]` has alignment 1.
        unsafe {
            match out.len() {
                1 => out[0] = src.read_volatile(),
                2 => out.copy_from_slice(&src.cast::<[u8; 2]>().read_volatile()),
                4 => out.copy_from_slice(&src.cast::<[u8; 4]>().read_volatile()),
                8 => out.copy_from_slice(&src.cast::<[u8; 8]>().read_volatile()),
                n => std::ptr::copy_nonoverlapping(src, out.as_mut_ptr(), n),
            }
        }
        true
    }

    /// Stores `data` in game memory at `addr` in place, as
    /// [`MemView::read_in_place`] reads; false when the router has to
    /// serve the write.
    #[inline]
    pub(crate) fn write_in_place(self, addr: u32, data: &[u8]) -> bool {
        let Some(dst) = self.at(addr, data.len()) else {
            return false;
        };
        // SAFETY: as `read_in_place`: one writable page. Volatile stores, so
        // each one reaches the memory the game's other threads read.
        unsafe {
            match data.len() {
                1 => dst.write_volatile(data[0]),
                2 => dst.cast::<[u8; 2]>().write_volatile([data[0], data[1]]),
                4 => dst
                    .cast::<[u8; 4]>()
                    .write_volatile([data[0], data[1], data[2], data[3]]),
                8 => dst.cast::<[u8; 8]>().write_volatile([
                    data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7],
                ]),
                n => std::ptr::copy_nonoverlapping(data.as_ptr(), dst, n),
            }
        }
        true
    }

    /// The [`Value::PLAIN`] value at `addr` when its bytes lie in one
    /// mapped page, loaded where it is: the bytes [`MemView::read_in_place`]
    /// copies (a volatile load for one, two, four and eight bytes, a copy
    /// for the rest), no buffer between.
    #[inline(always)]
    pub(crate) fn read_value<T: Value>(self, addr: u32) -> Option<T> {
        let src = self.at(addr, T::SIZE)?.cast_const();
        let mut v = std::mem::MaybeUninit::<T>::uninit();
        let dst = v.as_mut_ptr().cast::<u8>();
        // SAFETY: as `read_in_place`; `dst` is `T::SIZE` bytes. A `PLAIN`
        // value takes every bit pattern, so the bytes are a `T` once copied.
        unsafe {
            match T::SIZE {
                1 => dst.write(src.read_volatile()),
                2 => dst
                    .cast::<[u8; 2]>()
                    .write(src.cast::<[u8; 2]>().read_volatile()),
                4 => dst
                    .cast::<[u8; 4]>()
                    .write(src.cast::<[u8; 4]>().read_volatile()),
                8 => dst
                    .cast::<[u8; 8]>()
                    .write(src.cast::<[u8; 8]>().read_volatile()),
                n => std::ptr::copy_nonoverlapping(src, dst, n),
            }
            Some(v.assume_init())
        }
    }

    /// Stores the [`Value::PLAIN`] `value` at `addr` where it is, as
    /// [`MemView::write_in_place`] stores its bytes; false when the router
    /// has to take it.
    #[inline(always)]
    pub(crate) fn write_value<T: Value>(self, addr: u32, value: T) -> bool {
        let Some(dst) = self.at(addr, T::SIZE) else {
            return false;
        };
        let src = std::ptr::from_ref(&value).cast::<u8>();
        // SAFETY: as `write_in_place`; a `PLAIN` value has no padding, so
        // all `T::SIZE` bytes of `value` are its own.
        unsafe {
            match T::SIZE {
                1 => dst.write_volatile(src.read()),
                2 => dst
                    .cast::<[u8; 2]>()
                    .write_volatile(src.cast::<[u8; 2]>().read()),
                4 => dst
                    .cast::<[u8; 4]>()
                    .write_volatile(src.cast::<[u8; 4]>().read()),
                8 => dst
                    .cast::<[u8; 8]>()
                    .write_volatile(src.cast::<[u8; 8]>().read()),
                n => std::ptr::copy_nonoverlapping(src, dst, n),
            }
        }
        true
    }
}

/// Whether the router at `router` (its address) is the one this thread
/// has entered, with its view ([`enter`]): one read of the thread's own
/// slot.
#[inline]
#[must_use]
pub fn is_entered(router: *const ()) -> bool {
    ENTRY
        .with(|e| e.router.get())
        .is_some_and(|p| std::ptr::eq(p.as_ptr().cast::<()>(), router))
}

/// Whether this thread has a router (runs in `ffx-host`).
#[must_use]
pub fn active() -> bool {
    ENTRY.with(|e| e.router.get()).is_some()
}

/// Runs `f` on this thread's router, if it has one.
pub fn with<R>(f: impl FnOnce(&mut (dyn Router + 'static)) -> R) -> Option<R> {
    let p = ENTRY.with(|e| e.router.get())?;
    // SAFETY: `enter`'s caller keeps the router valid and unaliased while
    // it is set; calls nest, so this borrow ends before the router's own
    // frame resumes.
    Some(f(unsafe { &mut *p.as_ptr() }))
}

/// [`Router::with_slots`] on this thread's router; `None` without one or
/// from one without a game stack.
pub fn with_slots(args: &Args, run: fn(&Args) -> Ret) -> Option<Ret> {
    with(|r| r.with_slots(args, run)).flatten()
}

/// The primitive call: `addr` with `stack` words, `ecx`/`edx` as `conv`
/// takes them (ignored otherwise), `float` saying what to pop from `ST0`.
#[allow(clippy::must_use_candidate)] // a void original's result goes unread
pub fn call(addr: u32, conv: Conv, ecx: u32, edx: u32, stack: &[u32], float: Float) -> Raw {
    let Some(p) = ENTRY.with(|e| e.router.get()) else {
        return native(addr, ecx, edx, stack, &[], float);
    };
    // a call the router serves directly (a COM method of the D3D11 layer,
    // stdcall: the registers are not read) gets the words as they are
    // SAFETY: as [`with`]: valid and unaliased while set; the borrow ends
    // with this call.
    if let Some(raw) = unsafe { &mut *p.as_ptr() }.call_direct(addr, conv, ecx, edx, stack, float) {
        return raw;
    }
    // (the words stay where the caller has them: a copy into a kept buffer
    // here was a `memcpy` and two thread-local borrows at every call a port
    // makes, and an allocation and a release before that)
    let args = Args {
        ecx,
        edx,
        // SAFETY: `stack` outlives `args`, which lives in this frame and is
        // only lent down as `&Args`.
        stack: unsafe { Words::lent(stack) },
        slots: 0,
    };
    // SAFETY: as [`with`]: valid and unaliased while set, and this borrow
    // ends before the router's own frame resumes.
    unsafe { &mut *p.as_ptr() }.call(addr, conv, &args, float)
}

/// Calls the CRT intrinsic behind the import thunk at `addr` (`_CIsin`,
/// `_CIpow`, ...) with `st` loaded on the x87 stack in order (`fld`, the
/// last one in `ST0`); returns its `ST0` stored as `float` asks.
#[allow(clippy::must_use_candidate)] // a void original's result goes unread
pub fn x87_raw(addr: u32, st: &[f64], float: Float) -> f64 {
    if let Some(v) = with(|r| r.call_x87(addr, st, float)) {
        return v;
    }
    native(addr, 0, 0, &[], st, float).st0
}

/// [`x87_raw`] read as `R` (`f32`: `fstp dword`; `f64`: `fstp qword`).
#[allow(clippy::must_use_candidate)] // a void original's result goes unread
pub fn x87<R: Out>(addr: u32, st: &[f64]) -> R {
    let st0 = x87_raw(addr, st, R::FLOAT);
    R::from_raw(&Raw {
        eax: 0,
        edx: 0,
        st0,
    })
}

/// A result type of the typed calls: where it comes from.
pub trait Out {
    /// What to pop from `ST0`.
    const FLOAT: Float;
    /// The value from the registers.
    fn from_raw(r: &Raw) -> Self;
}

impl Out for () {
    const FLOAT: Float = Float::None;
    fn from_raw(_: &Raw) -> Self {}
}

macro_rules! out_int {
    ($($t:ty),*) => {$(
        impl Out for $t {
            const FLOAT: Float = Float::None;
            #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)] // the low bits
            fn from_raw(r: &Raw) -> Self {
                r.eax as $t
            }
        }
    )*};
}
out_int!(u32, i32, u16, i16, u8, i8);

impl Out for bool {
    const FLOAT: Float = Float::None;
    fn from_raw(r: &Raw) -> Self {
        r.eax & 0xff != 0
    }
}

impl Out for u64 {
    const FLOAT: Float = Float::None;
    fn from_raw(r: &Raw) -> Self {
        u64::from(r.edx) << 32 | u64::from(r.eax)
    }
}

impl Out for i64 {
    const FLOAT: Float = Float::None;
    fn from_raw(r: &Raw) -> Self {
        u64::from_raw(r).cast_signed()
    }
}

impl Out for f32 {
    const FLOAT: Float = Float::F32;
    #[allow(clippy::cast_possible_truncation)] // exact: it was an f32
    fn from_raw(r: &Raw) -> Self {
        r.st0 as f32
    }
}

impl Out for f64 {
    const FLOAT: Float = Float::F64;
    fn from_raw(r: &Raw) -> Self {
        r.st0
    }
}

fn typed<R: Out>(addr: u32, conv: Conv, ecx: u32, edx: u32, stack: &[u32]) -> R {
    R::from_raw(&call(addr, conv, ecx, edx, stack, R::FLOAT))
}

/// A cdecl call of `addr` with exactly `args`.
#[allow(clippy::must_use_candidate)] // a void original's result goes unread
pub fn cdecl<R: Out>(addr: u32, args: &[u32]) -> R {
    typed(addr, Conv::Cdecl, 0, 0, args)
}

/// A stdcall call of `addr` with exactly `args` (the callee pops them).
#[allow(clippy::must_use_candidate)] // a void original's result goes unread
pub fn stdcall<R: Out>(addr: u32, args: &[u32]) -> R {
    typed(addr, Conv::Stdcall, 0, 0, args)
}

/// A thiscall call of `addr`: `this` in `ecx`, exactly `args` on the
/// stack (the callee pops them).
#[allow(clippy::must_use_candidate)] // a void original's result goes unread
pub fn thiscall<R: Out>(addr: u32, this: u32, args: &[u32]) -> R {
    typed(addr, Conv::Thiscall, this, 0, args)
}

/// A fastcall call of `addr`: the first two of `args` in `ecx` and `edx`
/// (zero when missing), the rest on the stack (the callee pops them).
#[allow(clippy::must_use_candidate)] // a void original's result goes unread
pub fn fastcall<R: Out>(addr: u32, args: &[u32]) -> R {
    let (ecx, edx) = (
        args.first().copied().unwrap_or(0),
        args.get(1).copied().unwrap_or(0),
    );
    typed(addr, Conv::Fastcall, ecx, edx, args.get(2..).unwrap_or(&[]))
}

/// A [`Conv::FastcallCallerPops`] call of `addr`: as [`fastcall`], the
/// caller popping the stack words.
#[allow(clippy::must_use_candidate)] // a void original's result goes unread
pub fn caller_pops<R: Out>(addr: u32, args: &[u32]) -> R {
    let (ecx, edx) = (
        args.first().copied().unwrap_or(0),
        args.get(1).copied().unwrap_or(0),
    );
    typed(
        addr,
        Conv::FastcallCallerPops,
        ecx,
        edx,
        args.get(2..).unwrap_or(&[]),
    )
}

/// Which per-thread scratch ([`Router::scratch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scratch {
    /// `ffx_bridge::Host::callee_scratch`.
    Bridge,
    /// `ffx_graphic::host::Host::scratch`.
    Graphic,
    /// `ffx_script`'s `NativeHost::scratch`.
    Script,
    /// A shim's per-thread block that the game reads after the shim
    /// returns (`TOGetChangeMacroAddress`'s folded macro text, a
    /// `thread_local!` in the hooked game).
    Shim,
}

/// The thread's scratch `slot` in game memory, when a router serves one.
#[must_use]
pub fn scratch(slot: Scratch) -> Option<u32> {
    with(|r| r.scratch(slot))
}

/// The current host's fixed-client pointer mapping, when available.
#[must_use]
pub fn logical_client_point(hwnd: u32, screen: (i32, i32)) -> Option<(i32, i32)> {
    with(|r| r.logical_client_point(hwnd, screen)).flatten()
}

/// What [`native`] hands its assembly (offsets fixed: the asm reads them).
#[cfg(target_arch = "x86")]
#[repr(C)]
struct NativeCall {
    addr: u32,         // 0
    ecx: u32,          // 4
    edx: u32,          // 8
    words: u32,        // 12
    stack: *const u32, // 16
    eax_out: u32,      // 20
    edx_out: u32,      // 24
    float: u32,        // 28: 0 none, 1 fstp dword, 2 fstp qword
    st0: [u32; 2],     // 32
    st: *const f64,    // 40
    sts: u32,          // 44
}

/// The call itself, in this process: loads `st` on the x87 stack, pushes
/// `stack` (last word first), sets `ecx` and `edx`, calls `addr`, puts
/// `esp` back (whoever popped), and reads `eax`, `edx` and, as `float`
/// says, `ST0`.
#[cfg(target_arch = "x86")]
#[must_use]
pub fn native(addr: u32, ecx: u32, edx: u32, stack: &[u32], st: &[f64], float: Float) -> Raw {
    #[allow(clippy::cast_possible_truncation)] // a 32-bit process
    let mut c = NativeCall {
        addr,
        ecx,
        edx,
        words: stack.len() as u32,
        stack: stack.as_ptr(),
        eax_out: 0,
        edx_out: 0,
        float: match float {
            Float::None => 0,
            Float::F32 => 1,
            Float::F64 => 2,
        },
        st0: [0; 2],
        st: st.as_ptr(),
        sts: st.len().min(7) as u32,
    };
    // SAFETY: `addr` is a function of this process taking these words and
    // registers by its convention (the caller's promise, as for the
    // transmuted calls this replaces). The callee keeps ebx, esi, edi and
    // ebp (every convention does), so `esp` comes back from edi whether
    // the callee popped its words or not; the x87 stack is empty here
    // (Rust keeps nothing in it) and left as the callee leaves it but for
    // the popped result.
    unsafe {
        std::arch::asm!(
            "push ebp",
            "push ebx",
            "push esi",
            "push edi",
            "mov ebx, eax",
            "mov edi, esp",
            "mov ecx, [ebx + 44]",
            "mov edx, [ebx + 40]",
            "2:",
            "test ecx, ecx",
            "jz 3f",
            "fld qword ptr [edx]",
            "add edx, 8",
            "dec ecx",
            "jmp 2b",
            "3:",
            "mov ecx, [ebx + 12]",
            "mov edx, [ebx + 16]",
            "4:",
            "test ecx, ecx",
            "jz 5f",
            "push dword ptr [edx + 4 * ecx - 4]",
            "dec ecx",
            "jmp 4b",
            "5:",
            "mov ecx, [ebx + 4]",
            "mov edx, [ebx + 8]",
            "call dword ptr [ebx]",
            "mov esp, edi",
            "mov [ebx + 20], eax",
            "mov [ebx + 24], edx",
            "mov ecx, [ebx + 28]",
            "cmp ecx, 1",
            "jne 6f",
            "fstp dword ptr [ebx + 32]",
            "jmp 7f",
            "6:",
            "cmp ecx, 2",
            "jne 7f",
            "fstp qword ptr [ebx + 32]",
            "7:",
            "pop edi",
            "pop esi",
            "pop ebx",
            "pop ebp",
            in("eax") &raw mut c,
            clobber_abi("C"),
        );
    }
    let st0 = match float {
        Float::None => 0.0,
        Float::F32 => f64::from(f32::from_bits(c.st0[0])),
        Float::F64 => f64::from_bits(u64::from(c.st0[1]) << 32 | u64::from(c.st0[0])),
    };
    Raw {
        eax: c.eax_out,
        edx: c.edx_out,
        st0,
    }
}

/// Off the game's architecture there is no native code to call: without a
/// router a call does nothing and returns zeros (said once on stderr).
#[cfg(not(target_arch = "x86"))]
#[must_use]
pub fn native(addr: u32, _: u32, _: u32, _: &[u32], _: &[f64], _: Float) -> Raw {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "ffx_bridge::route: no router on this thread; {addr:#010x} not called"
        );
    }
    Raw::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo(Vec<(u32, Conv, Args)>);

    impl Router for Echo {
        fn call(&mut self, addr: u32, conv: Conv, args: &Args, _: Float) -> Raw {
            self.0.push((addr, conv, args.clone()));
            Raw {
                eax: args.stack.iter().sum::<u32>() + args.ecx,
                edx: 7,
                st0: 1.5,
            }
        }
        fn call_x87(&mut self, _: u32, st: &[f64], _: Float) -> f64 {
            st.iter().sum()
        }
        fn read_bytes(&mut self, _: u32, out: &mut [u8]) {
            out.fill(0xab);
        }
        fn write_bytes(&mut self, _: u32, _: &[u8]) {}
        fn scratch(&mut self, _: Scratch) -> u32 {
            0x1234
        }
        fn frame_alloc(&mut self, _: u32) -> u32 {
            0
        }
        fn frame_free(&mut self, _: u32) {}
    }

    #[test]
    fn calls_reach_the_router() {
        let mut echo = Echo(Vec::new());
        {
            let p = NonNull::from(&mut echo as &mut dyn Router);
            // SAFETY: `echo` outlives the guard and is used only through it.
            let _g = unsafe { enter(p) };
            assert!(active());
            assert_eq!(cdecl::<u32>(0x10, &[1, 2]), 3);
            assert_eq!(thiscall::<u32>(0x20, 5, &[1]), 6);
            assert_eq!(fastcall::<u32>(0x30, &[4, 9, 1, 1]), 6);
            assert_eq!(cdecl::<u64>(0x10, &[1]), 7 << 32 | 1);
            assert!((cdecl::<f64>(0x10, &[]) - 1.5).abs() < f64::EPSILON);
            assert!((x87::<f64>(0x40, &[1.0, 2.0]) - 3.0).abs() < f64::EPSILON);
            assert_eq!(scratch(Scratch::Bridge), Some(0x1234));
        }
        assert!(!active());
        let (addr, conv, args) = &echo.0[2];
        assert_eq!(
            (*addr, *conv, args.ecx, args.edx),
            (0x30, Conv::Fastcall, 4, 9)
        );
        assert_eq!(args.stack, [1, 1]);
    }

    /// Lent words read as the slice they lend, a clone owns its own copy that
    /// outlives the original, and owned words survive a move of the `Words`.
    #[test]
    fn lent_words_read_as_the_slice() {
        let src = [7u32, 8, 9];
        let kept;
        {
            let lent = unsafe { Words::lent(&src) };
            assert_eq!(lent, src);
            assert_eq!(lent.len(), 3);
            assert_eq!(lent.first(), Some(&7));
            kept = lent.clone();
        }
        assert_eq!(kept, [7, 8, 9]);
        assert!(!std::ptr::eq(kept.as_ptr(), src.as_ptr()));
        let moved = Box::new(Words::from(vec![1, 2, 3, 4]));
        let again = *moved;
        assert_eq!(again, vec![1, 2, 3, 4]);
        assert!(Words::default().is_empty());
        let src = [1u32, 2];
        let mut written = unsafe { Words::lent(&src) };
        written[0] = 9;
        assert_eq!((written, src), (Words::from(vec![9, 2]), [1, 2]));
        assert!(unsafe { Words::lent(&[]) }.is_empty());
    }
}
