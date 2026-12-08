//! Developer cheats: harness commands that skip the walking, the grinding
//! and the fighting a test would otherwise have to play through
//! (docs/harness.md, "Developer cheats"). Nothing here runs unless the
//! harness's `cheat` command asks for it; a player's run never reaches it.
//!
//! Each cheat goes through the game's own state or code where the game has
//! one, so what follows (the map's load, a KO, the battle's end and its
//! rewards) is the game's:
//!
//! | Command | Does |
//! |---|---|
//! | `cheat warp <map> [entrance]` | the map change `Native_MapChange` makes (`AtelSetEventJump2`, [`jump`]); refused in battle |
//! | `cheat battle <field> <group> <formation>` | requests that battle now ([`ask_battle`], the replay's `battle`) |
//! | `cheat encounters off\|on\|x10` | `g_EncountMode` (`0x00c421d8`): 0 no random battles, 1 normal, 2 ten times the steps |
//! | `cheat god on\|off` | the PC booster `g_BtlCheatPowerup` (`0x012fb7cc`): party HP, MP and overdrive full at each turn |
//! | `cheat kill enemies\|party\|<actor>` | in battle: HP 0, then the game's `MsDamageCheckDeath(i, j, 0, 0)` (`0x0078c740`): the KO, kill counts, drops and the battle's end as for a hit |
//! | `cheat onehit` | in battle: every monster's HP to 1 |
//! | `cheat hp enemies\|party\|<actor> <n\|full>` | in battle the actors' HP; out of battle (`party` only) the party records' HP in `g_SaveData` |
//! | `cheat pos <x> <y> <z>` | the player's worker to that point (`AtelSetPos3d(w, x, y, z, 1)`, `0x00870b20`, the worker `AtelGetBasicWork(ctrl 0 +0xa)`), control taken as for a warp |
//! | `cheat req <worker> <entry> [level]` | queues a request for that worker's entry in the current map's script, as its `req` opcode does: `AtelRegistSignal(0xffff, worker, 0, level, entry)` (`0x0086e990`, level 1 when left out), ctrl work 0 current; refused in battle |
//! | `cheat worker <n>` | a readout of that worker of the current map's script (`AtelGetBasicWork`, ctrl work 0 current): its type, flags `+0x34`/`+0x36`, level, entry and request queue |
//! | `cheat var <worker> <var> [index] [value]` | reads (with `value`, stores) element `index` of that worker's script variable, resolved as `AtelGetRealVarAdrs` does (descriptor storage, type, offset; the index clamped to the length) |
//! | `cheat give items\|gil\|members\|aeons\|abilities\|stats` | the developers' own fills: `MsDebugFullItem` (every item, 99), `MsDebugFullGill`, `MsDebugFullMember`, `MsDebugFullSummon`, `MsDebugFullCommand` (the PC booster's all abilities), `0x00784b00` (every record 99999 HP, 9999 MP) |
//! | `cheat gil <n>` | `MsSetGIL(n)` (`0x00785c20`) |
//! | `cheat apx100 on\|off`, `cheat gilx100 on\|off` | the battle's debug bytes `g_BtlDebugApX100` / `g_BtlDebugGilX100`: a monster's AP or gil times 100 |
//! | `cheat status` | the map, the battle phase, the cheats' words and the battlers' HP |
//!
//! [`Cheat::parse`] is pure and tested; [`run`] is the impure edge, called
//! on the main thread at a frame boundary.

use ffx_bridge::Mem;

