//! The battle kit: opt-in harness commands that drive a battle and wait
//! on the game's own state, so a sweep can get into a fight, win it and
//! come back to the field without a person (docs/harness.md, "Battle
//! kit"). Nothing here runs unless a replay line or a harness command
//! asks for it: a player's run never reads or presses anything.
//!
//! | Command | Does |
//! |---|---|
//! | `waitstate <cond> [frames]` | until a condition on the game's state holds ([`Cond`]): `battle`, `battle-ended`, `win`, `escape`, `gameover`, `map=<n>`, `menu`, `movie`, `window`, `field`, and `no-` the negatable ones |
//! | `autobattle [turns=N] [start=F] [frames=F] [cmds=A,B:2,...]` | fights the battle that starts (or runs) by reading the command window: Attack on the first enemy by default, or a command per turn ([`Plan`]), until the battle is over and the field is back; one `battlekit: summary ...` line ([`Summary`]) |
//! | `encounter [frames=F] [seg=N]` | walks back and forth on the field until a random battle starts (no memory is written: the game's own encounter counter does it) |
//!
//! The pure parts (what a state is, a condition, a plan, the choice of the
//! next button) take a [`State`] read by [`State::read`] from any
//! [`Peek`], so they are tested without a game. [`Run::tick`] is the
//! impure edge: it reads the state at a frame boundary and sets the pad
//! the clock's `Input_KeyHeld` wrapper answers from.
//!
//! Addresses (`symbols/ffx.sym`; `ffx_state::read`, `ffx_battle`): the
//! battle phase `g_BtlStatus` `0x0112a8e0` (1 the battle proper, 2 and
//! `0x17..=0x21` the end, 0 none), the end kind `g_BtlEndKind` and
//! `g_BtlEndForced`, the command window (`g_BtlWindowOpen`,
//! `g_BtlActionDepth` and the window records), the menu mask
//! `g_TkMenuMainActiveMask`, and the movie player's `+0x6d0`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::Ordering;

use crate::exec::Exec;

/// `g_SaveData`: `+0` the map, `+2` the previous map.
const SAVE_DATA: u32 = 0x0112_ca90;
/// `g_BtlStatus` (`i8`), `g_BtlExe` (the request flag), `g_BtlEndKind`.
const BTL_STATUS: u32 = 0x0112_a8e0;
const BTL_EXE: u32 = 0x0112_a8e2;
const BTL_END_KIND: u32 = 0x0112_a8e3;
/// `g_BtlEndForced`: the end `MsGetBattleEndStatus` reports.
const BTL_END_FORCED: u32 = 0x0112_c9f1;
/// The battle request: the field (`i16`), the group and the formation
/// (`MsBattleEncountExe` writes them for a random encounter, the harness's
/// `battle` for its own).
const BTL_FIELD: u32 = 0x0112_c256;
const BTL_GROUP: u32 = 0x0112_c258;
const BTL_FORMATION: u32 = 0x0112_c259;
/// Control work 0: `+0` bit 1 the player has control.
const CTRL_WORK: u32 = 0x0132_5ba0;
/// `g_TkEventJumpRequest`: a map jump pending.
const JUMP_REQUEST: u32 = 0x0133_084c;
/// `g_TkMenuMainActiveMask`; bit `0x2` the main menu, `0x20000` the battle
/// results.
const MENU_MASK: u32 = 0x0184_08ec;
#[cfg(test)]
const MENU_MAIN: u32 = 0x2;
const MENU_RESULTS: u32 = 0x2_0000;
/// `g_FMVPlayerManager`: a pointer; `+0x6d0` playing.
const FMV_MANAGER: u32 = 0x00cd_ed3c;
const FMV_PLAYING: u32 = 0x6d0;
/// The command window: `g_BtlWindowOpen` (the character's bit),
/// `g_BtlWindowChr`, `g_BtlActionDepth` (`i8`, -1 none) and the records
/// (`0xf0` bytes a level: `+2` kind, `+0x20` the ids' pointer, `+0x42`
/// the cursor, `+0x44` the count).
const WINDOW_OPEN: u32 = 0x023c_c08c;
const WINDOW_CHR: u32 = 0x023c_c088;
const ACTION_DEPTH: u32 = 0x023c_c092;
const WINDOW_RECORDS: u32 = 0x0133_c950;
const RECORD_SIZE: u32 = 0xf0;
const RECORD_KIND: u32 = 2;
const RECORD_IDS: u32 = 0x20;
const RECORD_CURSOR: u32 = 0x42;
const RECORD_COUNT: u32 = 0x44;
const MAX_IDS: u32 = 128;
/// `0x011334d4`: the actors' table (`MsGetChr`), `0xf90` bytes each.
const CHR_TOP: u32 = 0x0113_34d4;
const ACTOR_SIZE: u32 = 0xf90;
/// The extra MP `TOCheckBtlCommandUse` hands `MsCheckUseCommand`.
const EXTRA_MP: u32 = 0x0133_f106;
/// The `u16`s of an actor's command-off bits from `+0x690` that
/// `MsSetRamChr` clears (11 words of 4 bytes).
const COMMAND_WORDS: u32 = 22;
/// `g_KernelCommand` (command.bin's table) and the save config's kana bit
/// (`g_SaveMenu` `0x0113079c`, bit 3), which picks the name's variant.
const KERNEL_COMMAND: u32 = 0x0112_a92c;
const SAVE_MENU: u32 = 0x0113_079c;
/// `g_SaveData_PlayerPos` (three `f32`, `Sg_GetPlayerPos` every update).
const PLAYER_POS: u32 = 0x00cc_b9a8;

/// `g_BtlStatus` of the battle's end: 2 an end status found, `0x17..=0x21`
/// the closing (`MsBattleProcess_Status`, docs/formats/battle.md).
const PHASE_ENDING: i8 = 2;
const PHASE_CLOSING_FIRST: i8 = 0x17;
const PHASE_KIND_KNOWN: i8 = 0x1d;
/// Phases above it (`0x22` seen at the start of a battle, before the first
/// window) are not the end.
const PHASE_CLOSING_LAST: i8 = 0x21;

/// The PS2 pad bits (`crate::replay::parse_buttons`).
pub mod pad {
    /// Circle: confirm with the sandbox's key bindings
    /// (`tools/sandbox/GameSetting.ini`; docs/harness.md, "Input facts").
    pub const CIRCLE: u32 = 0x20;
    /// Cross: cancel.
    pub const CROSS: u32 = 0x40;
    /// Choose: Circle, as every battle replay does (`press circle`).
    pub const CONFIRM: u32 = CIRCLE;
    /// Back out of a menu: Cross.
    pub const CANCEL: u32 = CROSS;
    /// The d-pad.
    pub const UP: u32 = 0x1000;
    /// The d-pad.
    pub const RIGHT: u32 = 0x2000;
    /// The d-pad.
    pub const DOWN: u32 = 0x4000;
    /// The d-pad.
    pub const LEFT: u32 = 0x8000;
    /// Start (taps through the title's logos).
    pub const START: u32 = 0x800;
}

// ---- reading the game ----------------------------------------------------

/// Read-only game memory: the arena in a run, a fake in the tests.
pub trait Peek {
    /// Reads `out.len()` bytes at `at`; false where they are not all
    /// mapped.
    fn peek(&self, at: u32, out: &mut [u8]) -> bool;

    /// A byte (0 where unmapped).
    fn u8(&self, at: u32) -> u8 {
        let mut b = [0u8; 1];
        if self.peek(at, &mut b) { b[0] } else { 0 }
    }

    /// A little-endian `u16` (0 where unmapped).
    fn u16(&self, at: u32) -> u16 {
        let mut b = [0u8; 2];
        if self.peek(at, &mut b) {
            u16::from_le_bytes(b)
        } else {
            0
        }
    }

    /// A little-endian `u32` (0 where unmapped).
    fn u32(&self, at: u32) -> u32 {
        let mut b = [0u8; 4];
        if self.peek(at, &mut b) {
            u32::from_le_bytes(b)
        } else {
            0
        }
    }
}

impl<F: Fn(u32, &mut [u8]) -> bool> Peek for F {
    fn peek(&self, at: u32, out: &mut [u8]) -> bool {
        self(at, out)
    }
}

/// What a run needs of the game at one frame boundary.
#[allow(clippy::struct_excessive_bools)] // the game's own flags
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// The update the state was read at.
    pub frame: u32,
    /// The map (`g_SaveData +0`) and the one before it.
    pub map: u16,
    /// `g_SaveData +2`.
    pub previous_map: u16,
    /// `g_BtlStatus`: 0 no battle.
    pub phase: i8,
    /// `g_BtlExe`: a battle is requested.
    pub requested: bool,
    /// `g_BtlEndKind` and `g_BtlEndForced`.
    pub end_kind: i8,
    /// See [`State::end_kind`].
    pub end_forced: u8,
    /// The battle request's field, group and formation.
    pub battle: (i16, u8, u8),
    /// The player has control of the field (control work 0 bit 1).
    pub control: bool,
    /// A map jump is pending.
    pub jump: bool,
    /// The PS2 menus open (`g_TkMenuMainActiveMask`).
    pub menu_mask: u32,
    /// A movie plays (`g_FMVPlayerManager +0x6d0`).
    pub movie: bool,
    /// The command window's character bit (0 none) and character.
    pub window: u32,
    /// `g_BtlWindowChr`.
    pub window_chr: i16,
    /// The player's position (`f32` bits).
    pub pos: [u32; 3],
    /// The window's level (-1 none).
    pub depth: i8,
    /// That level's kind: 0 a list, 1 a target, 0xff none.
    pub kind: u8,
    /// That level's highlighted row.
    pub cursor: i16,
    /// That level's ids.
    pub ids: Vec<u16>,
    /// Their names, where the game has one (commands, `id >> 12 == 3`);
    /// empty strings elsewhere. As long as `ids`.
    pub names: Vec<String>,
    /// What `TOCheckBtlCommandUse` reads for the window's character.
    pub check: Check,
}

