//! Iggy's mask slots and stencil bits (`iggy_w32.dll` 1.2.37).
//!
//! FFX.exe leaves `GDraw` slots 28 and 29 (`DrawMaskBegin`, `DrawMaskEnd`,
//! the `iggy_start_masking` / `iggy_end_masking` callbacks at `0x1003d390`
//! and `0x1003d490`) null, so Iggy sends no mask calls at all. A mask is
//! only stencil bits in the render state of the ordinary draws
//! (`+0x10` test mask, `+0x11` write mask) plus `ClearStencilBits`
//! (`GDraw` slot 5). This module is the bookkeeping behind those bytes: the
//! 8 slots (player `+0x1cf4`, one `i16` each) and the per-level byte block
//! (player `+0x1a14 + level * 0x1c`).
//!
//! Slot value: `>= 0` in use (the mask's depth id), `-1` free and clean,
//! `-2` (`0xfffe`) freed but its stencil bit not yet cleared.
//!
//! | Block byte | Meaning | Written by |
//! |---|---|---|
//! | `+4` | slots in use | alloc sets, free clears |
//! | `+5` | test mask: masks finished and live (render state `+0x10`) | finish sets, free clears |
//! | `+6` | write mask: the mask being drawn (render state `+0x11`) | alloc sets, finish clears |
//! | `+7` | bits freed since the last clear | free sets, clear resets |
//!
//! Functions: alloc `0x10016690`, finish `0x100167a0`, free `0x10016750`,
//! clear `0x1007e300` (calls `GDraw` `ClearStencilBits(+7)`, then every slot
//! below -1 becomes -1), render state from the block `0x1007e100`, level
//! push `0x1007e370` (copies `+0`, `+4`, `+7` from the level below, `+5`
//! and `+6` start at 0).

/// Stencil bits (slots) the game's `GDraw` reports.
pub const SLOTS: usize = 8;

/// Slot value: freed, bit still set in the stencil buffer.
pub const DIRTY: i16 = -2;
/// Slot value: free and clean.
pub const FREE: i16 = -1;

/// One mask level's byte block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Level {
    /// `+4`: slots in use.
    pub used: u8,
    /// `+5`: test mask.
    pub test: u8,
    /// `+6`: write mask.
    pub write: u8,
    /// `+7`: freed bits waiting for `ClearStencilBits`.
    pub clear: u8,
}

/// The slots and the level stack of one player.
#[derive(Clone, Debug)]
pub struct Masks {
    /// `i16` per stencil bit.
    pub slot: [i16; SLOTS],
    /// Level blocks; `levels.last()` is the current one.
    pub levels: Vec<Level>,
}

impl Default for Masks {
    fn default() -> Self {
        Self::new()
    }
}

impl Masks {
    /// The per-frame reset (`0x10010000.c` frame setup: level 0, all slots -1).
    #[must_use]
    pub fn new() -> Self {
        Self {
            slot: [FREE; SLOTS],
            levels: vec![Level::default()],
        }
    }

    fn cur(&mut self) -> &mut Level {
        self.levels.last_mut().expect("a level")
    }

    /// The `(test, write)` bytes of the render state (`0x1007e100`).
    #[must_use]
    pub fn state(&self) -> (u8, u8) {
        let l = self.levels.last().expect("a level");
        (l.test, l.write)
    }

    /// `0x1007e370`: a new level inherits `used` and `clear`; test and write
    /// start empty.
    pub fn push_level(&mut self) {
        let p = *self.levels.last().expect("a level");
        self.levels.push(Level {
            used: p.used,
            clear: p.clear,
            ..Level::default()
        });
    }

    /// Leaves the level.
    pub fn pop_level(&mut self) {
        if self.levels.len() > 1 {
            self.levels.pop();
        }
    }

    /// `0x1007e300`: returns the bits for `ClearStencilBits` and resets the
    /// dirty slots.
    pub fn clear(&mut self) -> u8 {
        let bits = self.cur().clear;
        for s in &mut self.slot {
            if *s < FREE {
                *s = FREE;
            }
        }
        self.cur().clear = 0;
        bits
    }

    /// `0x10016690`: takes a slot for a mask with depth id `id`. The scan
    /// stops at the first free slot; with none, the last dirty slot is
    /// reused after a clear. Returns the bit and the `ClearStencilBits`
    /// argument if a clear was sent, or `None` when all 8 are in use
    /// (Iggy reports "Too many masks are nested inside each other").
    pub fn alloc(&mut self, id: i16) -> Option<(u8, Option<u8>)> {
        let mut dirty: Option<usize> = None;
        let mut pick: Option<usize> = None;
        for (i, &s) in self.slot.iter().enumerate() {
            if s < 0 {
                dirty = Some(i);
                if s == FREE {
                    pick = Some(i);
                    break;
                }
            }
        }
        let mut cleared = None;
        let i = if let Some(i) = pick {
            i
        } else {
            let i = dirty?;
            cleared = Some(self.clear());
            i
        };
        let bit = 1u8 << i;
        self.slot[i] = id;
        let l = self.cur();
        l.write |= bit;
        l.used |= bit;
        Some((bit, cleared))
    }

    /// `0x100167a0`: the mask's draw is done; it now tests.
    pub fn finish(&mut self, bit: u8) {
        let l = self.cur();
        l.write &= !bit;
        l.test |= bit;
    }

    /// `0x10016750`: the mask's scope ended.
    pub fn free(&mut self, bit: u8) {
        self.slot[bit.trailing_zeros() as usize] = DIRTY;
        let l = self.cur();
        l.clear |= bit;
        l.test &= !bit;
        l.used &= !bit;
    }
}

