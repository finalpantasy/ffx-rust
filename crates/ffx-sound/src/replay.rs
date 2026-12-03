//! Replays an FMOD call log (`FFX_FMOD_LOG`, `crates/ffx-hook/src/fmod_log.rs`)
//! through [`crate::mixer`]: the offline engine M5's mixer is measured
//! with. The log must carry the capture's update notes
//! (`# update <n> <dsp clock> <result>`, written with `FFX_AUDIO_WAV`): each
//! one mixes one block, after the calls logged before it.
//!
//! What it follows: projects loaded (`EventSystem::load`), groups
//! (`EventProject::getGroup`), event instances (`EventGroup::getEventByIndex`,
//! `getEvent`), their `start`, `stop`, `setVolume`, `setPaused`, the channel
//! pan (`getChannelGroup` -> `getChannel` -> `Channel::setPan`) and the Shout
//! bank (`System::createSound`, `Sound::getSubSound`, `System::playSound`,
//! `Channel::setVolume`). The movie's user stream is left out.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::fev::Project;
use crate::fsb::{Bank, Sample};
use crate::mixer::{BLOCK, Voice, Wave};

/// Reads a game file by its path below `Sound_PC/` (lower case, `/`).
pub trait Files {
    fn read(&mut self, path: &str) -> Option<Arc<Vec<u8>>>;
    /// `len` bytes of a file from `at` (the banks are read in parts: the
    /// music bank alone is 554 MB, too big for the game's 32-bit process).
    fn read_range(&mut self, path: &str, at: usize, len: usize) -> Option<Vec<u8>> {
        self.read(path)
            .and_then(|b| b.get(at..at + len).map(<[u8]>::to_vec))
    }
}

/// Decoded waves kept for reuse, in bytes of PCM, beyond which the ones no
/// voice plays are dropped.
const WAVE_CACHE: usize = 192 << 20;

/// One logged call.
#[derive(Debug, Clone, Default)]
pub struct Call {
    pub frame: u32,
    pub function: String,
    pub args: Vec<u32>,
    pub result: u32,
    /// `o<i>`: the word argument `i` pointed at after the call.
    pub outs: Vec<(usize, u32)>,
    /// `s<i>`: the string argument `i` pointed at.
    pub strings: Vec<(usize, String)>,
}

impl Call {
    fn out(&self, i: usize) -> Option<u32> {
        self.outs.iter().find(|(k, _)| *k == i).map(|(_, v)| *v)
    }
    fn string(&self, i: usize) -> Option<&str> {
        self.strings
            .iter()
            .find(|(k, _)| *k == i)
            .map(|(_, v)| v.as_str())
    }
    fn arg(&self, i: usize) -> u32 {
        self.args.get(i).copied().unwrap_or(0)
    }
}

/// A log entry.
#[derive(Debug, Clone)]
pub enum Entry {
    Call(Call),
    /// `# update <n> <dsp clock> <result>`.
    Update {
        n: u64,
        clock: u64,
    },
}

/// The short name of a decorated FMOD export: `Event::start`.
fn short(name: &str) -> String {
    let Some(rest) = name.strip_prefix('?') else {
        return name.to_owned();
    };
    let mut parts = rest.split('@');
    match (parts.next(), parts.next()) {
        (Some(m), Some(c)) if !c.is_empty() => format!("{c}::{m}"),
        _ => name.to_owned(),
    }
}

/// Parses a log.
#[must_use]
pub fn parse(text: &str) -> Vec<Entry> {
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# fn ") {
            let mut w = rest.split(' ');
            if let (Some(i), Some(name)) = (w.next().and_then(|i| i.parse().ok()), w.next_back()) {
                names.insert(i, short(name));
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("# update ") {
            let mut w = rest.split(' ').map(str::parse::<u64>);
            if let (Some(Ok(n)), Some(Ok(clock))) = (w.next(), w.next()) {
                out.push(Entry::Update { n, clock });
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let w: Vec<&str> = line.splitn(10, ' ').collect();
        if w.len() < 9 {
            continue;
        }
        let hex = |s: &str| u32::from_str_radix(s, 16).unwrap_or(0);
        let mut call = Call {
            frame: w[2].parse().unwrap_or(0),
            function: w[5]
                .parse()
                .ok()
                .and_then(|i| names.get(&i).cloned())
                .unwrap_or_default(),
            args: if w[7] == "-" {
                Vec::new()
            } else {
                w[7].split(',').map(hex).collect()
            },
            result: hex(w[8]),
            ..Call::default()
        };
        // each value follows a space (the first one too)
        let rest = format!(" {}", w.get(9).copied().unwrap_or(""));
        let mut r = rest.as_str();

        while let Some(at) = r.find(' ') {
            r = &r[at + 1..];
            if let Some(o) = r.strip_prefix('o') {
                if let Some((k, v)) = o.split_once('=') {
                    let v = v.split(' ').next().unwrap_or("");
                    if let Ok(k) = k.parse() {
                        call.outs.push((k, hex(v)));
                    }
                }
            } else if let Some(s) = r.strip_prefix('s')
                && let Some((k, v)) = s.split_once("=\"")
                && let Ok(k) = k.parse()
            {
                let mut text = String::new();
                let mut chars = v.chars();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => text.extend(chars.next()),
                        '"' => break,
                        c => text.push(c),
                    }
                }
                call.strings.push((k, text));
            }
        }
        out.push(Entry::Call(call));
    }
    out
}

