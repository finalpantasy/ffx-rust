//! Typo corrections for the English text tables (the `english-text-typos`
//! fix, `docs/fixes.md`).
//!
//! The game loads the monster text tables (`battle/kernel/monster1`-`3.bin`)
//! and the dialogue and battle message tables (`event/obj_ps3/...`,
//! `battle/btl/...`) with `TKMallocAndReadEventMessage` (`0x0088cac0`), one
//! file read whole into a `user_malloc` block. With the fix on, that port
//! (`ffx_menu::m5m_k::bridge::event_file`) hands the file's bytes to
//! [`patch_file`] before it returns the block; with the fix off nothing
//! here runs and the bytes are the file's.
//!
//! A [`Patch`] names one string by its file, its place in the file (a
//! kernel table's record and string field, or a message table's index), the
//! string's length and FNV-1a hash as shipped, and the one word to change.
//! A patch applies only when the string still has that length and hash and
//! the word to find occurs once in it, so a patch can never land on a
//! different string (another language's file, a later game version). The
//! words are written as plain ASCII; [`western_code`] gives the game's
//! bytes for the characters the patches use.
//!
//! To add a correction: add a [`Patch`] to [`PATCHES`] (the length and hash
//! come from `ffx_kernel::text_fix::fnv1a` of the string's bytes without
//! its terminator), and the game-data test
//! (`tests/game_data.rs`, `english_text_typos_apply`) checks it against the
//! shipped file.

use ffx_text::messages::MessageTable;

use crate::Table;

/// Where a string sits in its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A kernel table's record (`id`) and string field (the order of
    /// `Schema::strings`).
    Kernel { id: u16, field: usize },
    /// A message table's entry, its text (the alternate follows it when
    /// they were the same string).
    Message { index: usize },
}

/// One correction: `find` becomes `replace` inside one string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Patch {
    /// The file below `new_uspc/` (lower case, `/` separators).
    pub file: &'static str,
    pub place: Place,
    /// The string's length in bytes as shipped, without its terminator.
    pub len: usize,
    /// [`fnv1a`] of the string as shipped.
    pub hash: u64,
    /// The word to change (ASCII letters, digits, spaces and the
    /// punctuation of [`western_code`]); it must occur once.
    pub find: &'static str,
    pub replace: &'static str,
}

/// The shipped English corrections.
pub const PATCHES: &[Patch] = &[
    // Scan text of the Adamantoise (monster 187): "mutliple targets".
    Patch {
        file: "battle/kernel/monster3.bin",
        place: Place::Kernel { id: 187, field: 3 },
        len: 139,
        hash: 0xf9e7_86da_0318_119d,
        find: "mutliple",
        replace: "multiple",
    },
    // The Land Worm's text (monster 47): two spaces after "hits all.".
    Patch {
        file: "battle/kernel/monster1.bin",
        place: Place::Kernel { id: 47, field: 1 },
        len: 97,
        hash: 0x1627_ed6f_b11b_08de,
        find: "all.  It",
        replace: "all. It",
    },
    // A maester's line in event mmmc0000 (message 2): "tell youthe truth".
    Patch {
        file: "event/obj_ps3/mm/mmmc0000/mmmc0000.bin",
        place: Place::Message { index: 2 },
        len: 79,
        hash: 0x1ca6_9f0a_50c9_2d91,
        find: "youthe",
        replace: "you the",
    },
];

/// Extra bytes the loader reserves for a file with patches (a correction
/// may lengthen a string).
pub const GROWTH: u32 = 0x100;

/// The 64-bit FNV-1a hash of `bytes`.
#[must_use]
pub fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The first 32 characters of `ffxsjistbl_us.bin`, codes `0x30..=0x4f`
/// (`docs/formats/text.md`).
const FIRST: [char; 32] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', ' ', '!', '\u{201d}', '#', '$', '%', '&',
    '\u{2019}', '(', ')', '*', '+', ',', '-', '.', '/', ':', ';', '<', '=', '>', '?',
];