/// `g_SaveData`: `+0` the map, `+0xc` the entrance.
const SAVE_DATA: u32 = 0x0112_ca90;
/// The party records in `g_SaveData` (`0x94` bytes each, 18 of them):
/// `+0x1c` HP, `+0x24` max HP, `+0x2c` bit 0 joined.
const SAVE_PLY: u32 = SAVE_DATA + 0x55cc;
const PLY_SIZE: u32 = 0x94;
const PLY_COUNT: u32 = 18;
/// `g_BtlStatus` (`i8`): not 0 while a battle runs or ends.
const BTL_STATUS: u32 = 0x0112_a8e0;
/// `g_EncountMode`.
const ENCOUNT_MODE: u32 = 0x00c4_21d8;
/// `g_BtlCheatPowerup`.
const CHEAT_POWERUP: u32 = 0x012f_b7cc;
/// The actors' table (`MsGetChr`): a pointer, `0xf90` bytes each, `0x1f`.
const CHR_TOP: u32 = 0x0113_34d4;
const ACTOR_SIZE: u32 = 0xf90;
const ACTOR_COUNT: u8 = 0x1f;
/// `0x14..0x1c` are the monsters (`ffx_battle::actor::FIRST_MONSTER`).
const FIRST_MONSTER: u8 = 0x14;
const MONSTERS: u8 = 8;
/// Actor fields: HP, max HP, in the battle, KO'd.
const A_HP: u32 = 0x5d0;
const A_MAX_HP: u32 = 0x594;
const A_IN_BATTLE: u32 = 0xdc8;
const A_DEAD: u32 = 0xdcc;
/// `g_SaveData_PlayerPos`: the player's position, copied every update.
const PLAYER_POS: u32 = 0x00cc_b9a8;
/// `g_ScriptContext` and ctrl work 0 (`+0xa` the player's worker).
const SCRIPT_CONTEXT: u32 = 0x0132_6b28;
const CTRL_WORK0: u32 = 0x0132_5ba0;
const ATEL_GET_BASIC_WORK: u32 = 0x0086_a830;
const ATEL_SET_POS_3D: u32 = 0x0087_0b20;
/// `AtelRegistSignal(from, to, kind, level, entry)`: queues a request on worker
/// `to` of the current ctrl work (the event script's `req` opcodes).
const ATEL_REGIST_SIGNAL: u32 = 0x0086_e990;
/// The developers' fills (cdecl, no arguments).
const DEBUG_FULL_ITEM: u32 = 0x0078_49d0;
const DEBUG_FULL_GILL: u32 = 0x0078_49c0;
const DEBUG_FULL_MEMBER: u32 = 0x0078_4ac0;
const DEBUG_FULL_SUMMON: u32 = 0x0078_4b60;
const DEBUG_FULL_COMMAND: u32 = 0x0078_48b0;
const DEBUG_FULL_STATS: u32 = 0x0078_4b00;
/// `MsSetGIL(n)`.
const MS_SET_GIL: u32 = 0x0078_5c20;
/// `g_SaveGil`.
const SAVE_GIL: u32 = SAVE_DATA + 0x3d48;
/// `g_BtlDebugApX100`, `g_BtlDebugGilX100` (`u8`).
const DEBUG_AP_X100: u32 = 0x0112_a912;
const DEBUG_GIL_X100: u32 = 0x0112_a913;
/// `MsDamageCheckDeath(i, j, no_reward, flags)`.
const DAMAGE_CHECK_DEATH: u32 = 0x0078_c740;
/// `TITLE_MAP`: the title screen's map number in `g_SaveData`.
const TITLE_MAP: u16 = 0x17;
/// `AtelSetEventJump2` (`Native_MapChange`'s map jump).
const MAP_CHANGE: u32 = 0x0086_ff40;
/// `g_BtlFieldIndex`; the group and formation follow at `+2`, `+3`.
const BTL_FIELD_INDEX: u32 = 0x0112_c256;
/// `ResetEncountExe`.
const RESET_ENCOUNT_EXE: u32 = 0x0078_0ff0;
/// `g_BtlExe`: a battle asked for.
const BTL_EXE: u32 = 0x0112_a8e2;

/// Whose HP a cheat changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Enemies,
    Party,
    /// One actor by its index in the actors' table.
    One(u8),
}

impl Side {
    fn parse(word: &str) -> Result<Self, String> {
        match word {
            "enemies" | "enemy" | "monsters" => Ok(Self::Enemies),
            "party" | "allies" => Ok(Self::Party),
            w => parse_num(w)
                .ok()
                .and_then(|n| u8::try_from(n).ok())
                .filter(|&n| n < ACTOR_COUNT)
                .map(Self::One)
                .ok_or_else(|| format!("{w}: enemies, party or an actor 0..{ACTOR_COUNT}")),
        }
    }

    fn holds(self, i: u8) -> bool {
        match self {
            Self::Enemies => i.wrapping_sub(FIRST_MONSTER) < MONSTERS,
            Self::Party => i < FIRST_MONSTER,
            Self::One(n) => n == i,
        }
    }
}

/// An HP value: a number, or the actor's maximum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hp {
    Full,
    Value(u32),
}

/// What `cheat give` fills, and the developers' function that does it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Give {
    Items,
    Gil,
    Members,
    Aeons,
    Abilities,
    Stats,
}

impl Give {
    fn parse(w: &str) -> Result<Self, String> {
        Ok(match w {
            "items" => Self::Items,
            "gil" => Self::Gil,
            "members" | "party" => Self::Members,
            "aeons" | "summons" => Self::Aeons,
            "abilities" | "commands" => Self::Abilities,
            "stats" => Self::Stats,
            w => {
                return Err(format!(
                    "give {w}: items, gil, members, aeons, abilities or stats"
                ));
            }
        })
    }