/// The game's path of a sound file, below `Sound_PC/`, lower case.
fn sound_path(path: &str) -> String {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    match lower.find("sound_pc/") {
        Some(at) => lower[at + "sound_pc/".len()..].to_owned(),
        None => lower,
    }
}

struct LoadedProject {
    project: Project,
    /// Bank path (below `Sound_PC/`).
    bank: String,
}

enum IndexedWaveSource {
    Cached(Arc<Wave>),
    Sample(Sample),
    ReadBank,
    MissingSample,
}

/// The event and the minimum bank data needed to prepare its wave without
/// holding the engine lock.
pub struct IndexedEventPlan {
    bank: String,
    sample: u32,
    oneshot: bool,
    base: f32,
    length_ms: u32,
    project: u32,
    source: IndexedWaveSource,
    label: Option<String>,
}

/// The result of reading and decoding an indexed event's wave.
pub struct PreparedIndexedEvent {
    bank: String,
    sample: u32,
    oneshot: bool,
    base: f32,
    length_ms: u32,
    project: u32,
    wave: Option<Arc<Wave>>,
    bank_metadata: Option<Bank>,
    label: Option<String>,
}

fn read_bank(files: &mut impl Files, path: &str) -> Option<Bank> {
    let first = files.read_range(path, 0, 0x3c)?;
    let head = files.read_range(path, 0, Bank::head_len(&first)?)?;
    Bank::parse_head(&head).ok()
}

fn decode_wave(sample: &Sample, data: &[u8]) -> Arc<Wave> {
    let pcm = crate::ima::decode(data, sample.channels, sample.frames);
    Arc::new(Wave {
        frames: u32::try_from(pcm.len() / usize::from(sample.channels)).unwrap_or(0),
        pcm,
        channels: sample.channels,
        rate: sample.rate,
        looped: sample.looped,
    })
}

impl IndexedEventPlan {
    /// Reads and decodes the requested wave. Call this after releasing the
    /// engine lock, then pass its result to [`Engine::install_indexed_event`].
    pub fn prepare(self, files: &mut impl Files) -> PreparedIndexedEvent {
        let mut prepared = PreparedIndexedEvent {
            bank: self.bank,
            sample: self.sample,
            oneshot: self.oneshot,
            base: self.base,
            length_ms: self.length_ms,
            project: self.project,
            wave: None,
            bank_metadata: None,
            label: self.label,
        };

        let sample = match self.source {
            IndexedWaveSource::Cached(wave) => {
                prepared.wave = Some(wave);
                return prepared;
            }
            IndexedWaveSource::Sample(sample) => sample,
            IndexedWaveSource::ReadBank => {
                let Some(bank) = read_bank(files, &prepared.bank) else {
                    return prepared;
                };
                let Some(sample) = bank.samples.get(prepared.sample as usize).cloned() else {
                    prepared.bank_metadata = Some(bank);
                    return prepared;
                };
                prepared.bank_metadata = Some(bank);
                sample
            }
            IndexedWaveSource::MissingSample => return prepared,
        };

        let Some(data) = files.read_range(&prepared.bank, sample.data.start, sample.data.len())
        else {
            return prepared;
        };
        prepared.wave = Some(decode_wave(&sample, &data));
        prepared
    }
}

#[derive(Clone)]
struct Instance {
    wave: Arc<Wave>,
    oneshot: bool,
    /// The event's own volume (FEV).
    base: f32,
    /// The game's `setVolume`.
    volume: f32,
    /// The game's `Channel::setPan` (`None`: never called).
    pan: Option<f32>,
    paused: bool,
    voice: Option<u64>,
    /// The wave's length (FEV), for `Event::getInfo`.
    length_ms: u32,
    /// The project's handle.
    project: u32,
}

/// What `Event::getState` answers (FMOD Ex's bits, measured with
/// fmod-probe): ready, playing (0x08) with its channels playing (0x10).
pub const STATE_READY: u32 = 1;
pub const STATE_PLAYING: u32 = 0x18;
/// The last block is mixed, the end callbacks are still to come.
pub const STATE_ENDING: u32 = 0x08;
/// `FMOD_EVENT_CALLBACKTYPE_SOUNDDEF_END`, `..._EVENTFINISHED`.
pub const CALLBACK_SOUNDDEF_END: u32 = 2;
pub const CALLBACK_EVENTFINISHED: u32 = 4;

/// The engine: the log's FMOD state and the voices.
pub struct Engine<F: Files> {
    files: F,
    projects: HashMap<u32, LoadedProject>,
    groups: HashMap<u32, (u32, String)>,
    events: HashMap<u32, Instance>,
    channel_groups: HashMap<u32, u32>,
    channels: HashMap<u32, Target>,
    sounds: HashMap<u32, (String, Option<u32>)>,
    waves: HashMap<(String, u32), Arc<Wave>>,
    banks: HashMap<String, Bank>,
    /// Playing voices by start order (the mix order).
    voices: BTreeMap<u64, Voice>,
    next_voice: u64,
    /// The instance each voice plays.
    owners: HashMap<u64, u32>,
    /// Instances whose wave ended, with the update it ended in.
    ending: Vec<(u32, u64)>,
    callbacks: Vec<(u32, u32)>,
    /// FMOD channel index per voice, and the free ones.
    slots: HashMap<u64, u16>,
    free: std::collections::BTreeSet<u16>,
    /// `getChannel` handles whose index matched the allocator, and didn't.
    pub channel_checks: (u32, u32),
    /// The event log, when on (`Some`): one line per event started, ended
    /// or asked for and missing, with the update it happened in and the
    /// event's `project/group/name`. The host turns it on for
    /// `FFX_HOST_EVENT_TRACE` (docs/voice-language.md) and takes the lines.
    pub trace: Option<Vec<String>>,
    /// `project/group/name` of each instance, kept only while [`Engine::trace`] is on.
    labels: HashMap<u32, String>,
    /// The mixed output, interleaved stereo.
    pub out: Vec<f32>,
    /// Updates mixed.
    pub updates: u64,
    /// Calls the engine did not follow, by function (for the report).
    pub ignored: HashMap<String, u32>,
    /// FMOD's stereo speaker mode, as on a real stereo device (pans and
    /// mono waves, [`Voice::pan_gains`]); `false`: the raw mode the
    /// capture runs in (the audio replays compare that). For voices
    /// started after it is set.
    pub stereo: bool,
}