/// The game's western code for a digit, space, punctuation mark of the
/// table's first 32 characters (the curly quotes included, not `"` or `'`)
/// or ASCII letter: `"A"` is `0x50` and `"a"` `0x70`, after the 32
/// characters (`docs/formats/text.md`). `None` for anything else. The
/// game-data test checks every one against the shipped charset.
#[must_use]
pub fn western_code(c: char) -> Option<u8> {
    match c {
        'A'..='Z' => Some(0x50 + (c as u8 - b'A')),
        'a'..='z' => Some(0x70 + (c as u8 - b'a')),
        _ => FIRST
            .iter()
            .position(|&f| f == c)
            .map(|i| 0x30 + u8::try_from(i).expect("32 characters")),
    }
}

/// [`western_code`] of every character of `text`; `None` when one has no
/// code.
fn western(text: &str) -> Option<Vec<u8>> {
    text.chars().map(western_code).collect()
}

/// The part of a game file path below `new_uspc/`, lower case, for a
/// path as the loader builds it (`.../master/new_uspc/battle/kernel/monster3.bin`,
/// any case, `\` or `/`); `None` for any other language's file.
#[must_use]
pub fn english_key(path: &[u8]) -> Option<String> {
    let path = String::from_utf8_lossy(path)
        .to_ascii_lowercase()
        .replace('\\', "/");
    let at = path.find("/new_uspc/")?;
    Some(path[at + "/new_uspc/".len()..].to_owned())
}

/// Whether [`PATCHES`] has an entry for this file ([`english_key`]).
#[must_use]
pub fn has_patches(key: &str) -> bool {
    has_patches_in(PATCHES, key)
}

fn has_patches_in(patches: &[Patch], key: &str) -> bool {
    patches.iter().any(|p| p.file == key)
}

/// What [`patch_file`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Outcome {
    /// The file with the corrections, when at least one applied.
    pub bytes: Option<Vec<u8>>,
    /// The corrections applied.
    pub applied: usize,
    /// The corrections for this file that did not apply (the string was
    /// not the shipped one, the word was missing or not unique, the file
    /// did not parse).
    pub skipped: usize,
}

/// The file `key` ([`english_key`]) with [`PATCHES`]' corrections applied.
#[must_use]
pub fn patch_file(key: &str, bytes: &[u8]) -> Outcome {
    patch_file_with(PATCHES, key, bytes)
}

/// [`patch_file`] with a given list (the tests' synthetic tables).
#[must_use]
pub fn patch_file_with(patches: &[Patch], key: &str, bytes: &[u8]) -> Outcome {
    let mine: Vec<&Patch> = patches.iter().filter(|p| p.file == key).collect();
    let mut out = Outcome::default();
    if mine.is_empty() {
        return out;
    }
    if mine.iter().all(|p| matches!(p.place, Place::Kernel { .. })) {
        patch_kernel(&mine, bytes, &mut out);
    } else if mine
        .iter()
        .all(|p| matches!(p.place, Place::Message { .. }))
    {
        patch_messages(&mine, bytes, &mut out);
    } else {
        out.skipped = mine.len();
    }
    out
}

/// `string` with the patch's word changed, when it is the shipped string.
fn corrected(p: &Patch, string: &[u8]) -> Option<Vec<u8>> {
    if string.len() != p.len || fnv1a(string) != p.hash {
        return None;
    }
    let (find, replace) = (western(p.find)?, western(p.replace)?);
    let at = string
        .windows(find.len())
        .position(|w| w == find.as_slice())?;
    if string[at + 1..]
        .windows(find.len())
        .any(|w| w == find.as_slice())
    {
        return None;
    }
    let mut fixed = string[..at].to_vec();
    fixed.extend(replace);
    fixed.extend(&string[at + find.len()..]);
    Some(fixed)
}

