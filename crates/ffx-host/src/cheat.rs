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
//! | `cheat warp <map> [entrance]` | the map change `Native_MapChange` makes (`AtelSetEventJump2`, [`crate::devsave::jump`]); refused in battle |
//! | `cheat battle <field> <group> <formation>` | requests that battle now (`requests::ask_battle`, the replay's `battle`) |
//! | `cheat encounters off\|on\|x10` | `g_EncountMode` (`0x00c421d8`): 0 no random battles, 1 normal, 2 ten times the steps |
//! | `cheat god on\|off` | the PC booster `g_BtlCheatPowerup` (`0x012fb7cc`): party HP, MP and overdrive full at each turn |
//! | `cheat kill enemies\|party\|<actor>` | in battle: HP 0, then the game's `MsDamageCheckDeath(i, j, 0, 0)` (`0x0078c740`): the KO, kill counts, drops and the battle's end as for a hit |
//! | `cheat onehit` | in battle: every monster's HP to 1 |
//! | `cheat hp enemies\|party\|<actor> <n\|full>` | in battle the actors' HP; out of battle (`party` only) the party records' HP in `g_SaveData` |
//! | `cheat pos <x> <y> <z>` | the player's worker to that point (`AtelSetPos3d(w, x, y, z, 1)`, `0x00870b20`, the worker `AtelGetBasicWork(ctrl 0 +0xa)`), control taken as for a warp |
//! | `cheat give items\|gil\|members\|aeons\|abilities\|stats` | the developers' own fills: `MsDebugFullItem` (every item, 99), `MsDebugFullGill`, `MsDebugFullMember`, `MsDebugFullSummon`, `MsDebugFullCommand` (the PC booster's all abilities), `0x00784b00` (every record 99999 HP, 9999 MP) |
//! | `cheat gil <n>` | `MsSetGIL(n)` (`0x00785c20`) |
//! | `cheat apx100 on\|off`, `cheat gilx100 on\|off` | the battle's debug bytes `g_BtlDebugApX100` / `g_BtlDebugGilX100`: a monster's AP or gil times 100 |
//! | `cheat status` | the map, the battle phase, the cheats' words and the battlers' HP |
//!
//! [`Cheat::parse`] is pure and tested; [`run`] is the impure edge, called
//! on the main thread at a frame boundary.

use ffx_bridge::Mem;

use crate::exec::Exec;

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
            Some("give") => Give::parse(arg(1)?).map(Self::Give),
            Some("gil") => Ok(Self::Gil(parse_num(arg(1)?)?)),
            Some("apx100") => on_off(words.get(1)).map(Self::ApX100),
            Some("gilx100") => on_off(words.get(1)).map(Self::GilX100),
            Some("status") | None => Ok(Self::Status),
            Some(w) => Err(format!(
                "cheat {w}: warp, pos, battle, encounters, god, kill, onehit, hp, give, gil, apx100, gilx100 or status"
            )),
        }
    }
}

fn in_battle(e: &Exec) -> bool {
    e.mem().read::<u8>(BTL_STATUS) != 0
}

/// The actors in the battle (`+0xdc8` set) with their address.
fn battlers(e: &Exec) -> Vec<(u8, u32)> {
    let top: u32 = e.mem().read(CHR_TOP);
    if top == 0 || !in_battle(e) {
        return Vec::new();
    }
    (0..ACTOR_COUNT)
        .map(|i| (i, top.wrapping_add(u32::from(i) * ACTOR_SIZE)))
        .filter(|&(_, a)| e.mem().read::<u8>(a + A_IN_BATTLE) != 0)
        .collect()
}

fn alive(e: &Exec, a: u32) -> bool {
    e.mem().read::<u8>(a + A_DEAD) == 0 && e.mem().read::<i32>(a + A_HP) > 0
}

fn need_battle(e: &Exec, what: &str) -> Result<Vec<(u8, u32)>, String> {
    let b = battlers(e);
    if b.is_empty() {
        return Err(format!("{what}: no battle runs"));
    }
    Ok(b)
}