#[derive(Clone, Copy)]
enum Target {
    Event(u32),
    /// A channel the game played a Shout subsound on: its voice.
    Shout(Option<u64>),
}

impl<F: Files> Engine<F> {
    pub fn new(files: F) -> Self {
        Self {
            files,
            projects: HashMap::new(),
            groups: HashMap::new(),
            events: HashMap::new(),
            channel_groups: HashMap::new(),
            channels: HashMap::new(),
            sounds: HashMap::new(),
            waves: HashMap::new(),
            banks: HashMap::new(),
            voices: BTreeMap::new(),
            next_voice: 0,
            owners: HashMap::new(),
            ending: Vec::new(),
            callbacks: Vec::new(),
            slots: HashMap::new(),
            free: (0..128).collect(),
            channel_checks: (0, 0),
            trace: None,
            labels: HashMap::new(),
            out: Vec::new(),
            updates: 0,
            ignored: HashMap::new(),
            stereo: false,
        }
    }

    fn bank(&mut self, path: &str) -> Option<&Bank> {
        if !self.banks.contains_key(path) {
            let bank = read_bank(&mut self.files, path)?;
            self.banks.insert(path.to_owned(), bank);
        }
        self.banks.get(path)
    }

    fn wave(&mut self, bank: &str, index: u32) -> Option<Arc<Wave>> {
        let key = (bank.to_owned(), index);
        if let Some(w) = self.waves.get(&key) {
            return Some(w.clone());
        }
        let Some(s) = self
            .bank(bank)
            .and_then(|b| b.samples.get(index as usize))
            .cloned()
        else {
            return None;
        };
        let Some(data) = self.files.read_range(bank, s.data.start, s.data.len()) else {
            return None;
        };
        let w = decode_wave(&s, &data);
        self.cache_wave(key, w.clone());
        Some(w)
    }

    fn cache_wave(&mut self, key: (String, u32), wave: Arc<Wave>) {
        self.waves.insert(key, wave);
        let bytes: usize = self.waves.values().map(|w| w.pcm.len() * 2).sum();
        if bytes > WAVE_CACHE {
            self.waves.retain(|_, w| Arc::strong_count(w) > 1);
        }
    }

    fn install_instance(
        &mut self,
        project: u32,
        handle: u32,
        wave: Arc<Wave>,
        oneshot: bool,
        base: f32,
        length_ms: u32,
    ) {
        // FMOD returns an existing instance handle; its voice keeps playing
        // until the next `start` or `stop`.
        let voice = self.events.get(&handle).and_then(|i| i.voice);
        self.events.insert(
            handle,
            Instance {
                wave,
                oneshot,
                base,
                volume: 1.0,
                pan: None,
                paused: false,
                voice,
                length_ms,
                project,
            },
        );
    }

    fn new_instance(&mut self, project: u32, group: &str, index: u32, handle: u32) {
        let Some(p) = self.projects.get(&project) else {
            return;
        };
        let Some(ev) = p
            .project
            .group(group)
            .and_then(|g| g.events.get(index as usize))
        else {
            return;
        };
        let Some((wave, oneshot)) = p.project.wave(ev) else {
            return;
        };
        let (bank, sample, base, length_ms) =
            (p.bank.clone(), wave.index, ev.volume, wave.length_ms);
        let label = self
            .trace
            .is_some()
            .then(|| format!("{}/{group}/{}", p.project.name, ev.name));
        let Some(wave) = self.wave(&bank, sample) else {
            if let (Some(t), Some(label)) = (self.trace.as_mut(), label) {
                t.push(format!("update {}: no wave for {label}", self.updates));
            }
            return;
        };
        if let Some(label) = label {
            self.labels.insert(handle, label);
        }
        self.install_instance(project, handle, wave, oneshot, base, length_ms);
    }