fn patch_kernel(mine: &[&Patch], bytes: &[u8], out: &mut Outcome) {
    let Ok(mut table) = Table::parse(bytes) else {
        out.skipped = mine.len();
        return;
    };
    for p in mine {
        let Place::Kernel { id, field } = p.place else {
            continue;
        };
        let fixed = table
            .string(id, field)
            .and_then(|s| corrected(p, s))
            .and_then(|f| table.set_string(id, field, &f).ok());
        match fixed {
            Some(()) => out.applied += 1,
            None => out.skipped += 1,
        }
    }
    if out.applied > 0 {
        out.bytes = table.to_bytes().ok();
        if out.bytes.is_none() {
            out.skipped += out.applied;
            out.applied = 0;
        }
    }
}

fn patch_messages(mine: &[&Patch], bytes: &[u8], out: &mut Outcome) {
    let Ok(mut table) = MessageTable::parse(bytes) else {
        out.skipped = mine.len();
        return;
    };
    for p in mine {
        let Place::Message { index } = p.place else {
            continue;
        };
        let fixed = table
            .messages
            .get(index)
            .and_then(|m| m.text.as_deref())
            .and_then(|s| corrected(p, s));
        match fixed {
            Some(f) => {
                table.messages[index].text = Some(f);
                out.applied += 1;
            }
            None => out.skipped += 1,
        }
    }
    if out.applied > 0 {
        out.bytes = table.write().ok();
        if out.bytes.is_none() {
            out.skipped += out.applied;
            out.applied = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(s: &str) -> Vec<u8> {
        western(s).unwrap()
    }

    /// A kernel table of one 8-byte record (id 5: a string pair and 4
    /// data bytes) whose string is `text`.
    fn kernel(text: &[u8]) -> Vec<u8> {
        let mut t = vec![1, 0, 0, 0, 0, 0, 0, 0];
        t.extend([5, 0, 5, 0, 8, 0, 8, 0, 0x14, 0, 0, 0]);
        t.extend([0, 0, 7, 0, 1, 2, 3, 4]);
        t.extend(text);
        t.push(0);
        t
    }

    fn messages(texts: &[&[u8]]) -> Vec<u8> {
        MessageTable {
            messages: texts
                .iter()
                .map(|t| ffx_text::messages::Message {
                    text: Some(t.to_vec()),
                    flags: 0,
                    alternate: None,
                })
                .collect(),
        }
        .write()
        .unwrap()
    }

    fn patch(file: &'static str, place: Place, text: &[u8]) -> Patch {
        Patch {
            file,
            place,
            len: text.len(),
            hash: fnv1a(text),
            find: "mutliple",
            replace: "multiple",
        }
    }

    #[test]
    fn western_codes_follow_the_charset_order() {
        assert_eq!(western_code('0'), Some(0x30));
        assert_eq!(western_code(' '), Some(0x3a));
        assert_eq!(western_code('A'), Some(0x50));
        assert_eq!(western_code('a'), Some(0x70));
        assert_eq!(western_code('z'), Some(0x89));
        assert_eq!(western_code('.'), Some(0x48));
        assert_eq!(western_code(','), Some(0x46));
        assert_eq!(western_code('?'), Some(0x4f));
        assert_eq!(western_code('"'), None);
        assert_eq!(western_code('@'), None);
        assert_eq!(
            enc("multiple"),
            [0x7c, 0x84, 0x7b, 0x83, 0x78, 0x7f, 0x7b, 0x74]
        );
    }

    #[test]
    fn keys_are_the_english_files_only() {
        let p = b"/FFX_PS2/ffx/master/new_uspc/battle/kernel/Monster3.bin";
        assert_eq!(
            english_key(p).as_deref(),
            Some("battle/kernel/monster3.bin")
        );
        assert_eq!(
            english_key(b"host0:/ffx/master/new_uspc/event/x.bin").as_deref(),
            Some("event/x.bin")
        );
        assert_eq!(
            english_key(b"/ffx/master/new_jppc/battle/kernel/monster3.bin"),
            None
        );
        assert_eq!(english_key(b"/ffx/master/new_frpc/event/x.bin"), None);
    }

    #[test]
    fn a_kernel_string_is_corrected_and_nothing_else_moves() {
        let before = enc("two mutliple things");
        let original = kernel(&before);
        let list = [patch("k.bin", Place::Kernel { id: 5, field: 0 }, &before)];
        let out = patch_file_with(&list, "k.bin", &original);
        assert_eq!((out.applied, out.skipped), (1, 0));
        let fixed = Table::parse(&out.bytes.unwrap()).unwrap();
        assert_eq!(
            fixed.string(5, 0),
            Some(enc("two multiple things").as_slice())
        );
        assert_eq!(fixed.record(5).unwrap()[4..], [1, 2, 3, 4]);
    }

    #[test]
    fn a_message_is_corrected_in_place_of_the_same_entry() {
        let (a, b) = (enc("first"), enc("and mutliple here"));
        let original = messages(&[&a, &b, &a]);
        let list = [patch("m.bin", Place::Message { index: 1 }, &b)];
        let out = patch_file_with(&list, "m.bin", &original);
        assert_eq!((out.applied, out.skipped), (1, 0));
        let fixed = MessageTable::parse(&out.bytes.unwrap()).unwrap();
        assert_eq!(fixed.messages[0].text.as_deref(), Some(a.as_slice()));
        assert_eq!(
            fixed.messages[1].text.as_deref(),
            Some(enc("and multiple here").as_slice())
        );
        assert_eq!(fixed.messages[2].text.as_deref(), Some(a.as_slice()));
    }

    #[test]
    fn a_patch_never_lands_on_another_string() {
        let shipped = enc("two mutliple things");
        let other = enc("two mutliple thingz");
        let mut list = [patch("k.bin", Place::Kernel { id: 5, field: 0 }, &shipped)];
        // the file has a different string with the same length
        let out = patch_file_with(&list, "k.bin", &kernel(&other));
        assert_eq!((out.applied, out.skipped, out.bytes), (1 - 1, 1, None));
        // a wrong hash, a wrong length
        list[0].hash ^= 1;
        let out = patch_file_with(&list, "k.bin", &kernel(&shipped));
        assert_eq!((out.applied, out.skipped), (0, 1));
        list[0].hash = fnv1a(&shipped);
        list[0].len += 1;
        assert_eq!(
            patch_file_with(&list, "k.bin", &kernel(&shipped)).applied,
            0
        );
        // the word twice
        let twice = enc("mutliple mutliple");
        let list = [patch("k.bin", Place::Kernel { id: 5, field: 0 }, &twice)];
        assert_eq!(patch_file_with(&list, "k.bin", &kernel(&twice)).applied, 0);
        // the word missing, a missing record, garbage, another file
        let none = enc("nothing here");
        let list = [patch("k.bin", Place::Kernel { id: 5, field: 0 }, &none)];
        assert_eq!(patch_file_with(&list, "k.bin", &kernel(&none)).skipped, 1);
        let list = [patch("k.bin", Place::Kernel { id: 9, field: 0 }, &shipped)];
        assert_eq!(
            patch_file_with(&list, "k.bin", &kernel(&shipped)).skipped,
            1
        );
        let list = [patch("k.bin", Place::Kernel { id: 5, field: 0 }, &shipped)];
        assert_eq!(patch_file_with(&list, "k.bin", b"junk").skipped, 1);
        assert_eq!(
            patch_file_with(&list, "other.bin", &kernel(&shipped)),
            Outcome::default()
        );
    }

    #[test]
    fn a_shorter_replacement_shrinks_the_string() {
        let before = enc("it  is");
        let mut list = [patch("k.bin", Place::Kernel { id: 5, field: 0 }, &before)];
        list[0].find = "t  i";
        list[0].replace = "t i";
        let out = patch_file_with(&list, "k.bin", &kernel(&before));
        let fixed = Table::parse(&out.bytes.unwrap()).unwrap();
        assert_eq!(fixed.string(5, 0), Some(enc("it is").as_slice()));
    }

    #[test]
    fn the_shipped_list_is_well_formed() {
        for p in PATCHES {
            assert!(p.file.ends_with(".bin") && p.file == p.file.to_ascii_lowercase());
            assert!(
                western(p.find).is_some() && western(p.replace).is_some(),
                "{p:?}"
            );
            assert_ne!(p.find, p.replace);
            assert!(has_patches(p.file));
        }
    }
}
