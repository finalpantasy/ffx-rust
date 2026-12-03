//! The back end on its own thread (`FFX_HOST_ASYNC_BACKEND`; docs/host.md,
//! "The render worker").
//!
//! [`AsyncBackend`] stands in front of a back end (the wgpu one): the
//! render thread, which runs the game's code and the D3D11 layer, writes
//! each call as a record ([`super::wire`]) into a byte slab and sends the
//! slab to a worker thread that owns the real back end and runs the calls
//! in order. What the render thread no longer does is the back end's own
//! work for each call: the draws' translation, the command encoder, the
//! queue submit, the surface's blit and present (about 4 to 6 ms of a
//! 4K frame in the busiest places).
//!
//! What it keeps in order:
//!
//! - Calls that return nothing (`op`, `release`, `present`) are records.
//!   A record's bytes are copied at the call: the game rewrites a mapped
//!   buffer right after `Unmap`, so a borrowed slice would be gone. An
//!   `Update` of [`BIG`] bytes or more (a 4K Flash image is 33 MB) goes in
//!   a slab of its own, taken from the big slabs the worker gave back: a
//!   new vector that size costs its pages' first touch (about 3 ms at
//!   33 MB) on the render thread. The worker gives every slab sent that
//!   way back to that pool, which is emptied once big updates stop
//!   ([`BIG_IDLE`]); before, a slab over 8 MB was dropped after its run
//!   and the next 4K image paid for a new one.
//! - Calls that return something the game uses (`create`, `read`, the
//!   swap chain's `GetBuffer` and `ResizeBuffers`, screenshots, the gate's
//!   read-backs) send the slab, then a request, and wait for the reply: the
//!   worker has run everything before it. Each is tallied
//!   ([`crate::perf::sync_call`] names them) so a steady state with any
//!   shows in the profile.
//! - A query's data is answered here: `EVENT` is done at once (its record
//!   is a `Flush`, as the back end submits at an event), the timestamps are
//!   the back end's fake clock.
//! - `present` returns at once with `S_OK`; the render thread then waits,
//!   after the layer's lock is released ([`wait_for_pending_present`], run
//!   by [`super::method`]), until the worker has finished the frame before
//!   this one: one frame in the queue, so the game cannot run ahead of the
//!   display by more. A worker that failed (a lost device, a run that
//!   stopped waiting for the GPU) makes the next `present` return `E_FAIL`
//!   and asks the run to stop, as a failing present does without the
//!   worker.
//!
//! The picture does not change: the worker runs the same calls in the same
//! order on the same back end. The cadence stamp the pacing report takes
//! (`pacing start`) moves to the worker's `present`, so its intervals are
//! the display's, not the render thread's.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use ffx_gfx::Subresource;

use super::wire::{self, Dec, Enc, OpState, Unmapped};
use super::{Backend, Create, Op, S_OK, SwapChainDesc};
use crate::com::E_FAIL;
use crate::exec::Shared;

/// A slab goes to the worker at this size, or at a `Present` or a `Flush`.
const SLAB: usize = 64 * 1024;
/// Messages the queue holds before the render thread waits in `send`
/// (the frames' own limit is [`wait_for_pending_present`]'s).
const QUEUE: usize = 256;
/// A recycled normal slab bigger than this is dropped, not kept.
const KEEP: usize = 8 << 20;
/// An `Update` with this many bytes or more goes in a big slab of its own.
const BIG: usize = 1 << 20;
/// The big slabs given back are dropped after this many presents without
/// a big `Update` (the 4K menu closed).
const BIG_IDLE: u32 = 120;

/// Whether an [`AsyncBackend`] is in front of the back end: the render
/// thread's flip no longer ends when the frame is shown, so the pacing
/// stamp is the worker's ([`crate::clock`]).
static STAMPS_FROM_WORKER: AtomicBool = AtomicBool::new(false);

/// Whether the worker takes the pacing report's flip stamps.
pub(crate) fn worker_stamps() -> bool {
    STAMPS_FROM_WORKER.load(Ordering::Relaxed)
}

/// The three words of the request that need none: what the render thread
/// asks of the worker and waits for.
enum Req {
    Device(SwapChainDesc, u32),
    BackBuffer(u32),
    Resize(u32, u32, u32, u32),
    Association(u32, u32),
    /// An encoded `CREATE` record.
    Create(Vec<u8>),
    Read {
        id: u32,
        sub: u32,
        row: u32,
        out: Vec<u8>,
    },
    Image,
    Texture(u32, [u32; 11]),
    Object(u32),
    /// Nothing: the reply says the queue before it has run.
    Drain,
}

enum Reply {
    Hr(u32),
    Size(Option<(u32, u32)>),
    Read(bool, Vec<u8>),
    Image(Option<(u32, u32, Vec<u8>)>),
    Texture(Option<Vec<Subresource>>),
    Object(Option<usize>),
    Done,
}

enum Msg {
    /// Records, in order.
    Records(Vec<u8>),
    /// Records in a big slab ([`AsyncBackend::send_big`]): it goes back to
    /// the big pool, whatever its size.
    Big(Vec<u8>),
    Req(Req, Instant),
}