/// The inputs of `TOCheckBtlCommandUse(g_BtlWindowChr, Attack)`: its actor's
/// `MsChrUnableToAct` bytes, command-bit word and MP, and the extra MP.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Check {
    pub actor: u32,
    pub hp: i32,
    pub mp: i32,
    pub in_battle: u8,
    pub dcd: u8,
    pub d8: u8,
    pub bits: u16,
    /// The actor's command-off words from `+0x690` (`MsGetCommandUse`,
    /// kind 3: a set bit turns the command off; a battle script sets them
    /// with `MsSetCommandUse`, as Kimahri's Lancet lesson does).
    pub words: Vec<u16>,
    pub extra: u16,
    /// Every actor in the battle (`+0xdd4` set): its index and HP.
    pub hps: Vec<(u8, i32)>,
}

impl Check {
    fn read(mem: &impl Peek, chr: i16) -> Self {
        let mut c = Self {
            extra: mem.u16(EXTRA_MP),
            ..Self::default()
        };
        if !(0..0x1f).contains(&chr) {
            return c;
        }
        let top = mem.u32(CHR_TOP);
        if top == 0 {
            return c;
        }
        for i in 0..0x1f_u8 {
            let b = top.wrapping_add(u32::from(i) * ACTOR_SIZE);
            if mem.u8(b + 0xdd4) != 0 {
                c.hps.push((i, mem.u32(b + 0x5d0).cast_signed()));
            }
        }
        let a = top.wrapping_add(u32::from(chr.cast_unsigned()) * ACTOR_SIZE);
        c.actor = a;
        c.hp = mem.u32(a + 0x5d0).cast_signed();
        c.mp = mem.u32(a + 0x5d4).cast_signed();
        c.in_battle = mem.u8(a + 0xdd4);
        c.dcd = mem.u8(a + 0xdcd);
        c.d8 = mem.u8(a + 0x6d8);
        c.bits = mem.u16(a + 0x690);
        c.words = (0..COMMAND_WORDS)
            .map(|i| mem.u16(a + 0x690 + 2 * i))
            .collect();
        c
    }

    /// Command `id` (`0x3xxx`) is turned off for this character
    /// (`MsGetCommandUse`'s kind-3 bit; `TOCheckBtlCommandUse` then
    /// refuses it).
    #[must_use]
    pub fn off(&self, id: u16) -> bool {
        if id >> 12 != 3 {
            return false;
        }
        let k = usize::from(id & 0xfff);
        self.words
            .get(k >> 4)
            .is_some_and(|w| w & (1 << (k & 0xf)) != 0)
    }

    fn line(&self) -> String {
        format!(
            "actor {:#x} hp {} mp {} dd4 {} dcd {} 6d8 {} bits690 {:#06x} extra {} hps {:?}",
            self.actor,
            self.hp,
            self.mp,
            self.in_battle,
            self.dcd,
            self.d8,
            self.bits,
            self.extra,
            self.hps
        )
    }
}

impl State {
    /// The state at `frame`, read from `mem`.
    pub fn read(mem: &impl Peek, frame: u32) -> Self {
        let depth = mem.u8(ACTION_DEPTH).cast_signed();
        let mut s = Self {
            frame,
            map: mem.u16(SAVE_DATA),
            previous_map: mem.u16(SAVE_DATA + 2),
            phase: mem.u8(BTL_STATUS).cast_signed(),
            requested: mem.u8(BTL_EXE) != 0,
            end_kind: mem.u8(BTL_END_KIND).cast_signed(),
            end_forced: mem.u8(BTL_END_FORCED),
            battle: (
                mem.u16(BTL_FIELD).cast_signed(),
                mem.u8(BTL_GROUP),
                mem.u8(BTL_FORMATION),
            ),
            control: mem.u8(CTRL_WORK) & 0x02 != 0,
            jump: mem.u32(JUMP_REQUEST) != 0,
            menu_mask: mem.u32(MENU_MASK),
            movie: false,
            window: mem.u32(WINDOW_OPEN),
            window_chr: mem.u16(WINDOW_CHR).cast_signed(),
            pos: [
                mem.u32(PLAYER_POS),
                mem.u32(PLAYER_POS + 4),
                mem.u32(PLAYER_POS + 8),
            ],
            depth,
            kind: 0xff,
            cursor: 0,
            ids: Vec::new(),
            names: Vec::new(),
            check: Check::default(),
        };
        let fmv = mem.u32(FMV_MANAGER);
        s.movie = fmv != 0 && mem.u8(fmv.wrapping_add(FMV_PLAYING)) != 0;
        if s.window != 0 && depth >= 0 {
            s.check = Check::read(mem, s.window_chr);
        }
        if depth >= 0 {
            let record = WINDOW_RECORDS + u32::from(depth.min(7).cast_unsigned()) * RECORD_SIZE;
            s.kind = mem.u8(record + RECORD_KIND);
            s.cursor = mem.u16(record + RECORD_CURSOR).cast_signed();
            let ids_at = mem.u32(record + RECORD_IDS);
            let count = u32::from(mem.u16(record + RECORD_COUNT)).min(MAX_IDS);
            if ids_at != 0 && count > 0 {
                for i in 0..count {
                    s.ids.push(mem.u16(ids_at.wrapping_add(2 * i)));
                }
            }
            if s.kind == 0 {
                let kana = (mem.u32(SAVE_MENU) >> 3) & 1;
                s.names = s
                    .ids
                    .iter()
                    .map(|&id| command_name(mem, id, kana))
                    .collect();
            } else {
                s.names = vec![String::new(); s.ids.len()];
            }
        }
        s
    }

    /// The command window is open at a level (a character's turn).
    #[must_use]
    pub fn window_open(&self) -> bool {
        self.window != 0 && self.depth >= 0
    }

    /// The battle is in its end: an end status found or the closing.
    #[must_use]
    pub fn ending(&self) -> bool {
        self.phase == PHASE_ENDING
            || (PHASE_CLOSING_FIRST..=PHASE_CLOSING_LAST).contains(&self.phase)
    }

    /// The field has the player's control, with nothing else on top: no
    /// battle, no menu, no movie, no jump pending.
    #[must_use]
    pub fn on_field(&self) -> bool {
        self.phase == 0
            && !self.requested
            && self.control
            && !self.jump
            && self.menu_mask == 0
            && !self.movie
    }
}

/// `MsGetExcelData` over a [`Peek`] (`ffx_kernel::bridge::excel_data`):
/// the record of `id` and where its segment's strings start.
fn excel_data(mem: &impl Peek, id: i32, table: u32) -> (u32, u32) {
    let count = i32::from(mem.u16(table).cast_signed());
    let mut seg = table.wrapping_add(8);
    let mut found = false;
    for _ in 0..count.max(0) {
        let first = i32::from(mem.u16(seg));
        let last = i32::from(mem.u16(seg.wrapping_add(2)));
        if first <= id && id <= last {
            found = true;
            break;
        }
        seg = seg.wrapping_add(12);
    }
    if !found {
        seg = table.wrapping_add(8);
    }
    let data = mem.u32(seg.wrapping_add(8));
    let strings = u32::from(mem.u16(seg.wrapping_add(6)))
        .wrapping_add(data)
        .wrapping_add(table);
    if !found {
        return (data.wrapping_add(table), strings);
    }
    let first = u32::from(mem.u16(seg));
    let stride = u32::from(mem.u16(seg.wrapping_add(4)));
    let index = id.cast_unsigned().wrapping_sub(first);
    let record = stride
        .wrapping_mul(index)
        .wrapping_add(data)
        .wrapping_add(table);
    (record, strings)
}

/// The command `id`'s name as the game's text has it (`TOMenuGetGetCommandName`:
/// the record's `u16` `+0`, `+4` with the kana bit, plus its segment's
/// strings), for the player's commands (`id >> 12 == 3`); empty for the
/// other kinds and where the table is not there.
fn command_name(mem: &impl Peek, id: u16, kana: u32) -> String {
    if id >> 12 != 3 {
        return String::new();
    }
    let table = mem.u32(KERNEL_COMMAND);
    if table == 0 {
        return String::new();
    }
    let (record, strings) = excel_data(mem, i32::from(id & 0xfff), table);
    let at = u32::from(mem.u16(record.wrapping_add(kana * 4))).wrapping_add(strings);
    let mut text = Vec::new();
    for i in 0..40 {
        let b = mem.u8(at.wrapping_add(i));
        if b == 0 {
            break;
        }
        text.push(b);
    }
    decode_latin(&text)
}

/// The Latin part of the game's text encoding (docs/formats/text.md: `0x30`
/// is "0", `0x3a` a space, `0x50` "A", `0x70` "a"), up to the terminator:
/// control codes are skipped, other characters are `?`.
#[must_use]
pub fn decode_latin(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() && bytes[i] != 0 {
        let b = bytes[i];
        i += 1;
        match b {
            0x30..=0x39 => out.push(char::from(b - 0x30 + b'0')),
            0x3a => out.push(' '),
            0x50..=0x69 => out.push(char::from(b - 0x50 + b'A')),
            0x70..=0x89 => out.push(char::from(b - 0x70 + b'a')),
            // a control code takes its argument
            0x04 | 0x06..=0x2b => i += 1,
            0x01..=0x03 | 0x05 => {}
            _ => out.push('?'),
        }
    }
    out
}

// ---- conditions -----------------------------------------------------------

/// How a battle ended (`g_BtlEndKind`: 1 the party fell, 2 and 4 the
/// monsters, 3 and 5 an escape, docs/formats/battle.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The monsters are gone.
    Win,
    /// The party got away.
    Escape,
    /// The party fell (game over).
    GameOver,
    /// Another end kind (a soft reset).
    Other(i8),
}

impl End {
    /// The kind byte's meaning; `None` for 0 (no end yet).
    #[must_use]
    pub fn from_kind(kind: i8) -> Option<Self> {
        match kind {
            0 => None,
            2 | 4 => Some(Self::Win),
            3 | 5 => Some(Self::Escape),
            1 => Some(Self::GameOver),
            k => Some(Self::Other(k)),
        }
    }

    /// The word the summary line and the conditions use.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Win => "win",
            Self::Escape => "escape",
            Self::GameOver => "gameover",
            Self::Other(_) => "other",
        }
    }
}

/// A condition on the game's state ([`State`] and what [`Track`] has seen).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cond {
    /// A battle is on (any phase).
    Battle,
    /// No battle.
    NoBattle,
    /// A battle was seen and is over (phase 0 again), as `Some(end)` ends.
    Ended(Option<End>),
    /// The map is this.
    Map(u16),
    /// A PS2 menu is open (the main menu or any slot).
    Menu,
    /// No PS2 menu.
    NoMenu,
    /// A movie plays.
    Movie,
    /// No movie.
    NoMovie,
    /// A character's command window is open.
    Window,
    /// The field has the player's control ([`State::on_field`]).
    Field,
}

