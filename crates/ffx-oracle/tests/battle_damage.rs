//! The damage code (`ffx_battle::damage`: the `DmgCalc_*` steps, the
//! formulas, hits, criticals, elements, counters) against the original, as
//! in `battle.rs`: two oracles, the original in one and the Rust in the
//! other, on synthetic actors and commands and on the snapshots' actors and
//! kernel commands; results and every written byte must agree.

// a and b are the two oracles throughout; the checks are long lists
#![allow(clippy::many_single_char_names, clippy::too_many_lines)]

mod battle_common;

use battle_common::world::*;
use battle_common::*;
use ffx_battle::damage::bridge as d;
use ffx_oracle::{Conv, Oracle};

fn check(a: &mut Oracle, b: &mut Oracle, rng: &mut Xorshift, synthetic: bool) {
    let w = world(a, b, rng, synthetic);
    for o in [&mut *a, &mut *b] {
        let at = o.rebase(ACHIEVEMENT);
        o.stub_return(at, 0).unwrap();
    }
    for round in 0..2000 {
        w.shuffle(a, b, rng, round);
        let (i, j) = (rng.below(ACTORS), rng.below(ACTORS));
        let (user, target) = (w.actor(i), w.actor(j));
        let cmd = w.command(a, b, rng);
        let (info, out) = (w.info, w.out);
        let chr = if rng.below(6) == 0 {
            rng.below(0x100)
        } else {
            i
        };
        let dmg = damage(rng);
        twin("MsGetRamChrSummon", a, b, 0x0079_af60, &[chr], ALL, |m| {
            d::ms_get_ram_chr_summon(m, chr)
        });
        let kind = rng.range(-1, 4).cast_unsigned();
        twin("MsGetRndChr", a, b, 0x0078_d210, &[chr, kind], ALL, |m| {
            d::ms_get_rnd_chr(m, chr, kind.cast_signed())
        });
        // the formulas
        let formula = rng.range(-1, 0x19).cast_unsigned();
        let power = match rng.below(3) {
            0 => rng.word(),
            _ => rng.below(0x40),
        };
        let status = rng.next();
        let stat = [0, 1, 2, 4, 3][rng.below(5) as usize];
        // formulas 0x11-0x13 divide by the user's max HP or MP (a fault on 0)
        for at in [0x594, 0x598] {
            if u32::from_le_bytes(a.read(user + at, 4).unwrap().try_into().unwrap()) == 0 {
                poke(a, b, user + at, &1u32.to_le_bytes());
            }
        }
        let vary = rng.below(2);
        let outs = [[0, 0], [out, out + 4], [0, out + 8]][rng.below(3) as usize];
        let args = [
            user, target, cmd, formula, power, status, stat, vary, outs[0], outs[1], dmg,
        ];
        twin("MsCalcDamageCommand", a, b, 0x0078_9bf0, &args, ALL, |m| {
            d::ms_calc_damage_command(
                m,
                user,
                target,
                cmd,
                formula.cast_signed(),
                power.cast_signed(),
                status,
                stat.cast_signed(),
                vary.cast_signed(),
                outs[0],
                outs[1],
                dmg.cast_signed(),
            )
            .cast_unsigned()
        });
        if rng.below(4) == 0 {
            twin(
                "MsCalcDamageCommand",
                a,
                b,
                0x0078_9bf0,
                &[
                    user, target, 0, formula, power, status, stat, vary, 0, 0, dmg,
                ],
                ALL,
                |m| {
                    d::ms_calc_damage_command(
                        m,
                        user,
                        target,
                        0,
                        formula.cast_signed(),
                        power.cast_signed(),
                        status,
                        stat.cast_signed(),
                        vary.cast_signed(),
                        0,
                        0,
                        dmg.cast_signed(),
                    )
                    .cast_unsigned()
                },
            );
        }
        twin("MsCalcEscape", a, b, 0x0078_a780, &[chr], ALL, |m| {
            d::ms_calc_escape(m, chr)
        });
        let ids = [rng.below(0x20), rng.below(0x20)];
        twin(
            "DmgCalc_StatBoostAbility",
            a,
            b,
            0x0078_91e0,
            &[ids[0], ids[1], cmd, dmg],
            ALL,
            |m| {
                d::dmg_calc_stat_boost_ability(m, ids[0], ids[1], cmd, dmg.cast_signed())
                    .cast_unsigned()
            },
        );
        twin(
            "DmgCalc_PowerMagicBreak",
            a,
            b,
            0x0078_9290,
            &[user, cmd, dmg],
            ALL,
            |m| d::dmg_calc_power_magic_break(m, user, cmd, dmg.cast_signed()).cast_unsigned(),
        );
        twin(
            "DmgCalc_Crit",
            a,
            b,
            0x0078_9690,
            &[user, target, cmd, out, dmg],
            ALL,
            |m| d::dmg_calc_crit(m, user, target, cmd, out, dmg.cast_signed()).cast_unsigned(),
        );
        twin(
            "DmgCalc_ApplyZombieDrainInteraction",
            a,
            b,
            0x0078_a200,
            &[user, cmd, info, dmg],
            ALL,
            |m| {
                d::dmg_calc_apply_zombie_drain_interaction(m, user, cmd, info, dmg.cast_signed())
                    .cast_unsigned()
            },
        );
        let elements = if rng.below(8) == 0 {
            rng.next()
        } else {
            rng.below(0x100)
        };
        twin(
            "DmgCalc_Elem",
            a,
            b,
            0x0078_a360,
            &[target, cmd, elements, dmg],
            ALL,
            |m| d::dmg_calc_elem(m, target, elements, dmg.cast_signed()).cast_unsigned(),
        );
        twin(
            "DmgCalc_Defend",
            a,
            b,
            0x0078_a7d0,
            &[target, cmd, out, info, dmg],
            ALL,
            |m| d::dmg_calc_defend(m, target, cmd, out, info, dmg.cast_signed()).cast_unsigned(),
        );
        twin(
            "DmgCalc_Armored",
            a,
            b,
            0x0078_a830,
            &[user, target, cmd, info, out + 4, dmg],
            ALL,
            |m| {
                d::dmg_calc_armored(m, user, target, cmd, info, out + 4, dmg.cast_signed())
                    .cast_unsigned()
            },
        );
        let counter = rng.range(-1, 4).cast_unsigned();
        twin(
            "DmgCalc_CheckHit",
            a,
            b,
            0x0078_a890,
            &[user, target, cmd, info, counter],
            ALL,
            |m| d::dmg_calc_check_hit(m, user, target, cmd, info, counter.cast_signed()),
        );
        let mask = rng.next();
        twin(
            "DmgCalc_DmgImmunity",
            a,
            b,
            0x0078_aac0,
            &[target, cmd, out, mask, out + 8, dmg],
            ALL,
            |m| {
                d::dmg_calc_dmg_immunity(m, target, cmd, out, mask, out + 8, dmg.cast_signed())
                    .cast_unsigned()
            },
        );
        twin(
            "DmgCalc_GravImmunity",
            a,
            b,
            0x0078_ad80,
            &[target, formula, out, mask, out + 8, dmg],
            ALL,
            |m| {
                d::dmg_calc_grav_immunity(
                    m,
                    target,
                    formula.cast_signed(),
                    out,
                    mask,
                    out + 8,
                    dmg.cast_signed(),
                )
                .cast_unsigned()
            },
        );
        twin(
            "DmgCalc_Protect",
            a,
            b,
            0x0078_ad40,
            &[cmd, out, out + 4, info, dmg],
            ALL,
            |m| d::dmg_calc_protect(m, cmd, out, out + 4, info, dmg.cast_signed()).cast_unsigned(),
        );
        twin(
            "DmgCalc_Shell",
            a,
            b,
            0x0078_adc0,
            &[cmd, out, out + 4, info, dmg],
            ALL,
            |m| d::dmg_calc_shell(m, cmd, out, out + 4, info, dmg.cast_signed()).cast_unsigned(),
        );
        let flags = rng.next();
        twin(
            "DmgCalc_ShatterFail",
            a,
            b,
            0x0078_ba30,
            &[target, info, flags, out, out + 0x10, out + 0x40],
            0,
            |m| {
                d::dmg_calc_shatter_fail(m, info, flags, out, out + 0x10, out + 0x40);
                0
            },
        );
        twin(
            "DmgCalc_Threaten",
            a,
            b,
            0x0078_bd50,
            &[target, info, out, mask, flags, out + 0x10, out + 0x40],
            ALL,
            |m| d::dmg_calc_threaten(m, info, out, mask, flags, out + 0x10, out + 0x40),
        );
        twin(
            "DmgCalc_ReelBonus",
            a,
            b,
            0x0078_bd90,
            &[user, dmg],
            ALL,
            |m| d::dmg_calc_reel_bonus(m, user, dmg.cast_signed()),
        );
        let always = u32::from(rng.below(4) == 0);
        twin(
            "DmgCalc_MarkDamaged",
            a,
            b,
            0x0078_bf50,
            &[i, user, cmd, out + 0x40, always],
            ALL,
            |m| d::dmg_calc_mark_damaged(m, user, cmd, out + 0x40, always.cast_signed()),
        );
        twin(
            "DmgCalc_CheckNuls",
            a,
            b,
            0x0078_bfb0,
            &[cmd, elements, info],
            ALL,
            |m| d::dmg_calc_check_nuls(m, elements, info).cast_unsigned(),
        );
        twin(
            "DmgCalc_Berserk",
            a,
            b,
            0x0078_c0b0,
            &[user, dmg],
            ALL,
            |m| d::dmg_calc_berserk(m, user, dmg.cast_signed()).cast_unsigned(),
        );
        twin(
            "DmgCalc_QueueRemoveStatusOnHit",
            a,
            b,
            0x0078_c0f0,
            &[j, target, cmd, out, out + 0x10, info],
            0,
            |m| {
                d::dmg_calc_queue_remove_status_on_hit(m, target, cmd, out + 0x10, info);
                0
            },
        );
        let delayed = rng.below(2);
        twin(
            "DmgCalc_DelayImmunity",
            a,
            b,
            0x0078_c180,
            &[target, out + 0x40, out + 0x10, mask, flags, delayed],
            ALL,
            |m| {
                d::dmg_calc_delay_immunity(
                    m,
                    target,
                    out + 0x40,
                    out + 0x10,
                    flags,
                    delayed.cast_signed(),
                )
            },
        );
        let apply = rng.below(2);
        let (ui, ti) = if rng.below(4) == 0 { (i, i) } else { (i, j) };
        twin(
            "DmgCalc_CheckCounter",
            a,
            b,
            0x0078_c1d0,
            &[apply, ui, user, ti, target, cmd],
            ALL,
            |m| {
                d::dmg_calc_check_counter(
                    m,
                    apply.cast_signed(),
                    ui.cast_signed(),
                    user,
                    ti.cast_signed(),
                    target,
                    cmd,
                )
                .cast_unsigned()
            },
        );
        twin(
            "DmgCalc_NoDamageDeath",
            a,
            b,
            0x0078_c480,
            &[target, info, flags, mask, out + 0x40],
            ALL,
            |m| d::dmg_calc_no_damage_death(m, info, flags, mask, out + 0x40),
        );
        twin(
            "DmgCalc_ShieldBoost",
            a,
            b,
            0x0078_c530,
            &[target, out, dmg],
            ALL,
            |m| d::dmg_calc_shield_boost(m, target, out, dmg.cast_signed()).cast_unsigned(),
        );
        let id = match rng.below(4) {
            0 => 0x311f,
            1 => 0x2000 + rng.below(0x1000),
            _ => rng.next(),
        };
        let p = if rng.below(4) == 0 { 0 } else { out + 0x20 };
        twin(
            "DmgCalc_MagicBooster",
            a,
            b,
            0x0078_c580,
            &[user, cmd, id, p],
            ALL,
            |m| d::dmg_calc_magic_booster(m, user, cmd, id.cast_signed(), p).cast_unsigned(),
        );
        twin(
            "DmgCalc_Alchemy",
            a,
            b,
            0x0078_c5f0,
            &[user, cmd, id, formula, dmg],
            ALL,
            |m| {
                d::dmg_calc_alchemy(m, user, cmd, id, formula.cast_signed(), dmg.cast_signed())
                    .cast_unsigned()
            },
        );
        let missed = rng.below(3);
        let counts = [0, 0, 1, rng.next()];
        poke(
            a,
            b,
            out + 0x60,
            &[
                counts[rng.below(4) as usize].to_le_bytes(),
                counts[rng.below(4) as usize].to_le_bytes(),
            ]
            .concat(),
        );
        twin(
            "DmgCalc_HitKind",
            a,
            b,
            0x0078_c640,
            &[missed, out + 0x60],
            ALL,
            |m| d::dmg_calc_hit_kind(m, missed.cast_signed(), out + 0x60),
        );
        twin(
            "DmgCalc_IsDistill",
            a,
            b,
            0x0078_c670,
            &[flags],
            ALL,
            |_| d::dmg_calc_is_distill(flags).cast_unsigned(),
        );
        let (haste, slow) = (rng.below(2), rng.below(2));
        let ctb = rng.word();
        twin(
            "MsAdjustCTB",
            a,
            b,
            0x0078_c150,
            &[user, ctb, haste, slow],
            ALL,
            |_| {
                d::ms_adjust_ctb(ctb.cast_signed(), haste.cast_signed(), slow.cast_signed())
                    .cast_unsigned()
            },
        );
        let rank = rng.range(-2, 6).cast_unsigned();
        twin(
            "MsGetNextCTB",
            a,
            b,
            0x0078_d1d0,
            &[user, rank, haste, slow],
            ALL,
            |m| {
                d::ms_get_next_ctb(
                    m,
                    user,
                    rank.cast_signed(),
                    haste.cast_signed(),
                    slow.cast_signed(),
                )
                .cast_unsigned()
            },
        );
        twin("DebugCanTakeDamage", a, b, 0x0078_d3a0, &[chr], ALL, |m| {
            d::debug_can_take_damage(m, chr)
        });
        twin(
            "DmgCalc_ApplyStatUpBuffs",
            a,
            b,
            0x0078_d730,
            &[user, target, cmd],
            0,
            |m| {
                d::dmg_calc_apply_stat_up_buffs(m, target, cmd);
                0
            },
        );
        let parent = if rng.below(2) == 0 { 0 } else { out + 0x80 };
        twin(
            "SetUpDamageInfo",
            a,
            b,
            0x0078_dae0,
            &[info, parent, target],
            0,
            |m| {
                d::set_up_damage_info(m, info, parent, target);
                0
            },
        );
        twin(
            "DmgCalc_Delay",
            a,
            b,
            0x0078_e0f0,
            &[target, cmd, flags, out + 0x40],
            ALL,
            |m| d::dmg_calc_delay(m, target, cmd, flags, out + 0x40),
        );
        let s = rng.range(-2, 16);
        twin(
            "MsCheckStatCount",
            a,
            b,
            0x0079_e330,
            &[s.cast_unsigned()],
            ALL,
            |m| d::ms_check_stat_count(m, s),
        );
        twin("MsCheckWrongStatus", a, b, 0x0079_e340, &[cmd], ALL, |m| {
            d::ms_check_wrong_status(m, cmd).cast_unsigned()
        });
        let (inflicted, removed, delayed) = (out + 0x80, out + 0xa0, out + 0xc0);
        let ids = if rng.below(4) == 0 { [i, i] } else { [i, j] };
        twin(
            "DmgCalc_InflictStatus",
            a,
            b,
            0x0078_ae00,
            &[
                ids[0],
                user,
                ids[1],
                target,
                cmd,
                inflicted,
                removed,
                info,
                flags,
                out + 0x40,
                delayed,
            ],
            ALL,
            |m| {
                d::dmg_calc_inflict_status(
                    m,
                    ids[0],
                    user,
                    ids[1],
                    target,
                    cmd,
                    inflicted,
                    removed,
                    info,
                    flags,
                    out + 0x40,
                    delayed,
                )
            },
        );
        let s2 = if rng.below(2) == 0 {
            rng.next()
        } else {
            rng.below(0x1_0000)
        };
        twin(
            "DmgCalc_InflictStatus_Extra",
            a,
            b,
            0x0078_b4e0,
            &[
                ids[0],
                user,
                ids[1],
                target,
                cmd,
                inflicted,
                removed,
                info,
                flags,
                out + 0x40,
                s2,
            ],
            ALL,
            |m| {
                d::dmg_calc_inflict_status_extra(
                    m, ids[0], user, target, cmd, inflicted, removed, info, flags, s2,
                )
            },
        );
        // the result type: small counts and damage of every sign
        let small = |rng: &mut Xorshift| -> [u8; 4] {
            [0u32, 0, 1, 2][rng.below(4) as usize].to_le_bytes()
        };
        for at in (0x80..0xc0).step_by(4) {
            let v = small(rng);
            poke(a, b, out + at, &v);
        }
        for at in [0x40, 0x44, 0x48] {
            let v = [0, 0, 5, (-3i32).cast_unsigned(), 200][rng.below(5) as usize];
            poke(a, b, out + at, &v.to_le_bytes());
        }
        let args = [
            ids[0],
            ids[1],
            rng.below(4),
            rng.below(2),
            rng.range(90, 110).cast_unsigned(),
            rng.range(90, 110).cast_unsigned(),
            out + 0x40,
            inflicted,
            removed,
            cmd,
            rng.next(),
            [0, 0, 1, rng.next()][rng.below(4) as usize],
            if rng.below(2) == 0 {
                rng.below(8)
            } else {
                rng.next()
            },
            rng.next(),
            out + 0xd0,
        ];
        twin("DmgCalc_ResultType", a, b, 0x0078_c270, &args, ALL, |m| {
            d::dmg_calc_result_type(
                m,
                args[0],
                args[1],
                args[2].cast_signed(),
                args[3].cast_signed(),
                args[4].cast_signed(),
                args[5].cast_signed(),
                args[6],
                args[7],
                args[8],
                args[10],
                args[11].cast_signed(),
                args[12],
                args[14],
            )
        });
        // Bribe: the language from TOGetFFXLang (fixed on the image alone,
        // where the settings it reads do not exist)
        if w.synthetic {
            let lang = [1, 0xb][rng.below(2) as usize];
            for o in [&mut *a, &mut *b] {
                let at = o.rebase(TO_GET_FFX_LANG);
                o.stub_return(at, lang).unwrap();
            }
        }
        if rng.below(4) == 0 {
            poke(a, b, target + 0xe, &0x10efu16.to_le_bytes());
        }
        if u32::from_le_bytes(a.read(target + 0x594, 4).unwrap().try_into().unwrap()) == 0 {
            poke(a, b, target + 0x594, &1u32.to_le_bytes());
        }
        twin(
            "DmgCalc_Bribe",
            a,
            b,
            0x0078_bdd0,
            &[j, target, cmd, inflicted, info],
            ALL,
            |m| {
                d::dmg_calc_bribe_with(
                    m,
                    j,
                    target,
                    cmd,
                    inflicted,
                    info,
                    |m: &mut Oracle| {
                        let at = m.rebase(TO_GET_FFX_LANG);
                        m.call(at, Conv::Cdecl, &[]).unwrap().eax
                    },
                    false,
                )
            },
        );
        // the whole step for one target
        fill(a, b, rng, info, 0x2c);
        let id = match rng.below(3) {
            0 => 0x311f,
            1 => 0x2000 + rng.below(0x10),
            _ => 0x3000 + rng.below(0x100),
        };
        let o = d::DmgCalcOut {
            damage: if rng.below(2) == 0 { 0 } else { out + 0xe0 },
            hits: out + 0xf0,
            misses: out + 0xf4,
            changed: if rng.below(2) == 0 { 0 } else { out + 0xf8 },
        };
        let args = [
            ids[0], user, ids[1], target, cmd, id, info, o.damage, o.hits, o.misses, o.changed,
        ];
        twin("DmgCalc", a, b, 0x0078_e630, &args, ALL, |m| {
            d::dmg_calc(
                m,
                ids[0],
                user,
                ids[1],
                target,
                cmd,
                id,
                info,
                o,
                |m: &mut Oracle| {
                    let at = m.rebase(TO_GET_FFX_LANG);
                    m.call(at, Conv::Cdecl, &[]).unwrap().eax
                },
            )
            .cast_unsigned()
        });
        // several hits into a results block, and a drainer's own result
        let results = w.results;
        fill(a, b, rng, results, 0x2d8);
        let first = rng.below(4);
        let n = rng.range(0, 4).cast_unsigned();
        poke(a, b, results, &[first.to_le_bytes()[0]]);
        if rng.below(3) == 0 {
            poke(a, b, user + 0x50, &[0]);
        }
        let o = d::DmgCalcOut {
            damage: if rng.below(2) == 0 { 0 } else { out + 0xe0 },
            hits: out + 0xf0,
            misses: out + 0xf4,
            changed: 0,
        };
        let args = [
            ids[0], user, ids[1], target, cmd, id, results, o.damage, o.hits, o.misses, n,
        ];
        twin("MsCalcDamage", a, b, 0x0078_9740, &args, ALL, |m| {
            d::ms_calc_damage(
                m,
                ids[0],
                user,
                ids[1],
                target,
                cmd,
                id,
                results,
                o,
                n.cast_signed(),
                |m: &mut Oracle| {
                    let at = m.rebase(TO_GET_FFX_LANG);
                    m.call(at, Conv::Cdecl, &[]).unwrap().eax
                },
            )
            .cast_unsigned()
        });
        poke(a, b, results + 1, &[rng.below(0x12).to_le_bytes()[0]]);
        let none = rng.below(2);
        twin(
            "MsCalcDrainResult",
            a,
            b,
            0x0078_a240,
            &[ids[0], target, cmd, results, out + 0x40, none],
            0,
            |m| {
                d::ms_calc_drain_result(
                    m,
                    ids[0],
                    target,
                    cmd,
                    results,
                    out + 0x40,
                    none.cast_signed(),
                );
                0
            },
        );
        // steals and the inventory
        {
            use ffx_battle::save::bridge as sv;
            let ids: Vec<u8> = (0..0x70)
                .flat_map(|_| {
                    let id: u16 = match rng.below(4) {
                        0 => 0xff,
                        1 => 0,
                        _ => 0x2000 + u16::try_from(rng.below(0x48)).unwrap(),
                    };
                    id.to_le_bytes()
                })
                .collect();
            poke(a, b, sv::ITEM_IDS.ptr(b).addr, &ids);
            let counts: Vec<u8> = (0..0x70)
                .map(|_| [0, 1, 98, 99, 5][rng.below(5) as usize])
                .collect();
            poke(a, b, sv::ITEM_COUNTS.ptr(b).addr, &counts);
            set(a, b, sv::STEAL_RULE, [0, 2][rng.below(2) as usize]);
            set(a, b, sv::DEBUG_RARE_STEAL, u8::from(rng.below(5) == 0));
            if rng.below(3) == 0 {
                set(a, b, sv::STEAL_COUNT, 199);
            }
            let spoils = out;
            fill(a, b, rng, spoils, 0x100); // +0x113 lies in the results block after it
            for (at, v) in [
                (0x24u32, 0x2000 + rng.below(0x48)),
                (
                    0x26,
                    [0x2065, 0x2000 + rng.below(0x48), rng.next()][rng.below(3) as usize],
                ),
            ] {
                poke(a, b, spoils + at, &v.to_le_bytes()[..2]);
            }
            let item = [0x2000 + rng.below(0x48), rng.next()][rng.below(2) as usize];
            let n = rng.range(-120, 120).cast_unsigned();
            twin("MsSaveItemUse", a, b, 0x0079_0550, &[item, n], ALL, |m| {
                sv::ms_save_item_use(m, item, n.cast_signed()).cast_unsigned()
            });
            twin("MsSetItemWindow", a, b, 0x0079_06a0, &[], 0, |m| {
                sv::ms_set_item_window(m);
                0
            });
            let fail = u32::from(rng.below(4) == 0);
            let sp = if rng.below(8) == 0 { 0 } else { spoils };
            twin(
                "Battle_Steal",
                a,
                b,
                0x0078_b760,
                &[user, target, sp, info, fail],
                ALL,
                |m| {
                    sv::battle_steal(
                        m,
                        user,
                        target,
                        sp,
                        info,
                        fail.cast_signed(),
                        |m: &mut Oracle| {
                            let at = m.rebase(TO_GET_FFX_LANG);
                            m.call(at, Conv::Cdecl, &[]).unwrap().eax
                        },
                        |m: &mut Oracle, n| {
                            let at = m.rebase(ACHIEVEMENT);
                            m.call(at, Conv::Cdecl, &[n]).unwrap();
                        },
                    )
                },
            );
            twin(
                "Battle_StealGil",
                a,
                b,
                0x0078_b920,
                &[user, target, sp, info, fail],
                ALL,
                |m| sv::battle_steal_gil(m, target, sp, info, fail.cast_signed()),
            );
            let act = w.actor(rng.below(31));
            for k in 0..2 {
                let v = [0xffu8, 0, 1][rng.below(3) as usize];
                poke(a, b, act + 0x776 + k * 0x2d8, &[v]);
            }
            twin("MsGetActionBuffer", a, b, 0x0078_d040, &[act], ALL, |m| {
                sv::ms_get_action_buffer(m, act)
            });
        }
        same("damage steps", a, b);
    }
}

#[test]
fn damage_matches_the_original() {
    let Some((mut a, mut b)) = synthetic() else {
        return;
    };
    check(&mut a, &mut b, &mut Xorshift(0x0bad_cafe), true);
}

#[test]
fn damage_matches_the_original_on_a_snapshot() {
    let Some((mut a, mut b)) = snapshot() else {
        return;
    };
    check(&mut a, &mut b, &mut Xorshift(0x5eed_d00d), false);
}
