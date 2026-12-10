//! The audio coverage map: which FMOD Designer events the game's data
//! holds and which of them a run started (`docs/formats/audio-platform.md`,
//! "Audio coverage map"). The event list is read from the player's own
//! game files at run time; the run's side is the host's event trace
//! (`FFX_HOST_EVENT_TRACE=1`, [`crate::replay::Engine::trace`]).

use std::collections::BTreeSet;

use crate::fev::{Group, Project};

/// What an event is for, by where it lives in the data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// `sound_pc/music` (the remastered soundtrack, group `music`).
    Music,
    /// `sound_pc/voice` (group `voice`).
    Voice,
    /// An SFX project's group `loop`: looping sounds (ambience, engines,
    /// held effects).
    SfxLoop,
    /// An SFX project's group `nonloop`: one-shot effects.
    SfxOneShot,
}

impl Kind {
    /// The report's label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Kind::Music => "music",
            Kind::Voice => "voice",
            Kind::SfxLoop => "sfx loop (ambience, held)",
            Kind::SfxOneShot => "sfx one-shot",
        }
    }
}

/// The kind of an event from its project's path in the archive and its
/// group's name. `None` for a path that is no sound project.
#[must_use]
pub fn kind(path: &str, group: &str) -> Option<Kind> {
    let p = path.to_ascii_lowercase();
    if p.contains("/voice/") {
        Some(Kind::Voice)
    } else if p.contains("/music") {
        Some(Kind::Music)
    } else if p.contains("/sfx/") {
        Some(if group == "loop" {
            Kind::SfxLoop
        } else {
            Kind::SfxOneShot
        })
    } else {
        None
    }
}

/// An event's key as the trace writes it: `project/group/name`.
#[must_use]
pub fn key(project: &str, group: &str, name: &str) -> String {
    format!("{project}/{group}/{name}")
}

/// Every event of a project as `(group, name)`, nested groups included
/// (a nested group's own name; the game creates events by its direct group).
#[must_use]
pub fn events(p: &Project) -> Vec<(String, String)> {
    fn walk(g: &Group, out: &mut Vec<(String, String)>) {
        out.extend(g.events.iter().map(|e| (g.name.clone(), e.name.clone())));
        for c in &g.groups {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    for g in &p.groups {
        walk(g, &mut out);
    }
    out
}

/// The key of a trace line that says an event started, from
/// `fmod: update N: start project/group/name (project X ms, sample Y ms)`
/// (the `fmod: ` prefix is the host log's and optional here).
#[must_use]
pub fn started(line: &str) -> Option<&str> {
    let rest = line.split_once(": start ")?.1;
    let key = rest.split_once(" (project ").map_or(rest, |(k, _)| k);
    (key.matches('/').count() == 2).then_some(key.trim())
}

/// The keys every trace line of `text` started.
#[must_use]
pub fn reached(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(started)
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_follow_the_archive_layout() {
        assert_eq!(kind("sound_pc/music/ffx_music.fev", "music"), Some(Kind::Music));
        assert_eq!(kind("sound_pc/music_ps2/x.fev", "music"), Some(Kind::Music));
        assert_eq!(kind("sound_pc/voice/us/v.fev", "voice"), Some(Kind::Voice));
        assert_eq!(kind("sound_pc/sfx/us/0303.fev", "loop"), Some(Kind::SfxLoop));
        assert_eq!(kind("sound_pc/sfx/jp/0303.fev", "nonloop"), Some(Kind::SfxOneShot));
        assert_eq!(kind("sound_pc/other/0303.fev", "nonloop"), None);
    }

    #[test]
    fn a_trace_line_names_the_event_it_started() {
        let line = "fmod: update 12: start 0303/nonloop/9003 (project 400 ms, sample 400 ms)";
        assert_eq!(started(line), Some("0303/nonloop/9003"));
        assert_eq!(started("update 3: end 0303/nonloop/9003"), None);
        assert_eq!(started("update 3: not found 0303/loop/1"), None);
        let text = format!("{line}\n{line}\nnoise\nupdate 9: start ffx_music/music/1_02 (project 1 ms, sample 1 ms)");
        let got = reached(&text);
        assert_eq!(got.len(), 2);
        assert!(got.contains("ffx_music/music/1_02"));
    }
}