impl Cond {
    /// Parses a condition word.
    ///
    /// # Errors
    /// For a word that is none.
    pub fn parse(word: &str) -> Result<Self, String> {
        let w = word.to_ascii_lowercase();
        if let Some(n) = w.strip_prefix("map=").or_else(|| w.strip_prefix("map:")) {
            let n = n
                .strip_prefix("0x")
                .map_or_else(|| n.parse(), |h| u16::from_str_radix(h, 16))
                .map_err(|e| format!("{word}: {e}"))?;
            return Ok(Self::Map(n));
        }
        Ok(match w.as_str() {
            "battle" | "in-battle" => Self::Battle,
            "no-battle" | "not-battle" => Self::NoBattle,
            "battle-ended" | "battle-end" | "ended" => Self::Ended(None),
            "win" | "won" | "victory" => Self::Ended(Some(End::Win)),
            "escape" | "escaped" | "flee" => Self::Ended(Some(End::Escape)),
            "gameover" | "game-over" => Self::Ended(Some(End::GameOver)),
            "menu" | "menu-open" => Self::Menu,
            "no-menu" => Self::NoMenu,
            "movie" | "movie-playing" => Self::Movie,
            "no-movie" => Self::NoMovie,
            "window" | "command-window" => Self::Window,
            "field" | "control" => Self::Field,
            _ => {
                return Err(format!(
                    "{word}: want battle, no-battle, battle-ended, win, escape, gameover, \
                     map=<n>, menu, no-menu, movie, no-movie, window or field"
                ));
            }
        })
    }

    /// Whether it holds now.
    #[must_use]
    pub fn holds(self, s: &State, t: &Track) -> bool {
        match self {
            Self::Battle => s.phase != 0,
            Self::NoBattle => s.phase == 0,
            Self::Ended(want) => {
                t.seen_battle && s.phase == 0 && want.is_none_or(|w| t.end == Some(w))
            }
            Self::Map(m) => s.map == m,
            Self::Menu => s.menu_mask != 0,
            Self::NoMenu => s.menu_mask == 0,
            Self::Movie => s.movie,
            Self::NoMovie => !s.movie,
            Self::Window => s.window_open(),
            Self::Field => s.on_field(),
        }
    }
}

/// What a run has seen of a battle across frames.
#[derive(Debug, Clone, Default)]
pub struct Track {
    /// A battle has started since the run did.
    pub seen_battle: bool,
    /// The update it started at and the request it was made with.
    pub battle_frame: Option<u32>,
    /// The request: field, group, formation.
    pub battle: Option<(i16, u8, u8)>,
    /// How it ended, once the closing says.
    pub end: Option<End>,
    /// The kind byte behind [`Track::end`].
    pub end_kind: i8,
}

impl Track {
    /// Takes in the state of one more frame.
    pub fn observe(&mut self, s: &State) {
        if s.phase != 0 {
            if !self.seen_battle {
                self.seen_battle = true;
                self.battle_frame = Some(s.frame);
                self.battle = Some(s.battle);
            }
            // the end is kept in `g_BtlEndForced` at 0x17 and copied to
            // `g_BtlEndKind` at 0x1d
            if (PHASE_KIND_KNOWN..=PHASE_CLOSING_LAST).contains(&s.phase) {
                if let Some(e) = End::from_kind(s.end_kind) {
                    self.end = Some(e);
                    self.end_kind = s.end_kind;
                }
            } else if (PHASE_CLOSING_FIRST..PHASE_KIND_KNOWN).contains(&s.phase)
                && let Some(e) = End::from_kind(s.end_forced.cast_signed())
            {
                self.end = Some(e);
                self.end_kind = s.end_forced.cast_signed();
            }
        }
    }
}

// ---- the plan ---------------------------------------------------------------

/// One level of a command: what to choose in the window at that depth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The entry with this name (case-insensitive: exact, else a prefix,
    /// else contained), or an alias.
    Name(String),
    /// The entry with this id (`0x3000`).
    Id(u16),
    /// The n-th entry (1-based).
    Row(usize),
}

/// The ids the plan's aliases stand for when the game's names are not
/// there: Attack `0x3000` (the first entry of a party member's window,
/// seen in a run) and Item `0x3001` (`ffx_battle::death`: "item used
/// (command 0x3001)").
const ALIASES: [(&str, u16); 2] = [("attack", 0x3000), ("item", 0x3001)];

/// A command: a step per window level, from the top.
pub type Command = Vec<Step>;

/// What to choose in each turn: command `n` for turn `n + 1`, then Attack.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// The commands, one per turn.
    pub turns: Vec<Command>,
}

impl Plan {
    /// Parses `A,B:2,Summon 1,0x3000` (commas or semicolons between the
    /// turns; a command's levels by `:` or a trailing number, 1-based:
    /// `Summon 2` is Summon, then the second entry; `_` is a space inside
    /// a name).
    ///
    /// # Errors
    /// For an empty turn.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut turns = Vec::new();
        for item in text.split([',', ';']) {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            let mut steps = Vec::new();
            for part in item.split(':') {
                let part = part.trim().replace('_', " ");
                // `Summon 2`: a trailing number is the next level's row
                let (name, row) = match part.rsplit_once(' ') {
                    Some((n, r)) if r.chars().all(|c| c.is_ascii_digit()) && !r.is_empty() => {
                        (n.trim().to_owned(), r.parse::<usize>().ok())
                    }
                    _ => (part.clone(), None),
                };
                if name.is_empty() {
                    return Err(format!("{item}: an empty level"));
                }
                steps.push(step_of(&name)?);
                if let Some(r) = row {
                    steps.push(Step::Row(r));
                }
            }
            turns.push(steps);
        }
        Ok(Self { turns })
    }
}

fn step_of(word: &str) -> Result<Step, String> {
    if let Some(h) = word.strip_prefix("0x") {
        return u16::from_str_radix(h, 16)
            .map(Step::Id)
            .map_err(|e| format!("{word}: {e}"));
    }
    if word.chars().all(|c| c.is_ascii_digit()) {
        return word
            .parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
            .map(Step::Row)
            .ok_or_else(|| format!("{word}: rows count from 1"));
    }
    Ok(Step::Name(word.to_owned()))
}

/// The index of the entry `step` means among `s`'s ids, or `None` when
/// the list has no such entry.
#[must_use]
pub fn find_entry(s: &State, step: &Step) -> Option<usize> {
    match step {
        Step::Id(id) => s.ids.iter().position(|i| i == id),
        Step::Row(n) => (*n >= 1 && *n <= s.ids.len()).then(|| *n - 1),
        Step::Name(name) => {
            let want = name.to_ascii_lowercase();
            let names: Vec<String> = s.names.iter().map(|n| n.to_ascii_lowercase()).collect();
            names
                .iter()
                .position(|n| *n == want)
                .or_else(|| {
                    names
                        .iter()
                        .position(|n| !want.is_empty() && n.starts_with(&want))
                })
                .or_else(|| {
                    names
                        .iter()
                        .position(|n| !want.is_empty() && n.contains(&want))
                })
                .or_else(|| {
                    ALIASES
                        .iter()
                        .find(|(a, _)| *a == want)
                        .and_then(|(_, id)| s.ids.iter().position(|i| i == id))
                })
        }
    }
}

/// The d-pad button that moves the cursor from `cursor` toward `target`
/// in a list. `stuck` presses in a row left the cursor where it was, and
/// `sideways` allows left and right (a sub-menu's two columns; the top
/// level is one column). With two columns Down moves two entries: one
/// entry off is Left or Right, and a list that ignores those is a single
/// column, which `stuck` then turns into Down or Up.
#[must_use]
pub fn nav_button(cursor: i16, target: usize, stuck: u32, sideways: bool) -> u32 {
    let d = i64::try_from(target).unwrap_or(i64::MAX) - i64::from(cursor);
    let forward = d > 0;
    if sideways && d.abs() == 1 && stuck == 0 {
        return if forward { pad::RIGHT } else { pad::LEFT };
    }
    if forward { pad::DOWN } else { pad::UP }
}

// ---- the summary line ---------------------------------------------------------

/// One battle's outcome as the single line a sweep runner parses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    /// The request: field, group, formation.
    pub battle: Option<(i16, u8, u8)>,
    /// Turns the party had a command window.
    pub turns: u32,
    /// `win`, `escape`, `gameover`, `other`, `giveup`, `timeout`, `none`.
    pub result: String,
    /// `g_BtlEndKind` behind it.
    pub end_kind: i8,
    /// Updates from the start to the end of the run.
    pub frames: u32,
    /// Buttons pressed.
    pub presses: u32,
    /// Turns that used the default because the plan's command failed.
    pub fallbacks: u32,
    /// The plan's steps the window had no entry for.
    pub misses: Vec<String>,
    /// The map when the run started and when it ended.
    pub map: (u16, u16),
    /// The field had the player's control again at the end.
    pub field: bool,
}

impl Summary {
    /// The line: `battlekit: summary key=value ...`, no spaces in values.
    #[must_use]
    pub fn line(&self) -> String {
        let battle = self
            .battle
            .map_or_else(|| "-".to_owned(), |(f, g, n)| format!("{f}/{g}/{n}"));
        let misses = if self.misses.is_empty() {
            "-".to_owned()
        } else {
            self.misses.join("|").replace(' ', "_")
        };
        let mut s = String::from("battlekit: summary");
        let _ = write!(
            s,
            " battle={battle} turns={} result={} end_kind={} frames={} presses={} \
             fallbacks={} misses={misses} map={}>{} field={}",
            self.turns,
            self.result,
            self.end_kind,
            self.frames,
            self.presses,
            self.fallbacks,
            self.map.0,
            self.map.1,
            if self.field { "yes" } else { "no" },
        );
        s
    }
}