/// Runs a cheat on the main thread at a frame boundary.
///
/// # Errors
/// When the cheat does not apply now (a warp in battle, a kill outside
/// one), or a call into the game fails.
#[allow(clippy::too_many_lines)] // one arm per cheat
pub fn run(e: &mut Exec, cheat: &Cheat) -> Result<String, String> {
    match *cheat {
        Cheat::Warp { map, entrance } => {
            crate::harness::refuse_in_battle(e)?;
            crate::devsave::jump(e, map, entrance)
        }
        Cheat::Battle {
            field,
            group,
            formation,
        } => {
            crate::harness::refuse_in_battle(e)?;
            crate::requests::ask_battle(e, field, group, formation)
                .map_err(|err| err.to_string())?;
            Ok(format!(
                "battle requested: field {field} group {group} formation {formation}"
            ))
        }
        Cheat::Encounters(mode) => {
            let old: u32 = e.mem().read(ENCOUNT_MODE);
            e.mem().write(ENCOUNT_MODE, mode);
            Ok(format!("encounters {old} -> {mode}"))
        }
        Cheat::God(on) => {
            e.mem().write(CHEAT_POWERUP, u32::from(on));
            Ok(format!("god {}", if on { "on" } else { "off" }))
        }
        Cheat::OneHit => {
            let mut n = 0;
            for (i, a) in need_battle(e, "onehit")? {
                if Side::Enemies.holds(i) && alive(e, a) {
                    e.mem().write(a + A_HP, 1u32);
                    n += 1;
                }
            }
            Ok(format!("onehit: {n} monsters at 1 HP"))
        }
        Cheat::Kill(side) => {
            let b = need_battle(e, "kill")?;
            // the hit's author: the first living actor of the other side
            let mut killed = Vec::new();
            for &(i, a) in &b {
                if side.holds(i) && alive(e, a) {
                    let author = b
                        .iter()
                        .find(|&&(j, ja)| {
                            Side::Party.holds(j) != Side::Party.holds(i) && alive(e, ja)
                        })
                        .map_or(0, |&(j, _)| j);
                    e.mem().write(a + A_HP, 0u32);
                    e.call_cdecl(DAMAGE_CHECK_DEATH, &[u32::from(author), u32::from(i), 0, 0])
                        .map_err(|err| err.to_string())?;
                    killed.push(i);
                }
            }
            Ok(format!("kill: actors {killed:?}"))
        }
        Cheat::SetHp(side, hp) => {
            if in_battle(e) {
                let mut set = Vec::new();
                for (i, a) in battlers(e) {
                    if side.holds(i) && alive(e, a) {
                        let max: u32 = e.mem().read(a + A_MAX_HP);
                        let v = match hp {
                            Hp::Full => max,
                            Hp::Value(v) => v.clamp(1, max.max(1)),
                        };
                        e.mem().write(a + A_HP, v);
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
                if e.mem().read::<u8>(p + 0x2c) & 1 == 0 {
                    continue;
                }
                let max: u32 = e.mem().read(p + 0x24);
                let v = match hp {
                    Hp::Full => max,
                    Hp::Value(v) => v.min(max),
                };
                e.mem().write(p + 0x1c, v);
                set.push((k, v));
            }
            Ok(format!("hp (records): {set:?}"))
        }
        Cheat::Pos(at) => {
            crate::harness::refuse_in_battle(e)?;
            let top: u16 = e.mem().read(CTRL_WORK0 + 0xa);
            if top == 0xffff {
                return Err("pos: no player worker".into());
            }
            // as a warp: ctrl work 0 current, holding the control
            let old: u32 = e.mem().read(SCRIPT_CONTEXT);
            e.mem().write(SCRIPT_CONTEXT, CTRL_WORK0);
            let called = e
                .call_cdecl(ATEL_GET_BASIC_WORK, &[u32::from(top)])
                .and_then(|w| {
                    e.call_cdecl(
                        ATEL_SET_POS_3D,
                        &[w, at[0].to_bits(), at[1].to_bits(), at[2].to_bits(), 1],
                    )
                    .map(|_| w)
                });
            e.mem().write(SCRIPT_CONTEXT, old);
            let w = called.map_err(|err| err.to_string())?;
            Ok(format!("pos: worker {top} ({w:#x}) to {at:?}"))
        }
        Cheat::Give(g) => {
            e.call_cdecl(g.address(), &[])
                .map_err(|err| err.to_string())?;
            Ok(format!(
                "give {g:?}: gil now {}",
                e.mem().read::<u32>(SAVE_GIL)
            ))
        }
        Cheat::Gil(n) => {
            e.call_cdecl(MS_SET_GIL, &[n])
                .map_err(|err| err.to_string())?;
            Ok(format!("gil {}", e.mem().read::<u32>(SAVE_GIL)))
        }
        Cheat::ApX100(on) => {
            e.mem().write(DEBUG_AP_X100, u8::from(on));
            Ok(format!("apx100 {on}"))
        }
        Cheat::GilX100(on) => {
            e.mem().write(DEBUG_GIL_X100, u8::from(on));
            Ok(format!("gilx100 {on}"))
        }
        Cheat::Status => {
            let mem = e.mem();
            let hps: Vec<(u8, i32)> = battlers(e)
                .into_iter()
                .map(|(i, a)| (i, mem.read::<i32>(a + A_HP)))
                .collect();
            Ok(format!(
                "map {} entrance {} pos ({:.1}, {:.1}, {:.1}) gil {} battle {} encounters {} god {} battlers {hps:?}",
                mem.read::<u16>(SAVE_DATA),
                mem.read::<u8>(SAVE_DATA + 0xc),
                mem.read::<f32>(PLAYER_POS),
                mem.read::<f32>(PLAYER_POS + 4),
                mem.read::<f32>(PLAYER_POS + 8),
                mem.read::<u32>(SAVE_GIL),
                mem.read::<i8>(BTL_STATUS),
                mem.read::<u32>(ENCOUNT_MODE),
                mem.read::<u32>(CHEAT_POWERUP),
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
        assert_eq!(
            p("pos 493.2 -31.6 333.9"),
            Ok(Cheat::Pos([493.2, -31.6, 333.9]))
        );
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
