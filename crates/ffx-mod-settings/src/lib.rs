//! Mods' settings for players (docs/mods.md, "Settings for players to
//! change"): what the launcher and the in-game mod window show and write.
//!
//! - [`schema`]: a mod's `settings.default.toml` as groups of settings,
//!   each with its label, help text and kind, from the comments and the
//!   `# @` hints above it.
//! - [`values`]: the values of a settings file.
//! - [`write_changes`]: a settings file with some values changed, line by
//!   line, so its comments and layout stay.
//! - [`ModsFile`]: `mods.toml`, the mods' order and the ones turned off.

use std::collections::BTreeMap;

/// A setting's value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `true`/`false`.
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// A number with a fraction.
    Float(f64),
    /// A string.
    Str(String),
}

impl Value {
    /// As TOML writes it.
    #[must_use]
    pub fn to_toml(&self) -> String {
        match self {
            Self::Bool(b) => b.to_string(),
            Self::Int(i) => i.to_string(),
            Self::Float(f) => {
                let s = f.to_string();
                if s.contains(['.', 'e', 'E', 'n', 'i']) {
                    s
                } else {
                    format!("{s}.0")
                }
            }
            Self::Str(s) => toml::Value::String(s.clone()).to_string(),
        }
    }

    /// The number, for a number.
    #[must_use]
    #[allow(clippy::cast_precision_loss)] // settings' numbers are small
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(i) => Some(*i as f64),
            Self::Float(f) => Some(*f),
            _ => None,
        }
    }

    fn from_toml(v: &toml::Value) -> Option<Self> {
        Some(match v {
            toml::Value::Boolean(b) => Self::Bool(*b),
            toml::Value::Integer(i) => Self::Int(*i),
            toml::Value::Float(f) => Self::Float(*f),
            toml::Value::String(s) => Self::Str(s.clone()),
            _ => return None,
        })
    }
}

/// How a setting is shown.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// A checkbox.
    Bool,
    /// One of these values, each with the name shown.
    Choice(Vec<(String, String)>),
    /// A number: a slider when it has a range.
    Number {
        /// `@range`'s ends.
        range: Option<(f64, f64)>,
        /// `@step`.
        step: Option<f64>,
        /// Whether the default is a whole number (written without a fraction).
        integer: bool,
    },
    /// A text field.
    Text,
}

/// One setting.
#[derive(Debug, Clone, PartialEq)]
pub struct Setting {
    /// Its table (`frames.speed`; empty at the top).
    pub table: String,
    /// Its key.
    pub key: String,
    /// The name shown.
    pub label: String,
    /// The comment above it, without the hints.
    pub help: String,
    /// How it's shown.
    pub kind: Kind,
    /// Its default.
    pub default: Value,
    /// `@advanced` (or its group's).
    pub advanced: bool,
    /// `@restart`: takes effect at the next start.
    pub restart: bool,
}

/// A table's settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    /// The table (empty: the keys before the first table).
    pub table: String,
    /// The name shown.
    pub label: String,
    /// `@advanced`.
    pub advanced: bool,
    /// Its settings, in file order (`@hidden` ones left out).
    pub settings: Vec<Setting>,
}

/// A key's name as a label: `_` as spaces, the first letter upper case.
fn humanize(key: &str) -> String {
    let s = key.replace('_', " ");
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// The hints and the help text of a comment block.
#[derive(Debug, Default)]
struct Comment {
    help: Vec<String>,
    label: Option<String>,
    choices: Option<Vec<(String, String)>>,
    range: Option<(f64, f64)>,
    step: Option<f64>,
    advanced: bool,
    hidden: bool,
    restart: bool,
}

impl Comment {
    fn add(&mut self, text: &str) {
        let Some(hint) = text.strip_prefix('@') else {
            self.help.push(text.to_string());
            return;
        };
        let (name, rest) = hint.split_once(' ').unwrap_or((hint, ""));
        let rest = rest.trim();
        match name {
            "label" => self.label = Some(rest.to_string()),
            "choices" => {
                self.choices = Some(
                    rest.split('|')
                        .map(str::trim)
                        .filter(|c| !c.is_empty())
                        .map(|c| match c.split_once('=') {
                            Some((v, l)) => (v.trim().to_string(), l.trim().to_string()),
                            None => (c.to_string(), c.to_string()),
                        })
                        .collect(),
                );
            }
            "range" => {
                let mut n = rest
                    .split_whitespace()
                    .filter_map(|x| x.parse::<f64>().ok());
                if let (Some(a), Some(b)) = (n.next(), n.next()) {
                    self.range = Some((a, b));
                }
            }
            "step" => self.step = rest.parse().ok(),
            "advanced" => self.advanced = true,
            "hidden" => self.hidden = true,
            "restart" => self.restart = true,
            _ => {}
        }
    }
}

/// `[a.b]` → `a.b`.
fn table_header(line: &str) -> Option<&str> {
    let t = line.trim();
    t.strip_prefix('[')
        .and_then(|r| r.strip_suffix(']'))
        .filter(|r| !r.starts_with('['))
        .map(str::trim)
}

/// `key = value` → the key and the value (a one-line TOML value).
fn key_value(line: &str) -> Option<(String, Value)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with('[') {
        return None;
    }
    let (k, _) = t.split_once('=')?;
    let doc: toml::Table = toml::from_str(t).ok()?;
    let key = k.trim().trim_matches('"').to_string();
    let v = doc.get(&key)?;
    Some((key, Value::from_toml(v)?))
}

