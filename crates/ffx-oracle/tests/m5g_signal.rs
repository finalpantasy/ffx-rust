//! Parity tests (`m5g_*`) for the Atel signal-queue ports of
//! `ffx_script::vm::bridge::signal` that no other test calls on its own
//! (`AtelLinkSigWork*`, `AtelCancelSignals`, `AtelSignalReply`,
//! `AtelSearchReplySignal`, `AtelFreeSignal`, `AtelIsSignalQueued`,
//! `AtelChangeLevelHeader`, `AtelInitLevelMove`, `AtelStartSignal`,
//! `AtelFindActorByChar`, `Script_Op7a`): the original machine code and the
//! port on two oracles of `FFX_SNAPSHOT` (the field snapshot) with a
//! synthetic signal queue per worker; results and every byte written must
//! agree. Needs `FFX_GAME_DIR` and `FFX_SNAPSHOT`.

#![allow(clippy::cast_possible_truncation, clippy::too_many_lines)]

use std::path::PathBuf;

use ffx_bridge::Mem;
use ffx_oracle::{Conv, Oracle, Pages};
use ffx_script::vm::bridge::signal::{self as sg, sig, siglevel, sigwork};
use ffx_script::vm::{bridge as v, ctrl, level, worker};

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
}

fn pair() -> Option<(Oracle, Oracle)> {
    let (Some(dir), Some(snap)) = (
        std::env::var_os("FFX_GAME_DIR"),
        std::env::var_os("FFX_SNAPSHOT"),
    ) else {
        eprintln!("FFX_GAME_DIR or FFX_SNAPSHOT is not set; skipping");
        return None;
    };
    let exe = PathBuf::from(dir).join("FFX.exe");
    let pages = Pages::read(PathBuf::from(snap)).unwrap();
    let mut p = (
        Oracle::from_snapshot(&exe, &pages).unwrap(),
        Oracle::from_snapshot(&exe, &pages).unwrap(),
    );
    for o in [&mut p.0, &mut p.1] {
        // the debug hook REQ calls spins on a sound thread flag
        let at = o.rebase(sg::REQ_HOOK);
        o.stub_return(at, 0).unwrap();
    }
    Some(p)
}

fn orig(a: &mut Oracle, f: u32, args: &[u32]) -> u32 {
    let r = a
        .call(a.rebase(f), Conv::Cdecl, args)
        .unwrap_or_else(|e| panic!("{f:#x}{args:x?}: {e}"));
    assert!(r.st0_raw.is_none(), "{f:#x}: float result");
    r.eax
}

fn no_diff(a: &mut Oracle, b: &mut Oracle, what: &str) {
    let stack = a.stack_range();
    let d: Vec<_> = a
        .diff(b)
        .unwrap()
        .into_iter()
        .filter(|&(at, _, _)| {
            let w = at & !3;
            !(stack.contains(&Mem::read::<u32>(a, w)) && stack.contains(&Mem::read::<u32>(b, w)))
        })
        .collect();
    if !d.is_empty() {
        for &(at, _, _) in d.iter().take(8) {
            let base = at & !0x1f;
            let wa: Vec<u32> = (0..8).map(|k| Mem::read::<u32>(a, base + k * 4)).collect();
            let wb: Vec<u32> = (0..8).map(|k| Mem::read::<u32>(b, base + k * 4)).collect();
            eprintln!("DUMP {at:#x} node {base:#x}\n  orig {wa:x?}\n  port {wb:x?}");
        }
        eprintln!("DIFF {d:x?}");
    }
    assert_eq!(d, [], "{what}: memory");
    a.clear_dirty();
    b.clear_dirty();
}

fn poke<T: ffx_bridge::Value>(a: &mut Oracle, b: &mut Oracle, addr: u32, value: T) {
    Mem::write(a, addr, value);
    Mem::write(b, addr, value);
}

fn alloc_both(a: &mut Oracle, b: &mut Oracle, len: usize) -> u32 {
    let at = a.alloc(len).unwrap();
    assert_eq!(b.alloc(len).unwrap(), at);
    at
}

