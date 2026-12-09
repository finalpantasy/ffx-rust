//! The players on Ruffle (`ffx_swf::stage::Stage`), feature `swf`.
//!
//! Ruffle's players are not `Send` and the game calls Iggy from the main
//! thread (create, calls, events) and the render thread (ticks, draws), so
//! every stage lives on one thread of its own, which runs the requests in
//! order and answers each.
//!
//! - **AS3 external calls** (`ExternalInterface.call`) reach the game while
//!   the movie waits, as Iggy runs its callback: the stage thread hands the
//!   call to the game thread whose request is running (the one waiting in
//!   [`Slot::ask`]), which runs the game's callback ([`super::as3_call`])
//!   and sends the answer back; that is the call's result in the movie.
//!   Iggy calls the game makes from inside its callback are nested
//!   requests: the player is busy (Ruffle's player is locked during the
//!   call), so they are answered at once and run right after the request
//!   that made the call, their own external calls going to the same game
//!   thread. Other threads' requests wait their turn.
//! - **`IggyPlayerDraw`**: the image, premultiplied, for the D3D11 layer to
//!   composite (`crate::gfx` `Gfx::composite`). With `FFX_HOST_IGGY_OUT=<dir>`
//!   every 30th draw of a player is also written there as
//!   `<player>-<draw>.png` (straight alpha).

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::ThreadId;

use ffx_swf::stage::RuffleValue;
use ffx_swf::stage::{GameFont, Gpu, MouseButton, Render, Stage};

use super::Value;
use crate::exec::Exec;

/// A premultiplied image: width, height, RGBA rows. Shared: a player's
/// image is handed out again until the player changes ([`Drawn`]).
pub type Image = std::sync::Arc<(u32, u32, Vec<u8>)>;

/// Each player's last image, kept until a request changes the player. The
/// game draws at its frame rate (144 a second with the FPS unlock) and
/// ticks at 30, and a draw is a render and a read-back from Ruffle's own
/// GPU device (about 1 ms with the GPU free, 30 to 100 ms when the game's
/// frames or another process's keep it busy): the same picture is not
/// read back again. Every request but a draw can change what a movie
/// shows (a tick, a call, an event, a new size), so each one drops the
/// player's image: into `stale`, where the next draw takes its bytes (a
/// full-screen image is 33 MB at 4K) if the game has let go of it by then.
#[derive(Default)]
struct Drawn {
    images: HashMap<u32, Image>,
    /// Each player's dropped image, until its next draw or its destroy.
    stale: HashMap<u32, Image>,
    /// Each player's display size and last mouse position: the game sets
    /// the size and moves the mouse at every frame, to what they already
    /// are.
    size: HashMap<u32, (u32, u32)>,
    mouse: HashMap<u32, (i32, i32)>,
}

impl Drawn {
    /// Drops the player's image, keeping it as the next draw's spare bytes.
    fn drop_image(&mut self, p: u32) {
        if let Some(image) = self.images.remove(&p) {
            self.stale.insert(p, image);
        }
    }

    /// The bytes the player's next image is drawn into: its last image's, if
    /// the game no longer holds it, else a new vector.
    fn take_spare(&mut self, p: u32) -> Vec<u8> {
        let stale = self.stale.remove(&p);
        recycled(self.images.remove(&p).or(stale))
    }

    /// What the request does to the players' images.
    fn after(&mut self, req: &Req) {
        match req {
            Req::Draw(..) => {}
            Req::Size(p, size) => {
                if self.size.insert(*p, *size) != Some(*size) {
                    // its bytes are for the old size (a 4K movie resized
                    // small would keep 33 MB inside a small image): no spare
                    self.images.remove(p);
                    self.stale.remove(p);
                }
            }
            Req::Event(p, super::Event::Move { x, y }) => {
                if self.mouse.insert(*p, (*x, *y)) != Some((*x, *y)) {
                    self.drop_image(*p);
                }
            }
            Req::Create(p, ..) | Req::Destroy(p) => {
                self.images.remove(p);
                self.stale.remove(p);
                self.size.remove(p);
                self.mouse.remove(p);
            }
            Req::Event(p, _) | Req::Tick(p) | Req::Call(p, ..) | Req::Goto(p, ..) => {
                self.drop_image(*p);
            }
        }
    }
}

