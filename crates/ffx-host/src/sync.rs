//! The game's synchronisation objects on real host primitives
//! (docs/host.md, "Threads"): events, semaphores, mutexes, thread handles
//! and critical sections. Every game thread runs on its own host thread,
//! so a wait here blocks that host thread as the original's wait blocks
//! its thread.
//!
//! One lock and one condition variable cover every object: a change to
//! an object some thread waits on wakes all waiters, each re-checks its
//! own objects (a change nobody waits on wakes nobody: m5-perf1, the
//! game's critical sections and events woke every blocked thread at every
//! leave and reset, a third of the headless boot's CPU in futex calls). Waits also wake
//! every [`SLICE`] to see whether the run is ending
//! ([`Objects::stopping`]), so no host thread outlives the run blocked.
//!
//! A critical section that is free is entered, and one nobody waits for
//! is left, without that lock ([`Sections`]): the render thread enters
//! and leaves a few sections around every Direct3D call, the main thread
//! others all through its update, and through the one lock each of those
//! was a locked map lookup both threads queued for. Only a thread that
//! has to block takes the lock, and a leave takes it only to wake one.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::exec::MAIN_THREAD;

/// How often a blocked wait looks at the stop flag.
pub const SLICE: Duration = Duration::from_millis(50);

/// `WAIT_OBJECT_0`.
pub const WAIT_OBJECT_0: u32 = 0;
/// `WAIT_TIMEOUT`.
pub const WAIT_TIMEOUT: u32 = 0x102;
/// `WAIT_FAILED`.
pub const WAIT_FAILED: u32 = u32::MAX;
/// `INFINITE`.
pub const INFINITE: u32 = u32::MAX;
/// `STILL_ACTIVE`, a running thread's exit code.
pub const STILL_ACTIVE: u32 = 259;

/// One kernel object.
#[derive(Debug, Clone)]
pub enum Obj {
    /// An event: manual reset or not, signalled or not.
    Event {
        /// Stays signalled after a wait.
        manual: bool,
        /// Signalled.
        set: bool,
    },
    /// A semaphore.
    Semaphore {
        /// The count.
        count: i32,
        /// The maximum.
        max: i32,
    },
    /// A mutex: its owner's thread id (0: free) and recursion count.
    Mutex {
        /// The owner.
        owner: u32,
        /// How often the owner holds it.
        count: u32,
    },
    /// A thread: signalled when it ends.
    Thread {
        /// The game's thread id.
        id: u32,
        /// `STILL_ACTIVE`, or the exit code.
        code: u32,
        /// Ended.
        done: bool,
    },
}

impl Obj {
    /// Whether a wait by `me` would be satisfied now.
    fn ready(&self, me: u32) -> bool {
        match *self {
            Self::Event { set, .. } => set,
            Self::Semaphore { count, .. } => count > 0,
            Self::Mutex { owner, .. } => owner == 0 || owner == me,
            Self::Thread { done, .. } => done,
        }
    }

    /// What a satisfied wait takes.
    fn consume(&mut self, me: u32) {
        match self {
            Self::Event { manual, set } => {
                if !*manual {
                    *set = false;
                }
            }
            Self::Semaphore { count, .. } => *count -= 1,
            Self::Mutex { owner, count } => {
                *owner = me;
                *count += 1;
            }
            Self::Thread { .. } => {}
        }
    }
}

/// A critical section: its owner's thread id (0: free), the owner's
/// recursion count, and how many threads are blocked entering it.
#[derive(Debug, Default)]
struct SectionSlot {
    /// The game address of the `CRITICAL_SECTION` (0: a slot never used,
    /// [`GONE`]: a deleted section's). Written under the lock only.
    at: AtomicU32,
    owner: AtomicU32,
    /// The owner's alone to read and write.
    count: AtomicU32,
    /// Blocked `EnterCriticalSection`s ([`Objects::section_wait`]).
    waiters: AtomicU32,
}

/// The address of a deleted section's slot: no section's (it is not a
/// multiple of four), and free for the next new one.
const GONE: u32 = u32::MAX;

impl SectionSlot {
    /// `me` takes the section if it is free or `me`'s already.
    fn try_enter(&self, me: u32) -> bool {
        if self.owner.load(Ordering::Relaxed) == me {
            self.count
                .store(self.count.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
            return true;
        }
        if self
            .owner
            .compare_exchange(0, me, Ordering::SeqCst, Ordering::Relaxed)
            .is_ok()
        {
            self.count.store(1, Ordering::Relaxed);
            return true;
        }
        false
    }

    /// `me` leaves the section once; whether that freed it with a thread
    /// blocked on it, which the caller then wakes
    /// ([`Objects::wake_sections`]).
    ///
    /// The blocked thread counts itself in `waiters` and then tries the
    /// section; this frees the section and then reads `waiters`. Both
    /// pairs are sequentially consistent, so either that try sees the
    /// section free or this sees the waiter.
    fn leave(&self, me: u32) -> bool {
        if self.owner.load(Ordering::Relaxed) != me {
            return false;
        }
        let count = self.count.load(Ordering::Relaxed);
        if count == 0 {
            return false;
        }
        self.count.store(count - 1, Ordering::Relaxed);
        if count > 1 {
            return false;
        }
        self.owner.store(0, Ordering::SeqCst);
        self.waiters.load(Ordering::SeqCst) != 0
    }

    /// As new: free (a section initialised again, or deleted). Whether a
    /// thread is blocked on it.
    fn reset(&self) -> bool {
        self.count.store(0, Ordering::Relaxed);
        self.owner.store(0, Ordering::SeqCst);
        self.waiters.load(Ordering::SeqCst) != 0
    }
}

/// How many sections [`Sections`] holds by default: the game has a few
/// hundred alive at a time.
const SECTION_SLOTS: usize = 1 << 14;

/// The critical sections by the game address of their `CRITICAL_SECTION`:
/// an open-addressed table that is read without the lock. A slot gets its
/// address under the lock and keeps it until the section is deleted
/// ([`GONE`]); a slot once used is never empty again, so a probe that
/// reaches an empty slot has seen every slot the address could be in.
///
/// As in the original, a section deleted while another thread enters or
/// leaves it is the game's error: here that thread may find the slot the
/// next new section got.
struct Sections {
    slots: Box<[SectionSlot]>,
    /// `32 - log2(slots.len())`.
    shift: u32,
    /// Slots that ever had an address (it only grows; under the lock).
    used: AtomicUsize,
}

impl std::fmt::Debug for Sections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sections")
            .field("slots", &self.slots.len())
            .field("used", &self.used)
            .finish_non_exhaustive()
    }
}