/// A mod's settings as its `settings.default.toml` describes them.
#[must_use]
pub fn schema(defaults: &str) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut hidden_group = false;
    let mut comment = Comment::default();
    let mut group = Group {
        table: String::new(),
        label: String::new(),
        advanced: false,
        settings: Vec::new(),
    };
    for line in defaults.lines() {
        let t = line.trim();
        if let Some(text) = t.strip_prefix('#') {
            comment.add(text.strip_prefix(' ').unwrap_or(text).trim_end());
            continue;
        }
        if t.is_empty() {
            comment = Comment::default();
            continue;
        }
        if let Some(table) = table_header(t) {
            if !group.settings.is_empty() && !hidden_group {
                groups.push(group);
            }
            let c = std::mem::take(&mut comment);
            hidden_group = c.hidden;
            let last = table.rsplit('.').next().unwrap_or(table);
            group = Group {
                table: table.to_string(),
                label: c.label.unwrap_or_else(|| humanize(last)),
                advanced: c.advanced,
                settings: Vec::new(),
            };
            continue;
        }
        if let Some((key, default)) = key_value(t) {
            let c = std::mem::take(&mut comment);
            if c.hidden {
                continue;
            }
            let kind = match (&default, c.choices) {
                (Value::Bool(_), _) => Kind::Bool,
                (Value::Str(_), Some(ch)) => Kind::Choice(ch),
                (Value::Str(_), None) => Kind::Text,
                (Value::Int(_) | Value::Float(_), _) => Kind::Number {
                    range: c.range,
                    step: c.step,
                    integer: matches!(default, Value::Int(_)),
                },
            };
            group.settings.push(Setting {
                table: group.table.clone(),
                label: c.label.unwrap_or_else(|| humanize(&key)),
                key,
                help: c.help.join(" ").trim().to_string(),
                kind,
                default,
                advanced: c.advanced || group.advanced,
                restart: c.restart,
            });
        }
    }
    if !group.settings.is_empty() && !hidden_group {
        groups.push(group);
    }
    groups
}

/// The values of a settings file by (table, key).
#[must_use]
pub fn values(text: &str) -> BTreeMap<(String, String), Value> {
    let mut out = BTreeMap::new();
    let mut table = String::new();
    for line in text.lines() {
        if let Some(t) = table_header(line) {
            table = t.to_string();
        } else if let Some((k, v)) = key_value(line) {
            out.insert((table.clone(), k), v);
        }
    }
    out
}

/// `text` with the values in `changes` set: a key's line keeps its place,
/// its indentation and a comment after the value; a key the file lacks is
/// added at the end of its table (the table at the file's end when it has
/// none).
#[must_use]
pub fn write_changes(text: &str, changes: &[(String, String, Value)]) -> String {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    for (table, key, value) in changes {
        let mut current = String::new();
        let mut table_end: Option<usize> = table.is_empty().then_some(0);
        let mut done = false;
        for (i, line) in lines.iter_mut().enumerate() {
            if let Some(t) = table_header(line) {
                current = t.to_string();
                if current == *table {
                    table_end = Some(i + 1);
                }
                continue;
            }
            if current != *table {
                continue;
            }
            // after the table's last key: comments below it may belong to
            // the next table
            if let Some((k, _)) = key_value(line) {
                table_end = Some(i + 1);
                if k == *key {
                    let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
                    let tail = trailing_comment(line);
                    *line = format!("{indent}{key} = {}{tail}", value.to_toml());
                    done = true;
                    break;
                }
            }
        }
        if done {
            continue;
        }
        let line = format!("{key} = {}", value.to_toml());
        match table_end {
            Some(at) => lines.insert(at, line),
            None => {
                if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                    lines.push(String::new());
                }
                lines.push(format!("[{table}]"));
                lines.push(line);
            }
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// A `# comment` after a value on its line (with the spaces before it),
/// outside strings.
fn trailing_comment(line: &str) -> String {
    let Some(eq) = line.find('=') else {
        return String::new();
    };
    let mut quote: Option<char> = None;
    for (i, c) in line[eq..].char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '#') => {
                let at = eq + i;
                let start = line[..at].trim_end().len();
                return line[start..].to_string();
            }
            _ => {}
        }
    }
    String::new()
}