enum Req {
    Create(u32, Vec<u8>, (u32, u32)),
    Destroy(u32),
    Size(u32, (u32, u32)),
    Event(u32, super::Event),
    Tick(u32),
    Call(u32, String, Vec<Value>),
    /// `IggyPlayerGotoFrameRS(player, frame, stop)`.
    Goto(u32, u32, bool),
    Draw(u32, Option<std::path::PathBuf>),
}

impl Req {
    /// The name the profile's waits and tallies use.
    fn name(&self) -> &'static str {
        match self {
            Req::Create(..) => "swf_create",
            Req::Destroy(_) => "swf_destroy",
            Req::Size(..) => "swf_size",
            Req::Event(..) => "swf_event",
            Req::Tick(_) => "swf_tick",
            Req::Call(..) => "swf_call",
            Req::Goto(..) => "swf_goto",
            Req::Draw(..) => "swf_draw",
        }
    }
}

/// What reaches the stage thread.
enum ToStage {
    /// A request from a game thread, with where to answer.
    Req(Req, ThreadId, Sender<Reply>),
    /// The game's answer to the external call the stage waits on.
    Answer(Option<String>),
}

/// What a game thread waiting on a request gets.
enum Reply {
    /// The request is done (a draw's image).
    Done(Option<Image>),
    /// An external call to run now (player, name, arguments).
    External(u32, String, Vec<Value>),
}

/// The stage thread's handle.
#[derive(Default)]
pub struct Slot {
    tx: Mutex<Option<Sender<ToStage>>>,
    draws: Mutex<HashMap<u32, u64>>,
    /// Each player's last mouse move ([`event`]).
    moves: Mutex<HashMap<u32, (i32, i32)>>,
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("iggy::swf::Slot")
    }
}

impl Slot {
    /// The stage thread's inbox (started on first use).
    fn sender(&self) -> Option<Sender<ToStage>> {
        let mut tx = self.tx.lock().ok()?;
        if tx.is_none() {
            let (stx, srx) = channel::<ToStage>();
            std::thread::Builder::new()
                .name("ffx-host swf".into())
                .spawn(move || stage_thread(srx))
                .ok()?;
            *tx = Some(stx);
        }
        tx.clone()
    }
}

/// Sends `req` to the stage thread, runs the external calls it makes on
/// this game thread and waits for it to be done.
fn ask(e: &mut Exec, req: Req) -> Option<Image> {
    let tx = super::iggy(e).swf.sender()?;
    let (name, t) = (req.name(), std::time::Instant::now());
    let image = ask_stage(e, &tx, req);
    // the stage thread's answer is a wait of the asking thread (the render
    // thread draws and ticks, the main thread calls)
    crate::perf::blocked(name, 0, 0, false, t, t.elapsed());
    image
}

fn ask_stage(e: &mut Exec, tx: &Sender<ToStage>, req: Req) -> Option<Image> {
    {
        let (rtx, rrx) = channel::<Reply>();
        tx.send(ToStage::Req(req, std::thread::current().id(), rtx))
            .ok()?;
        loop {
            match rrx.recv().ok()? {
                Reply::Done(image) => return image,
                Reply::External(p, name, args) => {
                    let answer = super::as3_call(e, p, &name, &args);
                    if tx.send(ToStage::Answer(answer)).is_err() {
                        return None;
                    }
                }
            }
        }
    }
}