    /// Plans an indexed event without reading files. Prepare the returned
    /// request outside the engine lock, then install it under the lock.
    /// Project, group, and file callback mutations must stay serialized from
    /// planning through installation; `update_frames` may run between phases.
    pub fn plan_indexed_event(&self, group_handle: u32, index: u32) -> Option<IndexedEventPlan> {
        let (project, group) = self.groups.get(&group_handle)?;
        let loaded = self.projects.get(project)?;
        let event = loaded
            .project
            .group(group)
            .and_then(|g| g.events.get(index as usize))?;
        let (event_wave, oneshot) = loaded.project.wave(event)?;
        let (bank, sample, base, length_ms) = (
            loaded.bank.clone(),
            event_wave.index,
            event.volume,
            event_wave.length_ms,
        );
        let key = (bank.clone(), sample);
        let source = if let Some(wave) = self.waves.get(&key) {
            IndexedWaveSource::Cached(wave.clone())
        } else if let Some(metadata) = self.banks.get(&bank) {
            metadata
                .samples
                .get(sample as usize)
                .cloned()
                .map_or(IndexedWaveSource::MissingSample, IndexedWaveSource::Sample)
        } else {
            IndexedWaveSource::ReadBank
        };
        Some(IndexedEventPlan {
            bank,
            sample,
            oneshot,
            base,
            length_ms,
            project: *project,
            source,
            label: self
                .trace
                .is_some()
                .then(|| format!("{}/{group}/{}", loaded.project.name, event.name)),
        })
    }

    /// Installs a prepared indexed event and caches the bank metadata and
    /// decoded wave, if their reads succeeded.
    pub fn install_indexed_event(&mut self, prepared: PreparedIndexedEvent, handle: u32) {
        let key = (prepared.bank.clone(), prepared.sample);
        if let Some(bank) = prepared.bank_metadata {
            self.banks.entry(prepared.bank.clone()).or_insert(bank);
        }
        let Some(wave) = prepared.wave else {
            if let (Some(t), Some(label)) = (self.trace.as_mut(), prepared.label) {
                t.push(format!("update {}: no wave for {label}", self.updates));
            }
            return;
        };
        if let Some(label) = prepared.label {
            self.labels.insert(handle, label);
        }
        let wave = if let Some(cached) = self.waves.get(&key) {
            cached.clone()
        } else {
            self.cache_wave(key, wave.clone());
            wave
        };
        self.install_instance(
            prepared.project,
            handle,
            wave,
            prepared.oneshot,
            prepared.base,
            prepared.length_ms,
        );
    }

    fn voice(&mut self, v: Option<u64>) -> Option<&mut Voice> {
        v.and_then(|i| self.voices.get_mut(&i))
    }

    fn add_voice(&mut self, mut voice: Voice) -> u64 {
        voice.stereo = self.stereo;
        let id = self.next_voice;
        self.next_voice += 1;
        self.voices.insert(id, voice);
        // FMOD's channel: the highest free index (checked against the
        // handles `getChannel` hands out, `channel_checks`)
        if let Some(i) = self.free.pop_last() {
            self.slots.insert(id, i);
        }
        id
    }

    fn remove_voice(&mut self, id: u64) {
        self.voices.remove(&id);
        self.owners.remove(&id);
        if let Some(i) = self.slots.remove(&id) {
            self.free.insert(i);
        }
    }

    fn apply_instance(&mut self, handle: u32) {
        let Some(i) = self.events.get(&handle).cloned() else {
            return;
        };
        if let Some(v) = self.voice(i.voice) {
            v.volume = i.base * i.volume;
            v.pan = i.pan.unwrap_or(0.0);
            v.panned = i.pan.is_some();
            v.paused = i.paused;
        }
    }