    fn address(self) -> u32 {
        match self {
            Self::Items => DEBUG_FULL_ITEM,
            Self::Gil => DEBUG_FULL_GILL,
            Self::Members => DEBUG_FULL_MEMBER,
            Self::Aeons => DEBUG_FULL_SUMMON,
            Self::Abilities => DEBUG_FULL_COMMAND,
            Self::Stats => DEBUG_FULL_STATS,
        }
    }
}

/// One parsed `cheat` command.
#[derive(Clone, Debug, PartialEq)]
pub enum Cheat {
    Warp {
        map: u16,
        entrance: u8,
    },
    Battle {
        field: u16,
        group: u8,
        formation: u8,
    },
    Encounters(u32),
    God(bool),
    Kill(Side),
    OneHit,
    SetHp(Side, Hp),
    Pos([f32; 3]),
    /// A request for `entry` of `worker` at `level` (the script's `req`).
    Req {
        worker: u16,
        entry: u16,
        level: u8,
    },
    /// A readout of one worker of the current map's script: flags, level,
    /// the request queue.
    Worker(u16),
    /// A script variable of a worker of the current map: `var` of its
    /// descriptor table, element `index`; with `value`, stored.
    Var {
        worker: u16,
        var: u16,
        index: u16,
        value: Option<u32>,
    },
    Give(Give),
    Gil(u32),
    ApX100(bool),
    GilX100(bool),
    Status,
}

fn parse_num(w: &str) -> Result<u32, String> {
    let r = w
        .strip_prefix("0x")
        .map_or_else(|| w.parse::<u32>(), |h| u32::from_str_radix(h, 16));
    r.map_err(|e| format!("{w}: {e}"))
}

fn narrow<T: TryFrom<u32>>(w: &str) -> Result<T, String> {
    T::try_from(parse_num(w)?).map_err(|_| format!("{w}: out of range"))
}

fn on_off(w: Option<&&str>) -> Result<bool, String> {
    match w.copied() {
        Some("on" | "1") | None => Ok(true),
        Some("off" | "0") => Ok(false),
        Some(w) => Err(format!("{w}: on or off")),
    }
}

impl Cheat {
    /// Parses the words after `cheat`.
    ///
    /// # Errors
    /// An unknown cheat or a bad argument, with what was expected.
    pub fn parse(words: &[&str]) -> Result<Self, String> {
        let arg = |i: usize| {
            words
                .get(i)
                .copied()
                .ok_or_else(|| format!("cheat {}: argument {i} missing", words.join(" ")))
        };
        match words.first().copied() {
            Some("warp") => Ok(Self::Warp {
                map: narrow(arg(1)?)?,
                entrance: words.get(2).map_or(Ok(0), |w| narrow(w))?,
            }),
            Some("battle") => Ok(Self::Battle {
                field: narrow(arg(1)?)?,
                group: narrow(arg(2)?)?,
                formation: narrow(arg(3)?)?,
            }),
            Some("encounters") => match arg(1)? {
                "off" | "0" => Ok(Self::Encounters(0)),
                "on" | "1" => Ok(Self::Encounters(1)),
                "x10" | "2" => Ok(Self::Encounters(2)),
                w => Err(format!("{w}: off, on or x10")),
            },
            Some("god") => on_off(words.get(1)).map(Self::God),
            Some("kill") => Side::parse(words.get(1).copied().unwrap_or("enemies")).map(Self::Kill),
            Some("onehit") => Ok(Self::OneHit),
            Some("hp") => {
                let side = Side::parse(arg(1)?)?;
                let hp = match arg(2)? {
                    "full" | "max" => Hp::Full,
                    w => Hp::Value(parse_num(w)?),
                };
                Ok(Self::SetHp(side, hp))
            }
            Some("pos") => {
                let f = |i: usize| -> Result<f32, String> {
                    let w = arg(i)?;
                    w.parse::<f32>().map_err(|e| format!("{w}: {e}"))
                };
                Ok(Self::Pos([f(1)?, f(2)?, f(3)?]))
            }
            Some("req") => {
                let n = |i: usize, max: u32| -> Result<u32, String> {
                    let v = parse_num(arg(i)?)?;
                    if v > max {
                        return Err(format!("req: {v} out of range (at most {max})"));
                    }
                    Ok(v)
                };
                let level = if words.len() > 3 { n(3, 7)? } else { 1 };
                Ok(Self::Req {
                    worker: u16::try_from(n(1, 0xfffe)?).map_err(|e| e.to_string())?,
                    entry: u16::try_from(n(2, 0xffff)?).map_err(|e| e.to_string())?,
                    level: u8::try_from(level).map_err(|e| e.to_string())?,
                })
            }
            Some("var") => {
                let n = |i: usize| narrow::<u16>(arg(i)?);
                Ok(Self::Var {
                    worker: n(1)?,
                    var: n(2)?,
                    index: if words.len() > 3 { n(3)? } else { 0 },
                    value: words.get(4).map(|w| parse_num(w)).transpose()?,
                })
            }
            Some("worker") => {
                let v = parse_num(arg(1)?)?;
                u16::try_from(v)
                    .ok()
                    .filter(|&w| w != 0xffff)
                    .map(Self::Worker)
                    .ok_or_else(|| format!("worker: {v} out of range"))
            }
            Some("give") => Give::parse(arg(1)?).map(Self::Give),
            Some("gil") => Ok(Self::Gil(parse_num(arg(1)?)?)),
            Some("apx100") => on_off(words.get(1)).map(Self::ApX100),
            Some("gilx100") => on_off(words.get(1)).map(Self::GilX100),
            Some("status") | None => Ok(Self::Status),
            Some(w) => Err(format!(
                "cheat {w}: warp, pos, req, worker, var, battle, encounters, god, kill, onehit, hp, give, gil, apx100, gilx100 or status"
            )),
        }
    }
}