/// The `key=value` pairs of a summary line (anywhere in `text`: a log
/// line or a harness reply); `None` when there is none.
#[must_use]
pub fn parse_summary(text: &str) -> Option<BTreeMap<String, String>> {
    let at = text.find("battlekit: summary")?;
    let rest = &text[at + "battlekit: summary".len()..];
    let rest = rest.lines().next().unwrap_or("");
    let map: BTreeMap<String, String> = rest
        .split_whitespace()
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    (!map.is_empty()).then_some(map)
}

// ---- the auto-battle ------------------------------------------------------------

/// What a driver wants the pad to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// Nothing now.
    Idle,
    /// Hold these buttons, then let go.
    Press(u32),
}

/// Frames a button is held and left alone after, per press.
const HOLD: u32 = 4;
const GAP: u32 = 10;
/// Updates a window's state must stay the same before it is acted on (a
/// window that is still opening ignores the pad).
const SETTLE: u32 = 8;
/// Frames the command window must stay closed for a new one to be a new
/// turn.
const TURN_GAP: u32 = 6;
/// Presses of Circle at one place that change nothing, before the plan's
/// command is given up for the turn.
const STUCK_CONFIRMS: u32 = 3;
/// Updates a confirm in a command or target window is given to act
/// before the next press (a target level or the attack follows it).
const CONFIRM_WAIT: u32 = 60;
/// Presses one turn may take.
const TURN_PRESSES: u32 = 60;

/// Fights a battle by its command window.
#[derive(Debug, Clone)]
pub struct AutoBattle {
    plan: Plan,
    max_turns: u32,
    start_limit: u32,
    frame_limit: u32,
    first: Option<u32>,
    track: Track,
    map0: Option<u16>,
    // the turn
    turn: u32,
    window_key: Option<(u32, i16)>,
    closed_frames: u32,
    turn_presses: u32,
    fell_back: bool,
    /// Entries Circle did nothing on this turn (level, id): skipped.
    refused: Vec<(i8, u16)>,
    misses: Vec<String>,
    fallbacks: u32,
    // the window's stability and what was pressed
    shape: (u32, i8, u8, i16, usize),
    shape_since: u32,
    nav_stuck: u32,
    confirms_here: u32,
    last_cursor: Option<i16>,
    // buttons
    presses: u32,
    after_end: Option<u32>,
    last_tap: u32,
    /// No press before this update (a confirm is given time to act).
    quiet_until: u32,
}

/// What an auto-battle says each frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Go on.
    Go(Act),
    /// Over: the summary.
    Over(Summary),
}

impl AutoBattle {
    /// A driver. `start_limit`: updates to wait for a battle to start;
    /// `max_turns`: turns before it gives up; `frame_limit`: updates the
    /// whole run may take.
    #[must_use]
    pub fn new(plan: Plan, max_turns: u32, start_limit: u32, frame_limit: u32) -> Self {
        Self {
            plan,
            max_turns,
            start_limit,
            frame_limit,
            first: None,
            track: Track::default(),
            map0: None,
            turn: 0,
            window_key: None,
            closed_frames: 0,
            turn_presses: 0,
            fell_back: false,
            refused: Vec::new(),
            misses: Vec::new(),
            fallbacks: 0,
            shape: (0, -1, 0xff, 0, 0),
            shape_since: 0,
            nav_stuck: 0,
            confirms_here: 0,
            last_cursor: None,
            presses: 0,
            after_end: None,
            last_tap: 0,
            quiet_until: 0,
        }
    }

    /// The last update this run may use, from `now`.
    #[must_use]
    pub fn deadline(&self, now: u32) -> u32 {
        now + self.frame_limit
    }

    fn summary(&self, s: &State, result: &str) -> Summary {
        Summary {
            battle: self.track.battle,
            turns: self.turn,
            result: result.to_owned(),
            end_kind: self.track.end_kind,
            frames: s.frame.saturating_sub(self.first.unwrap_or(s.frame)),
            presses: self.presses,
            fallbacks: self.fallbacks,
            misses: self.misses.clone(),
            map: (self.map0.unwrap_or(s.map), s.map),
            field: s.on_field(),
        }
    }

    fn press(&mut self, s: &State, buttons: u32) -> Verdict {
        self.presses += 1;
        self.turn_presses += 1;
        self.last_tap = s.frame;
        crate::log::note(&format!(
            "battlekit: press {buttons:#x} at {} (turn {}, phase {}, depth {}, cursor {} of {}, ids {:x?} {:?})",
            s.frame,
            self.turn,
            s.phase,
            s.depth,
            s.cursor,
            s.ids.len(),
            s.ids,
            s.names
        ));
        Verdict::Go(Act::Press(buttons))
    }

    /// One frame: the state read, the verdict. Call only when the pad is
    /// free (the last press held and its gap over), but every frame is
    /// fine for the bookkeeping; a press is only returned when due.
    pub fn step(&mut self, s: &State, pad_free: bool) -> Verdict {
        let first = *self.first.get_or_insert(s.frame);
        self.map0.get_or_insert(s.map);
        self.track.observe(s);
        let used = s.frame.saturating_sub(first);
        if self.track.seen_battle {
            // the turn bookkeeping
            if s.window_open() {
                let key = (s.window, s.window_chr);
                if self.window_key != Some(key)
                    && (self.window_key.is_none()
                        || self.closed_frames >= TURN_GAP
                        || self.window_key.is_some_and(|k| k.0 != key.0))
                {
                    self.turn += 1;
                    self.window_key = Some(key);
                    self.turn_presses = 0;
                    self.fell_back = false;
                    self.refused.clear();
                    self.confirms_here = 0;
                    self.nav_stuck = 0;
                }
                self.closed_frames = 0;
            } else {
                self.closed_frames += 1;
                if self.closed_frames >= TURN_GAP {
                    self.window_key = None;
                }
            }
        }
        // over?
        if self.track.seen_battle && s.phase == 0 {
            let result = self.track.end.map_or("none", End::word);
            let results_up = s.menu_mask & MENU_RESULTS != 0;
            // game over leaves the field for the game-over screen: the
            // battle's end is the answer. Else wait for the field.
            if !results_up && (self.track.end == Some(End::GameOver) || s.on_field()) {
                let after = *self.after_end.get_or_insert(s.frame);
                // a few frames of the field, so the control is not a flash
                if s.frame >= after + 3 || self.track.end == Some(End::GameOver) {
                    return Verdict::Over(self.summary(s, result));
                }
            } else {
                self.after_end = None;
            }
        }
        if !self.track.seen_battle && used > self.start_limit {
            return Verdict::Over(self.summary(s, "timeout"));
        }
        if used > self.frame_limit {
            return Verdict::Over(self.summary(s, "timeout"));
        }
        if self.turn > self.max_turns {
            return Verdict::Over(self.summary(s, "giveup"));
        }
        if !pad_free {
            return Verdict::Go(Act::Idle);
        }
        // the end: tap Circle through the text and the results
        if (self.track.seen_battle && s.ending()) || s.menu_mask & MENU_RESULTS != 0 {
            if s.frame >= self.last_tap + HOLD + GAP {
                return self.press(s, pad::CONFIRM);
            }
            return Verdict::Go(Act::Idle);
        }
        if s.phase == 0 || !s.window_open() {
            return Verdict::Go(Act::Idle);
        }
        // a window: wait until it has stood still
        let shape = (s.window, s.depth, s.kind, s.cursor, s.ids.len());
        if shape != self.shape {
            // a cursor moving by our own press is not a new place
            if (shape.0, shape.1, shape.2, shape.4)
                != (self.shape.0, self.shape.1, self.shape.2, self.shape.4)
            {
                self.confirms_here = 0;
                self.nav_stuck = 0;
                self.last_cursor = None;
            }
            crate::log::note(&format!(
                "battlekit: window {:#x} chr {} depth {} kind {} cursor {} of {} at {} (phase {}) {}",
                s.window,
                s.window_chr,
                s.depth,
                s.kind,
                s.cursor,
                s.ids.len(),
                s.frame,
                s.phase,
                s.check.line()
            ));
            self.shape = shape;
            self.shape_since = s.frame;
            self.quiet_until = 0;
        }
        if s.frame < self.shape_since + SETTLE {
            return Verdict::Go(Act::Idle);
        }
        if s.frame < self.quiet_until {
            return Verdict::Go(Act::Idle);
        }
        if self.turn_presses >= TURN_PRESSES {
            self.misses.push("turn-stuck".into());
            return Verdict::Over(self.summary(s, "giveup"));
        }
        self.choose(s)
    }

    /// The next press in a window that has settled.
    fn choose(&mut self, s: &State) -> Verdict {
        if s.kind == 1 {
            // a target: the first enemy, where the cursor starts
            return self.confirm(s);
        }
        if s.ids.is_empty() {
            return Verdict::Go(Act::Idle);
        }
        let depth = usize::try_from(s.depth).unwrap_or(0);
        let wanted = if self.fell_back {
            None
        } else {
            self.plan
                .turns
                .get(self.turn.saturating_sub(1) as usize)
                .and_then(|c| c.get(depth))
        };
        let target = match wanted {
            Some(step) => match find_entry(s, step) {
                Some(i) => i,
                None => {
                    self.misses.push(format!("{step:?}").replace(' ', "_"));
                    self.fell_back = true;
                    self.fallbacks += 1;
                    // back to the top for the default
                    return if depth > 0 {
                        self.press(s, pad::CANCEL)
                    } else {
                        Verdict::Go(Act::Idle)
                    };
                }
            },
            // the default: Attack, else the first entry the game takes (a
            // battle script can turn commands off: Kimahri's Lancet lesson
            // leaves only Special)
            None => {
                let usable = |i: usize| {
                    let id = s.ids[i];
                    !s.check.off(id) && !self.refused.contains(&(s.depth, id))
                };
                let attack = if depth == 0 {
                    find_entry(s, &Step::Name("Attack".into()))
                        .or_else(|| find_entry(s, &Step::Id(0x3000)))
                } else {
                    None
                };
                attack
                    .filter(|&i| usable(i))
                    .or_else(|| (0..s.ids.len()).find(|&i| usable(i)))
                    .unwrap_or(0)
            }
        };
        let cursor = s.cursor;
        if usize::try_from(cursor).ok() == Some(target) {
            return self.confirm(s);
        }
        // a press that left the cursor where it was
        if self.last_cursor == Some(cursor) {
            self.nav_stuck += 1;
        } else {
            self.nav_stuck = 0;
        }
        self.last_cursor = Some(cursor);
        let button = nav_button(cursor, target, self.nav_stuck, depth > 0);
        self.press(s, button)
    }