/// What the render thread and the worker share.
struct State {
    /// The worker's `present` failed, or the worker is gone.
    failed: AtomicBool,
    /// Frames the worker has finished (`present` returned).
    done: AtomicU64,
    /// The back end's back buffer, `width << 32 | height`; 0: none.
    size: AtomicU64,
    aspect: AtomicBool,
    /// Wakes a render thread waiting for `done`.
    lock: Mutex<()>,
    cv: Condvar,
}

impl State {
    fn wake(&self) {
        let _g = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.cv.notify_all();
    }

    fn publish(&self, b: &dyn Backend) {
        let size = b
            .back_buffer_size()
            .map_or(0, |(w, h)| u64::from(w) << 32 | u64::from(h));
        self.size.store(size, Ordering::Release);
        self.aspect
            .store(b.preserves_present_aspect(), Ordering::Release);
    }
}

thread_local! {
    /// The frame the render thread must see finished before it goes on
    /// ([`AsyncBackend::present`]), taken by [`wait_for_pending_present`].
    static PENDING_WAIT: RefCell<Option<(Arc<State>, u64)>> = const { RefCell::new(None) };
}

/// Waits, if the last `present` on this thread asked for it, until the
/// worker has finished the frame before it (a wait on the surface: the
/// render thread's `render_wait`, not its busy time). Called by
/// [`super::method`] with the layer's lock released: the main thread and
/// the mods' overlay take that lock too.
pub(super) fn wait_for_pending_present() {
    let Some((st, target)) = PENDING_WAIT.with(|p| p.borrow_mut().take()) else {
        return;
    };
    if st.done.load(Ordering::Acquire) >= target {
        return;
    }
    let t = Instant::now();
    let mut g = st
        .lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while st.done.load(Ordering::Acquire) < target
        && !st.failed.load(Ordering::Acquire)
        && !super::stop_requested()
    {
        g = match st.cv.wait_timeout(g, Duration::from_millis(20)) {
            Ok((g, _)) => g,
            Err(p) => p.into_inner().0,
        };
    }
    drop(g);
    crate::perf::tally("async_present_waits", 1);
    crate::perf::blocked("gfx_async_wait", 0, 0, false, t, t.elapsed());
}

/// A hook the worker runs before each message: tests make it slow and
/// uneven.
pub type Jitter = Box<dyn FnMut() + Send>;

/// What a test changes about the worker.
pub struct Tuning {
    /// Run before each message the worker takes.
    pub jitter: Option<Jitter>,
    /// What a failed worker calls to stop the run
    /// ([`super::request_stop`]; a test counts the calls instead).
    pub stop: fn(),
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            jitter: None,
            stop: super::request_stop,
        }
    }
}

/// The back end on a worker thread; see the module's description.
pub struct AsyncBackend {
    name: &'static str,
    tx: Option<SyncSender<Msg>>,
    rx: Receiver<Reply>,
    spare: Receiver<Vec<u8>>,
    /// Big slabs the worker gave back ([`BIG`]).
    big: Receiver<Vec<u8>>,
    /// Presents since the last big `Update`.
    big_idle: u32,
    slab: RefCell<Enc>,
    st: Arc<State>,
    handle: Option<std::thread::JoinHandle<()>>,
    /// Frames queued so far.
    submitted: u64,
    /// Requests that waited for the worker.
    requests: Cell<u64>,
    stop: fn(),
    /// The kind of each query (`D3D11_QUERY`), for what is answered here.
    queries: HashMap<u32, u32>,
    clock: u64,
}

impl AsyncBackend {
    /// `inner` run on a new thread. `run` is the run whose pacing report
    /// the worker stamps.
    #[must_use]
    pub fn new(inner: Box<dyn Backend>, run: Weak<Shared>) -> Self {
        Self::with_tuning(inner, run, Tuning::default())
    }

    /// `inner` on a worker with no run to stamp or stop (the replays and
    /// the examples).
    #[must_use]
    pub fn detached(inner: Box<dyn Backend>) -> Self {
        Self::new(inner, Weak::new())
    }

    /// As [`AsyncBackend::new`], with `tuning`.
    #[must_use]
    pub fn with_tuning(inner: Box<dyn Backend>, run: Weak<Shared>, tuning: Tuning) -> Self {
        let name = inner.name();
        let st = Arc::new(State {
            failed: AtomicBool::new(false),
            done: AtomicU64::new(0),
            size: AtomicU64::new(0),
            aspect: AtomicBool::new(false),
            lock: Mutex::new(()),
            cv: Condvar::new(),
        });
        let (tx, rx) = sync_channel(QUEUE);
        let (reply_tx, reply_rx) = channel();
        let (spare_tx, spare_rx) = channel();
        let (big_tx, big_rx) = channel();
        let worker = Worker {
            b: inner,
            rx,
            reply: reply_tx,
            spare: spare_tx,
            big: big_tx,
            st: Arc::clone(&st),
            run,
            jitter: tuning.jitter,
            stop: tuning.stop,
            state: OpState::default(),
        };
        let handle = std::thread::Builder::new()
            .name("ffx-gfx-worker".into())
            .spawn(move || worker.run())
            .ok();
        if handle.is_some() {
            STAMPS_FROM_WORKER.store(true, Ordering::Relaxed);
        } else {
            st.failed.store(true, Ordering::Release);
        }
        Self {
            name,
            tx: Some(tx),
            rx: reply_rx,
            spare: spare_rx,
            big: big_rx,
            big_idle: 0,
            slab: RefCell::new(Enc::default()),
            st,
            handle,
            submitted: 0,
            requests: Cell::new(0),
            stop: tuning.stop,
            queries: HashMap::new(),
            clock: 0,
        }
    }

