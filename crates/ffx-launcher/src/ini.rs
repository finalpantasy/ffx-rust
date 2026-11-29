//! `GameSetting.ini` as the original launcher reads and writes it
//! (docs/formats/launcher.md, "The settings file"): `Program.LoadIniFile`
//! and `Program.SaveIniFile` of `FFX&X-2_LAUNCHER.exe`.
//!
//! - Reading: the text decoded as .NET's `File.ReadAllLines` does (a byte
//!   order mark picks UTF-8, UTF-16 or UTF-32, else UTF-8 with invalid bytes
//!   as U+FFFD), split at CR LF, LF or CR; each line matched against
//!   `^[ \t]*(.+?)[\t ]*=[\t ]*(.+?)[\t ]*$` ([`match_line`]), lines that
//!   don't match dropped. A key seen twice makes the whole file unreadable
//!   (`Dictionary.Add` throws, the catch returns null): [`Settings::parse`]
//!   gives `None`, as for a missing file. `Resolution`'s `*` becomes `x`.
//! - Writing: every entry in the order the keys first appeared (the
//!   file's, then keys added), `Key=Value` and CR LF after each line, UTF-8
//!   without a byte order mark (`File.WriteAllLines`); `Resolution`'s `x`
//!   becomes `*`. No entries at all (`null`): nothing is written.

/// The settings: keys and values in the order the original's
/// `Dictionary<string, string>` enumerates them (insertion order; the
/// launcher never removes a key).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    entries: Vec<(String, String)>,
}

impl Settings {
    /// The settings of a file's bytes, or `None` where the original's
    /// `LoadIniFile` returns null (a key seen twice).
    #[must_use]
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let mut s = Self::default();
        for line in lines(&decode(bytes)) {
            if let Some((k, v)) = match_line(line) {
                if s.get(k).is_some() {
                    return None;
                }
                s.entries.push((k.to_owned(), v.to_owned()));
            }
        }
        if let Some(r) = s.value_mut("Resolution") {
            *r = r.replace('*', "x");
        }
        Some(s)
    }

    /// The file's settings: `None` when it is missing, unreadable or has a
    /// key twice (`Program.LoadIniFile(string)`).
    #[must_use]
    pub fn load(path: &std::path::Path) -> Option<Self> {
        Self::parse(&std::fs::read(path).ok()?)
    }

    /// The file's bytes (`Program.SaveIniFile(string, Dictionary)`).
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = String::new();
        for (k, v) in &self.entries {
            out.push_str(k);
            out.push('=');
            if k == "Resolution" {
                out.push_str(&v.replace('x', "*"));
            } else {
                out.push_str(v);
            }
            out.push_str("\r\n");
        }
        out.into_bytes()
    }

    /// The value of `key` (case matters, as the original's dictionary).
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// `GetIniString(key, def)`.
    #[must_use]
    pub fn get_or<'a>(&'a self, key: &str, def: &'a str) -> &'a str {
        self.get(key).unwrap_or(def)
    }

    fn value_mut(&mut self, key: &str) -> Option<&mut String> {
        self.entries
            .iter_mut()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    /// `SetIniString(key, val)`: replaced in place, or added at the end.
    pub fn set(&mut self, key: &str, value: &str) {
        if let Some(v) = self.value_mut(key) {
            value.clone_into(v);
        } else {
            self.entries.push((key.to_owned(), value.to_owned()));
        }
    }

    /// The entries in file order.
    #[must_use]
    pub fn entries(&self) -> &[(String, String)] {
        &self.entries
    }
}

/// `GetIniString` on settings that may be null.
#[must_use]
pub fn get_or<'a>(s: Option<&'a Settings>, key: &str, def: &'a str) -> &'a str {
    s.map_or(def, |s| s.get_or(key, def))
}

/// The text of a file as `File.ReadAllLines` decodes it: its byte order
/// mark (UTF-32 LE before UTF-16 LE, as .NET's detection), else UTF-8.
fn decode(b: &[u8]) -> String {
    fn units<const N: usize>(b: &[u8], f: fn([u8; N]) -> u32) -> Vec<u32> {
        b.as_chunks::<N>().0.iter().map(|c| f(*c)).collect()
    }
    if let Some(rest) = b.strip_prefix(&[0xff, 0xfe, 0, 0]) {
        return units::<4>(rest, u32::from_le_bytes)
            .into_iter()
            .map(|u| char::from_u32(u).unwrap_or('\u{fffd}'))
            .collect();
    }
    if let Some(rest) = b.strip_prefix(&[0, 0, 0xfe, 0xff]) {
        return units::<4>(rest, u32::from_be_bytes)
            .into_iter()
            .map(|u| char::from_u32(u).unwrap_or('\u{fffd}'))
            .collect();
    }
    let utf16 = |rest: &[u8], le: bool| {
        let u: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| {
                if le {
                    u16::from_le_bytes(c)
                } else {
                    u16::from_be_bytes(c)
                }
            })
            .collect();
        String::from_utf16_lossy(&u)
    };
    if let Some(rest) = b.strip_prefix(&[0xff, 0xfe]) {
        return utf16(rest, true);
    }
    if let Some(rest) = b.strip_prefix(&[0xfe, 0xff]) {
        return utf16(rest, false);
    }
    String::from_utf8_lossy(b.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(b)).into_owned()
}