impl Default for Sections {
    fn default() -> Self {
        Self::new(SECTION_SLOTS)
    }
}

impl Sections {
    /// A table of `slots` slots (a power of two, at least two).
    fn new(slots: usize) -> Self {
        assert!(slots.is_power_of_two() && slots >= 2);
        Self {
            slots: (0..slots).map(|_| SectionSlot::default()).collect(),
            shift: 32 - slots.trailing_zeros(),
            used: AtomicUsize::new(0),
        }
    }

    /// Where the probe for `at` starts.
    fn start(&self, at: u32) -> usize {
        (at.wrapping_mul(0x9e37_79b1) >> self.shift) as usize
    }

    /// The section at `at`, if the table has it. Without the lock.
    fn find(&self, at: u32) -> Option<&SectionSlot> {
        if at == 0 || at == GONE {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut i = self.start(at);
        for _ in 0..self.slots.len() {
            let slot = &self.slots[i];
            match slot.at.load(Ordering::Acquire) {
                a if a == at => return Some(slot),
                0 => return None,
                _ => i = (i + 1) & mask,
            }
        }
        None
    }

    /// The section at `at`, added if the table does not have it; `None`
    /// when it has no room (the caller keeps the section itself:
    /// [`Inner::spilled`]). Under the lock.
    fn claim(&self, at: u32) -> Option<&SectionSlot> {
        if at == 0 || at == GONE {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut i = self.start(at);
        let mut free = None;
        for _ in 0..self.slots.len() {
            let slot = &self.slots[i];
            match slot.at.load(Ordering::Acquire) {
                a if a == at => return Some(slot),
                0 => {
                    // a slot never used, while one in four stays empty
                    // (every probe ends at an empty slot)
                    if free.is_none()
                        && self.used.load(Ordering::Relaxed) < self.slots.len() / 4 * 3
                    {
                        self.used.fetch_add(1, Ordering::Relaxed);
                        free = Some(slot);
                    }
                    break;
                }
                GONE => {
                    if free.is_none() {
                        free = Some(slot);
                    }
                }
                _ => {}
            }
            i = (i + 1) & mask;
        }
        let slot = free?;
        slot.reset();
        slot.at.store(at, Ordering::Release);
        Some(slot)
    }
}

/// A section: the table's, or one the table had no room for.
enum Sec<'a> {
    Slot(&'a SectionSlot),
    Spilled(Arc<SectionSlot>),
}

impl std::ops::Deref for Sec<'_> {
    type Target = SectionSlot;

    fn deref(&self) -> &SectionSlot {
        match self {
            Self::Slot(s) => s,
            Self::Spilled(s) => s,
        }
    }
}

#[derive(Debug, Default)]
struct Inner {
    objects: HashMap<u32, Obj>,
    /// The critical sections [`Sections`] had no room for, by the game
    /// address of their `CRITICAL_SECTION` (and the one at address 0).
    spilled: HashMap<u32, Arc<SectionSlot>>,
    /// Threads `TerminateThread` ended, by game thread id: the exit code.
    killed: HashMap<u32, u32>,
    /// Blocked waits per object handle ([`Objects::wait`]).
    waiting: HashMap<u32, u32>,
    /// The thread that last signalled each event or semaphore
    /// (`SetEvent`, `ReleaseSemaphore`): the one a waiter waits for.
    signaller: HashMap<u32, u32>,
    /// Game threads that stopped on a failure (an unported address, a
    /// failed trap), in order ([`Objects::thread_failed`]).
    failed: Vec<Failure>,
    /// Game threads that ended (returned, `ExitThread`, failed, or
    /// terminated), by id.
    ended: std::collections::HashSet<u32>,
    /// What each blocked thread waits for now (for the hang report).
    blocked: HashMap<u32, Blocked>,
    /// The stop for the main thread's last wait, which can never end
    /// ([`Objects::take_dead`]).
    dead: Option<Failure>,
}

/// A game thread's stop on a failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The game thread.
    pub thread: u32,
    /// Why (`Stop::Failed`'s text: the unported address and its callers).
    pub why: String,
    /// Where (`Stop::Failed`'s address).
    pub eip: u32,
}

/// What a blocked thread waits for.
#[derive(Debug, Clone)]
enum Blocked {
    /// `WaitFor*Object*` on these handles.
    Objects(Vec<u32>),
    /// `EnterCriticalSection` on the section at this address.
    Section(u32),
}