    /// Whether the worker is gone or failed.
    fn dead(&self) -> bool {
        self.st.failed.load(Ordering::Acquire)
    }

    /// Sends the slab on.
    fn send_slab(&self) {
        let mut slab = self.slab.borrow_mut();
        if slab.0.is_empty() {
            return;
        }
        let next = self.spare.try_recv().unwrap_or_default();
        let full = std::mem::replace(&mut slab.0, next);
        drop(slab);
        if let Some(tx) = &self.tx
            && tx.send(Msg::Records(full)).is_err()
        {
            self.st.failed.store(true, Ordering::Release);
        }
    }

    /// Sends `op`, an `Update` of `len` bytes, in a big slab of its own,
    /// after the slab before it.
    fn send_big(&mut self, op: &Op<'_>, len: usize) {
        self.send_slab();
        self.big_idle = 0;
        // a slab the worker gave back that holds it (a smaller one is
        // dropped), else a new one
        let buf = std::iter::from_fn(|| self.big.try_recv().ok())
            .find(|b| b.capacity() >= len + 64)
            .unwrap_or_else(|| Vec::with_capacity(len + 64));
        crate::perf::tally("async_big_updates", 1);
        let mut slab = self.slab.borrow_mut();
        let small = std::mem::replace(&mut slab.0, buf);
        wire::encode_op(&mut slab, op, Unmapped::Direct);
        let full = std::mem::replace(&mut slab.0, small);
        drop(slab);
        if let Some(tx) = &self.tx
            && tx.send(Msg::Big(full)).is_err()
        {
            self.st.failed.store(true, Ordering::Release);
        }
    }

    /// Sends the slab if it is big enough.
    fn maybe_send(&self) {
        if self.slab.borrow().0.len() >= SLAB {
            self.send_slab();
        }
    }

    /// The slab, then `req`, and its reply (`None`: the worker is gone).
    fn ask(&self, what: &'static str, req: Req) -> Option<Reply> {
        crate::perf::sync_call(what);
        self.requests.set(self.requests.get() + 1);
        self.send_slab();
        let tx = self.tx.as_ref()?;
        let t = Instant::now();
        if tx.send(Msg::Req(req, t)).is_err() {
            self.st.failed.store(true, Ordering::Release);
            return None;
        }
        let reply = crate::platform::wait_answering(&self.rx);
        crate::perf::tally(
            "ask_wait_us",
            u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX),
        );
        if let Ok(r) = reply {
            Some(r)
        } else {
            self.st.failed.store(true, Ordering::Release);
            None
        }
    }

    /// Everything sent so far has run.
    pub fn drain(&self) {
        let _ = self.ask("drain", Req::Drain);
    }

    /// Requests that waited for the worker so far (a steady state has
    /// none).
    #[must_use]
    pub fn requests(&self) -> u64 {
        self.requests.get()
    }

    /// Frames the worker has finished.
    #[must_use]
    pub fn frames_done(&self) -> u64 {
        self.st.done.load(Ordering::Acquire)
    }
}

impl Drop for AsyncBackend {
    fn drop(&mut self) {
        self.send_slab();
        // the worker leaves its loop at the closed queue, and drops the
        // back end on its own thread
        self.tx = None;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        STAMPS_FROM_WORKER.store(false, Ordering::Relaxed);
    }
}