/// Queues the player's stage and returns at once. The create used to wait
/// for it: Ruffle parsing the movie and building its stage (and, at the
/// first one, the stage thread's own wgpu device), all on the game thread
/// that called `IggyPlayerCreateFromMemory`, which needs nothing of it
/// (the player's block and properties come from the movie's header,
/// `super::create_from_memory`). The stage thread runs requests in the
/// order they come, so the game's next request for the player waits for
/// the stage behind it, only if it is not made by then. A create makes no
/// external call to wait on: the player's link to the game
/// (`Answers::live`) is set once the stage is made.
pub(super) fn create(e: &mut Exec, p: u32, swf: &[u8], size: (u32, u32)) {
    forget_move(e, p);
    post(e, Req::Create(p, swf.to_vec(), size));
}

/// Queues `req` and returns without waiting for it: the stage thread runs
/// requests in order, so every later one still comes after it.
fn post(e: &mut Exec, req: Req) {
    let Some(tx) = super::iggy(e).swf.sender() else {
        return;
    };
    // a reply nobody waits for
    let (rtx, _) = channel::<Reply>();
    let _ = tx.send(ToStage::Req(req, std::thread::current().id(), rtx));
}

fn forget_move(e: &mut Exec, p: u32) {
    if let Ok(mut m) = super::iggy(e).swf.moves.lock() {
        m.remove(&p);
    }
}

pub(super) fn destroy(e: &mut Exec, p: u32) {
    forget_move(e, p);
    ask(e, Req::Destroy(p));
}

pub(super) fn set_size(e: &mut Exec, p: u32, size: (u32, u32)) {
    ask(e, Req::Size(p, size));
}

/// An `IggyPlayerDispatchEventRS` event (none and unknown types do
/// nothing).
pub(super) fn event(e: &mut Exec, p: u32, event: super::Event) {
    if matches!(event, super::Event::None | super::Event::Other(_)) {
        return;
    }
    // The game moves the mouse at every update, with no mouse to the same
    // point left of or above the movie. Such a repeat reaches nothing in
    // the movie and changes no image (`Drawn::after`): it is queued, not
    // waited for, so the main thread does not stand behind the render
    // thread's draws in the stage's queue.
    if let super::Event::Move { x, y } = event
        && super::iggy(e)
            .swf
            .moves
            .lock()
            .is_ok_and(|mut m| m.insert(p, (x, y)) == Some((x, y)))
        && (x < 0 || y < 0)
    {
        crate::perf::tally("swf_move_posted", 1);
        post(e, Req::Event(p, event));
        return;
    }
    ask(e, Req::Event(p, event));
}

pub(super) fn tick(e: &mut Exec, p: u32) {
    ask(e, Req::Tick(p));
}

pub(super) fn goto_frame(e: &mut Exec, p: u32, frame: u32, stop: bool) {
    ask(e, Req::Goto(p, frame, stop));
}

pub(super) fn call(e: &mut Exec, p: u32, name: &str, args: Vec<Value>) {
    ask(e, Req::Call(p, name.to_owned(), args));
}

/// The player's image now (premultiplied), for the layer to composite.
pub(super) fn draw(e: &mut Exec, p: u32) -> Option<Image> {
    let slot = &super::iggy(e).swf;
    let n = slot.draws.lock().map_or(0, |mut d| {
        let n = d.entry(p).or_default();
        *n += 1;
        *n
    });
    let out = std::env::var_os("FFX_HOST_IGGY_OUT")
        .filter(|_| n % 30 == 1)
        .map(|d| std::path::PathBuf::from(d).join(format!("{p:08x}-{n:06}.png")));
    ask(e, Req::Draw(p, out))
}

fn to_ruffle(v: &Value) -> RuffleValue {
    match v {
        Value::Undefined => RuffleValue::Undefined,
        Value::Bool(b) => RuffleValue::Bool(*b),
        Value::Number(n) => RuffleValue::Number(*n),
        Value::String(s) => RuffleValue::String(s.clone()),
        Value::List(items) => RuffleValue::List(items.iter().map(to_ruffle).collect()),
    }
}

