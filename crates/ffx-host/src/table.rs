//! The function table (docs/host.md, "The function table"): every port
//! under its original address. Unicorn code that reaches a registered
//! address enters the port; a port that calls an address goes through
//! [`crate::exec::Exec::call`], which takes the port when there is one and
//! Unicorn otherwise. Later this is the modding seam: a mod replaces an
//! entry.

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};

use crate::exec::Exec;

/// The convention, the arguments and the result: `ffx_bridge::route`'s,
/// which the ports' calls into the game use too.
pub use ffx_bridge::route::{Args, Conv, Ret};

/// A port: the original's arguments in, its result out.
#[derive(Debug, Clone, Copy)]
pub enum Port {
    /// With the executor, for calls back into the game (the hand-written
    /// ports of [`crate::ports`]).
    Exec(fn(&mut Exec, &Args) -> Ret),
    /// A `ported!` shim (`ffx-host-ports`): its calls go through
    /// `ffx_bridge::route`, which the executor serves while it runs.
    Routed(fn(&Args) -> Ret),
    /// A hook chain ([`Table::chain`]): the index of its [`Chain`].
    Chain(u32),
}

/// A hook in a [`Chain`] (docs/mods.md, "How it works").
#[derive(Debug, Clone, Copy)]
pub enum Link {
    /// A Rust hook: the caller's arguments and the rest of the chain
    /// ([`crate::exec::Next`], which it calls to go on, or doesn't to
    /// replace the function).
    Rust(fn(&mut Exec, &Args, crate::exec::Next) -> Ret),
    /// A mod's .NET hook, by the number the mod host gave it.
    Managed(u32),
}

/// The hooks on one address and the entry they replaced (the chain's end).
/// The last hook added runs first.
#[derive(Debug, Clone)]
pub struct Chain {
    /// The address.
    pub addr: u32,
    /// The hooks, in the order they were added.
    pub links: Vec<Link>,
    /// What was registered there before the first hook.
    pub end: Entry,
}

/// One entry.
#[derive(Debug, Clone, Copy)]
pub struct Entry {
    /// The `ffx.sym` name.
    pub name: &'static str,
    /// The convention.
    pub conv: Conv,
    /// Stack words the caller pushes (register arguments not counted).
    pub words: usize,
    /// The port.
    pub port: Port,
}

/// A hasher for game addresses (`u32` keys): one multiply, for the maps
/// every call looks up (m5-perf1; `std`'s `SipHash` and the 15,000-entry
/// `BTreeMap` were a measurable part of each call's dispatch).
#[derive(Debug, Default, Clone, Copy)]
pub struct AddrHasher(u64);