    /// Applies one call.
    #[allow(clippy::too_many_lines, clippy::many_single_char_names)] // one arm per FMOD function
    pub fn call(&mut self, c: &Call) {
        let f = c.function.as_str();
        match f {
            "EventSystem::load" => {
                if c.result != 0 {
                    return;
                }
                let (Some(name), Some(handle)) = (c.string(1), c.out(3)) else {
                    return;
                };
                let path = sound_path(name);
                let Some(bytes) = self.files.read(&path) else {
                    return;
                };
                let Ok(project) = Project::parse(&bytes) else {
                    return;
                };
                let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
                let bank = format!(
                    "{dir}/{}.fsb",
                    project
                        .banks
                        .first()
                        .map_or(String::new(), |b| b.name.to_ascii_lowercase())
                );
                self.projects
                    .insert(handle, LoadedProject { project, bank });
            }
            "EventProjectI::stopAllEvents" => {
                let project = c.arg(0);
                let voices: Vec<u64> = self
                    .events
                    .values_mut()
                    .filter(|i| i.project == project)
                    .filter_map(|i| i.voice.take())
                    .collect();
                for v in voices {
                    self.remove_voice(v);
                }
            }
            "EventProjectI::release" => {}
            "EventProjectI::getGroup" => {
                if let (Some(name), Some(g)) = (c.string(1), c.out(3)) {
                    self.groups.insert(g, (c.arg(0), name.to_owned()));
                }
            }
            "EventGroupI::getEventByIndex" => {
                if let (Some((p, g)), Some(h)) = (self.groups.get(&c.arg(0)).cloned(), c.out(3)) {
                    self.new_instance(p, &g, c.arg(1), h);
                }
            }
            "EventGroupI::getEvent" => {
                let (Some((p, g)), Some(name), Some(h)) =
                    (self.groups.get(&c.arg(0)).cloned(), c.string(1), c.out(3))
                else {
                    return;
                };
                let index = self
                    .projects
                    .get(&p)
                    .and_then(|lp| lp.project.group(&g))
                    .and_then(|gr| gr.events.iter().position(|e| e.name == name));
                if let Some(i) = index {
                    self.new_instance(p, &g, u32::try_from(i).unwrap_or(0), h);
                } else if let Some(t) = self.trace.as_mut() {
                    let project = self
                        .projects
                        .get(&p)
                        .map_or("?", |lp| lp.project.name.as_str());
                    t.push(format!(
                        "update {}: not found {project}/{g}/{name}",
                        self.updates
                    ));
                }
            }
            "Event::start" => {
                let h = c.arg(0);
                let Some(i) = self.events.get(&h).cloned() else {
                    return;
                };
                if let Some(old) = i.voice {
                    self.remove_voice(old);
                }
                if let Some(t) = self.trace.as_mut() {
                    let label = self.labels.get(&h).map_or("?", String::as_str);
                    t.push(format!(
                        "update {}: start {label} (project {} ms, sample {} ms)",
                        self.updates,
                        i.length_ms,
                        u64::from(i.wave.frames) * 1000 / u64::from(i.wave.rate.max(1))
                    ));
                }
                let v = self.add_voice(Voice::new(i.wave.clone(), !i.oneshot));
                self.owners.insert(v, h);
                self.ending.retain(|&(e, _)| e != h);
                if let Some(e) = self.events.get_mut(&h) {
                    e.voice = Some(v);
                }
                self.apply_instance(h);
            }
            "Event::stop" => {
                if let Some(e) = self.events.get_mut(&c.arg(0))
                    && let Some(v) = e.voice.take()
                {
                    self.remove_voice(v);
                }
            }
            "Event::setVolume" => {
                if let Some(e) = self.events.get_mut(&c.arg(0)) {
                    e.volume = f32::from_bits(c.arg(1));
                }
                self.apply_instance(c.arg(0));
            }
            "Event::setPaused" => {
                if let Some(e) = self.events.get_mut(&c.arg(0)) {
                    e.paused = c.arg(1) & 0xff != 0;
                }
                self.apply_instance(c.arg(0));
            }
            "Event::getChannelGroup" => {
                if let Some(g) = c.out(1) {
                    self.channel_groups.insert(g, c.arg(0));
                }
            }
            "ChannelGroup::getChannel" => {
                if let (Some(&e), Some(ch)) = (self.channel_groups.get(&c.arg(0)), c.out(2)) {
                    self.channels.insert(ch, Target::Event(e));
                    let slot = self
                        .events
                        .get(&e)
                        .and_then(|i| i.voice)
                        .and_then(|v| self.slots.get(&v).copied());
                    let logged = u16::try_from(ch >> 16).ok();
                    if slot == logged {
                        self.channel_checks.0 += 1;
                    } else {
                        self.channel_checks.1 += 1;
                    }
                }
            }
            "Channel::setPan" => match self.channels.get(&c.arg(0)).copied() {
                Some(Target::Event(e)) => {
                    if let Some(i) = self.events.get_mut(&e) {
                        i.pan = Some(f32::from_bits(c.arg(1)));
                    }
                    self.apply_instance(e);
                }
                Some(Target::Shout(v)) => {
                    if let Some(v) = self.voice(v) {
                        v.pan = f32::from_bits(c.arg(1));
                        v.panned = true;
                    }
                }
                None => {}
            },
            "System::createSound" => {
                if let (Some(name), Some(s)) = (c.string(1), c.out(4)) {
                    self.sounds.insert(s, (sound_path(name), None));
                }
            }
            "Sound::getSubSound" => {
                if let (Some((path, _)), Some(sub)) =
                    (self.sounds.get(&c.arg(0)).cloned(), c.out(2))
                {
                    self.sounds.insert(sub, (path, Some(c.arg(1))));
                }
            }
            "System::playSound" => {
                let (Some((path, Some(index))), Some(ch)) =
                    (self.sounds.get(&c.arg(2)).cloned(), c.out(4))
                else {
                    *self.ignored.entry(f.to_owned()).or_default() += 1;
                    return;
                };
                if let Some(Target::Shout(Some(old))) = self.channels.get(&ch).copied() {
                    self.remove_voice(old);
                }
                let Some(wave) = self.wave(&path, index) else {
                    return;
                };
                let mut voice = Voice::new(wave, false);
                voice.paused = c.arg(3) & 0xff != 0;
                let v = self.add_voice(voice);
                self.channels.insert(ch, Target::Shout(Some(v)));
            }
            "Channel::setVolume" => {
                if let Some(Target::Shout(v)) = self.channels.get(&c.arg(0)).copied()
                    && let Some(v) = self.voice(v)
                {
                    v.volume = f32::from_bits(c.arg(1));
                }
            }
            "Channel::setPaused" => {
                if let Some(Target::Shout(v)) = self.channels.get(&c.arg(0)).copied()
                    && let Some(v) = self.voice(v)
                {
                    v.paused = c.arg(1) & 0xff != 0;
                }
            }
            f if f.starts_with("Event::get")
                || f.starts_with("FMOD_")
                || f.starts_with("ChannelGroup::getNum")
                || f.starts_with("EventProjectI::getInfo")
                || f == "Event::setCallback" => {}
            _ => *self.ignored.entry(f.to_owned()).or_default() += 1,
        }
    }

    /// Mixes one block (one `EventSystem::update`): every voice in start
    /// order (the order FMOD sums in, measured with fmod-probe; the
    /// four audio replays match FMOD sample for sample).
    pub fn update(&mut self) {
        self.update_frames(BLOCK);
    }