fn from_ruffle(v: &RuffleValue) -> Value {
    match v {
        RuffleValue::Bool(b) => Value::Bool(*b),
        RuffleValue::Number(n) => Value::Number(*n),
        RuffleValue::String(s) => Value::String(s.clone()),
        RuffleValue::List(items) => Value::List(items.iter().map(from_ruffle).collect()),
        _ => Value::Undefined,
    }
}

/// The game thread a request runs for, and where its replies go.
type Current = Rc<RefCell<Option<(ThreadId, Sender<Reply>)>>>;
/// Requests waiting: (request, thread, reply).
type Queue = Rc<RefCell<VecDeque<(Req, ThreadId, Sender<Reply>)>>>;

/// The stage's live answer: hands the call to the current game thread and
/// waits for its answer, keeping the requests that come meanwhile.
fn live(
    player: u32,
    inbox: &Rc<Receiver<ToStage>>,
    current: &Current,
    nested: &Queue,
    backlog: &Queue,
) -> ffx_swf::stage::Live {
    let (inbox, current, nested, backlog) = (
        inbox.clone(),
        current.clone(),
        nested.clone(),
        backlog.clone(),
    );
    Box::new(move |name: &str, args: &[RuffleValue]| {
        let Some((thread, reply)) = current.borrow().clone() else {
            return RuffleValue::Undefined;
        };
        let args = args.iter().map(from_ruffle).collect();
        if reply
            .send(Reply::External(player, name.to_owned(), args))
            .is_err()
        {
            crate::log::note(&format!("iggy: {name} from a request nobody waits for"));
            return RuffleValue::Undefined;
        }
        loop {
            match inbox.recv() {
                Ok(ToStage::Answer(a)) => {
                    return a.map_or(RuffleValue::Undefined, RuffleValue::String);
                }
                Ok(ToStage::Req(req, from, r)) if from == thread => {
                    // the game's callback calling Iggy: the player is busy
                    let _ = r.send(Reply::Done(None));
                    nested.borrow_mut().push_back((req, from, r));
                }
                Ok(ToStage::Req(req, from, r)) => backlog.borrow_mut().push_back((req, from, r)),
                Err(_) => return RuffleValue::Undefined,
            }
        }
    })
}

/// Whether `FFX_HOST_SWF_TRACE` is set: a line about the stage's players,
/// its device's resources and the process's private bytes at each create,
/// destroy and every 5 seconds of draws (the map-change soak's diagnostic,
/// `docs/host.md`).
fn trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("FFX_HOST_SWF_TRACE").is_some())
}

/// The bytes of an image nobody else holds, to draw the next one into
/// (cleared by the draw); nothing when the game still holds the image or
/// there is none.
fn recycled(old: Option<Image>) -> Vec<u8> {
    old.and_then(|i| Image::try_unwrap(i).ok())
        .map_or_else(Vec::new, |(_, _, bytes)| bytes)
}

/// Every player's Ruffle stage, one request at a time.
struct Stages {
    gpu: Option<Gpu>,
    font: Option<GameFont>,
    players: HashMap<u32, Stage>,
    drawn: Drawn,
    inbox: Rc<Receiver<ToStage>>,
    current: Current,
    nested: Queue,
    backlog: Queue,
}