/// What a cheat needs from the side it runs in: `ffx-rust`'s emulated
/// game or the hooked `FFX.exe`. Addresses given to it are `symbols/ffx.sym`'s;
/// the side rebases them.
pub trait Game {
    /// The game's memory.
    type M<'a>: Mem
    where
        Self: 'a;
    /// The game's memory, now.
    fn mem(&self) -> Self::M<'_>;
    /// A `__cdecl` call into the game at a symbol's address.
    ///
    /// # Errors
    /// When the call fails (the emulator stops).
    fn call(&mut self, sym: u32, args: &[u32]) -> Result<u32, String>;
    /// Leaves the title screen for a field before a map jump.
    ///
    /// # Errors
    /// When this side cannot.
    fn leave_title(&mut self) -> Result<(), String>;
}

fn rd<G: Game + ?Sized, T: ffx_bridge::Value>(g: &G, sym: u32) -> T {
    let m = g.mem();
    m.read(m.rebase(sym))
}

fn wr<G: Game + ?Sized, T: ffx_bridge::Value>(g: &G, sym: u32, v: T) {
    let mut m = g.mem();
    let at = m.rebase(sym);
    m.write(at, v);
}

/// An actor's (or any real, already rebased) address.
fn rd_at<G: Game + ?Sized, T: ffx_bridge::Value>(g: &G, at: u32) -> T {
    g.mem().read(at)
}

fn wr_at<G: Game + ?Sized, T: ffx_bridge::Value>(g: &G, at: u32, v: T) {
    g.mem().write(at, v);
}

/// Worker `id` of the current map's script (`AtelGetBasicWork` with ctrl
/// work 0 current), refused past the map's workers.
fn script_worker<G: Game + ?Sized>(g: &mut G, id: u16) -> Result<u32, String> {
    let total: u16 = rd(g, CTRL_WORK0 + 0x10);
    if id >= total {
        return Err(format!("worker {id} past the map's {total} workers"));
    }
    let old: u32 = rd(g, SCRIPT_CONTEXT);
    let ctrl = g.mem().rebase(CTRL_WORK0);
    wr(g, SCRIPT_CONTEXT, ctrl);
    let w = g.call(ATEL_GET_BASIC_WORK, &[u32::from(id)]);
    wr(g, SCRIPT_CONTEXT, old);
    w
}

/// Where variable `var` of worker `w` keeps element `index`, as
/// `AtelGetRealVarAdrs` and `AtelGetValueAdrs` resolve it
/// (docs/formats/script.md, "Variables"): the descriptor at block +
/// header `+0x14`, storage in bits 25-27, type in 28-31, offset in 0-23;
/// the index clamped to the length. Gives (address, type, length).
fn var_address<G: Game + ?Sized>(
    g: &G,
    w: u32,
    var: u16,
    index: u16,
) -> Result<(u32, u32, u16), String> {
    let hdr: u32 = rd_at(g, w);
    let block: u32 = rd_at(g, w + 4);
    if hdr == 0 || block == 0 {
        return Err("var: the worker has no script".into());
    }
    let table = block.wrapping_add(rd_at::<_, u32>(g, hdr + 0x14));
    let d = table + u32::from(var) * 8;
    let word: u32 = rd_at(g, d);
    let len: u16 = rd_at(g, d + 4);
    let ty = word >> 28;
    let base = match (word >> 25) & 7 {
        0 => rd_at::<_, u32>(g, g.mem().rebase(CTRL_WORK0) + 0x2c),
        1 => rd_at::<_, u32>(g, g.mem().rebase(CTRL_WORK0) + 0x30),
        k @ 2..=4 => block.wrapping_add(rd_at::<_, u32>(g, hdr + 0x28 + (k - 2) * 4)),
        5 => w + 0x48,
        6 => block.wrapping_add(rd_at::<_, u32>(g, block + 0x20)),
        _ => 0,
    };
    if base == 0 || ty > 6 {
        return Err(format!("var: v{var} has no storage (word {word:#010x})"));
    }
    let size = match ty {
        0 | 1 => 1,
        2 | 3 => 2,
        _ => 4,
    };
    let i = u32::from(index.min(len.max(1) - 1));
    Ok((base + (word & 0x00ff_ffff) + i * size, ty, len))
}