    /// Mixes `frames` frames as one update: [`BLOCK`] under the capture (one
    /// FMOD tick), the game time since the last update for a real device.
    pub fn update_frames(&mut self, frames: usize) {
        let at = self.out.len();
        self.out.resize(at + 2 * frames, 0.0);
        let block = &mut self.out[at..];
        for v in self.voices.values_mut() {
            v.mix(block);
        }
        let ended: Vec<u64> = self
            .voices
            .iter()
            .filter(|(_, v)| v.ended)
            .map(|(&id, _)| id)
            .collect();
        // measured with fmod-probe: a wave whose last frame is mixed in
        // update n calls back SOUNDDEF_END in update n + 1 and
        // EVENTFINISHED in n + 2; `getState` reads 0x08 in between
        let n = self.updates;
        self.callbacks.clear();
        let mut still = Vec::new();
        for (h, at) in std::mem::take(&mut self.ending) {
            if n == at + 1 {
                self.callbacks.push((h, CALLBACK_SOUNDDEF_END));
                still.push((h, at));
            } else if n >= at + 2 {
                self.callbacks.push((h, CALLBACK_EVENTFINISHED));
            } else {
                still.push((h, at));
            }
        }
        self.ending = still;
        for id in ended {
            if let Some(h) = self.owners.get(&id).copied() {
                if let Some(t) = self.trace.as_mut() {
                    let label = self.labels.get(&h).map_or("?", String::as_str);
                    t.push(format!("update {n}: end {label}"));
                }
                if let Some(e) = self.events.get_mut(&h) {
                    e.voice = None;
                }
                self.ending.push((h, n));
            }
            self.remove_voice(id);
        }
        self.updates += 1;
    }

    /// Loads an already parsed project under `handle`, as a successful
    /// `EventSystem::load` of its `.fev` does (`bank`: the bank's path below
    /// `Sound_PC/`). For hosts and tests that build a project without a file.
    pub fn install_project(&mut self, handle: u32, project: Project, bank: &str) {
        self.projects.insert(
            handle,
            LoadedProject {
                project,
                bank: bank.to_owned(),
            },
        );
    }

    /// Whether the group (an `EventProjectI::getGroup` handle) holds an
    /// event of this name: `Some(false)` is what FMOD answers with
    /// `FMOD_ERR_EVENT_NOTFOUND` (0x59), `None` a group or project this
    /// engine does not know (it follows no loaded project). The names
    /// compare without regard to ASCII case: whether FMOD Designer's own
    /// lookup is case-sensitive is not shown by FFX.exe or the recorded
    /// runs, so a name that differs only in case still counts as held
    /// (the voice is kept, as it was before this check), and only a name
    /// no event has is answered as missing.
    #[must_use]
    pub fn has_event_named(&self, group_handle: u32, name: &str) -> Option<bool> {
        let (project, group) = self.groups.get(&group_handle)?;
        let g = self.projects.get(project)?.project.group(group)?;
        Some(g.events.iter().any(|e| e.name.eq_ignore_ascii_case(name)))
    }