fn workers(b: &mut Oracle) -> Vec<u32> {
    let c = v::CONTEXT.get(&*b);
    let n = u32::from(Mem::read::<u16>(&*b, c + ctrl::WORKERS));
    (0..n).map(|i| v::atel_get_basic_work(b, i.cast_signed())).collect()
}

/// A queue of 1 to 5 random nodes and a free list of 3 on worker `w`.
fn make_queue(a: &mut Oracle, b: &mut Oracle, rng: &mut Rng, w: u32, n_workers: u32) -> Vec<u32> {
    let mut nodes = Vec::new();
    let count = 1 + rng.below(5);
    for _ in 0..count + 3 {
        let n = alloc_both(a, b, 0x20);
        for k in 0..0x20 {
            poke(a, b, n + k, 0u8);
        }
        nodes.push(n);
    }
    let (queue, free) = nodes.split_at(count as usize);
    for (i, &n) in queue.iter().enumerate() {
        let next = queue.get(i + 1).copied().unwrap_or(0);
        let prev = if i == 0 { w + sigwork::QUEUE } else { queue[i - 1] };
        poke(a, b, n + sig::NEXT, next);
        poke(a, b, n + sig::PREV, prev);
        poke(a, b, n + sig::ENTRY, rng.below(6) as u16);
        let from = if rng.below(4) == 0 { 0xffff } else { rng.below(n_workers) as u16 };
        poke(a, b, n + sig::FROM, from);
        poke(a, b, n + sig::TO, rng.below(n_workers) as u16);
        let state = rng.below(4) as u8;
        let new = (rng.below(2) as u8) << 7;
        poke(a, b, n + sig::LEVEL, (rng.below(4) as u8) | state << 4 | new);
        poke(a, b, n + sig::KIND, rng.below(4) as u8);
        poke(a, b, n + sig::HEADER, 0u16);
        poke(a, b, n + sig::HEADER + 2, 0u16);
        poke(a, b, n + sig::HEADER + 4, 0u16);
    }
    for (i, &n) in free.iter().enumerate() {
        let next = free.get(i + 1).copied().unwrap_or(0);
        let prev = if i == 0 { w + sigwork::FREE } else { free[i - 1] };
        poke(a, b, n + sig::NEXT, next);
        poke(a, b, n + sig::PREV, prev);
    }
    poke(a, b, w + sigwork::QUEUE, queue[0]);
    poke(a, b, w + sigwork::FREE, free[0]);
    poke(a, b, w + sigwork::CURRENT, 0u32);
    nodes
}

/// Runs `case` on `rounds` fresh queues of each real worker.
fn each_worker(seed: u32, rounds: u32, mut case: impl FnMut(&mut Oracle, &mut Oracle, &mut Rng, u32, u32, &[u32], u32)) {
    let Some((mut a, mut b)) = pair() else { return };
    let ws = workers(&mut b);
    assert!(!ws.is_empty());
    let nw = ws.len() as u32;
    let mut rng = Rng(seed);
    for round in 0..rounds {
        for (i, &w) in ws.iter().enumerate().take(12) {
            let nodes = make_queue(&mut a, &mut b, &mut rng, w, nw);
            let count = nodes.len() as u32 - 3;
            case(&mut a, &mut b, &mut rng, i as u32, w, &nodes, count);
            no_diff(&mut a, &mut b, &format!("round {round} worker {i}"));
        }
    }
}