/// `mods.toml`: the order mods load in and the ones turned off (ffx-rust's
/// `mods::Config`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct ModsFile {
    /// The order (ids); the rest follow by id.
    pub order: Vec<String>,
    /// The mods that don't run.
    pub disabled: Vec<String>,
}

impl ModsFile {
    /// From the file's text (unreadable: the defaults).
    #[must_use]
    pub fn parse(text: &str) -> Self {
        toml::from_str(text).unwrap_or_default()
    }

    /// Turns `id` on or off.
    pub fn set_enabled(&mut self, id: &str, on: bool) {
        self.disabled.retain(|d| d != id);
        if !on {
            self.disabled.push(id.to_string());
            self.disabled.sort();
        }
    }

    /// Whether `id` runs, given its `mod.toml`'s `enabled` (`manifest_on`).
    #[must_use]
    pub fn enabled(&self, id: &str, manifest_on: bool) -> bool {
        !self.disabled.iter().any(|d| d == id)
            && (manifest_on || self.order.iter().any(|o| o == id))
    }

    /// The file's text.
    #[must_use]
    pub fn to_text(&self) -> String {
        let list = |v: &[String]| {
            v.iter()
                .map(|s| Value::Str(s.clone()).to_toml())
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!(
            "# ffx-rust's mods (docs/mods.md): the order they load in, and the ones turned off.\n\
             order = [{}]\ndisabled = [{}]\n",
            list(&self.order),
            list(&self.disabled)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULTS: &str = "# header comment

# @label General
[frames]
# The whole mod.
# @label On
enabled = true
# How fast.
# @choices game=The game's | monitor=Monitor
target = \"monitor\"
# A rate, 10 to 1000.
# @range 10 1000
# @step 1
fixed_fps = 120.0
# @hidden
secret = 3

# @advanced
[frames.budget]
max_ticks = 100 # the most
";

    #[test]
    fn the_hints_make_the_controls() {
        let g = schema(DEFAULTS);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].label, "General");
        assert_eq!(g[0].settings.len(), 3);
        let on = &g[0].settings[0];
        assert_eq!(
            (on.label.as_str(), on.help.as_str()),
            ("On", "The whole mod.")
        );
        assert_eq!(on.kind, Kind::Bool);
        assert_eq!(
            g[0].settings[1].kind,
            Kind::Choice(vec![
                ("game".into(), "The game's".into()),
                ("monitor".into(), "Monitor".into())
            ])
        );
        assert_eq!(
            g[0].settings[2].kind,
            Kind::Number {
                range: Some((10.0, 1000.0)),
                step: Some(1.0),
                integer: false
            }
        );
        assert_eq!(g[1].label, "Budget");
        assert!(g[1].advanced && g[1].settings[0].advanced);
        assert_eq!(g[1].settings[0].label, "Max ticks");
    }

    #[test]
    fn changes_keep_the_comments() {
        let changes = [
            (
                "frames".to_string(),
                "target".to_string(),
                Value::Str("fixed".into()),
            ),
            (
                "frames.budget".to_string(),
                "max_ticks".to_string(),
                Value::Int(50),
            ),
            (
                "frames".to_string(),
                "new_key".to_string(),
                Value::Float(2.0),
            ),
            ("other".to_string(), "x".to_string(), Value::Bool(false)),
        ];
        let out = write_changes(DEFAULTS, &changes);
        assert!(out.contains(
            "# How fast.\n# @choices game=The game's | monitor=Monitor\ntarget = \"fixed\"\n"
        ));
        assert!(out.contains("max_ticks = 50 # the most"));
        assert!(out.contains("secret = 3\nnew_key = 2.0\n"));
        assert!(out.ends_with("[other]\nx = false\n"));
        let v = values(&out);
        assert_eq!(
            v[&("frames".into(), "target".into())],
            Value::Str("fixed".into())
        );
        assert_eq!(
            v[&("frames.budget".into(), "max_ticks".into())],
            Value::Int(50)
        );
    }

    #[test]
    fn mods_file() {
        let mut m = ModsFile::parse("order = [\"a\"]\ndisabled = [\"b\"]\n");
        assert!(m.enabled("a", false) && !m.enabled("b", true) && m.enabled("c", true));
        m.set_enabled("b", true);
        m.set_enabled("c", false);
        assert_eq!(ModsFile::parse(&m.to_text()), m);
        assert!(!m.enabled("c", true));
    }

    #[test]
    fn fps_unlocks_settings() {
        let g = schema(include_str!(
            "../../../mods/fps-unlock/settings.default.toml"
        ));
        let labels: Vec<&str> = g.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(labels[..3], ["General", "Speed", "Smooth movement"]);
        let target = g[0].settings.iter().find(|s| s.key == "target").unwrap();
        assert_eq!(target.label, "Frame rate");
        assert!(matches!(&target.kind, Kind::Choice(c) if c.len() == 4));
        assert!(g.iter().filter(|g| g.advanced).count() >= 3);
    }
}