/// The lines of a text as `StreamReader.ReadLine` splits it: at CR LF, LF
/// or CR; a line terminator at the very end makes no empty last line.
fn lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        match rest.find(['\r', '\n']) {
            Some(i) => {
                out.push(&rest[..i]);
                let skip = if rest[i..].starts_with("\r\n") { 2 } else { 1 };
                rest = &rest[i + skip..];
            }
            None => {
                out.push(rest);
                break;
            }
        }
    }
    out
}

fn blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// A line matched as .NET matches
/// `^[ \t]*(.+?)[\t ]*=[\t ]*(.+?)[\t ]*$`: the key and the value, tried
/// in the backtracking engine's order (the greedy leading blanks longest
/// first, the lazy key shortest first, the greedy blanks around `=`
/// longest first, the lazy value shortest first), so the edge cases come
/// out as the original's: `a= ` has the value `" "`, `  =x` the key `" "`,
/// `=x` and `a=` don't match.
#[must_use]
pub fn match_line(line: &str) -> Option<(&str, &str)> {
    // `.` matches anything but LF; lines have none
    let c: Vec<(usize, char)> = line.char_indices().collect();
    let n = c.len();
    let at = |i: usize| if i < n { c[i].0 } else { line.len() };
    let lead = c.iter().take_while(|(_, ch)| blank(*ch)).count();
    for l in (0..=lead).rev() {
        // key: c[l..k], at least one character
        for k in l + 1..=n {
            // blanks then `=`: greedy, longest run first
            let run = c[k..].iter().take_while(|(_, ch)| blank(*ch)).count();
            for s1 in (0..=run).rev() {
                if c.get(k + s1).map(|x| x.1) != Some('=') {
                    continue;
                }
                let vstart0 = k + s1 + 1;
                let run2 = c[vstart0..].iter().take_while(|(_, ch)| blank(*ch)).count();
                for s2 in (0..=run2).rev() {
                    let vs = vstart0 + s2;
                    // value: c[vs..ve], at least one character, then only blanks
                    for ve in vs + 1..=n {
                        if c[ve..].iter().all(|(_, ch)| blank(*ch)) {
                            return Some((&line[at(l)..at(k)], &line[at(vs)..at(ve)]));
                        }
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_like_readalllines() {
        assert_eq!(lines("a\r\nb\nc\rd"), ["a", "b", "c", "d"]);
        assert_eq!(lines("a\r\n"), ["a"]);
        assert_eq!(lines("a\r\n\r\nb"), ["a", "", "b"]);
        assert_eq!(lines(""), Vec::<&str>::new());
        assert_eq!(lines("\n"), [""]);
    }

    #[test]
    fn line_matching_edge_cases() {
        assert_eq!(match_line("Language=en"), Some(("Language", "en")));
        assert_eq!(match_line("  Language = de  "), Some(("Language", "de")));
        assert_eq!(match_line("foo=a=b"), Some(("foo", "a=b")));
        assert_eq!(match_line("\tTab\t=\tx y \t"), Some(("Tab", "x y")));
        assert_eq!(match_line("empty="), None);
        assert_eq!(match_line("=nokey"), None);
        assert_eq!(match_line("# comment"), None);
        assert_eq!(match_line("a= "), Some(("a", " ")));
        assert_eq!(match_line("a = "), Some(("a", " ")));
        assert_eq!(match_line("  =x"), Some((" ", "x")));
        assert_eq!(match_line("a=="), Some(("a", "=")));
        assert_eq!(match_line("ü=ö"), Some(("ü", "ö")));
    }

    #[test]
    fn duplicate_key_is_unreadable() {
        assert_eq!(
            Settings::parse(b"Language=en\nMute=Off\nLanguage=jp\n"),
            None
        );
        // the same key in another case is another key
        assert!(Settings::parse(b"Language=en\nlanguage=jp\n").is_some());
    }

    #[test]
    fn set_keeps_order() {
        let mut s = Settings::parse(b"B=1\nA=2\n").unwrap();
        s.set("A", "3");
        s.set("C", "4");
        assert_eq!(s.to_bytes(), b"B=1\r\nA=3\r\nC=4\r\n");
    }

    #[test]
    fn encodings() {
        let s = Settings::parse(b"\xef\xbb\xbfLanguage=jp\nBad=a\xffb\n").unwrap();
        assert_eq!(s.get("Language"), Some("jp"));
        assert_eq!(s.get("Bad"), Some("a\u{fffd}b"));
        let utf16: Vec<u8> = [0xff, 0xfe]
            .into_iter()
            .chain("Mute=On\r\n".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(Settings::parse(&utf16).unwrap().get("Mute"), Some("On"));
    }
}