macro_rules! seeds {
    ($($name:ident: $body:ident, $seed:expr;)*) => {
        $( #[test] fn $name() { $body($seed); } )*
    };
}

fn link(seed: u32) {
    let Some((mut a, mut b)) = pair() else { return };
    let mut rng = Rng(seed);
    for round in 0..60 {
        let pool: Vec<u32> = (0..6).map(|_| alloc_both(&mut a, &mut b, 0x20)).collect();
        for (k, &n) in pool.iter().enumerate() {
            let next = pool.get(k + 1).copied().filter(|_| rng.below(4) != 0).unwrap_or(0);
            let prev = if k > 0 && rng.below(4) != 0 { pool[k - 1] } else { 0 };
            poke(&mut a, &mut b, n, next);
            poke(&mut a, &mut b, n + 4, prev);
        }
        let i = rng.below(5) as usize;
        let at = pool[i];
        let n = pool[5];
        let head = pool[0];
        for which in 0..3 {
            let (f, name) = [
                (0x0086_dc10, "AtelLinkSigWorkNext"),
                (0x0086_dc30, "AtelLinkSigWorkPrev"),
                (0x0086_dc50, "AtelLinkSigWorkButtom"),
            ][which];
            // each variant on a fresh copy of the pool state: run the
            // original on a, the port on b, compare, then both continue
            let arg = if which == 2 { head } else { at };
            orig(&mut a, f, &[arg, n]);
            match which {
                0 => sg::atel_link_sig_work_next(&mut b, arg, n),
                1 => sg::atel_link_sig_work_prev(&mut b, arg, n),
                _ => sg::atel_link_sig_work_buttom(&mut b, arg, n),
            }
            no_diff(&mut a, &mut b, &format!("{name} round {round}"));
            // restore the new node's links for the next variant
            poke(&mut a, &mut b, n, 0u32);
            poke(&mut a, &mut b, n + 4, 0u32);
        }
    }
}

fn cancel(seed: u32) {
    each_worker(seed, 8, |a, b, rng, _i, w, _n, _c| {
        let lvl = rng.below(6).wrapping_sub(1);
        let mode = rng.below(3);
        orig(a, 0x0087_2860, &[w, lvl, mode]);
        sg::atel_cancel_signals(b, w, lvl.cast_signed(), mode);
    });
}

fn reply(seed: u32) {
    each_worker(seed, 8, |a, b, rng, _i, w, nodes, count| {
        let n = if rng.below(6) == 0 { 0 } else { nodes[rng.below(count) as usize] };
        orig(a, 0x0087_1650, &[w, n]);
        sg::atel_signal_reply(b, w, n);
    });
}

fn search(seed: u32) {
    each_worker(seed, 8, |a, b, rng, _i, w, nodes, count| {
        let l = w + worker::LEVELS + rng.below(3) * level::SIZE;
        let pick = nodes[rng.below(count) as usize];
        // wait on what a node of the queue is, or on something random
        let (entry, from, lvl) = if rng.below(3) == 0 {
            (rng.below(6) as u16, rng.below(4) as u16, rng.below(4) as u16)
        } else {
            (
                Mem::read::<u16>(b, pick + sig::ENTRY),
                Mem::read::<u16>(b, pick + sig::FROM),
                u16::from(Mem::read::<u8>(b, pick + sig::LEVEL) & 0xf),
            )
        };
        poke(a, b, l + siglevel::WAIT_ENTRY, entry);
        poke(a, b, l + siglevel::WAIT_WORKER, from);
        poke(a, b, l + siglevel::WAIT_LEVEL, lvl);
        let ra = orig(a, 0x0086_35c0, &[w, l]);
        let rb = sg::atel_search_reply_signal(b, w, l);
        assert_eq!(ra, rb, "AtelSearchReplySignal result");
    });
}

fn free_signal(seed: u32) {
    each_worker(seed, 8, |a, b, rng, i, _w, nodes, count| {
        let n = if rng.below(6) == 0 { 0 } else { nodes[rng.below(count) as usize] };
        orig(a, 0x0086_54c0, &[i, n]);
        sg::atel_free_signal(b, i, n);
    });
}

fn queued(seed: u32) {
    each_worker(seed, 8, |a, b, rng, i, _w, nodes, count| {
        let entry = if rng.below(2) == 0 {
            u32::from(Mem::read::<u16>(b, nodes[rng.below(count) as usize] + sig::ENTRY))
        } else {
            rng.below(8)
        };
        let ra = orig(a, 0x0086_3570, &[i, entry]);
        let rb = sg::atel_is_signal_queued(b, i, entry);
        assert_eq!(ra, rb, "AtelIsSignalQueued result");
    });
}

fn level_header(seed: u32) {
    each_worker(seed, 8, |a, b, rng, _i, w, _n, _c| {
        let l = w + worker::LEVELS + rng.below(3) * level::SIZE;
        poke(a, b, l + siglevel::CTRL, rng.below(4) as u16);
        poke(a, b, l + siglevel::TABLE, rng.below(3) as u16);
        orig(a, 0x0086_2c60, &[w, l]);
        sg::atel_change_level_header(b, w, l);
    });
}

fn init_move(seed: u32) {
    each_worker(seed, 8, |a, b, rng, _i, w, _n, _c| {
        let l = w + worker::LEVELS + rng.below(3) * level::SIZE;
        let n = rng.below(4);
        orig(a, 0x0086_3750, &[w, l, n]);
        sg::atel_init_level_move(b, w, l, n);
    });
}

fn start(seed: u32) {
    each_worker(seed, 8, |a, b, rng, _i, w, nodes, count| {
        let n = if rng.below(8) == 0 { 0 } else { nodes[rng.below(count) as usize] };
        orig(a, 0x0086_90a0, &[w, n]);
        sg::atel_start_signal(b, w, n);
    });
}

fn find_actor(seed: u32) {
    let Some((mut a, mut b)) = pair() else { return };
    let ws = workers(&mut b);
    let mut rng = Rng(seed);
    for _ in 0..40 {
        let chr = if rng.below(2) == 0 {
            Mem::read::<u32>(&b, ws[rng.below(ws.len() as u32) as usize] + worker::BIND_PC)
        } else {
            rng.below(0x20)
        };
        let ra = orig(&mut a, 0x0086_a470, &[chr]);
        let rb = sg::atel_find_actor_by_char(&mut b, chr);
        assert_eq!(ra, rb, "AtelFindActorByChar({chr:#x})");
    }
    no_diff(&mut a, &mut b, "AtelFindActorByChar");
}

fn op7a(seed: u32) {
    each_worker(seed, 6, |a, b, rng, _i, w, _n, _c| {
        let t = Mem::read::<u32>(b, w + 0x2e4);
        let key = if t != 0 && rng.below(2) == 0 {
            u32::from(Mem::read::<u16>(b, t + rng.below(7) * 8))
        } else {
            rng.below(0x40)
        };
        let value = rng.next();
        let ra = orig(a, 0x0086_fab0, &[w, key, value]);
        let rb = sg::script_op7a(b, w, key, value);
        assert_eq!(ra, rb, "Script_Op7a result");
    });
}

seeds! {
    m5g_link_sig_work_a: link, 0x1234_5671;
    m5g_link_sig_work_b: link, 0x2345_6781;
    m5g_link_sig_work_c: link, 0x3456_7891;
    m5g_cancel_signals_a: cancel, 0x1111_0001;
    m5g_cancel_signals_b: cancel, 0x1111_0002;
    m5g_cancel_signals_c: cancel, 0x1111_0003;
    m5g_signal_reply_a: reply, 0x2222_0001;
    m5g_signal_reply_b: reply, 0x2222_0002;
    m5g_search_reply_signal_a: search, 0x3333_0001;
    m5g_search_reply_signal_b: search, 0x3333_0002;
    m5g_free_signal_a: free_signal, 0x4444_0001;
    m5g_free_signal_b: free_signal, 0x4444_0002;
    m5g_is_signal_queued_a: queued, 0x5555_0001;
    m5g_is_signal_queued_b: queued, 0x5555_0002;
    m5g_change_level_header: level_header, 0x6666_0001;
    m5g_init_level_move_a: init_move, 0x7777_0001;
    m5g_init_level_move_b: init_move, 0x7777_0002;
    m5g_start_signal_a: start, 0x8888_0001;
    m5g_start_signal_b: start, 0x8888_0002;
    m5g_find_actor_by_char: find_actor, 0x9999_0001;
    m5g_script_op7a_a: op7a, 0xaaaa_0001;
    m5g_script_op7a_b: op7a, 0xaaaa_0002;
}