/// What the `GDraw` stub sees, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A draw's render state `+0x10` (test) and `+0x11` (write).
    Draw { test: u8, write: u8 },
    /// `ClearStencilBits(bits)`.
    Clear(u8),
}

/// `(matched, total)` per check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// Mask allocations: the write bit is the slot the model picks.
    pub alloc: (u32, u32),
    /// `ClearStencilBits`: sent exactly when the model sends it, with its bits.
    pub clear: (u32, u32),
    /// Draws whose test mask only holds live finished masks.
    pub test: (u32, u32),
}

fn add(t: &mut (u32, u32), ok: bool) {
    t.0 += u32::from(ok);
    t.1 += 1;
}

/// Replays one frame's captured stream through [`Masks`]. Allocation is
/// read from a write mask appearing, finish from it ending, and free after
/// the last draw that tests the bit (Iggy's frees are not visible to `GDraw`).
#[must_use]
pub fn replay(events: &[Event]) -> Tally {
    let mut t = Tally::default();
    let mut last_use = [None::<usize>; SLOTS];
    for (i, e) in events.iter().enumerate() {
        if let Event::Draw { test, .. } = *e {
            for (b, u) in last_use.iter_mut().enumerate() {
                if test >> b & 1 != 0 {
                    *u = Some(i);
                }
            }
        }
    }
    let mut m = Masks::new();
    let mut open = 0u8;
    let mut pending: Option<u8> = None;
    let mut live = 0u8; // finished, not freed
    let free_after = |m: &mut Masks, live: &mut u8, i: usize| {
        for (b, u) in last_use.iter().enumerate() {
            let bit = 1u8 << b;
            if *live & bit != 0 && u.is_none_or(|u| u <= i) {
                m.free(bit);
                *live &= !bit;
            }
        }
    };
    for (i, e) in events.iter().enumerate() {
        match *e {
            Event::Clear(b) => {
                // The cleared bits are exactly the slots Iggy freed since the last
                // clear: free those still held here (a mask nobody tests again).
                if open & b != 0 {
                    m.finish(open);
                    live |= open;
                    open = 0;
                }
                for bit in (0..SLOTS).map(|k| 1u8 << k) {
                    if live & bit & b != 0 {
                        m.free(bit);
                        live &= !bit;
                    }
                }
                if let Some(p) = pending.replace(b) {
                    let _ = p;
                    add(&mut t.clear, false);
                }
            }
            Event::Draw { test, write } => {
                if open != 0 && write != open {
                    m.finish(open);
                    live |= open;
                    open = 0;
                    free_after(&mut m, &mut live, i.saturating_sub(1));
                }
                if write != 0 && write != open {
                    let got = m.alloc(0x7fff);
                    add(&mut t.alloc, got.is_some_and(|(b, _)| b == write));
                    let model_clear = got.and_then(|g| g.1);
                    match (model_clear, pending.take()) {
                        (Some(a), Some(b)) => add(&mut t.clear, a == b),
                        (None, None) => {}
                        _ => add(&mut t.clear, false),
                    }
                    open = write;
                } else if let Some(p) = pending.take() {
                    let _ = p;
                    add(&mut t.clear, false);
                }
                add(&mut t.test, test & !live == 0 || test & !(live | open) == 0);
                if open == 0 {
                    free_after(&mut m, &mut live, i);
                }
            }
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(test: u8, write: u8) -> Event {
        Event::Draw { test, write }
    }

    #[test]
    fn nested_masks_take_fresh_slots() {
        // The first saveload frame: 1 written, tested; 2, 4, 8 written under
        // it; 8 tested with 1; then 16.
        let ev = [
            d(0, 0),
            d(0, 1),
            d(1, 0),
            d(1, 2),
            d(1, 4),
            d(1, 8),
            d(9, 0),
            d(1, 0),
            d(1, 16),
            d(17, 0),
            d(0, 0),
        ];
        let t = replay(&ev);
        assert_eq!(t.alloc, (5, 5));
        assert_eq!(t.clear, (0, 0));
        assert_eq!(t.test.0, t.test.1);
    }

    #[test]
    fn nine_masks_clear_dirty_slots() {
        let mut m = Masks::new();
        for i in 0..8 {
            let (b, c) = m.alloc(1).unwrap();
            assert_eq!((b, c), (1 << i, None));
            m.finish(b);
            m.free(b);
        }
        // Every slot is dirty: the 9th reuses the last dirty slot after a clear.
        let (b, c) = m.alloc(1).unwrap();
        assert_eq!((b, c), (0x80, Some(0xff)));
        assert_eq!(m.slot[0], FREE);
        assert_eq!(m.state(), (0, 0x80));
    }
}

#[cfg(test)]
mod saveload_tests {
    use super::*;

    #[test]
    fn ninth_mask_clears_the_freed_bits() {
        // saveload frame 0: slots 1..0x80 written in turn, the last one is
        // freed unused, then ClearStencilBits(0xfe) and the same bit again.
        let d = |test, write| Event::Draw { test, write };
        let mut ev = vec![d(0, 1), d(1, 0)];
        for b in [2u8, 4, 8, 16, 32, 64, 128] {
            ev.push(d(1, b));
        }
        ev.extend([Event::Clear(0xfe), d(1, 128), d(129, 0)]);
        let t = replay(&ev);
        assert_eq!(t.alloc, (9, 9));
        assert_eq!(t.clear, (1, 1));
    }
}