impl Stages {
    fn run(&mut self, req: Req) -> Option<Image> {
        self.drawn.after(&req);
        match req {
            Req::Create(p, swf, size) => {
                self.create(p, &swf, size);
                if trace_on() {
                    self.trace("create");
                }
                None
            }
            Req::Destroy(p) => {
                self.players.remove(&p);
                crate::log::note(&format!(
                    "iggy: stage {p:#x} gone: {} players",
                    self.players.len()
                ));
                if trace_on() {
                    self.trace("destroy");
                }
                None
            }
            Req::Size(p, (w, h)) => {
                if let Some(s) = self.players.get_mut(&p) {
                    s.set_size(w, h);
                }
                None
            }
            Req::Event(p, event) => {
                if let Some(s) = self.players.get_mut(&p) {
                    match event {
                        super::Event::Move { x, y } => s.mouse_move(x, y),
                        super::Event::Button { button, down } => {
                            let button = match button {
                                super::Button::Left => MouseButton::Left,
                                super::Button::Right => MouseButton::Right,
                                super::Button::Middle => MouseButton::Middle,
                            };
                            s.mouse_button(button, down);
                        }
                        super::Event::Wheel(delta) => s.mouse_wheel(delta),
                        super::Event::None | super::Event::Other(_) => {}
                    }
                }
                None
            }
            Req::Tick(p) => {
                if let Some(s) = self.players.get_mut(&p) {
                    s.tick();
                }
                None
            }
            Req::Call(p, name, args) => {
                if let Some(s) = self.players.get_mut(&p) {
                    s.call_values(&name, args.iter().map(to_ruffle).collect());
                }
                None
            }
            Req::Goto(p, frame, stop) => {
                if let Some(s) = self.players.get_mut(&p) {
                    s.goto_frame(frame, stop);
                }
                None
            }
            Req::Draw(p, out) => {
                let t = std::time::Instant::now();
                let r = self.draw(p, out);
                let took = u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX);
                crate::perf::tally("swf_draw_us", took);
                // the split of the stage's draws, as the counters grew
                crate::perf::tally("swf_render_us", ffx_swf::stage::RENDER_US.swap(0, Relaxed));
                crate::perf::tally(
                    "swf_capture_us",
                    ffx_swf::stage::CAPTURE_US.swap(0, Relaxed),
                );
                if trace_on() {
                    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
                    let due = LAST.lock().is_ok_and(|mut l| {
                        let now = std::time::Instant::now();
                        let due = l.is_none_or(|t| now.duration_since(t).as_secs() >= 5);
                        if due {
                            *l = Some(now);
                        }
                        due
                    });
                    if due {
                        self.trace("5 s");
                    }
                }
                if took > 20_000 {
                    // the 1st, 2nd, 4th, ... of them
                    static SLOW: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(0);
                    let n = SLOW.fetch_add(1, Relaxed) + 1;
                    if n.is_power_of_two() {
                        crate::log::note(&format!(
                            "iggy: slow draw {n} ({} ms) of {p:#x}: {} players",
                            took / 1000,
                            self.players.len()
                        ));
                    }
                }
                r
            }
        }
    }

    /// The trace line (`FFX_HOST_SWF_TRACE`): why, the process's private
    /// MB, each player's display size, kept image and spare bytes (`kept+spare`,
    /// in K), the device's report.
    fn trace(&self, why: &str) {
        let mut players: Vec<_> = self
            .players
            .iter()
            .map(|(p, s)| {
                let (w, h) = s.size();
                let kept = self.drawn.images.get(p).map_or(0, |i| i.2.len() >> 10);
                let spare = self.drawn.stale.get(p).map_or(0, |i| i.2.capacity() >> 10);
                format!("{p:#x}={w}x{h}/{kept}K+{spare}K")
            })
            .collect();
        players.sort();
        let gpu = self.gpu.as_ref().map(ffx_swf::stage::Gpu::report);
        crate::log::note(&format!(
            "iggy-trace: {why}: private {} MB, {} players [{}], kept {}, ruffle {}",
            crate::perf::private_mb(),
            self.players.len(),
            players.join(" "),
            self.drawn.images.len(),
            gpu.unwrap_or_default(),
        ));
    }

    fn draw(&mut self, p: u32, out: Option<std::path::PathBuf>) -> Option<Image> {
        // a file of the image (FFX_HOST_IGGY_OUT) is always drawn anew
        if out.is_none()
            && let Some(image) = self.drawn.images.get(&p)
        {
            crate::perf::tally("swf_draw_kept", 1);
            return Some(Image::clone(image));
        }
        let s = self.players.get_mut(&p)?;
        if let Some(path) = out {
            match s.capture() {
                Ok(img) => {
                    let _ = img.save(&path);
                }
                Err(e) => crate::log::note(&format!("iggy: no image of {p:#x}: {e}")),
            }
        }
        // the player's last image, if nobody else holds it, gives its bytes
        // to this one (a full-screen image is 33 MB at 4K, and a new vector
        // that size costs 3 ms of page faults a draw)
        let spare = self.drawn.take_spare(p);
        if spare.capacity() > 0 {
            crate::perf::tally("swf_draw_recycled", 1);
        }
        match s.capture_premultiplied_into(spare) {
            Ok(img) => {
                let image = Image::new(img);
                self.drawn.images.insert(p, Image::clone(&image));
                Some(image)
            }
            Err(e) => {
                crate::log::note(&format!("iggy: no image of {p:#x}: {e}"));
                None
            }
        }
    }

    fn create(&mut self, p: u32, swf: &[u8], size: (u32, u32)) {
        let Some(gpu) = &self.gpu else {
            return;
        };
        let t = std::time::Instant::now();
        // the game's font is `box.swf`'s DefineFont3: a movie whose font
        // registers keeps it for the others
        let own = GameFont::from_swf(swf).ok();
        let url = format!("file:///{p:08x}.swf");
        let render = render_for(swf, vector_aa_on());
        // a movie without a font is no candidate of its own (its stage is
        // built once, with the kept font: building it to find out cost a
        // second stage a create)
        let made = [
            own.as_ref().map(|f| (0, Some(f))),
            self.font.as_ref().map(|f| (1, Some(f))),
            Some((2, None)),
        ]
        .into_iter()
        .flatten()
        .find_map(|(i, f)| {
            Stage::new(gpu, swf, &url, size, f, &render)
                .ok()
                .map(|s| (i, s))
        });
        match made {
            Some((i, s)) => {
                if i == 0 {
                    self.font = own;
                }
                s.answers.borrow_mut().live = Some(live(
                    p,
                    &self.inbox,
                    &self.current,
                    &self.nested,
                    &self.backlog,
                ));
                self.players.insert(p, s);
                crate::log::note(&format!(
                    "iggy: stage {p:#x} made at {}x{} in {} ms: {} players",
                    size.0,
                    size.1,
                    t.elapsed().as_millis(),
                    self.players.len()
                ));
            }
            None => crate::log::note(&format!("iggy: Ruffle refused {p:#x}")),
        }
    }

    /// Runs one request and the nested ones it left, then answers it.
    fn serve(&mut self, req: Req, from: ThreadId, reply: &Sender<Reply>) {
        *self.current.borrow_mut() = Some((from, reply.clone()));
        let image = self.run(req);
        loop {
            let next = self.nested.borrow_mut().pop_front();
            let Some((req, ..)) = next else { break };
            self.run(req);
        }
        *self.current.borrow_mut() = None;
        let _ = reply.send(Reply::Done(image));
    }
}