    /// The event log's lines since the last call ([`Engine::trace`]).
    pub fn take_trace(&mut self) -> Vec<String> {
        self.trace.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// A project loaded under this handle.
    #[must_use]
    pub fn has_project(&self, handle: u32) -> bool {
        self.projects.contains_key(&handle)
    }

    /// The callbacks the last [`Engine::update`] raised: `(event, type)`.
    #[must_use]
    pub fn callbacks(&self) -> &[(u32, u32)] {
        &self.callbacks
    }

    /// `Event::getState` of an instance.
    #[must_use]
    pub fn state(&self, event: u32) -> u32 {
        match self.events.get(&event) {
            Some(i) if i.voice.is_some() => STATE_PLAYING,
            Some(_) if self.ending.iter().any(|&(h, _)| h == event) => STATE_ENDING,
            _ => STATE_READY,
        }
    }

    /// The wave length (ms) and whether the instance plays, for
    /// `Event::getInfo`.
    #[must_use]
    pub fn info(&self, event: u32) -> Option<(u32, bool)> {
        self.events
            .get(&event)
            .map(|i| (i.length_ms, i.voice.is_some()))
    }

    /// The instance loops (`Channel::getLoopCount` -1) or plays once (0).
    #[must_use]
    pub fn looping(&self, event: u32) -> bool {
        self.events.get(&event).is_some_and(|i| !i.oneshot)
    }

    /// Paused (`Event::getPaused`), and the game's volume (`getVolume`).
    #[must_use]
    pub fn paused_volume(&self, event: u32) -> (bool, f32) {
        self.events
            .get(&event)
            .map_or((false, 0.0), |i| (i.paused, i.volume))
    }

    /// Instances of a project still playing or ending
    /// (`EventProject::getInfo`'s `numplayingevents`).
    #[must_use]
    pub fn playing_events(&self, project: u32) -> u32 {
        let n = self
            .events
            .iter()
            .filter(|(h, i)| {
                i.project == project
                    && (i.voice.is_some() || self.ending.iter().any(|(e, _)| e == *h))
            })
            .count();
        u32::try_from(n).unwrap_or(u32::MAX)
    }

    /// The names of a bank's samples (the Shout FSB's subsounds), loaded on
    /// first use.
    pub fn sample_names(&mut self, bank: &str) -> Vec<String> {
        self.bank(bank)
            .map(|b| b.samples.iter().map(|s| s.name.clone()).collect())
            .unwrap_or_default()
    }

    /// The bank path a `System::createSound` name maps to.
    #[must_use]
    pub fn bank_path(name: &str) -> String {
        sound_path(name)
    }

    /// Replays a whole log.
    pub fn run(&mut self, log: &[Entry]) {
        for e in log {
            match e {
                Entry::Call(c) => self.call(c),
                Entry::Update { .. } => self.update(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };
    use std::time::Duration;

    use super::*;
    use crate::fev::{Bank as ProjectBank, Category, Event, Group, Layer, Project, SoundDef};

    const BANK_PATH: &str = "fixture.fsb";
    const DATA_AT: usize = 0x4c;
    const HANDLE: u32 = 99;

    struct ReadGate {
        entered: Mutex<mpsc::Sender<()>>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    #[derive(Clone)]
    struct FixtureFiles {
        bytes: Arc<Vec<u8>>,
        range_reads: Arc<AtomicUsize>,
        payload_reads: Arc<AtomicUsize>,
        missing_payload: Arc<AtomicBool>,
        gate: Option<Arc<ReadGate>>,
    }

    impl FixtureFiles {
        fn new(missing_payload: bool, gate: Option<Arc<ReadGate>>) -> Self {
            Self {
                bytes: Arc::new(fixture_bank()),
                range_reads: Arc::new(AtomicUsize::new(0)),
                payload_reads: Arc::new(AtomicUsize::new(0)),
                missing_payload: Arc::new(AtomicBool::new(missing_payload)),
                gate,
            }
        }
    }

    impl Files for FixtureFiles {
        fn read(&mut self, _path: &str) -> Option<Arc<Vec<u8>>> {
            Some(Arc::clone(&self.bytes))
        }

        fn read_range(&mut self, _path: &str, at: usize, len: usize) -> Option<Vec<u8>> {
            self.range_reads.fetch_add(1, Ordering::Relaxed);
            if at == DATA_AT {
                self.payload_reads.fetch_add(1, Ordering::Relaxed);
                if let Some(gate) = &self.gate {
                    let _ = gate.entered.lock().ok()?.send(());
                    let _ = gate
                        .release
                        .lock()
                        .ok()?
                        .recv_timeout(Duration::from_secs(5));
                }
                if self.missing_payload.load(Ordering::Relaxed) {
                    return None;
                }
            }
            let end = at.checked_add(len)?;
            self.bytes.get(at..end).map(<[u8]>::to_vec)
        }
    }

    fn fixture_bank() -> Vec<u8> {
        let mut bytes = vec![0; DATA_AT + 0x24];
        bytes[..4].copy_from_slice(b"FSB5");
        let put = |bytes: &mut [u8], at, value| {
            bytes[at..at + 4].copy_from_slice(&u32::to_le_bytes(value));
        };
        put(&mut bytes, 4, 1); // FSB5 version
        put(&mut bytes, 8, 1); // sample count
        put(&mut bytes, 12, 8); // one 64-bit sample header
        put(&mut bytes, 16, 8); // one name offset and a padded name
        put(&mut bytes, 20, 0x24); // one mono IMA block
        put(&mut bytes, 24, 7); // IMA ADPCM
        let header = (64_u64 << 34) | (8 << 1); // 64 frames, 44.1 kHz, mono
        bytes[0x3c..0x44].copy_from_slice(&header.to_le_bytes());
        bytes[0x44..0x48].copy_from_slice(&0_u32.to_le_bytes());
        bytes[0x48..0x50].copy_from_slice(b"voice\0\0\0");
        bytes[DATA_AT..DATA_AT + 2].copy_from_slice(&8000_i16.to_le_bytes());
        bytes
    }

    fn fixture_engine(files: FixtureFiles) -> Engine<FixtureFiles> {
        let event = Event {
            name: "fixture".to_owned(),
            guid: [0; 16],
            volume: 0.5,
            pitch: 0.0,
            pitch_randomization: 0.0,
            volume_randomization: 0.0,
            mode: 0,
            max_playbacks: 1,
            flags: 0,
            layers: vec![Layer {
                sound_def: 0,
                oneshot: true,
            }],
            category: "master".to_owned(),
            raw: [0; 36],
        };
        let project = Project {
            name: "fixture".to_owned(),
            version: 1,
            banks: vec![ProjectBank {
                name: "fixture".to_owned(),
                mode: 0,
                max_streams: 1,
            }],
            category: Category {
                name: "master".to_owned(),
                volume: 1.0,
                pitch: 1.0,
                children: vec![],
            },
            groups: vec![Group {
                name: "loop".to_owned(),
                groups: vec![],
                events: vec![event],
            }],
            configs: vec![],
            sound_defs: vec![SoundDef {
                name: "fixture".to_owned(),
                config: 0,
                waves: vec![crate::fev::Wave {
                    file: "voice.wav".to_owned(),
                    bank: 0,
                    index: 0,
                    length_ms: 1,
                    weight: 100,
                }],
            }],
        };
        let mut engine = Engine::new(files);
        engine.projects.insert(
            1,
            LoadedProject {
                project,
                bank: BANK_PATH.to_owned(),
            },
        );
        engine.groups.insert(7, (1, "loop".to_owned()));
        engine
    }

    fn event_call() -> Call {
        Call {
            function: "EventGroupI::getEventByIndex".to_owned(),
            args: vec![7, 0],
            outs: vec![(3, HANDLE)],
            ..Call::default()
        }
    }

    fn start_call() -> Call {
        Call {
            function: "Event::start".to_owned(),
            args: vec![HANDLE],
            ..Call::default()
        }
    }

    #[test]
    fn preparing_an_indexed_wave_does_not_hold_the_engine_lock() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let gate = Arc::new(ReadGate {
            entered: Mutex::new(entered_tx),
            release: Mutex::new(release_rx),
        });
        let files = FixtureFiles::new(false, Some(gate));
        let read_files = files.clone();
        let engine = Arc::new(Mutex::new(fixture_engine(files)));
        let plan = engine
            .lock()
            .unwrap()
            .plan_indexed_event(7, 0)
            .expect("fixture event should plan");

        let (prepared, read_blocked, mixed_while_blocked) = std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                let mut read_files = read_files;
                plan.prepare(&mut read_files)
            });
            let read_blocked = entered_rx.recv_timeout(Duration::from_secs(1)).is_ok();
            let mixed_while_blocked = if read_blocked {
                match engine.try_lock() {
                    Ok(mut state) => {
                        state.update_frames(BLOCK);
                        state.updates == 1
                    }
                    Err(_) => false,
                }
            } else {
                false
            };
            // Always release before asserting, so a regression cannot strand
            // the scoped worker or hang the test process.
            let _ = release_tx.send(());
            let prepared = worker.join().expect("preparation worker should finish");
            (prepared, read_blocked, mixed_while_blocked)
        });
        assert!(read_blocked, "the fake sample read should block");
        assert!(mixed_while_blocked, "the engine should mix during file I/O");

        {
            let mut state = engine.lock().unwrap();
            state.install_indexed_event(prepared, HANDLE);
            state.call(&start_call());
            state.update_frames(BLOCK);
        }

        let mut normal = fixture_engine(FixtureFiles::new(false, None));
        normal.update_frames(BLOCK);
        normal.call(&event_call());
        normal.call(&start_call());
        normal.update_frames(BLOCK);
        assert!(normal.out.iter().any(|sample| *sample != 0.0));
        assert_eq!(&engine.lock().unwrap().out, &normal.out);
    }