    fn confirm(&mut self, s: &State) -> Verdict {
        self.confirms_here += 1;
        if self.confirms_here > STUCK_CONFIRMS {
            // Circle does nothing here (no MP, a disabled entry): give the
            // plan up for this turn and back out to Attack
            self.confirms_here = 0;
            crate::log::note(&format!(
                "battlekit: stuck at {} chr {} {}",
                s.frame,
                s.window_chr,
                s.check.line()
            ));
            if s.kind == 0
                && let Some(&id) = usize::try_from(s.cursor).ok().and_then(|i| s.ids.get(i))
            {
                self.refused.push((s.depth, id));
            }
            if !self.fell_back {
                self.fell_back = true;
                self.fallbacks += 1;
                self.misses.push("stuck".into());
            }
            return self.press(s, pad::CANCEL);
        }
        self.quiet_until = s.frame + CONFIRM_WAIT;
        self.press(s, pad::CONFIRM)
    }
}

// ---- the encounter walker -----------------------------------------------------------

/// Walks back and forth on the field until a battle starts.
#[derive(Debug, Clone)]
pub struct Walker {
    frame_limit: u32,
    seg: u32,
    first: Option<u32>,
    map0: Option<u16>,
    moved: u32,
    /// Where the walk began and the farthest it got from there.
    origin: Option<[f32; 3]>,
    far: f32,
    /// The direction in use (an index into `WALK`), the updates it has
    /// been held and where it began.
    leg: usize,
    leg_frames: u32,
    leg_pos: [f32; 3],
}

/// Updates a direction is held before a check that the player moved.
const BLOCKED_AFTER: u32 = 20;
/// Distance under which the player has not moved (the game's units).
const MOVED_LESS: f32 = 0.05;

fn pos_of(s: &State) -> [f32; 3] {
    s.pos.map(f32::from_bits)
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
}

/// The directions the walk cycles through: out and back, then across and
/// back, so it stays near where it started.
const WALK: [u32; 4] = [pad::LEFT, pad::RIGHT, pad::UP, pad::DOWN];

impl Walker {
    /// A walker that gives up after `frame_limit` updates and turns every
    /// `seg` frames of walking.
    #[must_use]
    pub fn new(frame_limit: u32, seg: u32) -> Self {
        Self {
            frame_limit,
            seg: seg.max(1),
            first: None,
            map0: None,
            moved: 0,
            origin: None,
            far: 0.0,
            leg: 0,
            leg_frames: 0,
            leg_pos: [0.0; 3],
        }
    }

    /// The pad for this frame, or the end: `Ok(Some(line))` when a battle
    /// started, `Err` when the limit passed or the walk left the map.
    ///
    /// # Errors
    /// When no battle started in time, or the walk crossed into another
    /// map: a battle there is the next map's event (a boss, a scripted
    /// fight), not an encounter of this one.
    pub fn step(&mut self, s: &State) -> Result<(u32, Option<String>), String> {
        let first = *self.first.get_or_insert(s.frame);
        let map0 = *self.map0.get_or_insert(s.map);
        if s.jump || s.map != map0 {
            return Err(format!(
                "left map {map0} (for {}) after {} updates, walked {}: start from a save away from the exits",
                s.map,
                s.frame - first,
                self.moved
            ));
        }
        if s.phase != 0 || s.requested {
            return Ok((
                0,
                Some(format!(
                    "battlekit: encounter battle={}/{}/{} frames={} moved={} map={}>{} far={:.2}",
                    s.battle.0,
                    s.battle.1,
                    s.battle.2,
                    s.frame - first,
                    self.moved,
                    map0,
                    s.map,
                    self.far
                )),
            ));
        }
        if s.frame - first > self.frame_limit {
            return Err(format!(
                "no battle in {} updates (walked {} of them, map {}>{}, at most {:.2} from the start)",
                self.frame_limit, self.moved, map0, s.map, self.far
            ));
        }
        if !s.on_field() {
            return Ok((0, None));
        }
        let pos = pos_of(s);
        let origin = *self.origin.get_or_insert(pos);
        self.far = self.far.max(dist(pos, origin));
        if self.leg_frames == 0 {
            self.leg_pos = pos;
        }
        // a wall: the player has not moved after a while in this direction
        let blocked = self.leg_frames == BLOCKED_AFTER && dist(pos, self.leg_pos) < MOVED_LESS;
        if blocked || self.leg_frames >= self.seg {
            self.leg += 1;
            self.leg_frames = 0;
            self.leg_pos = pos;
        }
        self.leg_frames += 1;
        self.moved += 1;
        Ok((WALK[self.leg % WALK.len()], None))
    }
}

// ---- running them --------------------------------------------------------------------

/// What a run answers at a boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Poll {
    /// Not yet.
    Pending,
    /// Done: the reply.
    Done(String),
    /// Failed: why.
    Failed(String),
}

/// A kit command being run.
#[derive(Debug, Clone)]
pub enum Run {
    /// `waitstate`.
    Wait {
        /// The condition.
        cond: Cond,
        /// The last update to check.
        limit: u32,
        /// What has been seen.
        track: Track,
    },
    /// `autobattle`.
    Auto(Box<AutoBattle>),
    /// `encounter`.
    Walk(Walker),
}

/// The number in `key=value` among `words`, else `default`.
fn option(words: &[&str], key: &str, default: u32) -> Result<u32, String> {
    for w in words {
        if let Some(v) = w.strip_prefix(key).and_then(|v| v.strip_prefix('=')) {
            return v
                .strip_prefix("0x")
                .map_or_else(|| v.parse(), |h| u32::from_str_radix(h, 16))
                .map_err(|e| format!("{w}: {e}"));
        }
    }
    Ok(default)
}

impl Run {
    /// Whether `word` is a kit command.
    #[must_use]
    pub fn is_command(word: &str) -> bool {
        matches!(word, "waitstate" | "autobattle" | "encounter")
    }

    /// Parses a kit command line starting at update `now`.
    ///
    /// # Errors
    /// For a line that is none or has a bad argument.
    pub fn parse(line: &str, now: u32) -> Result<Self, String> {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.first().copied() {
            Some("waitstate") => {
                let cond = Cond::parse(
                    words
                        .get(1)
                        .copied()
                        .ok_or("waitstate: missing the condition")?,
                )?;
                let frames = words.get(2).map_or(Ok(3000), |w| {
                    w.parse::<u32>().map_err(|e| format!("{w}: {e}"))
                })?;
                Ok(Self::Wait {
                    cond,
                    limit: now + frames,
                    track: Track::default(),
                })
            }
            Some("autobattle") => {
                let args = &words[1..];
                let turns = option(args, "turns", 40)?;
                let start = option(args, "start", 1800)?;
                let frames = option(args, "frames", 30_000)?;
                let cmds = line
                    .find("cmds=")
                    .map_or("", |i| &line[i + "cmds=".len()..]);
                let plan = Plan::parse(cmds)?;
                Ok(Self::Auto(Box::new(AutoBattle::new(
                    plan, turns, start, frames,
                ))))
            }
            Some("encounter") => {
                let args = &words[1..];
                Ok(Self::Walk(Walker::new(
                    option(args, "frames", 6000)?,
                    option(args, "seg", 90)?,
                )))
            }
            _ => Err(format!("{line}: not a battle-kit command")),
        }
    }

    /// The last update the run may use (what lockstep must allow).
    #[must_use]
    pub fn deadline(&self, now: u32) -> u32 {
        match self {
            Self::Wait { limit, .. } => *limit,
            Self::Auto(a) => a.deadline(now),
            Self::Walk(w) => now + w.frame_limit,
        }
    }

    /// The run's turn at a frame boundary: reads the state, sets the pad.
    pub fn tick(&mut self, e: &Exec, frame: u32, pad_state: &mut PadState) -> Poll {
        let arena = e.shared().arena();
        let reader = |at: u32, out: &mut [u8]| {
            if !arena.is_mapped(at, out.len()) {
                return false;
            }
            arena.read_bytes(at, out);
            true
        };
        let s = State::read(&reader, frame);
        let buttons = &e.shared().clock.buttons;
        let poll = self.decide(&s, pad_state);
        match &poll {
            Poll::Pending => {
                buttons.store(pad_state.held(frame), Ordering::Release);
            }
            _ => buttons.store(0, Ordering::Release),
        }
        poll
    }

    /// The pure part of [`Run::tick`].
    pub fn decide(&mut self, s: &State, pad_state: &mut PadState) -> Poll {
        match self {
            Self::Wait { cond, limit, track } => {
                track.observe(s);
                if cond.holds(s, track) {
                    return Poll::Done(format!("ok {}", s.frame));
                }
                if s.frame >= *limit {
                    return Poll::Failed(format!(
                        "timeout at {}: map {} phase {} window {:#x} depth {} menu {:#x} movie {} control {}",
                        s.frame, s.map, s.phase, s.window, s.depth, s.menu_mask, s.movie, s.control
                    ));
                }
                Poll::Pending
            }
            Self::Auto(a) => match a.step(s, pad_state.free(s.frame)) {
                Verdict::Go(Act::Idle) if s.frame.is_multiple_of(600) => {
                    crate::log::note(&format!(
                        "battlekit: frame {} map {} phase {} window {:#x} depth {} menu {:#x} turn {}",
                        s.frame, s.map, s.phase, s.window, s.depth, s.menu_mask, a.turn
                    ));
                    Poll::Pending
                }
                Verdict::Go(Act::Idle) => Poll::Pending,
                Verdict::Go(Act::Press(b)) => {
                    pad_state.press(s.frame, b);
                    Poll::Pending
                }
                Verdict::Over(sum) => {
                    let line = sum.line();
                    crate::log::note_always(&line);
                    match sum.result.as_str() {
                        "win" | "escape" | "gameover" => Poll::Done(format!("ok {line}")),
                        _ => Poll::Failed(line),
                    }
                }
            },
            Self::Walk(w) => match w.step(s) {
                Ok((mask, None)) => {
                    pad_state.hold_now(mask);
                    Poll::Pending
                }
                Ok((_, Some(line))) => {
                    crate::log::note_always(&line);
                    Poll::Done(format!("ok {line}"))
                }
                Err(why) => Poll::Failed(why),
            },
        }
    }
}