/// The stage thread.
fn stage_thread(inbox: Receiver<ToStage>) {
    let gpu = match Gpu::new() {
        Ok(g) => Some(g),
        Err(e) => {
            crate::log::note(&format!("iggy: no GPU for Ruffle ({e}): null players"));
            None
        }
    };
    ffx_swf::stage::gdraw_like();
    let mut st = Stages {
        gpu,
        font: None,
        players: HashMap::new(),
        drawn: Drawn::default(),
        inbox: Rc::new(inbox),
        current: Rc::new(RefCell::new(None)),
        nested: Rc::new(RefCell::new(VecDeque::new())),
        backlog: Rc::new(RefCell::new(VecDeque::new())),
    };
    loop {
        let waiting = st.backlog.borrow_mut().pop_front();
        let next = match waiting {
            Some(r) => r,
            None => match st.inbox.recv() {
                Ok(ToStage::Req(req, from, reply)) => (req, from, reply),
                // an answer nobody waits for (a stage gone meanwhile)
                Ok(ToStage::Answer(_)) => continue,
                Err(_) => return,
            },
        };
        let (req, from, reply) = next;
        st.serve(req, from, &reply);
    }
}

/// How a movie is drawn: 8 samples for vector text without bitmaps
/// (`box.swf`, the HUD tips: [`ffx_swf::stage::vector_text`]), else
/// [`Render::gdraw_for`] (8 samples for a movie of shapes only) when
/// `vector_aa`, else [`Render::gdraw`] (one sample).
fn render_for(swf: &[u8], vector_aa: bool) -> Render {
    if ffx_swf::stage::vector_text(swf) {
        Render::gdraw_vector_text()
    } else if vector_aa {
        Render::gdraw_for(swf)
    } else {
        Render::gdraw()
    }
}