    #[test]
    fn missing_sample_data_keeps_the_parsed_bank_metadata() {
        let files = FixtureFiles::new(true, None);
        let mut engine = fixture_engine(files.clone());
        let plan = engine
            .plan_indexed_event(7, 0)
            .expect("fixture event should plan");
        let prepared = plan.prepare(&mut files.clone());
        engine.install_indexed_event(prepared, HANDLE);

        assert!(engine.banks.contains_key(BANK_PATH));
        assert!(!engine.events.contains_key(&HANDLE));
        assert_eq!(files.payload_reads.load(Ordering::Relaxed), 1);

        let reads_after_failure = files.range_reads.load(Ordering::Relaxed);
        files.missing_payload.store(false, Ordering::Relaxed);
        let retry = engine
            .plan_indexed_event(7, 0)
            .expect("fixture event should still plan after a failed read");
        let prepared = retry.prepare(&mut files.clone());
        engine.install_indexed_event(prepared, HANDLE);

        assert!(engine.events.contains_key(&HANDLE));
        assert_eq!(files.payload_reads.load(Ordering::Relaxed), 2);
        assert_eq!(
            files.range_reads.load(Ordering::Relaxed),
            reads_after_failure + 1,
            "the second request should reuse parsed bank metadata"
        );
    }
    fn named_event_call(name: &str) -> Call {
        Call {
            function: "EventGroupI::getEvent".to_owned(),
            args: vec![7],
            outs: vec![(3, HANDLE)],
            strings: vec![(1, name.to_owned())],
            ..Call::default()
        }
    }

    #[test]
    fn a_group_knows_which_events_it_holds() {
        let engine = fixture_engine(FixtureFiles::new(false, None));
        assert_eq!(engine.has_event_named(7, "fixture"), Some(true));
        // what FMOD answers `FMOD_ERR_EVENT_NOTFOUND` (0x59) to
        assert_eq!(engine.has_event_named(7, "010203ga"), Some(false));
        // a name that differs only in case is not reported missing
        assert_eq!(engine.has_event_named(7, "FIXTURE"), Some(true));
        assert_eq!(engine.has_event_named(7, "Fixture"), Some(true));
        // a group the engine never saw is not a missing event
        assert_eq!(engine.has_event_named(99, "fixture"), None);
    }

    #[test]
    fn a_planned_event_keeps_its_name_for_the_trace() {
        let files = FixtureFiles::new(false, None);
        let mut engine = fixture_engine(files.clone());
        engine.trace = Some(Vec::new());
        let plan = engine
            .plan_indexed_event(7, 0)
            .expect("fixture event plans");
        let prepared = plan.prepare(&mut files.clone());
        engine.install_indexed_event(prepared, HANDLE);
        assert_eq!(
            engine.labels.get(&HANDLE).map(String::as_str),
            Some("fixture/loop/fixture")
        );
    }

    #[test]
    fn the_event_trace_names_what_starts_ends_and_is_missing() {
        let mut engine = fixture_engine(FixtureFiles::new(false, None));
        assert!(engine.take_trace().is_empty(), "off by default");
        engine.trace = Some(Vec::new());
        engine.call(&named_event_call("nothing"));
        engine.call(&named_event_call("fixture"));
        engine.call(&start_call());
        for _ in 0..3 {
            engine.update();
        }
        let lines = engine.take_trace();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(lines[0], "update 0: not found fixture/loop/nothing");
        assert!(
            lines[1]
                .starts_with("update 0: start fixture/loop/fixture (project 1 ms, sample 1 ms)"),
            "{}",
            lines[1]
        );
        assert_eq!(lines[2], "update 0: end fixture/loop/fixture");
        assert!(engine.take_trace().is_empty(), "taken once");
    }
}