impl Inner {
    /// Whether a wait blocks on `handle` now.
    fn awaited(&self, handle: u32) -> bool {
        self.waiting.get(&handle).is_some_and(|&n| n > 0)
    }

    /// The failure of game thread `id`, if it stopped on one.
    fn failure(&self, id: u32) -> Option<&Failure> {
        self.failed.iter().find(|f| f.thread == id)
    }

    /// The main thread's stop when its wait on `handle`, not satisfied
    /// now, can never end: its mutex's owner, or the thread that signalled
    /// it before, stopped on a failure. The failure's text and address
    /// first (the cause), then the wait.
    fn dead_handle(&self, handle: u32) -> Option<Failure> {
        let (who, what, kind) = match self.objects.get(&handle)? {
            Obj::Mutex { owner, .. } if *owner != 0 => (*owner, "holds", "mutex"),
            Obj::Event { .. } => (*self.signaller.get(&handle)?, "signals", "event"),
            Obj::Semaphore { .. } => (*self.signaller.get(&handle)?, "releases", "semaphore"),
            Obj::Mutex { .. } | Obj::Thread { .. } => return None,
        };
        let f = self.failure(who)?;
        Some(Failure {
            thread: who,
            why: format!(
                "{} on thread {who:#x}; the main thread waits for {kind} {handle:#x}, which that \
                 thread {what}",
                f.why
            ),
            eip: f.eip,
        })
    }

    /// The owner of the section at `at` (0: free), if there is one.
    fn section_owner(&self, sections: &Sections, at: u32) -> Option<u32> {
        sections
            .find(at)
            .or_else(|| self.spilled.get(&at).map(|s| &**s))
            .map(|s| s.owner.load(Ordering::SeqCst))
    }

    /// What thread `id` waits for, in words.
    fn blocked_text(&self, sections: &Sections, id: u32) -> Option<String> {
        Some(match self.blocked.get(&id)? {
            Blocked::Objects(h) => {
                let list: Vec<String> = h
                    .iter()
                    .map(|h| {
                        let kind = match self.objects.get(h) {
                            Some(Obj::Event { .. }) => "event",
                            Some(Obj::Semaphore { .. }) => "semaphore",
                            Some(Obj::Mutex { .. }) => "mutex",
                            Some(Obj::Thread { .. }) => "thread",
                            None => "handle",
                        };
                        match self.signaller.get(h) {
                            Some(t) => format!("{kind} {h:#x} (last signalled by thread {t:#x})"),
                            None => format!("{kind} {h:#x}"),
                        }
                    })
                    .collect();
                format!("waits for {}", list.join(", "))
            }
            Blocked::Section(at) => match self.section_owner(sections, *at) {
                Some(owner) if owner != 0 => format!(
                    "waits for critical section {at:#010x}, held by thread {owner:#x}{}",
                    if self.killed.contains_key(&owner) {
                        " (terminated)"
                    } else if self.ended.contains(&owner) {
                        " (ended)"
                    } else {
                        ""
                    }
                ),
                _ => format!("waits for critical section {at:#010x}"),
            },
        })
    }
}

/// A wait shorter than this is a poll: a hang through polls is the
/// watchdog's to find (`Shared::check_hang`), not the wait's.
const DEAD_MIN_MS: u32 = 1000;

/// Counts `key` in or out of a waiting map.
fn note_wait(map: &mut HashMap<u32, u32>, key: u32, on: bool) {
    if on {
        *map.entry(key).or_default() += 1;
    } else if let Some(n) = map.get_mut(&key) {
        *n -= 1;
        if *n == 0 {
            map.remove(&key);
        }
    }
}

/// Every object, shared by the game's threads.
#[derive(Debug, Default)]
pub struct Objects {
    inner: Mutex<Inner>,
    changed: Condvar,
    sections: Sections,
    stopping: AtomicBool,
    /// Some thread was terminated ([`Objects::killed`]'s fast path).
    any_killed: AtomicBool,
    /// Some game thread stopped on a failure (the dead-wait check's fast
    /// path).
    any_failed: AtomicBool,
}