impl Backend for AsyncBackend {
    fn name(&self) -> &'static str {
        self.name
    }

    fn create_device(&mut self, desc: &SwapChainDesc, flags: u32) -> u32 {
        match self.ask("create_device", Req::Device(*desc, flags)) {
            Some(Reply::Hr(hr)) => hr,
            _ => E_FAIL,
        }
    }

    fn back_buffer(&mut self, id: u32) -> u32 {
        match self.ask("back_buffer", Req::BackBuffer(id)) {
            Some(Reply::Hr(hr)) => hr,
            _ => E_FAIL,
        }
    }

    fn resize_buffers(
        &mut self,
        id: u32,
        width: u32,
        height: u32,
        format: u32,
    ) -> Option<(u32, u32)> {
        match self.ask("resize_buffers", Req::Resize(id, width, height, format)) {
            Some(Reply::Size(s)) => s,
            _ => None,
        }
    }

    fn window_association(&mut self, window: u32, flags: u32) -> u32 {
        match self.ask("window_association", Req::Association(window, flags)) {
            Some(Reply::Hr(hr)) => hr,
            _ => E_FAIL,
        }
    }

    fn create(&mut self, id: u32, what: &Create<'_>) -> u32 {
        let mut e = Enc::default();
        wire::encode_create(&mut e, id, what);
        let hr = match self.ask("create", Req::Create(e.0)) {
            Some(Reply::Hr(hr)) => hr,
            _ => E_FAIL,
        };
        if let Create::Query(d) = what
            && hr >> 31 == 0
        {
            self.queries.insert(id, d[0]);
        }
        hr
    }

    fn release(&mut self, id: u32) {
        self.slab.borrow_mut().u8(wire::RELEASE).u32(id);
        self.maybe_send();
    }

    fn op(&mut self, op: &Op<'_>) {
        if let Op::Update(_, _, _, data, _, _) = op
            && data.len() >= BIG
        {
            self.send_big(op, data.len());
            return;
        }
        wire::encode_op(&mut self.slab.borrow_mut(), op, Unmapped::Direct);
        if matches!(op, Op::Flush) {
            self.send_slab();
        } else {
            self.maybe_send();
        }
    }

    fn read(&mut self, id: u32, sub: u32, row: u32, out: &mut [u8]) -> bool {
        let req = Req::Read {
            id,
            sub,
            row,
            out: out.to_vec(),
        };
        match self.ask("read", req) {
            Some(Reply::Read(true, data)) => {
                let n = data.len().min(out.len());
                out[..n].copy_from_slice(&data[..n]);
                true
            }
            _ => false,
        }
    }

    fn query_data(&mut self, id: u32, out: &mut [u8]) -> u32 {
        out.fill(0);
        match self.queries.get(&id) {
            // EVENT: done, the commands before it submitted
            Some(0) => {
                self.op(&Op::Flush);
                put(out, &1u32.to_le_bytes());
            }
            // TIMESTAMP: a 1 GHz clock, a millisecond a query
            Some(2) => {
                self.clock += 1_000_000;
                put(out, &self.clock.to_le_bytes());
            }
            // TIMESTAMP_DISJOINT: 1 GHz, not disjoint
            Some(3) => put(out, &1_000_000_000u64.to_le_bytes()),
            Some(_) => {}
            None => return E_FAIL,
        }
        S_OK
    }

    fn present(&mut self, sync: u32, flags: u32) -> u32 {
        if self.dead() {
            (self.stop)();
            return E_FAIL;
        }
        self.slab
            .borrow_mut()
            .u8(wire::PRESENT)
            .u32(sync)
            .u32(flags);
        self.send_slab();
        self.submitted += 1;
        // the big slabs go once big updates have stopped
        self.big_idle = self.big_idle.saturating_add(1);
        if self.big_idle > BIG_IDLE {
            while self.big.try_recv().is_ok() {}
        }
        // one frame behind: the render thread records the next one while
        // the worker runs this
        let target = self.submitted - 1;
        PENDING_WAIT.with(|p| *p.borrow_mut() = Some((Arc::clone(&self.st), target)));
        S_OK
    }

    fn xr_present(&mut self, _: &crate::xr::Frame) {}

    fn back_buffer_size(&self) -> Option<(u32, u32)> {
        let s = self.st.size.load(Ordering::Acquire);
        (s != 0).then(|| {
            (
                u32::try_from(s >> 32).unwrap_or(0),
                u32::try_from(s & 0xffff_ffff).unwrap_or(0),
            )
        })
    }

    fn preserves_present_aspect(&self) -> bool {
        self.st.aspect.load(Ordering::Acquire)
    }

    fn back_buffer_image(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        match self.ask("back_buffer_image", Req::Image) {
            Some(Reply::Image(i)) => i,
            _ => None,
        }
    }

    fn read_texture(&mut self, id: u32, desc: &[u32; 11]) -> Option<Vec<Subresource>> {
        match self.ask("read_texture", Req::Texture(id, *desc)) {
            Some(Reply::Texture(t)) => t,
            _ => None,
        }
    }

    fn object(&self, id: u32) -> Option<usize> {
        match self.ask("object", Req::Object(id)) {
            Some(Reply::Object(o)) => o,
            _ => None,
        }
    }
}

fn put(out: &mut [u8], b: &[u8]) {
    let n = b.len().min(out.len());
    out[..n].copy_from_slice(&b[..n]);
}

/// The worker's side.
struct Worker {
    b: Box<dyn Backend>,
    rx: Receiver<Msg>,
    reply: Sender<Reply>,
    spare: Sender<Vec<u8>>,
    big: Sender<Vec<u8>>,
    st: Arc<State>,
    run: Weak<Shared>,
    jitter: Option<Jitter>,
    stop: fn(),
    state: OpState,
}