fn read_var<G: Game + ?Sized>(g: &G, at: u32, ty: u32) -> u32 {
    match ty {
        0 | 1 => u32::from(rd_at::<_, u8>(g, at)),
        2 | 3 => u32::from(rd_at::<_, u16>(g, at)),
        _ => rd_at(g, at),
    }
}

fn in_battle<G: Game + ?Sized>(g: &G) -> bool {
    rd::<_, u8>(g, BTL_STATUS) != 0
}

/// Refuses while a battle stands: a map load then would leave its script
/// spinning.
///
/// # Errors
/// While `g_BtlStatus` is not 0.
pub fn refuse_in_battle<G: Game + ?Sized>(g: &G) -> Result<(), String> {
    let status: u8 = rd(g, BTL_STATUS);
    if status == 0 {
        Ok(())
    } else {
        Err(format!(
            "a battle stands (g_BtlStatus {status}): finish it first (autobattle, waitstate battle-ended), a load now would leave its script spinning"
        ))
    }
}

/// The actors in the battle (`+0xdc8` set) with their address.
fn battlers<G: Game + ?Sized>(g: &G) -> Vec<(u8, u32)> {
    let top: u32 = rd(g, CHR_TOP);
    if top == 0 || !in_battle(g) {
        return Vec::new();
    }
    (0..ACTOR_COUNT)
        .map(|i| (i, top.wrapping_add(u32::from(i) * ACTOR_SIZE)))
        .filter(|&(_, a)| rd_at::<_, u8>(g, a + A_IN_BATTLE) != 0)
        .collect()
}

fn alive<G: Game + ?Sized>(g: &G, a: u32) -> bool {
    rd_at::<_, u8>(g, a + A_DEAD) == 0 && rd_at::<_, i32>(g, a + A_HP) > 0
}

fn need_battle<G: Game + ?Sized>(g: &G, what: &str) -> Result<Vec<(u8, u32)>, String> {
    let b = battlers(g);
    if b.is_empty() {
        return Err(format!("{what}: no battle runs"));
    }
    Ok(b)
}

/// The map change `Native_MapChange` makes: `AtelSetEventJump2(map,
/// entrance, 1)` (`0x0086ff40`) with ctrl work 0 current and holding the
/// control (`+0` bit 7), from the title through [`Game::leave_title`].
///
/// # Errors
/// Before the first event runs, or when the call fails.
pub fn jump<G: Game + ?Sized>(g: &mut G, map: u16, entrance: u8) -> Result<String, String> {
    if rd::<_, u32>(g, SCRIPT_CONTEXT) == 0 {
        return Err("no event runs yet".into());
    }
    let title = rd::<_, u16>(g, SAVE_DATA) == TITLE_MAP;
    if title {
        g.leave_title()?;
    }
    let old: u32 = rd(g, SCRIPT_CONTEXT);
    let ctrl = g.mem().rebase(CTRL_WORK0);
    wr(g, SCRIPT_CONTEXT, ctrl);
    let flags: u8 = rd(g, CTRL_WORK0);
    wr(g, CTRL_WORK0, flags | 0x80);
    let forced = flags & 0x80 == 0;
    let r = g.call(MAP_CHANGE, &[u32::from(map), u32::from(entrance), 1]);
    wr(g, SCRIPT_CONTEXT, old);
    r?;
    Ok(format!(
        "map jump {map} entrance {entrance}: map words {} {} {} context {old:#x}{}{}",
        rd::<_, u16>(g, SAVE_DATA),
        rd::<_, u16>(g, SAVE_DATA + 2),
        rd::<_, u8>(g, SAVE_DATA + 0xc),
        if title { " (from the title)" } else { "" },
        if forced { " (control taken)" } else { "" }
    ))
}