impl Hasher for AddrHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(8) ^ u64::from(b)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
    }
    fn write_u32(&mut self, n: u32) {
        // the high bits carry the mix: hashbrown takes its tag from them
        self.0 = (self.0 ^ u64::from(n)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, n: usize) {
        self.0 = (self.0 ^ n as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

/// A map keyed by game address with [`AddrHasher`].
pub type AddrMap<V> = HashMap<u32, V, BuildHasherDefault<AddrHasher>>;

/// One slot of [`Table::hot`], the open-addressed index of the ports by
/// address: 16 bytes, so a lookup reads one cache line, and a plain
/// `ported!` port's function comes with it (the executor's common call
/// needs nothing else of the entry).
#[derive(Debug, Clone, Copy)]
pub struct Hot {
    addr: u32,
    /// The address's dense number ([`PortHits`]); [`Hot::EMPTY`] for a free slot.
    id: u32,
    /// The function, when the entry is a [`Port::Routed`] one.
    routed: Option<fn(&Args) -> Ret>,
}

impl Hot {
    const EMPTY: u32 = u32::MAX;
    const FREE: Self = Self {
        addr: 0,
        id: Self::EMPTY,
        routed: None,
    };

    /// The dense number of the address.
    #[must_use]
    #[inline(always)]
    #[allow(clippy::inline_always)] // a field
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The function, when the entry is a [`Port::Routed`] one.
    #[must_use]
    #[inline(always)]
    #[allow(clippy::inline_always)] // a field
    pub fn routed(&self) -> Option<fn(&Args) -> Ret> {
        self.routed
    }
}

/// Every port by original address.
#[derive(Debug, Clone, Default)]
pub struct Table {
    entries: BTreeMap<u32, Entry>,
    /// The entries by dense number (the number the address got when it
    /// was first registered; the executor's call counters are an array by
    /// it, [`PortHits`]), as [`Table::get`] answers them.
    by_id: Vec<Entry>,
    /// The index of [`Table::by_id`] by address, linear probing, at most
    /// half full, a power of two long (every call looks one up; this
    /// replaced a hash map whose 64-byte buckets held whole entries, 2 MB
    /// for the 15,000 ports: past L2).
    hot: Vec<Hot>,
    /// Every registered address by its dense number.
    addrs: Vec<u32>,
    /// Ports that wrap their original: address → the original's first
    /// instructions (whole ones, position-independent), which the executor
    /// copies into a trampoline ([`crate::exec::Exec::call_original`]).
    wraps: BTreeMap<u32, &'static [u8]>,
    /// The ports wrappers replaced: address → the port.
    wrapped_ports: BTreeMap<u32, Entry>,
    /// The hook chains ([`Port::Chain`]'s index).
    chains: Vec<Chain>,
}

impl Table {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `entry` at `addr`, replacing (and returning) an earlier one.
    pub fn register(&mut self, addr: u32, entry: Entry) -> Option<Entry> {
        self.set_slot(addr, entry);
        self.entries.insert(addr, entry)
    }

    /// `entry` in the index at `addr`, under the number the address has
    /// (a new one on its first entry).
    fn set_slot(&mut self, addr: u32, entry: Entry) {
        let routed = match entry.port {
            Port::Routed(f) => Some(f),
            _ => None,
        };
        if let Some(h) = self.find_mut(addr) {
            h.routed = routed;
            let id = h.id as usize;
            self.by_id[id] = entry;
            return;
        }
        // (at most half full)
        if (self.by_id.len() + 1) * 2 > self.hot.len() {
            self.grow();
        }
        let id = u32::try_from(self.addrs.len()).unwrap_or(u32::MAX - 1);
        let mask = self.hot.len() - 1;
        let mut i = Self::home(addr, mask);
        while self.hot[i].id != Hot::EMPTY {
            i = (i + 1) & mask;
        }
        self.hot[i] = Hot { addr, id, routed };
        self.by_id.push(entry);
        self.addrs.push(addr);
    }

    /// Where `addr`'s probe starts: a multiplicative hash, whose high bits
    /// spread the 16-byte-aligned addresses of functions.
    #[inline(always)]
    #[allow(clippy::inline_always)] // a multiply and a shift
    fn home(addr: u32, mask: usize) -> usize {
        {
            let h = addr.wrapping_mul(0x9e37_79b1);
            ((h ^ (h >> 15)) as usize) & mask
        }
    }

    /// The slot of `addr`, when it has one.
    #[inline(always)]
    #[allow(clippy::inline_always)] // the lookup of every call
    fn find(&self, addr: u32) -> Option<&Hot> {
        let mask = self.hot.len().checked_sub(1)?;
        let mut i = Self::home(addr, mask);
        loop {
            let h = &self.hot[i];
            if h.id == Hot::EMPTY {
                return None;
            }
            if h.addr == addr {
                return Some(h);
            }
            i = (i + 1) & mask;
        }
    }

    fn find_mut(&mut self, addr: u32) -> Option<&mut Hot> {
        let mask = self.hot.len().checked_sub(1)?;
        let mut i = Self::home(addr, mask);
        loop {
            let id = self.hot[i].id;
            if id == Hot::EMPTY {
                return None;
            }
            if self.hot[i].addr == addr {
                return Some(&mut self.hot[i]);
            }
            i = (i + 1) & mask;
        }
    }

    /// The index twice as long (at least 64 slots), every address placed again.
    fn grow(&mut self) {
        let len = (self.hot.len() * 2).max(64);
        let mask = len - 1;
        let mut hot = vec![Hot::FREE; len];
        for h in self.hot.iter().filter(|h| h.id != Hot::EMPTY) {
            let mut i = Self::home(h.addr, mask);
            while hot[i].id != Hot::EMPTY {
                i = (i + 1) & mask;
            }
            hot[i] = *h;
        }
        self.hot = hot;
    }

    /// The index slot of `addr`: its dense number and, for a plain
    /// `ported!` port, its function. One 16-byte read.
    #[must_use]
    #[inline(always)]
    #[allow(clippy::inline_always)] // the lookup of every call
    pub fn hot(&self, addr: u32) -> Option<&Hot> {
        self.find(addr)
    }

    /// The entry with dense number `id`.
    #[must_use]
    pub fn by_id(&self, id: u32) -> Option<&Entry> {
        self.by_id.get(id as usize)
    }

    /// Registers `entry` at `addr` as a wrapper of the original there,
    /// whose code starts with `prologue` (checked against the image when
    /// the executor is built; the wrapper calls the original through
    /// [`crate::exec::Exec::call_original`]). When a port was registered
    /// there (a `ported!` entry), that port is what the wrapper calls as
    /// its original.
    pub fn wrap(&mut self, addr: u32, entry: Entry, prologue: &'static [u8]) -> Option<Entry> {
        self.wraps.insert(addr, prologue);
        self.set_slot(addr, entry);
        let replaced = self.entries.insert(addr, entry);
        if let Some(e) = replaced {
            self.wrapped_ports.insert(addr, e);
        }
        replaced
    }

    /// Adds `link` to the hooks on `addr`, in front of the ones there: the
    /// first hook makes a chain whose end is the entry registered there.
    /// `false` when no entry is registered at `addr` (nothing to hook).
    pub fn chain(&mut self, addr: u32, link: Link) -> bool {
        let Some(&entry) = self.entries.get(&addr) else {
            return false;
        };
        if let Port::Chain(i) = entry.port {
            self.chains[i as usize].links.push(link);
            return true;
        }
        let Ok(i) = u32::try_from(self.chains.len()) else {
            return false;
        };
        self.chains.push(Chain {
            addr,
            links: vec![link],
            end: entry,
        });
        let hooked = Entry {
            port: Port::Chain(i),
            ..entry
        };
        self.set_slot(addr, hooked);
        self.entries.insert(addr, hooked);
        true
    }

    /// The hook chain `i` ([`Port::Chain`]).
    #[must_use]
    pub fn chain_at(&self, i: u32) -> Option<&Chain> {
        self.chains.get(i as usize)
    }

    /// The port a wrapper at `addr` replaced ([`Table::wrap`]).
    #[must_use]
    pub fn wrapped_port(&self, addr: u32) -> Option<&Entry> {
        self.wrapped_ports.get(&addr)
    }

    /// The wrapped originals: address and prologue.
    pub fn wrapped(&self) -> impl Iterator<Item = (u32, &'static [u8])> + '_ {
        self.wraps.iter().map(|(&a, &p)| (a, p))
    }

    /// The port at `addr`.
    #[must_use]
    #[inline]
    pub fn get(&self, addr: u32) -> Option<&Entry> {
        self.find(addr).and_then(|h| self.by_id.get(h.id as usize))
    }

    /// The port at `addr` and the dense number of the address
    /// ([`PortHits::hit`]): one lookup for both.
    #[must_use]
    #[inline]
    pub fn get_numbered(&self, addr: u32) -> Option<(&Entry, u32)> {
        self.find(addr)
            .and_then(|h| self.by_id.get(h.id as usize).map(|e| (e, h.id)))
    }

    /// The addresses by their dense numbers, for [`PortHits`].
    #[must_use]
    pub fn port_ids(&self) -> std::sync::Arc<PortIds> {
        let live = crate::hook_hits::enabled().then(|| {
            let names: Vec<&'static str> = self
                .addrs
                .iter()
                .map(|&a| self.get(a).map_or("?", |e| e.name))
                .collect();
            crate::hook_hits::register(&self.addrs, &names)
        });
        std::sync::Arc::new(PortIds {
            addrs: self.addrs.clone(),
            ids: (0u32..).zip(&self.addrs).map(|(i, &a)| (a, i)).collect(),
            live: live.flatten(),
        })
    }

    /// Every address with a port.
    pub fn addresses(&self) -> impl Iterator<Item = u32> + '_ {
        self.entries.keys().copied()
    }

    /// Every entry by address.
    pub fn entries(&self) -> impl Iterator<Item = (u32, Entry)> + '_ {
        self.entries.iter().map(|(&a, &e)| (a, e))
    }

    /// How many ports.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The dense numbers of a table's addresses ([`Table::port_ids`]).
#[derive(Debug, Default)]
pub struct PortIds {
    addrs: Vec<u32>,
    ids: AddrMap<u32>,
    /// The process-wide counts of `FFX_HOST_HOOK_HITS`
    /// ([`crate::hook_hits`]), by dense number; none when the mode is off.
    pub(crate) live: Option<crate::hook_hits::Live>,
}

/// How often each port was entered, by address: [`Stats::ports`]
/// (`crate::exec::Stats`). The executor counts at every call, so the
/// counts are an array by the dense number the table gave the address
/// ([`Table::get_numbered`]), not a hash map; it reads as one: an address
/// is present once it has a count, and the addresses and counts come out
/// in no particular order (sort for a listing).
#[derive(Debug, Default, Clone)]
pub struct PortHits {
    ids: std::sync::Arc<PortIds>,
    /// The counts by dense number (zero: never entered).
    dense: Vec<u64>,
    /// The counts of addresses that have no number (not in the table the
    /// numbers came from).
    sparse: AddrMap<u64>,
    /// `ids`' process-wide counts (`FFX_HOST_HOOK_HITS`; none when off).
    live: Option<crate::hook_hits::Live>,
}

impl PortHits {
    /// Counts by `ids`' numbers.
    #[must_use]
    pub fn new(ids: std::sync::Arc<PortIds>) -> Self {
        Self {
            dense: vec![0; ids.addrs.len()],
            live: ids.live.clone(),
            ids,
            sparse: AddrMap::default(),
        }
    }

    /// One entry of the port at `addr` that came without its number (a
    /// port Unicorn code or a wrapper called): counted as [`PortHits::add`]
    /// does, and in the process-wide counts when `FFX_HOST_HOOK_HITS` is on.
    pub fn enter(&mut self, addr: u32) {
        self.add(addr, 1);
        if let Some(live) = &self.live
            && let Some(&id) = self.ids.ids.get(&addr)
            && let Some(n) = live.get(id as usize)
        {
            n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// One entry of the port numbered `id` (at `addr`).
    #[inline]
    pub fn hit(&mut self, id: u32, addr: u32) {
        debug_assert!(self.ids.addrs.get(id as usize).is_none_or(|&a| a == addr));
        if let Some(live) = &self.live
            && let Some(n) = live.get(id as usize)
        {
            n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        match self.dense.get_mut(id as usize) {
            Some(n) => *n += 1,
            None => *self.sparse.entry(addr).or_default() += 1,
        }
    }

    /// `n` entries of the port at `addr`.
    pub fn add(&mut self, addr: u32, n: u64) {
        match self
            .ids
            .ids
            .get(&addr)
            .and_then(|&i| self.dense.get_mut(i as usize))
        {
            Some(c) => *c += n,
            None => *self.sparse.entry(addr).or_default() += n,
        }
    }

    /// The entries of the port at `addr`, once it has any.
    #[must_use]
    pub fn get(&self, addr: &u32) -> Option<&u64> {
        let n = match self
            .ids
            .ids
            .get(addr)
            .and_then(|&i| self.dense.get(i as usize))
        {
            Some(n) => n,
            None => self.sparse.get(addr)?,
        };
        (*n != 0).then_some(n)
    }

    /// The ports with entries and their counts.
    pub fn iter(&self) -> impl Iterator<Item = (&u32, &u64)> {
        self.ids
            .addrs
            .iter()
            .zip(&self.dense)
            .filter(|(_, n)| **n != 0)
            .chain(self.sparse.iter().filter(|(_, n)| **n != 0))
    }

    /// The counts of the ports with entries.
    pub fn values(&self) -> impl Iterator<Item = &u64> {
        self.iter().map(|(_, n)| n)
    }

    /// How many ports have entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.iter().count()
    }

    /// Whether no port has.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }
}

impl<'a> IntoIterator for &'a PortHits {
    type Item = (&'a u32, &'a u64);
    type IntoIter = Box<dyn Iterator<Item = (&'a u32, &'a u64)> + 'a>;
    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}

impl std::ops::Index<&u32> for PortHits {
    type Output = u64;
    fn index(&self, addr: &u32) -> &u64 {
        self.get(addr).expect("a port with entries")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nothing(_: &Args) -> Ret {
        Ret::VOID
    }

    fn entry(name: &'static str, words: usize) -> Entry {
        Entry {
            name,
            conv: Conv::Cdecl,
            words,
            port: Port::Routed(nothing),
        }
    }

    /// A xorshift stream.
    fn rng(seed: u32) -> impl FnMut() -> u32 {
        let mut x = seed | 1;
        move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        }
    }

    /// The table's lookup against the map it replaced, over registers,
    /// wraps and chains in a random order (an address registered twice
    /// keeps its number and takes the later entry).
    #[test]
    fn the_numbered_index_matches_a_plain_map() {
        let mut next = rng(0x1234_5678);
        let mut t = Table::new();
        let mut model: BTreeMap<u32, Entry> = BTreeMap::new();
        for step in 0..3000u32 {
            let addr = 0x0040_0000 + (next() % 700) * 16;
            match next() % 5 {
                0 | 1 => {
                    let e = entry("reg", (step % 9) as usize);
                    assert_eq!(
                        t.register(addr, e).map(|e| e.words),
                        model.insert(addr, e).map(|e| e.words)
                    );
                }
                2 => {
                    let e = entry("wrap", (step % 9) as usize);
                    let was = t.wrap(addr, e, &[0x90]).map(|e| e.words);
                    assert_eq!(was, model.insert(addr, e).map(|e| e.words));
                }
                _ => {
                    let link = Link::Managed(step);
                    let had = model.contains_key(&addr);
                    assert_eq!(t.chain(addr, link), had);
                    if had {
                        let e = t.get(addr).copied().unwrap();
                        assert!(matches!(e.port, Port::Chain(_)));
                        model.insert(addr, e);
                    }
                }
            }
        }
        let ids = t.port_ids();
        let mut seen = std::collections::BTreeSet::new();
        for addr in 0x0040_0000..0x0040_0000 + 720 * 16 {
            let want = model.get(&addr).map(|e| (e.name, e.words));
            assert_eq!(t.get(addr).map(|e| (e.name, e.words)), want, "{addr:#x}");
            let numbered = t.get_numbered(addr);
            assert_eq!(numbered.map(|(e, _)| (e.name, e.words)), want, "{addr:#x}");
            // the compact index agrees: the number, and the function only for a plain port
            assert_eq!(
                t.hot(addr).map(Hot::id),
                numbered.map(|(_, id)| id),
                "{addr:#x}"
            );
            if let (Some(h), Some((e, _))) = (t.hot(addr), numbered) {
                assert_eq!(h.routed().is_some(), matches!(e.port, Port::Routed(_)));
            }
            if let Some((_, id)) = numbered {
                assert_eq!(ids.addrs[id as usize], addr);
                assert_eq!(ids.ids.get(&addr), Some(&id));
                assert!(seen.insert(id), "a number given twice");
            }
        }
        assert_eq!(seen.len(), model.len());
        assert_eq!(ids.addrs.len(), model.len());
    }

    /// The index through several growths (15,000 ports, as the game's table),
    /// addresses of both 16-byte and odd alignment, and addresses it lacks.
    #[test]
    fn the_hot_index_holds_a_full_table() {
        let mut next = rng(0xdead_beef);
        let mut t = Table::new();
        let mut want = BTreeMap::new();
        for _ in 0..15_000 {
            let mut addr = 0x0040_1000 + (next() % 0x0050_0000);
            if next() % 4 != 0 {
                addr &= !0xf;
            }
            if want.contains_key(&addr) {
                continue;
            }
            want.insert(addr, u32::try_from(want.len()).unwrap());
            t.register(addr, entry("p", 1));
        }
        for (&addr, &id) in &want {
            let h = t.hot(addr).expect("registered");
            assert_eq!(h.id(), id);
            assert!(h.routed().is_some());
            assert_eq!(t.by_id(id).map(|e| e.words), Some(1));
        }
        for _ in 0..50_000 {
            let addr = 0x0040_1000 + (next() % 0x0050_0000);
            assert_eq!(t.hot(addr).map(Hot::id), want.get(&addr).copied());
        }
        // at most half full, so a probe ends
        assert!(t.hot.len() >= want.len() * 2);
        assert!(Table::new().hot(0x0040_1000).is_none());
    }

    /// The counts against the hash map they replaced: hits through the
    /// numbers, adds by address (also of addresses the table lacks),
    /// merges, and every read.
    #[test]
    fn port_hits_match_a_hash_map() {
        let mut next = rng(0x9e37_79b9);
        let mut t = Table::new();
        for i in 0..400u32 {
            t.register(0x0050_0000 + i * 24, entry("p", 0));
        }
        let ids = t.port_ids();
        let mut hits = PortHits::new(ids.clone());
        let mut model = AddrMap::<u64>::default();
        let mut other = PortHits::new(ids.clone());
        let mut other_model = AddrMap::<u64>::default();
        for step in 0..20_000u32 {
            // (some addresses are not in the table)
            let addr = 0x0050_0000 + (next() % 450) * 24;
            match next() % 7 {
                0..=3 => {
                    if let Some((_, id)) = t.get_numbered(addr) {
                        hits.hit(id, addr);
                    } else {
                        hits.add(addr, 1);
                    }
                    *model.entry(addr).or_default() += 1;
                }
                4 => {
                    let n = u64::from(next() % 5);
                    hits.add(addr, n);
                    if n != 0 {
                        *model.entry(addr).or_default() += n;
                    }
                }
                5 => {
                    other.add(addr, 2);
                    *other_model.entry(addr).or_default() += 2;
                }
                _ => {
                    for (k, v) in &other {
                        hits.add(*k, *v);
                    }
                    for (k, v) in &other_model {
                        *model.entry(*k).or_default() += v;
                    }
                }
            }
            if step % 997 == 0 || step > 19_990 {
                for a in (0x0050_0000..0x0050_0000 + 460 * 24).step_by(24) {
                    assert_eq!(hits.get(&a), model.get(&a), "{a:#x}");
                    if let Some(n) = model.get(&a) {
                        assert_eq!(hits[&a], *n);
                    }
                }
                let mut got: Vec<_> = hits.iter().map(|(&a, &n)| (a, n)).collect();
                let mut want: Vec<_> = model.iter().map(|(&a, &n)| (a, n)).collect();
                got.sort_unstable();
                want.sort_unstable();
                assert_eq!(got, want);
                assert_eq!(hits.len(), model.len());
                assert_eq!(hits.is_empty(), model.is_empty());
                assert_eq!(hits.values().sum::<u64>(), model.values().sum::<u64>());
            }
        }
        // the default (no table) counts through the fallback alone
        let mut d = PortHits::default();
        assert!(d.is_empty());
        d.hit(7, 0x1234);
        d.hit(7, 0x1234);
        assert_eq!(d.get(&0x1234), Some(&2));
        assert_eq!(d.len(), 1);
    }
}