impl Worker {
    fn run(mut self) {
        crate::perf::mark_gfx_worker();
        let st = Arc::clone(&self.st);
        let stop = self.stop;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.pump()));
        if outcome.is_err() {
            crate::log::note("gfx: the render worker panicked; the run stops");
            st.failed.store(true, Ordering::Release);
            stop();
        }
        // the back end goes with this thread, after the queue is empty
        st.wake();
    }

    fn pump(&mut self) {
        while let Ok(msg) = self.rx.recv() {
            if let Some(j) = self.jitter.as_mut() {
                j();
            }
            let _span = crate::perf::span(crate::perf::Kind::GfxWorker);
            match msg {
                Msg::Records(buf) => self.records(buf, false),
                Msg::Big(buf) => self.records(buf, true),
                Msg::Req(req, sent) => {
                    crate::perf::tally(
                        "ask_queue_us",
                        u64::try_from(sent.elapsed().as_micros()).unwrap_or(u64::MAX),
                    );
                    let t = Instant::now();
                    self.request(req);
                    crate::perf::tally(
                        "ask_run_us",
                        u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX),
                    );
                }
            }
        }
    }

    fn records(&mut self, buf: Vec<u8>, big: bool) {
        let mut d = Dec { b: &buf, at: 0 };
        while d.at < buf.len() {
            let ok = match d.u8() {
                Some(wire::OP) => wire::play_op(&mut d, self.b.as_mut(), &mut self.state),
                Some(wire::RELEASE) => d.u32().map(|id| self.b.release(id)),
                Some(wire::PRESENT) => match (d.u32(), d.u32()) {
                    (Some(sync), Some(flags)) => {
                        self.present(sync, flags);
                        Some(())
                    }
                    _ => None,
                },
                _ => None,
            };
            if ok.is_none() {
                // a record the encoder wrote and the decoder cannot read:
                // a bug, not a state to go on from
                crate::log::note("gfx: the render worker met a bad record; the run stops");
                self.st.failed.store(true, Ordering::Release);
                (self.stop)();
                break;
            }
        }
        let mut buf = buf;
        buf.clear();
        // a slab that went out as a big one comes back to the big pool;
        // the others keep the small spares' rule ([`KEEP`])
        if big {
            let _ = self.big.send(buf);
        } else if buf.capacity() <= KEEP {
            let _ = self.spare.send(buf);
        }
    }

    fn present(&mut self, sync: u32, flags: u32) {
        let hr = self.b.present(sync, flags);
        self.st.publish(self.b.as_ref());
        if hr >> 31 != 0 {
            self.st.failed.store(true, Ordering::Release);
            (self.stop)();
        }
        // the frame is on its way to the display: the pacing report's stamp
        if let Some(shared) = self.run.upgrade() {
            shared.clock.pacing.record(crate::pacing::Event::FlipReturn);
        }
        self.st.done.fetch_add(1, Ordering::AcqRel);
        self.st.wake();
    }

    fn request(&mut self, req: Req) {
        let r = match req {
            Req::Device(desc, flags) => {
                let hr = self.b.create_device(&desc, flags);
                self.st.publish(self.b.as_ref());
                Reply::Hr(hr)
            }
            Req::BackBuffer(id) => {
                let hr = self.b.back_buffer(id);
                self.st.publish(self.b.as_ref());
                Reply::Hr(hr)
            }
            Req::Resize(id, w, h, f) => {
                let s = self.b.resize_buffers(id, w, h, f);
                self.st.publish(self.b.as_ref());
                Reply::Size(s)
            }
            Req::Association(window, flags) => Reply::Hr(self.b.window_association(window, flags)),
            Req::Create(bytes) => {
                let mut d = Dec { b: &bytes, at: 0 };
                let hr = match (d.u8(), d.u32()) {
                    (Some(wire::CREATE), Some(id)) => {
                        wire::decode_create(&mut d, |what| self.b.create(id, what))
                    }
                    _ => None,
                };
                Reply::Hr(hr.unwrap_or(E_FAIL))
            }
            Req::Read {
                id,
                sub,
                row,
                mut out,
            } => {
                let ok = self.b.read(id, sub, row, &mut out);
                Reply::Read(ok, out)
            }
            Req::Image => Reply::Image(self.b.back_buffer_image()),
            Req::Texture(id, desc) => Reply::Texture(self.b.read_texture(id, &desc)),
            Req::Object(id) => Reply::Object(self.b.object(id)),
            Req::Drain => Reply::Done,
        };
        let _ = self.reply.send(r);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;
    use std::thread::ThreadId;

    use super::super::wire::tests::{Rng, SHAPES, describe, with_op};
    use super::*;

    /// What the recording back end saw, in order.
    type Calls = Arc<Mutex<Vec<String>>>;

    /// A back end that writes its calls down; can be slow, fail, panic.
    struct Rec {
        calls: Calls,
        /// A `Present` takes this long.
        present_takes: Duration,
        /// `Present` number (from 1) that fails, with this `HRESULT`.
        fail_at: Option<(u32, u32)>,
        /// An `Op::Begin(id)` with this id panics.
        panic_on: Option<u32>,
        presents: u32,
        dropped_on: Arc<Mutex<Option<ThreadId>>>,
    }

    impl Rec {
        fn new() -> (Self, Calls) {
            let calls = Calls::default();
            (
                Self {
                    calls: Arc::clone(&calls),
                    present_takes: Duration::ZERO,
                    fail_at: None,
                    panic_on: None,
                    presents: 0,
                    dropped_on: Arc::default(),
                },
                calls,
            )
        }
        fn note(&self, s: String) {
            self.calls.lock().unwrap().push(s);
        }
    }

    impl Drop for Rec {
        fn drop(&mut self) {
            *self.dropped_on.lock().unwrap() = Some(std::thread::current().id());
        }
    }

    impl Backend for Rec {
        fn name(&self) -> &'static str {
            "rec"
        }
        fn create_device(&mut self, d: &SwapChainDesc, f: u32) -> u32 {
            self.note(format!("device {:?} {f}", d.0));
            0
        }
        fn back_buffer(&mut self, id: u32) -> u32 {
            self.note(format!("bb {id}"));
            0
        }
        fn create(&mut self, id: u32, what: &Create<'_>) -> u32 {
            self.note(format!("create {id} {what:?}"));
            0
        }
        fn release(&mut self, id: u32) {
            self.note(format!("release {id}"));
        }
        fn op(&mut self, op: &Op<'_>) {
            if let (Op::Begin(id), Some(p)) = (op, self.panic_on)
                && *id == p
            {
                panic!("a test back end that panics");
            }
            self.note(describe(op));
        }
        fn read(&mut self, id: u32, sub: u32, row: u32, out: &mut [u8]) -> bool {
            self.note(format!("read {id} {sub} {row} {}", out.len()));
            out.fill(9);
            true
        }
        fn query_data(&mut self, _: u32, _: &mut [u8]) -> u32 {
            self.note("query_data (never: answered by the queue)".into());
            0
        }
        fn present(&mut self, s: u32, f: u32) -> u32 {
            std::thread::sleep(self.present_takes);
            self.presents += 1;
            self.note(format!("present {s} {f}"));
            match self.fail_at {
                Some((n, hr)) if n == self.presents => hr,
                _ => 0,
            }
        }
        fn back_buffer_size(&self) -> Option<(u32, u32)> {
            Some((1280, 720))
        }
        fn preserves_present_aspect(&self) -> bool {
            true
        }
        fn back_buffer_image(&mut self) -> Option<(u32, u32, Vec<u8>)> {
            self.note("image".into());
            Some((1, 1, vec![1, 2, 3, 4]))
        }
    }

    /// A stop that counts instead of stopping the test binary's run.
    static STOPS: AtomicU32 = AtomicU32::new(0);
    fn count_stop() {
        STOPS.fetch_add(1, Ordering::SeqCst);
    }

    fn started(rec: Rec) -> AsyncBackend {
        AsyncBackend::with_tuning(
            Box::new(rec),
            Weak::new(),
            Tuning {
                jitter: None,
                stop: count_stop,
            },
        )
    }

    /// A request returns only when everything queued before it has run.
    #[test]
    fn a_request_waits_for_the_queued_calls() {
        let (rec, calls) = Rec::new();
        let mut b = AsyncBackend::with_tuning(
            Box::new(rec),
            Weak::new(),
            Tuning {
                // a slow worker: every message takes 2 ms
                jitter: Some(Box::new(|| std::thread::sleep(Duration::from_millis(2)))),
                stop: count_stop,
            },
        );
        let n = 60;
        for i in 0..n {
            b.op(&Op::Topology(i));
            // a flush sends the slab: many small messages
            if i % 6 == 5 {
                b.op(&Op::Flush);
            }
        }
        let queued = n as usize + n as usize / 6;
        assert!(calls.lock().unwrap().len() < queued, "the worker is slow");
        let mut out = [0u8; 3];
        assert!(b.read(5, 1, 2, &mut out));
        assert_eq!(out, [9, 9, 9]);
        let log = calls.lock().unwrap();
        assert_eq!(log.len(), queued + 1, "all the calls, then the read");
        assert!(log[queued].starts_with("read 5 1 2 3"));
        assert_eq!(log[0], "Topology(0)");
    }

    /// The game rewrites a mapped buffer right after `Unmap`: the queue
    /// holds the bytes it was given.
    #[test]
    fn bytes_are_copied_at_the_call() {
        let (rec, calls) = Rec::new();
        let mut b = started(rec);
        let mut data = vec![7u8; 100_000];
        b.op(&Op::Unmapped(3, 0, 0, 0, &data, None));
        data.fill(0xee);
        let mut ring = vec![1u8; 4096];
        b.op(&Op::Unmapped(4, 0, 0, 0, &ring, Some(&[(10, 20)])));
        ring.fill(0xee);
        let mut tex = vec![5u8; 64];
        b.op(&Op::Update(6, 0, None, &tex, 16, 0));
        tex.fill(0xee);
        b.drain();
        let log = calls.lock().unwrap();
        assert!(log[0].contains("len 100000") && log[0].contains("[7, 7, 7"));
        assert!(!log[0].contains("238"));
        assert!(log[1].contains("[1, 1, 1"), "{}", log[1]);
        assert!(!log[2].contains("238") && log[2].contains("5, 5, 5"));
    }

    /// A big image's `Update` goes in a big slab between the calls around
    /// it, in order, with its bytes as they were at the call; the big slab
    /// comes back for the next one and is let go once they stop.
    #[test]
    fn a_big_update_keeps_its_place_and_its_slab_comes_back() {
        let (rec, calls) = Rec::new();
        let mut b = started(rec);
        // past BIG (a 4K image is 33 MB; the test back end prints the bytes)
        let mut image = vec![9u8; BIG + 4096];
        for frame in 0..3u8 {
            b.op(&Op::Update(6, 0, None, &[frame; 64], 16, 0));
            image[0] = frame;
            b.op(&Op::Update(7, 0, None, &image, 16, 0));
            image.fill(0xee);
            b.op(&Op::Update(8, 0, None, &[frame; 64], 16, 0));
            assert_eq!(b.present(1, 0), S_OK);
            wait_for_pending_present();
            image.fill(9);
        }
        b.drain();
        {
            let log = calls.lock().unwrap();
            let ups: Vec<&String> = log.iter().filter(|l| l.starts_with("Update")).collect();
            assert_eq!(ups.len(), 9, "{ups:?}");
            for (frame, three) in ups.chunks(3).enumerate() {
                assert!(three[0].starts_with("Update(6"), "{}", three[0]);
                assert!(
                    three[1].starts_with("Update(7")
                        && three[1].contains(&format!("[{frame}, 9, 9")),
                    "{}",
                    three[1]
                );
                assert!(!three[1].contains("238"));
                assert!(three[2].starts_with("Update(8"), "{}", three[2]);
            }
        }
        // the worker gave the big slab back after each run: it is reused
        let back = std::iter::from_fn(|| b.big.try_recv().ok()).count();
        // (at least one is reused; at most one for each frame, when the
        // worker had not given the one before back yet: that depends on
        // the two threads' timing)
        assert!((1..=3).contains(&back), "{back} big slabs went round");
        // nothing big for longer than BIG_IDLE presents: the pool is empty
        b.op(&Op::Update(7, 0, None, &image, 16, 0));
        for _ in 0..=BIG_IDLE {
            assert_eq!(b.present(1, 0), S_OK);
            wait_for_pending_present();
        }
        b.drain();
        assert!(b.big.try_recv().is_err());
    }

    /// A normal slab grown to between 1 and 8 MB by a large record that is
    /// not a big `Update` still goes back to the small spares, not to the
    /// big pool.
    #[test]
    fn a_normal_slab_grown_past_one_megabyte_stays_a_spare() {
        let (rec, _calls) = Rec::new();
        let mut b = started(rec);
        let data = vec![5u8; 2 << 20];
        b.op(&Op::Unmapped(3, 0, 16, 0, &data, None));
        b.drain();
        // the worker has run the slab and given it back
        let spare =
            std::iter::from_fn(|| b.spare.try_recv().ok()).find(|s| s.capacity() >= data.len());
        assert!(spare.is_some(), "the grown slab is a spare again");
        assert!(b.big.try_recv().is_err());
    }

    /// Random delays in the worker, a long random sequence of every shape
    /// of call, presents and requests among them: the back end sees the
    /// calls the layer made, in the same order, with the same bytes.
    #[test]
    fn random_worker_delays_keep_the_order_and_the_bytes() {
        for seed in [1u64, 2, 3] {
            let (rec, calls) = Rec::new();
            let (mut direct, direct_calls) = Rec::new();
            let mut jitter = Rng(seed * 0x9e37_79b9);
            let mut b = AsyncBackend::with_tuning(
                Box::new(rec),
                Weak::new(),
                Tuning {
                    jitter: Some(Box::new(move || {
                        // mostly nothing, now and then a pause
                        if jitter.below(4) == 0 {
                            std::thread::sleep(Duration::from_micros(jitter.below(600) as u64));
                        }
                    })),
                    stop: count_stop,
                },
            );
            let mut r = Rng(seed);
            for i in 0..3000u32 {
                match r.below(60) {
                    0 => {
                        let (hr, hd) = (b.present(1, 0), direct.present(1, 0));
                        assert_eq!((hr, hd), (S_OK, 0));
                        wait_for_pending_present();
                    }
                    1 => {
                        let mut a = [0u8; 4];
                        let mut d = [0u8; 4];
                        assert_eq!(b.read(i, 0, 4, &mut a), direct.read(i, 0, 4, &mut d));
                        assert_eq!(a, d);
                    }
                    2 => {
                        b.release(i);
                        direct.release(i);
                    }
                    3 => {
                        let c = Create::Query([2, 0]);
                        assert_eq!(b.create(i, &c), direct.create(i, &c));
                    }
                    _ => with_op(&mut r, i as usize, |op| {
                        // the layer's own ops are never `Begin` with the
                        // test back end's panicking id (none set here)
                        b.op(op);
                        direct.op(op);
                    }),
                }
            }
            b.drain();
            let (got, want) = (calls.lock().unwrap(), direct_calls.lock().unwrap());
            assert_eq!(got.len(), want.len(), "seed {seed}");
            for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
                assert_eq!(g, w, "seed {seed} call {i}");
            }
        }
    }

    /// The steady state of a frame asks the worker for nothing: ops,
    /// releases, presents, both clocks and the event query are answered or
    /// queued here.
    #[test]
    fn a_steady_frame_makes_no_request() {
        let (rec, calls) = Rec::new();
        let mut b = started(rec);
        for (id, kind) in [(1u32, 0u32), (2, 2), (3, 3)] {
            assert_eq!(b.create(id, &Create::Query([kind, 0])), S_OK);
        }
        let before = b.requests();
        let mut r = Rng(5);
        for frame in 0..30 {
            for s in 0..SHAPES {
                with_op(&mut r, s + frame, |op| b.op(op));
            }
            let mut out = [0u8; 8];
            // the event: done, a flush queued
            assert_eq!(b.query_data(1, &mut out), S_OK);
            assert_eq!(out[0], 1);
            // timestamps: the fake clock, a millisecond a query
            assert_eq!(b.query_data(2, &mut out), S_OK);
            assert_eq!(u64::from_le_bytes(out), 1_000_000 * (frame as u64 + 1));
            let mut dj = [0u8; 8];
            assert_eq!(b.query_data(3, &mut dj), S_OK);
            assert_eq!(u64::from_le_bytes(dj), 1_000_000_000);
            assert_eq!(b.query_data(99, &mut out), E_FAIL);
            assert_eq!(b.present(1, 0), S_OK);
            wait_for_pending_present();
            if frame > 0 {
                // the worker publishes before it counts the frame done
                assert_eq!(b.back_buffer_size(), Some((1280, 720)));
            }
            let _ = b.preserves_present_aspect();
        }
        assert_eq!(b.requests(), before, "no round trip in the steady state");
        b.drain();
        let log = calls.lock().unwrap();
        assert_eq!(log.iter().filter(|l| l.starts_with("present")).count(), 30);
        assert!(!log.iter().any(|l| l.starts_with("query_data")));
        assert!(log.iter().filter(|l| *l == "Flush").count() >= 30);
    }

    /// The render thread is held to one frame behind the worker, and the
    /// wait is not in `present`.
    #[test]
    fn present_returns_at_once_and_the_wait_keeps_one_frame_behind() {
        let (mut rec, _calls) = Rec::new();
        rec.present_takes = Duration::from_millis(30);
        let mut b = started(rec);
        let t = Instant::now();
        for frame in 0..5u32 {
            b.op(&Op::Topology(frame));
            let p = Instant::now();
            assert_eq!(b.present(1, 0), S_OK);
            assert!(p.elapsed() < Duration::from_millis(10), "present queues");
            wait_for_pending_present();
            // one frame behind: this one may be running, the one before
            // it is done
            assert!(
                b.frames_done() >= u64::from(frame),
                "frame {frame}: {}",
                b.frames_done()
            );
        }
        // five frames of 30 ms, the last still running or just done
        assert!(
            t.elapsed() >= Duration::from_millis(30 * 4),
            "{:?}",
            t.elapsed()
        );
        assert!(t.elapsed() < Duration::from_millis(30 * 5 + 200));
    }

    /// A worker whose present fails: the next `present` returns `E_FAIL`
    /// and asks the run to stop.
    #[test]
    fn a_failed_present_fails_the_next_one_and_stops_the_run() {
        let (mut rec, _calls) = Rec::new();
        // the 2nd present: a lost device (DXGI_ERROR_DEVICE_REMOVED)
        rec.fail_at = Some((2, 0x887a_0005));
        let mut b = started(rec);
        let stops = STOPS.load(Ordering::SeqCst);
        assert_eq!(b.present(1, 0), S_OK);
        wait_for_pending_present();
        assert_eq!(b.present(1, 0), S_OK);
        wait_for_pending_present();
        // the worker has the failure by the time the frame behind is done
        b.drain();
        assert_eq!(b.present(1, 0), E_FAIL);
        assert!(STOPS.load(Ordering::SeqCst) > stops);
    }

    /// A worker that panics neither hangs the render thread nor goes
    /// unreported.
    #[test]
    fn a_panicking_worker_is_reported_and_does_not_hang() {
        let (mut rec, _calls) = Rec::new();
        rec.panic_on = Some(77);
        let mut b = started(rec);
        let stops = STOPS.load(Ordering::SeqCst);
        b.op(&Op::Begin(1));
        b.op(&Op::Begin(77));
        b.op(&Op::Flush);
        // requests after the panic return their defaults
        let mut out = [0u8; 2];
        assert!(!b.read(1, 0, 0, &mut out));
        assert_eq!(b.create(5, &Create::Query([0, 0])), E_FAIL);
        assert_eq!(b.present(1, 0), E_FAIL);
        assert!(STOPS.load(Ordering::SeqCst) > stops);
        assert_eq!(b.back_buffer_image(), None);
        // and the render thread's wait for a frame that never comes ends
        wait_for_pending_present();
    }

    /// The back end is dropped on the worker's thread, after the queue.
    #[test]
    fn the_back_end_is_dropped_on_the_worker_after_the_queue() {
        let (rec, calls) = Rec::new();
        let dropped = Arc::clone(&rec.dropped_on);
        let mut b = started(rec);
        for i in 0..50 {
            b.op(&Op::Topology(i));
        }
        drop(b);
        assert_eq!(calls.lock().unwrap().len(), 50, "the queue ran out first");
        let thread = dropped.lock().unwrap().expect("dropped");
        assert_ne!(thread, std::thread::current().id());
    }

    /// Resizes and size reads: the layer's overlay reads the size the
    /// worker last published.
    #[test]
    fn the_size_and_the_aspect_come_from_the_worker() {
        let (rec, _calls) = Rec::new();
        let mut b = started(rec);
        assert_eq!(b.back_buffer_size(), None);
        assert_eq!(b.create_device(&SwapChainDesc([0; 15]), 0), S_OK);
        assert_eq!(b.back_buffer_size(), Some((1280, 720)));
        assert!(b.preserves_present_aspect());
        assert_eq!(b.name(), "rec");
    }
}