/// Asks for a battle as the field's encounter does: `g_BtlFieldIndex` and
/// the group and formation after it, `ResetEncountExe(1)`, then
/// `g_BtlExe` 1.
///
/// # Errors
/// When the call fails.
pub fn ask_battle<G: Game + ?Sized>(
    g: &mut G,
    field: u16,
    group: u8,
    formation: u8,
) -> Result<(), String> {
    wr(g, BTL_FIELD_INDEX, field);
    wr(g, BTL_FIELD_INDEX + 2, group);
    wr(g, BTL_FIELD_INDEX + 3, formation);
    g.call(RESET_ENCOUNT_EXE, &[1])?;
    wr(g, BTL_EXE, 1u8);
    Ok(())
}

/// Runs a cheat on the main thread at a frame boundary.
///
/// # Errors
/// When the cheat does not apply now (a warp in battle, a kill outside
/// one), or a call into the game fails.
#[allow(clippy::too_many_lines)] // one arm per cheat
pub fn run<G: Game + ?Sized>(g: &mut G, cheat: &Cheat) -> Result<String, String> {
    match *cheat {
        Cheat::Warp { map, entrance } => {
            refuse_in_battle(g)?;
            jump(g, map, entrance)
        }
        Cheat::Battle {
            field,
            group,
            formation,
        } => {
            refuse_in_battle(g)?;
            ask_battle(g, field, group, formation)?;
            Ok(format!(
                "battle requested: field {field} group {group} formation {formation}"
            ))
        }
        Cheat::Encounters(mode) => {
            let old: u32 = rd(g, ENCOUNT_MODE);
            wr(g, ENCOUNT_MODE, mode);
            Ok(format!("encounters {old} -> {mode}"))
        }
        Cheat::God(on) => {
            wr(g, CHEAT_POWERUP, u32::from(on));
            Ok(format!("god {}", if on { "on" } else { "off" }))
        }
        Cheat::OneHit => {
            let mut n = 0;
            for (i, a) in need_battle(g, "onehit")? {
                if Side::Enemies.holds(i) && alive(g, a) {
                    wr_at(g, a + A_HP, 1u32);
                    n += 1;
                }
            }
            Ok(format!("onehit: {n} monsters at 1 HP"))
        }
        Cheat::Kill(side) => {
            let b = need_battle(g, "kill")?;
            // the hit's author: the first living actor of the other side
            let mut killed = Vec::new();
            for &(i, a) in &b {
                if side.holds(i) && alive(g, a) {
                    let author = b
                        .iter()
                        .find(|&&(j, ja)| {
                            Side::Party.holds(j) != Side::Party.holds(i) && alive(g, ja)
                        })
                        .map_or(0, |&(j, _)| j);
                    wr_at(g, a + A_HP, 0u32);
                    g.call(DAMAGE_CHECK_DEATH, &[u32::from(author), u32::from(i), 0, 0])?;
                    killed.push(i);
                }
            }
            Ok(format!("kill: actors {killed:?}"))
        }
        Cheat::SetHp(side, hp) => {
            if in_battle(g) {
                let mut set = Vec::new();
                for (i, a) in battlers(g) {
                    if side.holds(i) && alive(g, a) {
                        let max: u32 = rd_at(g, a + A_MAX_HP);
                        let v = match hp {
                            Hp::Full => max,
                            Hp::Value(v) => v.clamp(1, max.max(1)),
                        };
                        wr_at(g, a + A_HP, v);
                        set.push((i, v));
                    }
                }
                return Ok(format!("hp (battle): {set:?}"));
            }
            if side != Side::Party {
                return Err("hp: out of battle only the party's records".into());
            }
            let mut set = Vec::new();
            for k in 0..PLY_COUNT {
                let p = SAVE_PLY + PLY_SIZE * k;
                if rd::<_, u8>(g, p + 0x2c) & 1 == 0 {
                    continue;
                }
                let max: u32 = rd(g, p + 0x24);
                let v = match hp {
                    Hp::Full => max,
                    Hp::Value(v) => v.min(max),
                };
                wr(g, p + 0x1c, v);
                set.push((k, v));
            }
            Ok(format!("hp (records): {set:?}"))
        }
        Cheat::Pos(at) => {
            refuse_in_battle(g)?;
            let top: u16 = rd(g, CTRL_WORK0 + 0xa);
            if top == 0xffff {
                return Err("pos: no player worker".into());
            }
            // as a warp: ctrl work 0 current, holding the control
            let old: u32 = rd(g, SCRIPT_CONTEXT);
            let ctrl = g.mem().rebase(CTRL_WORK0);
            wr(g, SCRIPT_CONTEXT, ctrl);
            let called = g
                .call(ATEL_GET_BASIC_WORK, &[u32::from(top)])
                .and_then(|w| {
                    g.call(
                        ATEL_SET_POS_3D,
                        &[w, at[0].to_bits(), at[1].to_bits(), at[2].to_bits(), 1],
                    )
                    .map(|_| w)
                });
            wr(g, SCRIPT_CONTEXT, old);
            let w = called?;
            Ok(format!("pos: worker {top} ({w:#x}) to {at:?}"))
        }
        Cheat::Var {
            worker,
            var,
            index,
            value,
        } => {
            refuse_in_battle(g)?;
            let w = script_worker(g, worker)?;
            let (at, ty, len) = var_address(g, w, var, index)?;
            let old = read_var(g, at, ty);
            if let Some(v) = value {
                match ty {
                    0 | 1 => wr_at(g, at, v.to_le_bytes()[0]),
                    2 | 3 => wr_at(
                        g,
                        at,
                        u16::from_le_bytes([v.to_le_bytes()[0], v.to_le_bytes()[1]]),
                    ),
                    _ => wr_at(g, at, v),
                }
            }
            let now = read_var(g, at, ty);
            Ok(format!(
                "var: worker {worker} v{var}[{index}] (type {ty}, length {len}, {at:#x}) {old:#x} -> {now:#x}"
            ))
        }
        Cheat::Worker(id) => {
            refuse_in_battle(g)?;
            let w = script_worker(g, id)?;
            let hdr: u32 = rd_at(g, w);
            let kind: u8 = if hdr == 0 { 0xff } else { rd_at(g, hdr) };
            let flags: u16 = rd_at(g, w + 0x34);
            let flags2: u16 = rd_at(g, w + 0x36);
            let lvl: u8 = rd_at(g, w + 0x32);
            let entry: u16 = rd_at(g, w + 0x2c);
            let mut queue = Vec::new();
            let mut n: u32 = rd_at(g, w + 0x80);
            while n != 0 && queue.len() < 16 {
                let from: u16 = rd_at(g, n + 0x0a);
                let st: u8 = rd_at(g, n + 0x0e);
                let sk: u8 = rd_at(g, n + 0x0f);
                queue.push(format!(
                    "from {from:#x} level {} state {} kind {sk}",
                    st & 0xf,
                    (st >> 4) & 7
                ));
                n = rd_at(g, n);
            }
            Ok(format!(
                "worker {id} ({w:#x}) type {kind} flags {flags:#06x} flags2 {flags2:#06x} level {lvl} entry {entry} queue {queue:?}"
            ))
        }
        Cheat::Req {
            worker,
            entry,
            level,
        } => {
            refuse_in_battle(g)?;
            let old: u32 = rd(g, SCRIPT_CONTEXT);
            let ctrl = g.mem().rebase(CTRL_WORK0);
            wr(g, SCRIPT_CONTEXT, ctrl);
            let r = g.call(
                ATEL_REGIST_SIGNAL,
                &[
                    0xffff,
                    u32::from(worker),
                    0,
                    u32::from(level),
                    u32::from(entry),
                ],
            );
            wr(g, SCRIPT_CONTEXT, old);
            match r? {
                0 => Err(format!(
                    "req: worker {worker} entry {entry} not queued (no free request node)"
                )),
                _ => Ok(format!(
                    "req: worker {worker} entry {entry} level {level} queued"
                )),
            }
        }
        Cheat::Give(k) => {
            g.call(k.address(), &[])?;
            Ok(format!("give {k:?}: gil now {}", rd::<_, u32>(g, SAVE_GIL)))
        }
        Cheat::Gil(n) => {
            g.call(MS_SET_GIL, &[n])?;
            Ok(format!("gil {}", rd::<_, u32>(g, SAVE_GIL)))
        }
        Cheat::ApX100(on) => {
            wr(g, DEBUG_AP_X100, u8::from(on));
            Ok(format!("apx100 {on}"))
        }
        Cheat::GilX100(on) => {
            wr(g, DEBUG_GIL_X100, u8::from(on));
            Ok(format!("gilx100 {on}"))
        }
        Cheat::Status => {
            let hps: Vec<(u8, i32)> = battlers(g)
                .into_iter()
                .map(|(i, a)| (i, rd_at::<_, i32>(g, a + A_HP)))
                .collect();
            Ok(format!(
                "map {} entrance {} pos ({:.1}, {:.1}, {:.1}) gil {} battle {} encounters {} god {} battlers {hps:?}",
                rd::<_, u16>(g, SAVE_DATA),
                rd::<_, u8>(g, SAVE_DATA + 0xc),
                rd::<_, f32>(g, PLAYER_POS),
                rd::<_, f32>(g, PLAYER_POS + 4),
                rd::<_, f32>(g, PLAYER_POS + 8),
                rd::<_, u32>(g, SAVE_GIL),
                rd::<_, i8>(g, BTL_STATUS),
                rd::<_, u32>(g, ENCOUNT_MODE),
                rd::<_, u32>(g, CHEAT_POWERUP),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Cheat, String> {
        Cheat::parse(&s.split_whitespace().collect::<Vec<_>>())
    }

    #[test]
    fn parses_every_cheat() {
        assert_eq!(
            p("warp 290 4"),
            Ok(Cheat::Warp {
                map: 290,
                entrance: 4
            })
        );
        assert_eq!(
            p("warp 0x17"),
            Ok(Cheat::Warp {
                map: 0x17,
                entrance: 0
            })
        );
        assert_eq!(
            p("battle 3 0 1"),
            Ok(Cheat::Battle {
                field: 3,
                group: 0,
                formation: 1
            })
        );
        assert_eq!(p("encounters off"), Ok(Cheat::Encounters(0)));
        assert_eq!(p("encounters x10"), Ok(Cheat::Encounters(2)));
        assert_eq!(p("god"), Ok(Cheat::God(true)));
        assert_eq!(p("god off"), Ok(Cheat::God(false)));
        assert_eq!(p("kill"), Ok(Cheat::Kill(Side::Enemies)));
        assert_eq!(p("kill party"), Ok(Cheat::Kill(Side::Party)));
        assert_eq!(p("kill 0x14"), Ok(Cheat::Kill(Side::One(0x14))));
        assert_eq!(p("onehit"), Ok(Cheat::OneHit));
        assert_eq!(p("hp party full"), Ok(Cheat::SetHp(Side::Party, Hp::Full)));
        assert_eq!(
            p("hp enemies 1"),
            Ok(Cheat::SetHp(Side::Enemies, Hp::Value(1)))
        );
        assert_eq!(p("status"), Ok(Cheat::Status));
        assert_eq!(p("worker 70"), Ok(Cheat::Worker(70)));
        assert_eq!(
            p("var 70 8 1"),
            Ok(Cheat::Var {
                worker: 70,
                var: 8,
                index: 1,
                value: None
            })
        );
        assert_eq!(
            p("var 70 8 1 0x3"),
            Ok(Cheat::Var {
                worker: 70,
                var: 8,
                index: 1,
                value: Some(3)
            })
        );
        assert!(p("var 70").is_err());
        assert!(p("worker 0xffff").is_err());
        assert!(p("worker").is_err());
        assert_eq!(
            p("pos 493.2 -31.6 333.9"),
            Ok(Cheat::Pos([493.2, -31.6, 333.9]))
        );
        assert_eq!(
            p("req 41 16"),
            Ok(Cheat::Req {
                worker: 41,
                entry: 16,
                level: 1
            })
        );
        assert_eq!(
            p("req 70 2 3"),
            Ok(Cheat::Req {
                worker: 70,
                entry: 2,
                level: 3
            })
        );
        assert!(p("req 70 2 9").is_err());
        assert!(p("req 70").is_err());
        assert_eq!(p("give items"), Ok(Cheat::Give(Give::Items)));
        assert_eq!(p("give summons"), Ok(Cheat::Give(Give::Aeons)));
        assert_eq!(p("gil 0x100"), Ok(Cheat::Gil(256)));
        assert_eq!(p("apx100"), Ok(Cheat::ApX100(true)));
        assert_eq!(p("gilx100 off"), Ok(Cheat::GilX100(false)));
        assert_eq!(p(""), Ok(Cheat::Status));
    }

    #[test]
    fn refuses_bad_words() {
        assert!(p("warp").is_err());
        assert!(p("warp 70000").is_err());
        assert!(p("encounters sometimes").is_err());
        assert!(p("kill 0x1f").is_err());
        assert!(p("hp party").is_err());
        assert!(p("fly").is_err());
        assert!(p("pos 1 2").is_err());
        assert!(p("give love").is_err());
    }

    #[test]
    fn sides_split_the_table_as_the_game_does() {
        assert!(Side::Party.holds(0) && Side::Party.holds(0x13));
        assert!(!Side::Party.holds(0x14));
        assert!(Side::Enemies.holds(0x14) && Side::Enemies.holds(0x1b));
        assert!(!Side::Enemies.holds(0x1c) && !Side::Enemies.holds(0x13));
        assert!(Side::One(5).holds(5) && !Side::One(5).holds(6));
    }
}