/// Whether `FFX_HOST_IGGY_VECTOR_AA` turns the 8 samples on: `1`, `true`
/// or `on` (any case). Anything else, and unset, leaves them off.
fn vector_aa_on_in(v: Option<&std::ffi::OsStr>) -> bool {
    v.and_then(std::ffi::OsStr::to_str).is_some_and(|v| {
        let v = v.trim();
        v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on")
    })
}

/// `FFX_HOST_IGGY_VECTOR_AA=1` (or `true`, `on`) draws a movie of vector
/// shapes with 8 samples ([`Render::gdraw_for`]); off by default, every
/// movie one sample ([`Render::gdraw`]). Off because the replays' battle
/// screenshots stopped matching the original with it on
/// (docs/formats/pc-ui.md "Vector movies"). A comparison knob for replays,
/// not a player setting (docs/host.md). Read once per process.
fn vector_aa_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| vector_aa_on_in(std::env::var_os("FFX_HOST_IGGY_VECTOR_AA").as_deref()))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::{Drawn, Image, Req, recycled, render_for, vector_aa_on_in};

    #[test]
    fn a_players_image_is_kept_until_a_request_changes_the_player() {
        use crate::iggy::Event;
        let img = || Image::new((1, 1, vec![1, 2, 3, 4]));
        let mut d = Drawn::default();
        let fresh = |d: &mut Drawn| {
            d.images.insert(7, img());
            d.images.insert(8, img());
        };
        fresh(&mut d);
        // a draw, and the size and mouse position the player has: no change
        d.after(&Req::Size(7, (4, 4)));
        d.after(&Req::Event(7, Event::Move { x: 1, y: 2 }));
        fresh(&mut d);
        for req in [
            Req::Draw(7, None),
            Req::Size(7, (4, 4)),
            Req::Event(7, Event::Move { x: 1, y: 2 }),
        ] {
            d.after(&req);
            assert!(d.images.contains_key(&7) && d.images.contains_key(&8));
        }
        // each other request drops its player's image, and only that one's
        for (req, name) in [
            (Req::Tick(7), "tick"),
            (Req::Size(7, (2, 2)), "a new size"),
            (Req::Event(7, Event::Move { x: 3, y: 2 }), "a mouse move"),
            (Req::Event(7, Event::None), "an event"),
            (Req::Call(7, "f".into(), vec![]), "call"),
            (Req::Goto(7, 0, false), "goto"),
            (Req::Create(7, vec![], (1, 1)), "create"),
            (Req::Destroy(7), "destroy"),
        ] {
            fresh(&mut d);
            d.after(&req);
            assert!(!d.images.contains_key(&7), "{name}");
            assert!(d.images.contains_key(&8), "{name} left the other player");
        }
        // a new player of the same id starts from nothing
        d.after(&Req::Size(7, (2, 2)));
        assert_eq!(d.size.get(&7), Some(&(2, 2)));
        d.after(&Req::Destroy(7));
        assert!(!d.size.contains_key(&7) && !d.mouse.contains_key(&7));
    }

    #[test]
    fn an_image_nobody_holds_gives_its_bytes_to_the_next_draw() {
        let held = Image::new((2, 2, vec![7; 16]));
        let spare = recycled(Some(Image::clone(&held)));
        // the game still holds it: a new vector
        assert_eq!(spare.capacity(), 0);
        let alone = Image::new((2, 2, vec![7; 16]));
        let spare = recycled(Some(alone));
        assert!(spare.capacity() >= 16);
        assert_eq!(recycled(None).capacity(), 0);
    }

    #[test]
    fn a_tick_then_a_draw_draws_into_the_dropped_images_bytes() {
        let mut d = Drawn::default();
        let bytes = vec![7u8; 4096];
        let ptr = bytes.as_ptr();
        d.images.insert(7, Image::new((32, 32, bytes)));
        d.images.insert(8, Image::new((1, 1, vec![1; 4])));
        // the game's request sequence: a tick drops the image, a draw follows
        d.after(&Req::Tick(7));
        assert!(!d.images.contains_key(&7));
        let spare = d.take_spare(7);
        assert_eq!(spare.as_ptr(), ptr, "the same allocation");
        assert!(spare.capacity() >= 4096);
        // the other player's image is not touched, and a spare is used once
        assert!(d.images.contains_key(&8));
        assert_eq!(d.take_spare(7).capacity(), 0);
        // an image the game still holds gives nothing (a new vector), and a
        // destroy forgets the spare
        let held = Image::new((2, 2, vec![7; 16]));
        d.images.insert(7, Image::clone(&held));
        d.after(&Req::Call(7, "f".into(), vec![]));
        assert_eq!(d.take_spare(7).capacity(), 0);
        d.images.insert(7, Image::new((2, 2, vec![7; 16])));
        d.after(&Req::Tick(7));
        d.after(&Req::Destroy(7));
        assert!(d.stale.is_empty() || !d.stale.contains_key(&7));
        assert_eq!(d.take_spare(7).capacity(), 0);
        // a new display size gives up the spare: its bytes are for the old one
        d.after(&Req::Size(7, (32, 32)));
        d.images.insert(7, Image::new((32, 32, vec![7; 4096])));
        d.after(&Req::Tick(7));
        assert!(d.stale.contains_key(&7));
        d.after(&Req::Size(7, (8, 8)));
        assert!(!d.stale.contains_key(&7));
        assert_eq!(d.take_spare(7).capacity(), 0);
    }

    #[test]
    fn the_vector_aa_knob_turns_on_with_1_true_or_on_only() {
        assert!(!vector_aa_on_in(None));
        for off in ["", "0", "false", "off", "yes", "8x8", "11"] {
            assert!(!vector_aa_on_in(Some(OsStr::new(off))), "{off:?}");
        }
        for on in ["1", "true", "TRUE", "On", " 1 "] {
            assert!(vector_aa_on_in(Some(OsStr::new(on))), "{on:?}");
        }
    }

    /// An uncompressed movie of one shape (`FWS`, empty RECT, 0 fps, 1 frame).
    fn shape_movie() -> Vec<u8> {
        // DefineShape (code 2) with a 20-byte body, ShowFrame, End
        let mut body = vec![0u8, 0, 0, 1, 0];
        body.extend_from_slice(&[0x94, 0x00]); // tag 2, 20 bytes
        body.extend_from_slice(&[0; 20]);
        body.extend_from_slice(&[0x40, 0x00, 0x00, 0x00]); // ShowFrame, End
        let mut m = b"FWS	".to_vec();
        m.extend_from_slice(&u32::try_from(body.len() + 8).unwrap().to_le_bytes());
        m.extend_from_slice(&body);
        m
    }

    #[test]
    fn a_movie_of_shapes_plays_with_8_samples_only_when_the_knob_is_on() {
        let m = shape_movie();
        assert_eq!(render_for(&m, true).quality.as_deref(), Some("8x8"));
        assert_eq!(render_for(&m, false).quality.as_deref(), Some("low"));
        // a movie that does not parse is drawn with one sample either way
        assert_eq!(render_for(b"junk", true).quality.as_deref(), Some("low"));
    }
}