impl Objects {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Ends every wait (the run is over): they return `WAIT_TIMEOUT` /
    /// leave sections unowned, and the threads unwind.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        self.changed.notify_all();
    }

    /// Whether the run is ending.
    #[must_use]
    pub fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    /// `TerminateThread` of game thread `id` by another thread: its waits
    /// end (as at [`Objects::stop`]) and its executor unwinds at its next
    /// block or call ([`Objects::killed`]), with exit code `code`.
    pub fn kill(&self, id: u32, code: u32) {
        // the flag first: a waiter that sees itself in the map must find it
        // set ([`Objects::killed`]'s fast path)
        self.any_killed.store(true, Ordering::Release);
        self.lock().killed.entry(id).or_insert(code);
        self.changed.notify_all();
    }

    /// A game thread stopped on a failure: a wait of the main thread on
    /// what it signals, or a section it holds, can never end
    /// ([`Objects::wait`], [`Objects::section_enter`]).
    pub fn thread_failed(&self, f: Failure) {
        let mut g = self.lock();
        if g.failure(f.thread).is_none() {
            g.failed.push(f);
        }
        self.any_failed.store(true, Ordering::Release);
        drop(g);
        self.changed.notify_all();
    }

    /// The first game thread that stopped on a failure.
    #[must_use]
    pub fn first_failure(&self) -> Option<Failure> {
        if !self.any_failed.load(Ordering::Acquire) {
            return None;
        }
        self.lock().failed.first().cloned()
    }

    /// The stop for the main thread's wait that just ended as one that
    /// never could (`WAIT_FAILED` from [`Objects::wait`], false from
    /// [`Objects::section_enter`]): the failed thread's failure, then the
    /// wait. Taken once.
    pub fn take_dead(&self) -> Option<Failure> {
        self.lock().dead.take()
    }

    /// What game thread `id` is blocked on now, in words (`None` when it
    /// is not in a wait or a critical section).
    #[must_use]
    pub fn blocked(&self, id: u32) -> Option<String> {
        self.lock().blocked_text(&self.sections, id)
    }

    /// The thread holding the critical section game thread `id` waits
    /// to enter (`None` when it waits for nothing, or for something else).
    #[must_use]
    pub fn section_holder(&self, id: u32) -> Option<u32> {
        let inner = self.lock();
        match inner.blocked.get(&id)? {
            Blocked::Section(at) => inner.section_owner(&self.sections, *at).filter(|&o| o != 0),
            Blocked::Objects(_) => None,
        }
    }

    /// Whether any thread was terminated.
    #[must_use]
    pub fn any_killed(&self) -> bool {
        self.any_killed.load(Ordering::Acquire)
    }

    /// Whether game thread `id` was terminated: its exit code.
    #[must_use]
    pub fn killed(&self, id: u32) -> Option<u32> {
        if !self.any_killed() {
            return None;
        }
        self.lock().killed.get(&id).copied()
    }

    /// The game thread id behind thread handle `handle`, and whether it
    /// ended.
    #[must_use]
    pub fn thread_of(&self, handle: u32) -> Option<(u32, bool)> {
        match self.lock().objects.get(&handle) {
            Some(Obj::Thread { id, done, .. }) => Some((*id, *done)),
            _ => None,
        }
    }

    /// Adds `obj` under `handle`.
    pub fn insert(&self, handle: u32, obj: Obj) {
        self.lock().objects.insert(handle, obj);
    }

    /// Whether `handle` is one of these objects.
    #[must_use]
    pub fn contains(&self, handle: u32) -> bool {
        self.lock().objects.contains_key(&handle)
    }

    /// Drops `handle` (`CloseHandle`).
    pub fn remove(&self, handle: u32) {
        self.lock().objects.remove(&handle);
    }

    /// `SetEvent` / `ResetEvent` by game thread `me`; false for a handle
    /// that is no event.
    pub fn set_event(&self, handle: u32, to: bool, me: u32) -> bool {
        let mut g = self.lock();
        let ok = match g.objects.get_mut(&handle) {
            Some(Obj::Event { set, .. }) => {
                *set = to;
                true
            }
            _ => false,
        };
        if ok && to {
            g.signaller.insert(handle, me);
        }
        // a reset satisfies no wait
        let wake = to && g.awaited(handle);
        drop(g);
        if wake {
            self.changed.notify_all();
        }
        ok
    }

    /// `ReleaseSemaphore` by game thread `me`: the previous count, or
    /// `None` (not a semaphore, or past its maximum).
    pub fn release_semaphore(&self, handle: u32, by: i32, me: u32) -> Option<i32> {
        let mut g = self.lock();
        let r = match g.objects.get_mut(&handle) {
            Some(Obj::Semaphore { count, max }) if *count + by <= *max => {
                let prev = *count;
                *count += by;
                Some(prev)
            }
            _ => None,
        };
        if r.is_some() {
            g.signaller.insert(handle, me);
        }
        let wake = g.awaited(handle);
        drop(g);
        if wake {
            self.changed.notify_all();
        }
        r
    }

    /// `ReleaseMutex` by `me`.
    pub fn release_mutex(&self, handle: u32, me: u32) -> bool {
        let mut g = self.lock();
        let ok = match g.objects.get_mut(&handle) {
            Some(Obj::Mutex { owner, count }) if *owner == me && *count > 0 => {
                *count -= 1;
                if *count == 0 {
                    *owner = 0;
                }
                true
            }
            _ => false,
        };
        let wake = g.awaited(handle);
        drop(g);
        if wake {
            self.changed.notify_all();
        }
        ok
    }

    /// A thread ended with `code`.
    pub fn thread_done(&self, handle: u32, exit: u32) {
        let mut g = self.lock();
        if let Some(Obj::Thread { id, code, done }) = g.objects.get_mut(&handle) {
            *code = exit;
            *done = true;
            let id = *id;
            g.ended.insert(id);
        }
        drop(g);
        self.changed.notify_all();
    }

    /// `GetExitCodeThread`.
    #[must_use]
    pub fn thread_code(&self, handle: u32) -> Option<u32> {
        match self.lock().objects.get(&handle) {
            Some(Obj::Thread { code, .. }) => Some(*code),
            _ => None,
        }
    }

    /// `WaitForSingleObject` / `WaitForMultipleObjects` by thread `me`:
    /// waits until one (or, with `all`, every) handle is signalled, or
    /// `ms` milliseconds pass, or the run ends. Handles that are no object
    /// here (files, pseudo handles) count as signalled.
    pub fn wait(&self, me: u32, handles: &[u32], all: bool, ms: u32) -> u32 {
        let deadline = (ms != INFINITE).then(|| Instant::now() + Duration::from_millis(ms.into()));
        let mut g = self.lock();
        // whether `blocked` holds this wait (taken out on every return)
        let mut noted = false;
        loop {
            let ready: Vec<bool> = handles
                .iter()
                .map(|h| g.objects.get(h).is_none_or(|o| o.ready(me)))
                .collect();
            let hit = if all {
                ready.iter().all(|&r| r).then_some(0)
            } else {
                ready.iter().position(|&r| r)
            };
            if let Some(i) = hit {
                let take: Vec<u32> = if all {
                    handles.to_vec()
                } else {
                    vec![handles[i]]
                };
                for h in take {
                    if let Some(o) = g.objects.get_mut(&h) {
                        o.consume(me);
                    }
                }
                if noted {
                    g.blocked.remove(&me);
                }
                return WAIT_OBJECT_0 + u32::try_from(i).unwrap_or(0);
            }
            if self.stopping() || g.killed.contains_key(&me) {
                g.blocked.remove(&me);
                return WAIT_TIMEOUT;
            }
            // the main thread waiting for what a failed thread would have
            // signalled: the wait never ends (`all`: one such handle is
            // enough; else every handle not yet signalled must be one)
            if me == MAIN_THREAD && ms >= DEAD_MIN_MS && self.any_failed.load(Ordering::Acquire) {
                let dead: Vec<Option<Failure>> = handles
                    .iter()
                    .zip(&ready)
                    .filter(|(_, r)| !**r)
                    .map(|(h, _)| g.dead_handle(*h))
                    .collect();
                let hit = if all {
                    dead.iter().flatten().next().cloned()
                } else if dead.iter().all(Option::is_some) {
                    dead.first().cloned().flatten()
                } else {
                    None
                };
                if hit.is_some() {
                    g.dead = hit;
                    g.blocked.remove(&me);
                    return WAIT_FAILED;
                }
            }
            if !noted {
                g.blocked.insert(me, Blocked::Objects(handles.to_vec()));
                noted = true;
            }
            let slice = match deadline {
                Some(d) => {
                    let left = d.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        g.blocked.remove(&me);
                        return WAIT_TIMEOUT;
                    }
                    left.min(SLICE)
                }
                None => SLICE,
            };
            for &h in handles {
                note_wait(&mut g.waiting, h, true);
            }
            g = self
                .changed
                .wait_timeout(g, slice)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
            for &h in handles {
                note_wait(&mut g.waiting, h, false);
            }
        }
    }

    /// The section at `at`, new if there is none. Under the lock.
    fn section(&self, g: &mut Inner, at: u32) -> Sec<'_> {
        if let Some(s) = g.spilled.get(&at) {
            return Sec::Spilled(Arc::clone(s));
        }
        match self.sections.claim(at) {
            Some(s) => Sec::Slot(s),
            None => {
                let s = Arc::new(SectionSlot {
                    at: AtomicU32::new(at),
                    ..SectionSlot::default()
                });
                g.spilled.insert(at, Arc::clone(&s));
                Sec::Spilled(s)
            }
        }
    }

    /// Wakes the threads blocked on a section that was just freed. Taking
    /// the lock first lets a thread that counted itself as waiting, and
    /// then found the section still held, get to its wait: it holds the
    /// lock from the one to the other ([`Objects::section_wait`]).
    #[cold]
    fn wake_sections(&self) {
        drop(self.lock());
        self.changed.notify_all();
    }

    /// `InitializeCriticalSection*`.
    pub fn section_init(&self, at: u32) {
        let mut g = self.lock();
        let wake = self.section(&mut g, at).reset();
        drop(g);
        if wake {
            self.changed.notify_all();
        }
    }

    /// `DeleteCriticalSection`.
    pub fn section_delete(&self, at: u32) {
        let mut g = self.lock();
        let s = match g.spilled.remove(&at) {
            Some(s) => Sec::Spilled(s),
            None => match self.sections.find(at) {
                Some(s) => Sec::Slot(s),
                None => return,
            },
        };
        // a thread blocked on it sees the address gone and starts over
        s.at.store(GONE, Ordering::Release);
        let wake = s.reset();
        drop(g);
        if wake {
            self.changed.notify_all();
        }
    }

    /// `EnterCriticalSection` by `me` when it does not block (the section
    /// is free, or `me`'s already): whether `me` has it now. Without the
    /// lock; false also for a section not seen before.
    #[must_use]
    pub fn section_enter_free(&self, at: u32, me: u32) -> bool {
        self.sections.find(at).is_some_and(|s| s.try_enter(me))
    }

    /// `EnterCriticalSection` by `me` (blocks); false when the run ended
    /// before it got the section, or (the main thread) when its owner
    /// stopped on a failure, so it is never left ([`Objects::take_dead`]).
    pub fn section_enter(&self, at: u32, me: u32) -> bool {
        self.section_enter_free(at, me) || self.section_wait(at, me)
    }

    /// [`Objects::section_enter`] of a section that is held, or new.
    #[cold]
    fn section_wait(&self, at: u32, me: u32) -> bool {
        let mut g = self.lock();
        let mut s = self.section(&mut g, at);
        // counted before the try: a leave from here on sees this thread
        // and wakes it ([`SectionSlot::leave`])
        s.waiters.fetch_add(1, Ordering::SeqCst);
        let mut noted = false;
        let entered = loop {
            if s.at.load(Ordering::Acquire) != at {
                // deleted while this thread waited: a new section now
                s.waiters.fetch_sub(1, Ordering::SeqCst);
                s = self.section(&mut g, at);
                s.waiters.fetch_add(1, Ordering::SeqCst);
            }
            if s.try_enter(me) {
                break true;
            }
            let owner = s.owner.load(Ordering::SeqCst);
            if self.stopping() || g.killed.contains_key(&me) {
                break false;
            }
            if me == MAIN_THREAD
                && self.any_failed.load(Ordering::Acquire)
                && let Some(f) = g.failure(owner)
            {
                g.dead = Some(Failure {
                    thread: owner,
                    why: format!(
                        "{} on thread {owner:#x}; the main thread waits for critical section \
                         {at:#010x}, which that thread holds",
                        f.why
                    ),
                    eip: f.eip,
                });
                break false;
            }
            // a terminated thread never leaves what it holds (it unwinds
            // at its next call, `LeaveCriticalSection` included), nor one
            // that ended without leaving it
            if me == MAIN_THREAD
                && owner != 0
                && (g.ended.contains(&owner) || g.killed.contains_key(&owner))
            {
                let how = if g.killed.contains_key(&owner) {
                    "was terminated (TerminateThread)"
                } else {
                    "ended"
                };
                g.dead = Some(Failure {
                    thread: owner,
                    why: format!(
                        "thread {owner:#x} {how} holding critical section {at:#010x}; the main \
                         thread waits for it"
                    ),
                    eip: at,
                });
                break false;
            }
            if !noted {
                g.blocked.insert(me, Blocked::Section(at));
                noted = true;
            }
            g = self
                .changed
                .wait_timeout(g, SLICE)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        };
        s.waiters.fetch_sub(1, Ordering::SeqCst);
        g.blocked.remove(&me);
        entered
    }

    /// `TryEnterCriticalSection` by `me`.
    pub fn section_try(&self, at: u32, me: u32) -> bool {
        if self.section_enter_free(at, me) {
            return true;
        }
        let mut g = self.lock();
        self.section(&mut g, at).try_enter(me)
    }

    /// `LeaveCriticalSection` by `me`.
    pub fn section_leave(&self, at: u32, me: u32) {
        let wake = match self.sections.find(at) {
            Some(s) => s.leave(me),
            None => self.lock().spilled.get(&at).is_some_and(|s| s.leave(me)),
        };
        if wake {
            self.wake_sections();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn auto_reset_event_wakes_one_waiter_per_set() {
        let o = Arc::new(Objects::default());
        o.insert(
            8,
            Obj::Event {
                manual: false,
                set: false,
            },
        );
        let o2 = Arc::clone(&o);
        let t = std::thread::spawn(move || o2.wait(2, &[8], false, INFINITE));
        std::thread::sleep(Duration::from_millis(20));
        assert!(o.set_event(8, true, 1));
        assert_eq!(t.join().unwrap(), WAIT_OBJECT_0);
        // consumed: the next wait times out
        assert_eq!(o.wait(1, &[8], false, 10), WAIT_TIMEOUT);
    }

    #[test]
    fn critical_section_excludes_other_threads_and_recurses() {
        let o = Arc::new(Objects::default());
        o.section_init(0x100);
        assert!(o.section_enter(0x100, 1));
        assert!(o.section_enter(0x100, 1));
        assert!(!o.section_try(0x100, 2));
        let o2 = Arc::clone(&o);
        let t = std::thread::spawn(move || o2.section_enter(0x100, 2));
        o.section_leave(0x100, 1);
        std::thread::sleep(Duration::from_millis(20));
        assert!(!t.is_finished());
        o.section_leave(0x100, 1);
        assert!(t.join().unwrap());
    }

    #[test]
    fn semaphore_counts_and_stop_ends_waits() {
        let o = Arc::new(Objects::default());
        o.insert(4, Obj::Semaphore { count: 1, max: 2 });
        assert_eq!(o.wait(1, &[4], false, 0), WAIT_OBJECT_0);
        assert_eq!(o.wait(1, &[4], false, 0), WAIT_TIMEOUT);
        assert_eq!(o.release_semaphore(4, 2, 1), Some(0));
        assert_eq!(o.release_semaphore(4, 1, 1), None);
        let o2 = Arc::clone(&o);
        o.insert(
            12,
            Obj::Event {
                manual: true,
                set: false,
            },
        );
        let t = std::thread::spawn(move || o2.wait(3, &[12], false, INFINITE));
        o.stop();
        assert_eq!(t.join().unwrap(), WAIT_TIMEOUT);
    }

    #[test]
    fn kill_ends_only_that_threads_waits() {
        let o = Arc::new(Objects::default());
        o.insert(
            16,
            Obj::Event {
                manual: true,
                set: false,
            },
        );
        o.section_init(0x200);
        assert!(o.section_enter(0x200, 9));
        assert_eq!(o.killed(5), None);
        let (o2, o3) = (Arc::clone(&o), Arc::clone(&o));
        let waiter = std::thread::spawn(move || o2.wait(5, &[16], false, INFINITE));
        let entering = std::thread::spawn(move || o3.section_enter(0x200, 5));
        let o4 = Arc::clone(&o);
        let other = std::thread::spawn(move || o4.wait(6, &[16], false, 300));
        std::thread::sleep(Duration::from_millis(20));
        o.kill(5, 0x77);
        assert_eq!(waiter.join().unwrap(), WAIT_TIMEOUT);
        assert!(!entering.join().unwrap());
        assert_eq!(o.killed(5), Some(0x77));
        assert_eq!(o.killed(6), None);
        // thread 6 waits its full time out; the section stays thread 9's
        assert_eq!(other.join().unwrap(), WAIT_TIMEOUT);
        assert!(!o.section_try(0x200, 6));
    }

    fn event(o: &Objects, h: u32) {
        o.insert(
            h,
            Obj::Event {
                manual: false,
                set: false,
            },
        );
    }

    fn failure(thread: u32) -> Failure {
        Failure {
            thread,
            why: "unported address 0x0077ba70 (x) called from y".into(),
            eip: 0x0077_ba70,
        }
    }

    #[test]
    fn the_main_threads_wait_for_a_failed_threads_event_ends_naming_both() {
        let o = Arc::new(Objects::default());
        event(&o, 20);
        event(&o, 24);
        // thread 7 signalled 20 once (consumed), thread 8 signals 24
        assert!(o.set_event(20, true, 7));
        assert_eq!(o.wait(MAIN_THREAD, &[20], false, 0), WAIT_OBJECT_0);
        assert!(o.set_event(24, true, 8));
        assert_eq!(o.wait(MAIN_THREAD, &[24], false, 0), WAIT_OBJECT_0);
        // the failure comes while the main thread waits
        let o2 = Arc::clone(&o);
        let main = std::thread::spawn(move || o2.wait(MAIN_THREAD, &[20], false, INFINITE));
        std::thread::sleep(Duration::from_millis(30));
        assert!(!main.is_finished());
        o.thread_failed(failure(7));
        assert_eq!(main.join().unwrap(), WAIT_FAILED);
        let dead = o.take_dead().expect("the dead wait's stop");
        assert_eq!((dead.thread, dead.eip), (7, 0x0077_ba70));
        assert!(
            dead.why
                .starts_with("unported address 0x0077ba70 (x) called from y on thread 0x7; ")
                && dead
                    .why
                    .contains("waits for event 0x14, which that thread signals"),
            "{}",
            dead.why
        );
        assert!(o.take_dead().is_none(), "taken once");
        // another thread's wait on it is only a wait (it times out)
        assert_eq!(o.wait(3, &[20], false, 1000), WAIT_TIMEOUT);
        // a poll is not judged; nor an any-wait with a live signaller
        assert_eq!(o.wait(MAIN_THREAD, &[20], false, 100), WAIT_TIMEOUT);
        assert_eq!(
            o.wait(MAIN_THREAD, &[20, 24], false, 1000),
            WAIT_TIMEOUT,
            "thread 8 can still signal 24"
        );
        assert!(o.take_dead().is_none());
        // a wait for all: the dead handle is enough
        assert_eq!(o.wait(MAIN_THREAD, &[24, 20], true, INFINITE), WAIT_FAILED);
        assert_eq!(o.take_dead().map(|d| d.thread), Some(7));
        assert_eq!(o.first_failure(), Some(failure(7)));
    }

    #[test]
    fn the_main_thread_entering_a_failed_threads_section_ends() {
        let o = Arc::new(Objects::default());
        o.section_init(0x300);
        assert!(o.section_enter(0x300, 9));
        o.thread_failed(failure(9));
        // another thread just waits (until the run stops)
        let o2 = Arc::clone(&o);
        let other = std::thread::spawn(move || o2.section_enter(0x300, 5));
        assert!(!o.section_enter(0x300, MAIN_THREAD));
        let dead = o.take_dead().expect("the dead wait's stop");
        assert!(
            dead.why
                .contains("waits for critical section 0x00000300, which that thread holds"),
            "{}",
            dead.why
        );
        std::thread::sleep(Duration::from_millis(30));
        assert!(!other.is_finished());
        assert!(
            o.blocked(5)
                .is_some_and(|b| b.contains("held by thread 0x9"))
        );
        o.stop();
        assert!(!other.join().unwrap());
        assert!(o.blocked(5).is_none());
    }

    #[test]
    fn the_main_thread_entering_a_section_a_terminated_thread_holds_ends() {
        let o = Objects::default();
        o.section_init(0x400);
        o.insert(
            40,
            Obj::Thread {
                id: 11,
                code: STILL_ACTIVE,
                done: false,
            },
        );
        assert!(o.section_enter(0x400, 11));
        o.kill(11, 0);
        assert!(!o.section_enter(0x400, MAIN_THREAD));
        let dead = o.take_dead().expect("the dead wait's stop");
        assert_eq!(
            dead.why,
            "thread 0xb was terminated (TerminateThread) holding critical section 0x00000400; \
             the main thread waits for it"
        );
        // one that ended holding it
        o.section_init(0x404);
        o.insert(
            44,
            Obj::Thread {
                id: 12,
                code: STILL_ACTIVE,
                done: false,
            },
        );
        assert!(o.section_enter(0x404, 12));
        o.thread_done(44, 0);
        assert!(!o.section_enter(0x404, MAIN_THREAD));
        assert!(
            o.take_dead()
                .is_some_and(|d| d.why.starts_with("thread 0xc ended holding"))
        );
    }

    /// Many threads in and out of a few sections, each adding to a count
    /// its section guards: no addition is lost, and every thread ends.
    #[test]
    fn critical_sections_exclude_under_contention() {
        const THREADS: u32 = 8;
        const ROUNDS: u32 = 20_000;
        let o = Arc::new(Objects::default());
        let counts: Arc<Vec<AtomicU32>> = Arc::new((0..3).map(|_| AtomicU32::new(0)).collect());
        let threads: Vec<_> = (0..THREADS)
            .map(|t| {
                let (o, counts) = (Arc::clone(&o), Arc::clone(&counts));
                std::thread::spawn(move || {
                    let me = 0x2000 + t;
                    for round in 0..ROUNDS {
                        let i = (round + t) % 3;
                        let at = 0x5000 + 0x18 * i;
                        let count = &counts[i as usize];
                        assert!(o.section_enter(at, me));
                        // entered again by its owner, as the game does
                        assert!(o.section_enter(at, me));
                        // not one atomic step: a second thread in here
                        // loses an addition
                        let n = count.load(Ordering::Relaxed);
                        std::hint::spin_loop();
                        count.store(n + 1, Ordering::Relaxed);
                        o.section_leave(at, me);
                        o.section_leave(at, me);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let total: u32 = counts.iter().map(|c| c.load(Ordering::Relaxed)).sum();
        assert_eq!(total, THREADS * ROUNDS);
        // all left: free for anyone
        assert!(o.section_try(0x5000, 1));
    }

    #[test]
    fn a_leave_wakes_the_thread_blocked_on_the_section() {
        let o = Arc::new(Objects::default());
        // a wake lost would show as a wait's whole slice
        let mut slow = 0;
        for round in 0..200u32 {
            let at = 0x6000 + 0x18 * (round % 4);
            assert!(o.section_enter(at, 1));
            let o2 = Arc::clone(&o);
            let t = std::thread::spawn(move || {
                let entered = o2.section_enter(at, 2);
                o2.section_leave(at, 2);
                entered
            });
            // sometimes before the other thread blocks, sometimes after
            if round % 2 == 0 {
                while o.blocked(2).is_none() {
                    std::thread::yield_now();
                }
            }
            let left = Instant::now();
            o.section_leave(at, 1);
            assert!(t.join().unwrap());
            if left.elapsed() >= SLICE - Duration::from_millis(5) {
                slow += 1;
            }
        }
        // a busy machine may hold a thread up for a slice once or twice;
        // lost wakes would do it in most rounds
        assert!(slow <= 4, "{slow} of 200 leaves woke nobody");
    }

    #[test]
    fn a_deleted_sections_slot_serves_the_next_new_section() {
        let o = Objects {
            sections: Sections::new(4),
            ..Objects::default()
        };
        // three of the four slots get an address, the rest spill
        for at in [0x100, 0x118, 0x130, 0x148, 0x160] {
            o.section_init(at);
            assert!(o.section_enter(at, 7));
            assert!(!o.section_try(at, 8));
        }
        assert_eq!(o.sections.used.load(Ordering::Relaxed), 3);
        assert_eq!(o.lock().spilled.len(), 2);
        assert!(o.sections.find(0x148).is_none() && o.sections.find(0x130).is_some());
        // a spilled section leaves and is deleted like any other
        o.section_leave(0x148, 7);
        assert!(o.section_try(0x148, 8));
        o.section_delete(0x148);
        assert_eq!(o.lock().spilled.len(), 1);
        // a deleted one is free again under its address, as a new section
        o.section_delete(0x118);
        assert!(o.sections.find(0x118).is_none());
        assert!(o.section_try(0x118, 8));
        o.section_delete(0x118);
        // and its slot serves another address; the others are still held
        assert!(o.section_enter(0x200, 9));
        assert!(o.sections.find(0x200).is_some());
        assert_eq!(o.sections.used.load(Ordering::Relaxed), 3);
        for at in [0x100, 0x130, 0x160] {
            assert!(!o.section_try(at, 8), "{at:#x}");
            o.section_leave(at, 7);
            assert!(o.section_try(at, 8), "{at:#x}");
        }
        // address 0 is a section too (never the table's)
        assert!(o.section_enter(0, 7));
        assert!(!o.section_try(0, 8));
        o.section_leave(0, 7);
        assert!(o.section_try(0, 8));
        // a leave by a thread that does not hold it changes nothing
        o.section_leave(0x200, 8);
        assert!(!o.section_try(0x200, 8));
    }

    #[test]
    fn a_thread_blocked_on_a_section_that_is_deleted_enters_the_new_one() {
        let o = Arc::new(Objects::default());
        assert!(o.section_enter(0x700, 1));
        let o2 = Arc::clone(&o);
        let t = std::thread::spawn(move || o2.section_enter(0x700, 2));
        while o.blocked(2).is_none() {
            std::thread::yield_now();
        }
        o.section_delete(0x700);
        assert!(t.join().unwrap());
        assert!(!o.section_try(0x700, 1), "thread 2 holds the new section");
        assert!(o.blocked(2).is_none());
    }

    /// Timing only (`--ignored --nocapture`): a free section entered and
    /// left, by one thread alone and while a second thread does the same
    /// on another section (the main and the render thread).
    #[test]
    #[ignore = "a benchmark: prints the time of an enter and leave"]
    fn bench_section_enter_and_leave() {
        const N: u32 = 2_000_000;
        fn run(o: &Objects, at: u32, me: u32) -> f64 {
            let t = Instant::now();
            for _ in 0..N {
                o.section_enter(at, me);
                o.section_leave(at, me);
            }
            t.elapsed().as_secs_f64() * 1e9 / f64::from(N)
        }
        let o = Arc::new(Objects::default());
        for at in (0x1000..0x4000).step_by(0x18) {
            o.section_init(at);
        }
        let alone = run(&o, 0x1000, 1);
        let o2 = Arc::clone(&o);
        let other = std::thread::spawn(move || run(&o2, 0x1018, 2));
        let with = run(&o, 0x1000, 1);
        let theirs = other.join().unwrap();
        println!(
            "section enter and leave: alone {alone:.1} ns; two threads on two sections \
             {with:.1} and {theirs:.1} ns"
        );
    }
}