/// The pad a run holds: a press for [`HOLD`] frames and a gap, or a
/// direction held while walking.
#[derive(Debug, Clone, Copy, Default)]
pub struct PadState {
    mask: u32,
    release_at: u32,
    free_at: u32,
    steady: u32,
}

impl PadState {
    /// Presses `mask` at `frame`.
    pub fn press(&mut self, frame: u32, mask: u32) {
        self.mask = mask;
        self.release_at = frame + HOLD;
        self.free_at = frame + HOLD + GAP;
    }

    /// Holds `mask` until changed (walking).
    pub fn hold_now(&mut self, mask: u32) {
        self.steady = mask;
    }

    /// The pad is free for a new press at `frame`.
    #[must_use]
    pub fn free(&self, frame: u32) -> bool {
        frame >= self.free_at
    }

    /// The buttons held at `frame`.
    #[must_use]
    pub fn held(&self, frame: u32) -> u32 {
        if frame < self.release_at {
            self.mask | self.steady
        } else {
            self.steady
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A fake memory: bytes where something was put.
    #[derive(Default)]
    struct Fake(HashMap<u32, u8>);

    impl Fake {
        fn put(&mut self, at: u32, bytes: &[u8]) {
            for (i, b) in bytes.iter().enumerate() {
                self.0.insert(at + u32::try_from(i).unwrap(), *b);
            }
        }
        fn put8(&mut self, at: u32, v: u8) {
            self.put(at, &[v]);
        }
        fn put16(&mut self, at: u32, v: u16) {
            self.put(at, &v.to_le_bytes());
        }
        fn put32(&mut self, at: u32, v: u32) {
            self.put(at, &v.to_le_bytes());
        }
    }

    impl Peek for Fake {
        fn peek(&self, at: u32, out: &mut [u8]) -> bool {
            for (i, o) in out.iter_mut().enumerate() {
                match self.0.get(&(at + u32::try_from(i).unwrap())) {
                    Some(b) => *o = *b,
                    None => return false,
                }
            }
            true
        }
    }

    /// The text encoding of ASCII letters, digits and spaces.
    fn enc(s: &str) -> Vec<u8> {
        let mut v: Vec<u8> = s
            .bytes()
            .map(|b| match b {
                b'0'..=b'9' => b - b'0' + 0x30,
                b' ' => 0x3a,
                b'A'..=b'Z' => b - b'A' + 0x50,
                _ => b - b'a' + 0x70,
            })
            .collect();
        v.push(0);
        v
    }

    /// A game at a command window: level `depth` with `ids`, a command
    /// table naming `0x3000` Attack, `0x3003` Bribe and `0x3004` Summon.
    fn window(depth: i8, kind: u8, cursor: i16, ids: &[u16]) -> Fake {
        let mut m = Fake::default();
        m.put16(SAVE_DATA, 67);
        m.put8(BTL_STATUS, 1);
        m.put32(WINDOW_OPEN, 1);
        m.put16(WINDOW_CHR, 0);
        m.put8(ACTION_DEPTH, depth.cast_unsigned());
        let record = WINDOW_RECORDS + u32::from(depth.cast_unsigned()) * RECORD_SIZE;
        m.put8(record + RECORD_KIND, kind);
        m.put16(record + RECORD_CURSOR, cursor.cast_unsigned());
        m.put16(record + RECORD_COUNT, u16::try_from(ids.len()).unwrap());
        m.put32(record + RECORD_IDS, 0x3000);
        for (i, id) in ids.iter().enumerate() {
            m.put16(0x3000 + 2 * u32::try_from(i).unwrap(), *id);
        }
        // command.bin: one segment of ids 1..=15, 8-byte records, strings
        // at 0x1140
        m.put32(KERNEL_COMMAND, 0x1000);
        m.put16(0x1000, 1);
        m.put16(0x1008, 0);
        m.put16(0x100a, 15);
        m.put16(0x100c, 8);
        m.put16(0x100e, 0x100);
        m.put32(0x1010, 0x40);
        for (id, off, name) in [(0u32, 0u16, "Attack"), (3, 8, "Bribe"), (4, 16, "Summon")] {
            m.put16(0x1040 + 8 * id, off);
            m.put(0x1140 + u32::from(off), &enc(name));
        }
        m
    }

    #[test]
    fn a_command_window_is_read_with_its_names() {
        let m = window(0, 0, 1, &[0x3000, 0x3003, 0x3004, 0x2001]);
        let s = State::read(&m, 10);
        assert!(s.window_open());
        assert_eq!(
            (s.map, s.phase, s.depth, s.kind, s.cursor),
            (67, 1, 0, 0, 1)
        );
        assert_eq!(s.ids, [0x3000, 0x3003, 0x3004, 0x2001]);
        assert_eq!(s.names, ["Attack", "Bribe", "Summon", ""]);
        assert!(!s.on_field());
    }

    #[test]
    fn a_target_level_has_no_names() {
        let m = window(1, 1, 0, &[0x0001, 0x0002]);
        let s = State::read(&m, 10);
        assert_eq!((s.depth, s.kind), (1, 1));
        assert_eq!(s.names, ["", ""]);
    }

    #[test]
    fn no_window_means_depth_below_zero() {
        let mut m = Fake::default();
        m.put8(ACTION_DEPTH, 0xff);
        let s = State::read(&m, 3);
        assert!(!s.window_open());
        assert_eq!(s.ids.len(), 0);
        // nothing mapped: all zeros, no panic
        let s = State::read(&Fake::default(), 3);
        assert_eq!((s.phase, s.map, s.window), (0, 0, 0));
    }

    #[test]
    fn the_field_needs_control_and_nothing_on_top() {
        let mut m = Fake::default();
        m.put8(CTRL_WORK, 0x02);
        assert!(State::read(&m, 1).on_field());
        m.put32(MENU_MASK, MENU_MAIN);
        assert!(!State::read(&m, 1).on_field());
        m.put32(MENU_MASK, 0);
        m.put32(JUMP_REQUEST, 1);
        assert!(!State::read(&m, 1).on_field());
        m.put32(JUMP_REQUEST, 0);
        m.put32(FMV_MANAGER, 0x5000);
        m.put8(0x5000 + FMV_PLAYING, 1);
        let s = State::read(&m, 1);
        assert!(s.movie && !s.on_field());
    }

    #[test]
    fn names_decode_the_games_latin() {
        assert_eq!(decode_latin(&enc("Gil Toss 2")), "Gil Toss 2");
        // a control code and its argument are skipped, an unknown byte is ?
        assert_eq!(decode_latin(&[0x50, 0x0a, 0x12, 0x71, 0x2c, 0x00]), "Ab?");
    }

    #[test]
    fn conditions_parse_and_hold() {
        assert_eq!(Cond::parse("battle").unwrap(), Cond::Battle);
        assert_eq!(Cond::parse("MAP=0x43").unwrap(), Cond::Map(0x43));
        assert_eq!(Cond::parse("map=67").unwrap(), Cond::Map(67));
        assert_eq!(Cond::parse("win").unwrap(), Cond::Ended(Some(End::Win)));
        assert!(Cond::parse("sleeping").is_err());
        assert!(Cond::parse("map=x").is_err());

        let mut s = State::default();
        let mut t = Track::default();
        assert!(Cond::NoBattle.holds(&s, &t));
        assert!(!Cond::Ended(None).holds(&s, &t), "no battle seen yet");
        s.phase = 1;
        t.observe(&s);
        assert!(Cond::Battle.holds(&s, &t));
        s.phase = 0x1e;
        s.end_kind = 4;
        t.observe(&s);
        s.phase = 0;
        assert!(Cond::Ended(None).holds(&s, &t));
        assert!(Cond::Ended(Some(End::Win)).holds(&s, &t));
        assert!(!Cond::Ended(Some(End::GameOver)).holds(&s, &t));
        s.movie = true;
        s.menu_mask = MENU_MAIN;
        s.map = 9;
        assert!(
            Cond::Movie.holds(&s, &t) && Cond::Menu.holds(&s, &t) && Cond::Map(9).holds(&s, &t)
        );
    }

    #[test]
    fn the_end_kind_is_told_at_the_closing() {
        let mut t = Track::default();
        let mut s = State {
            phase: 1,
            battle: (34, 0, 1),
            frame: 5,
            ..State::default()
        };
        t.observe(&s);
        assert_eq!(t.battle, Some((34, 0, 1)));
        assert_eq!(t.battle_frame, Some(5));
        // 0x17: the forced end (5: escape) is kept
        s.phase = 0x17;
        s.end_forced = 5;
        t.observe(&s);
        assert_eq!(t.end, Some(End::Escape));
        // 0x1d: the kind byte wins
        s.phase = 0x1d;
        s.end_kind = 1;
        t.observe(&s);
        assert_eq!((t.end, t.end_kind), (Some(End::GameOver), 1));
        assert_eq!(End::from_kind(0), None);
        assert_eq!(End::from_kind(2), Some(End::Win));
        assert_eq!(End::from_kind(6), Some(End::Other(6)));
    }

    #[test]
    fn plans_parse_commands_and_levels() {
        let p = Plan::parse("Bribe, Summon 2; Overdrive,0x3000,Gil_Toss:1").unwrap();
        assert_eq!(p.turns.len(), 5);
        assert_eq!(p.turns[0], [Step::Name("Bribe".into())]);
        assert_eq!(p.turns[1], [Step::Name("Summon".into()), Step::Row(2)]);
        assert_eq!(p.turns[2], [Step::Name("Overdrive".into())]);
        assert_eq!(p.turns[3], [Step::Id(0x3000)]);
        assert_eq!(p.turns[4], [Step::Name("Gil Toss".into()), Step::Row(1)]);
        assert_eq!(Plan::parse("").unwrap().turns.len(), 0);
        assert_eq!(
            Plan::parse("Summon:2").unwrap().turns[0],
            [Step::Name("Summon".into()), Step::Row(2)]
        );
        assert!(Plan::parse("Summon:0").is_err());
        assert!(Plan::parse("0xzz").is_err());
    }

    #[test]
    fn entries_are_found_by_name_id_row_and_alias() {
        let s = State::read(&window(0, 0, 0, &[0x3000, 0x3003, 0x3004, 0x2001]), 1);
        assert_eq!(find_entry(&s, &Step::Name("bribe".into())), Some(1));
        assert_eq!(
            find_entry(&s, &Step::Name("Sum".into())),
            Some(2),
            "a prefix"
        );
        assert_eq!(
            find_entry(&s, &Step::Name("ribe".into())),
            Some(1),
            "contained"
        );
        assert_eq!(find_entry(&s, &Step::Id(0x2001)), Some(3));
        assert_eq!(find_entry(&s, &Step::Row(1)), Some(0));
        assert_eq!(find_entry(&s, &Step::Row(5)), None);
        assert_eq!(find_entry(&s, &Step::Name("Overdrive".into())), None);
        // without names the alias finds Attack by its id
        let mut bare = s.clone();
        bare.names = vec![String::new(); 4];
        assert_eq!(find_entry(&bare, &Step::Name("Attack".into())), Some(0));
    }

    #[test]
    fn navigation_moves_toward_the_target() {
        assert_eq!(nav_button(0, 3, 0, false), pad::DOWN);
        assert_eq!(nav_button(4, 1, 0, false), pad::UP);
        // one entry off in a sub-menu: sideways first, then, stuck, down
        assert_eq!(nav_button(2, 3, 0, true), pad::RIGHT);
        assert_eq!(nav_button(3, 2, 0, true), pad::LEFT);
        assert_eq!(nav_button(2, 3, 1, true), pad::DOWN);
        // the top level never goes sideways
        assert_eq!(nav_button(2, 3, 0, false), pad::DOWN);
    }

    #[test]
    fn a_summary_line_round_trips() {
        let s = Summary {
            battle: Some((34, 0, 1)),
            turns: 3,
            result: "win".into(),
            end_kind: 4,
            frames: 2210,
            presses: 17,
            fallbacks: 1,
            misses: vec!["Name(\"Gil Toss\")".into()],
            map: (67, 67),
            field: true,
        };
        let line = s.line();
        assert!(line.starts_with("battlekit: summary battle=34/0/1 turns=3 result=win "));
        let kv = parse_summary(&format!("[12:00] ffx-host: {line}\nnext line")).unwrap();
        assert_eq!(kv["battle"], "34/0/1");
        assert_eq!(kv["turns"], "3");
        assert_eq!(kv["result"], "win");
        assert_eq!(kv["map"], "67>67");
        assert_eq!(kv["field"], "yes");
        assert_eq!(kv["misses"], "Name(\"Gil_Toss\")");
        assert!(parse_summary("nothing here").is_none());
        let none = Summary {
            battle: None,
            misses: vec![],
            field: false,
            ..s
        };
        assert!(none.line().contains("battle=- ") && none.line().contains("misses=- "));
    }

    fn frame_state(frame: u32, mut s: State) -> State {
        s.frame = frame;
        s
    }

    /// A state in a battle at a list with a cursor.
    fn listing(depth: i8, cursor: i16, ids: &[u16], names: &[&str]) -> State {
        State {
            map: 67,
            phase: 1,
            window: 1,
            depth,
            kind: 0,
            cursor,
            ids: ids.to_vec(),
            names: names.iter().map(|n| (*n).to_owned()).collect(),
            control: false,
            ..State::default()
        }
    }

    #[test]
    fn a_command_the_game_turned_off_is_skipped() {
        // Kimahri's Lancet lesson: Attack, Item and the rest of word 0 off
        let mut s = listing(
            0,
            0,
            &[0x3000, 0x3114, 0x3116, 0x3001],
            &["Attack", "Special", "Wht Magic", "Item"],
        );
        s.check.words = vec![0x003f, 0, 0];
        assert!(s.check.off(0x3000) && s.check.off(0x3001));
        assert!(!s.check.off(0x3114) && !s.check.off(0x2000));
        let mut a = AutoBattle::new(Plan::default(), 40, 100, 10_000);
        // the cursor on Attack: the driver moves down to Special
        let (_, b) = first_press(&mut a, &s, 0, 100).unwrap();
        assert_eq!(b, pad::DOWN);
        // nothing off: Attack is taken where the cursor stands
        let mut a = AutoBattle::new(Plan::default(), 40, 100, 10_000);
        s.check.words.clear();
        let (_, b) = first_press(&mut a, &s, 0, 100).unwrap();
        assert_eq!(b, pad::CONFIRM);
    }

    /// Steps the driver on `s` for `frames` updates from `from`; the first
    /// press it makes, if any, and the frame.
    fn first_press(a: &mut AutoBattle, s: &State, from: u32, frames: u32) -> Option<(u32, u32)> {
        for f in from..from + frames {
            if let Verdict::Go(Act::Press(b)) = a.step(&frame_state(f, s.clone()), true) {
                return Some((f, b));
            }
        }
        None
    }

    #[test]
    fn attack_is_chosen_at_the_top_and_the_target_confirmed() {
        let mut a = AutoBattle::new(Plan::default(), 40, 100, 1000);
        let top = listing(0, 0, &[0x3000, 0x3002], &["Attack", "Switch"]);
        let (f, b) = first_press(&mut a, &top, 10, 30).expect("a press");
        assert_eq!(b, pad::CONFIRM);
        assert!(f >= 10 + SETTLE, "waited for the window to settle: {f}");
        // the target level
        let mut target = listing(1, 0, &[0x0001], &[""]);
        target.kind = 1;
        let (_, b) = first_press(&mut a, &target, 100, 30).expect("a press");
        assert_eq!(b, pad::CONFIRM);
        assert_eq!(a.turn, 1);
    }

    #[test]
    fn a_planned_command_is_walked_to_by_the_cursor() {
        let plan = Plan::parse("Summon 2").unwrap();
        let mut a = AutoBattle::new(plan, 40, 100, 1000);
        // turn 1, top level, the cursor on Attack: down toward Summon (2)
        let top = listing(
            0,
            0,
            &[0x3000, 0x3003, 0x3004],
            &["Attack", "Bribe", "Summon"],
        );
        let (_, b) = first_press(&mut a, &top, 10, 30).unwrap();
        assert_eq!(b, pad::DOWN);
        // on Summon: Circle
        let top = listing(
            0,
            2,
            &[0x3000, 0x3003, 0x3004],
            &["Attack", "Bribe", "Summon"],
        );
        let (_, b) = first_press(&mut a, &top, 60, 30).unwrap();
        assert_eq!(b, pad::CONFIRM);
        // the aeon list: the second row
        let aeons = listing(1, 0, &[0x4001, 0x4002, 0x4003], &["", "", ""]);
        let (_, b) = first_press(&mut a, &aeons, 120, 30).unwrap();
        assert_eq!(b, pad::RIGHT, "one entry off in a sub-menu: sideways first");
        let aeons = listing(1, 1, &[0x4001, 0x4002, 0x4003], &["", "", ""]);
        let (_, b) = first_press(&mut a, &aeons, 180, 30).unwrap();
        assert_eq!(b, pad::CONFIRM);
    }

    #[test]
    fn a_command_the_window_lacks_falls_back_to_attack() {
        let plan = Plan::parse("Overdrive").unwrap();
        let mut a = AutoBattle::new(plan, 40, 100, 1000);
        let top = listing(0, 1, &[0x3000, 0x3003], &["Attack", "Bribe"]);
        // the first look finds no Overdrive: no press yet, the miss noted
        let p = first_press(&mut a, &top, 10, 30);
        // then Attack is chosen: the cursor is on Bribe (1), so up
        assert_eq!(p.map(|p| p.1), Some(pad::UP));
        assert_eq!(a.fallbacks, 1);
        assert_eq!(a.misses.len(), 1);
    }

    #[test]
    fn turns_count_by_windows_that_reopen() {
        let mut a = AutoBattle::new(Plan::default(), 2, 100, 1000);
        let top = listing(0, 0, &[0x3000], &["Attack"]);
        let closed = State {
            phase: 1,
            map: 67,
            ..State::default()
        };
        let mut f = 0;
        for round in 1..=3u32 {
            for _ in 0..20 {
                f += 1;
                let _ = a.step(&frame_state(f, top.clone()), false);
            }
            assert_eq!(a.turn, round);
            for _ in 0..(TURN_GAP + 2) {
                f += 1;
                let _ = a.step(&frame_state(f, closed.clone()), false);
            }
        }
        // a third turn is past the limit of 2
        let v = a.step(&frame_state(f + 1, closed), false);
        match v {
            Verdict::Over(s) => assert_eq!((s.result.as_str(), s.turns), ("giveup", 3)),
            Verdict::Go(_) => panic!("should give up"),
        }
    }

    #[test]
    fn a_flicker_of_the_window_is_not_a_new_turn() {
        let mut a = AutoBattle::new(Plan::default(), 40, 100, 1000);
        let top = listing(0, 0, &[0x3000], &["Attack"]);
        let closed = State {
            phase: 1,
            map: 67,
            ..State::default()
        };
        for f in 1..15 {
            let _ = a.step(&frame_state(f, top.clone()), false);
        }
        for f in 15..18 {
            let _ = a.step(&frame_state(f, closed.clone()), false);
        }
        for f in 18..30 {
            let _ = a.step(&frame_state(f, top.clone()), false);
        }
        assert_eq!(a.turn, 1);
    }

    #[test]
    fn a_confirm_that_does_nothing_is_given_up() {
        let mut a = AutoBattle::new(Plan::parse("Bribe").unwrap(), 40, 100, 5000);
        let top = listing(0, 1, &[0x3000, 0x3003], &["Attack", "Bribe"]);
        let mut confirms = 0;
        let mut circle = false;
        let mut f = 10;
        // the window never changes: Circle is pressed STUCK_CONFIRMS times,
        // then the driver backs out with Cross
        while f < 400 && !circle {
            if let Verdict::Go(Act::Press(b)) = a.step(&frame_state(f, top.clone()), true) {
                match b {
                    pad::CONFIRM => confirms += 1,
                    pad::CANCEL => circle = true,
                    _ => {}
                }
                f += HOLD + GAP;
            }
            f += 1;
        }
        assert_eq!(confirms, STUCK_CONFIRMS);
        assert!(circle);
        assert_eq!(a.fallbacks, 1);
    }

    #[test]
    fn the_end_is_tapped_through_and_the_field_waited_for() {
        let mut a = AutoBattle::new(Plan::default(), 40, 100, 5000);
        // a battle seen
        let _ = a.step(
            &frame_state(1, listing(0, 0, &[0x3000], &["Attack"])),
            false,
        );
        // the closing: Circle taps
        let closing = State {
            phase: 0x1e,
            map: 67,
            end_kind: 4,
            ..State::default()
        };
        let (_, b) = first_press(&mut a, &closing, 50, 40).expect("a tap");
        assert_eq!(b, pad::CONFIRM);
        // phase 0 with the results up: not over; with the field back: over
        let results = State {
            map: 67,
            menu_mask: MENU_RESULTS,
            ..State::default()
        };
        assert!(matches!(
            a.step(&frame_state(200, results), false),
            Verdict::Go(_)
        ));
        let field = State {
            map: 67,
            control: true,
            ..State::default()
        };
        let mut over = None;
        for f in 210..220 {
            if let Verdict::Over(s) = a.step(&frame_state(f, field.clone()), false) {
                over = Some(s);
                break;
            }
        }
        let s = over.expect("over once the field is back");
        assert_eq!((s.result.as_str(), s.end_kind, s.field), ("win", 4, true));
        assert_eq!(s.battle, Some((0, 0, 0)));
    }

    #[test]
    fn a_game_over_ends_the_run_without_a_field() {
        let mut a = AutoBattle::new(Plan::default(), 40, 100, 5000);
        let _ = a.step(
            &frame_state(1, listing(0, 0, &[0x3000], &["Attack"])),
            false,
        );
        let closing = State {
            phase: 0x1e,
            map: 67,
            end_kind: 1,
            ..State::default()
        };
        let _ = a.step(&frame_state(2, closing), false);
        let gone = State {
            map: 0x21,
            ..State::default()
        };
        match a.step(&frame_state(3, gone), false) {
            Verdict::Over(s) => assert_eq!((s.result.as_str(), s.map), ("gameover", (67, 0x21))),
            Verdict::Go(_) => panic!("game over ends the run"),
        }
    }

    #[test]
    fn no_battle_in_time_is_a_timeout() {
        let mut a = AutoBattle::new(Plan::default(), 40, 50, 5000);
        let field = State {
            map: 67,
            control: true,
            ..State::default()
        };
        assert!(matches!(
            a.step(&frame_state(1, field.clone()), true),
            Verdict::Go(Act::Idle)
        ));
        match a.step(&frame_state(60, field), true) {
            Verdict::Over(s) => assert_eq!(s.result, "timeout"),
            Verdict::Go(_) => panic!("should time out"),
        }
    }

    #[test]
    fn the_walker_turns_and_stops_at_a_battle() {
        let mut w = Walker::new(1000, 3);
        let field = |f| {
            frame_state(
                f,
                State {
                    map: 67,
                    control: true,
                    ..State::default()
                },
            )
        };
        let mut dirs = Vec::new();
        for f in 0..12 {
            let (mask, end) = w.step(&field(f)).unwrap();
            assert!(end.is_none());
            dirs.push(mask);
        }
        assert_eq!(
            dirs,
            [
                pad::LEFT,
                pad::LEFT,
                pad::LEFT,
                pad::RIGHT,
                pad::RIGHT,
                pad::RIGHT,
                pad::UP,
                pad::UP,
                pad::UP,
                pad::DOWN,
                pad::DOWN,
                pad::DOWN
            ]
        );
        // no control (a message, a fade): the pad is let go and no step counted
        let busy = frame_state(
            12,
            State {
                map: 67,
                control: false,
                ..State::default()
            },
        );
        assert_eq!(w.step(&busy).unwrap(), (0, None));
        // a battle starts
        let battle = frame_state(
            13,
            State {
                map: 67,
                phase: 4,
                battle: (34, 0, 2),
                ..State::default()
            },
        );
        let (mask, line) = w.step(&battle).unwrap();
        assert_eq!(mask, 0);
        let line = line.unwrap();
        assert!(
            line.starts_with("battlekit: encounter battle=34/0/2 frames=13 moved=12 map=67>67"),
            "{line}"
        );
        // a walk into the next map: its battle is that map's event
        let mut w = Walker::new(1000, 3);
        let _ = w.step(&field(0));
        let jump = frame_state(
            5,
            State {
                map: 67,
                jump: true,
                control: true,
                ..State::default()
            },
        );
        assert!(
            w.step(&jump)
                .unwrap_err()
                .starts_with("left map 67 (for 67)")
        );
        let mut w = Walker::new(1000, 3);
        let _ = w.step(&field(0));
        let next = frame_state(
            6,
            State {
                map: 68,
                phase: 4,
                battle: (86, 0, 0),
                ..State::default()
            },
        );
        assert!(
            w.step(&next)
                .unwrap_err()
                .starts_with("left map 67 (for 68)")
        );
        // the limit
        let mut w = Walker::new(10, 3);
        let _ = w.step(&field(0));
        assert!(
            w.step(&field(11))
                .unwrap_err()
                .contains("no battle in 10 updates")
        );
    }

    #[test]
    fn the_start_phase_is_not_the_end() {
        let mut a = AutoBattle::new(Plan::default(), 40, 100, 1000);
        // phase 0x22 comes before the first window: no tap, no end latched
        let intro = State {
            phase: 0x22,
            map: 18,
            end_kind: 4,
            ..State::default()
        };
        assert!(!intro.ending());
        assert_eq!(first_press(&mut a, &intro, 10, 40), None);
        let mut t = Track::default();
        t.observe(&intro);
        assert_eq!(t.end, None);
        assert!(
            State {
                phase: 0x21,
                ..State::default()
            }
            .ending()
        );
        assert!(
            State {
                phase: 2,
                ..State::default()
            }
            .ending()
        );
    }

    #[test]
    fn a_turn_that_never_ends_is_given_up() {
        let mut a = AutoBattle::new(Plan::parse("Bribe").unwrap(), 40, 100, 100_000);
        let top = listing(0, 0, &[0x3000, 0x3003], &["Attack", "Bribe"]);
        let mut over = None;
        let mut f = 10;
        // the cursor never moves and Circle changes nothing: Cross, again
        while f < 20_000 && over.is_none() {
            match a.step(&frame_state(f, top.clone()), true) {
                Verdict::Over(s) => over = Some(s),
                Verdict::Go(_) => f += 1,
            }
        }
        let s = over.expect("gives up");
        assert_eq!(s.result, "giveup");
        assert!(
            s.misses.contains(&"turn-stuck".to_owned()),
            "{:?}",
            s.misses
        );
    }

    #[test]
    fn a_wall_turns_the_walker() {
        let at = |f: u32, x: f32| {
            frame_state(
                f,
                State {
                    control: true,
                    pos: [x.to_bits(), 0, 0],
                    ..State::default()
                },
            )
        };
        // standing still: the direction changes after BLOCKED_AFTER updates
        let mut w = Walker::new(1000, 100);
        let dirs: Vec<u32> = (0..=BLOCKED_AFTER)
            .map(|f| w.step(&at(f, 5.0)).unwrap().0)
            .collect();
        assert!(
            dirs[..BLOCKED_AFTER as usize]
                .iter()
                .all(|d| *d == pad::LEFT)
        );
        assert_eq!(dirs[BLOCKED_AFTER as usize], pad::RIGHT);
        // moving: it goes on
        let mut w = Walker::new(1000, 100);
        let dirs: Vec<u32> = (0..=BLOCKED_AFTER)
            .map(|f| {
                w.step(&at(f, f32::from(u8::try_from(f).unwrap()) * 0.1))
                    .unwrap()
                    .0
            })
            .collect();
        assert!(dirs.iter().all(|d| *d == pad::LEFT));
        assert!(w.far > 1.9, "{}", w.far);
    }

    #[test]
    fn run_lines_parse() {
        let r = Run::parse("waitstate map=67 500", 100).unwrap();
        assert!(matches!(
            &r,
            Run::Wait {
                cond: Cond::Map(67),
                limit: 600,
                ..
            }
        ));
        assert_eq!(r.deadline(100), 600);
        assert!(Run::parse("waitstate", 0).is_err());
        assert!(Run::parse("waitstate nonsense", 0).is_err());
        let a = Run::parse("autobattle turns=9 start=50 cmds=Bribe,Summon 1", 10).unwrap();
        match a {
            Run::Auto(a) => {
                assert_eq!((a.max_turns, a.start_limit), (9, 50));
                assert_eq!(a.plan.turns.len(), 2);
            }
            _ => panic!("autobattle"),
        }
        assert!(Run::parse("autobattle turns=x", 0).is_err());
        let w = Run::parse("encounter frames=300 seg=20", 0).unwrap();
        assert_eq!(w.deadline(5), 305);
        assert!(Run::parse("fight", 0).is_err());
        assert!(Run::is_command("encounter") && !Run::is_command("press"));
    }

    #[test]
    fn a_wait_ends_on_its_condition_or_its_limit() {
        let mut pad_state = PadState::default();
        let mut r = Run::parse("waitstate battle 20", 0).unwrap();
        let none = State {
            frame: 5,
            ..State::default()
        };
        assert_eq!(r.decide(&none, &mut pad_state), Poll::Pending);
        let battle = State {
            frame: 6,
            phase: 1,
            ..State::default()
        };
        assert_eq!(r.decide(&battle, &mut pad_state), Poll::Done("ok 6".into()));
        let mut r = Run::parse("waitstate battle 20", 0).unwrap();
        let late = State {
            frame: 20,
            map: 9,
            ..State::default()
        };
        match r.decide(&late, &mut pad_state) {
            Poll::Failed(why) => assert!(why.starts_with("timeout at 20: map 9 phase 0"), "{why}"),
            p => panic!("{p:?}"),
        }
    }

    #[test]
    fn the_pad_holds_a_press_then_lets_go() {
        let mut p = PadState::default();
        assert!(p.free(0));
        p.press(100, pad::CROSS);
        assert_eq!(p.held(100), pad::CROSS);
        assert_eq!(p.held(100 + HOLD - 1), pad::CROSS);
        assert_eq!(p.held(100 + HOLD), 0);
        assert!(!p.free(100 + HOLD + GAP - 1));
        assert!(p.free(100 + HOLD + GAP));
        p.hold_now(pad::LEFT);
        assert_eq!(p.held(300), pad::LEFT);
    }
}
