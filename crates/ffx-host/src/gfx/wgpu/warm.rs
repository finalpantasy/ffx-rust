//! The first-use cost of a pipeline, counted, and what cuts it: the
//! driver's pipeline cache on disk and the warm-up list (docs/host.md,
//! "Pipeline cache and warm-up").
//!
//! A draw that needs a pipeline the back end has not made yet translates
//! the shaders and makes the pipeline on the render thread, inside the
//! frame, a possible hitch the first time an effect, a shader or a blend
//! state shows (what it costs has not been measured yet). [`PipeStats`]
//! counts those. Two things aim to take them out of the frame:
//!
//! - the driver cache (Vulkan; [`pipecache`]) makes a pipeline made before
//!   cheap for the driver;
//! - the warm-up list records the pipelines a session made and has a
//!   worker thread make them (shaders, then pipelines) in the next
//!   session while the game starts and loads; the render thread adopts
//!   what the worker made, in [`Wgpu::frame_end`], when the game has not
//!   made it first. Off unless `FFX_HOST_WARMUP=1`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use ::wgpu as w;

use super::pipecache::{self, List, Recipe};
use super::{Cfg, Linked, VERTEX_SLOTS, Wgpu, compile_pipeline, link_shaders, pipeline_key};

/// How soon the caches are written after the pipelines changed (the game
/// ends without telling the back end, so the last write is the one made
/// while it ran).
const SAVE_EVERY: Duration = Duration::from_secs(3);
/// The serials of shader pairs the worker makes start here, out of the
/// way of the ones the render thread hands out.
const WORKER_SERIALS: u64 = 1 << 62;
/// Lines about first-use frames the log takes.
const MAX_LOG_LINES: u32 = 300;
/// A frame whose first uses took this long is a hitch in the log.
const HITCH: Duration = Duration::from_millis(2);

/// First uses on the render thread, counted.
#[derive(Default)]
pub(super) struct PipeStats {
    presents: u64,
    frame_pipes: u32,
    frame_links: u32,
    frame_time: Duration,
    pipes: u32,
    links: u32,
    time: Duration,
    frames: u32,
    hitches: u32,
    worst: Duration,
    logged: u32,
    warm_made: u32,
    warm_adopted: u32,
    warm_late: u32,
    warm_failed: u32,
}

impl PipeStats {
    /// A pipeline made on the render thread.
    pub(super) fn pipeline(&mut self, took: Duration) {
        self.frame_pipes += 1;
        self.frame_time += took;
    }

    /// Pipelines the render thread made so far, this frame's included.
    pub(super) fn first_uses(&self) -> u32 {
        self.pipes + self.frame_pipes
    }

    /// Pipelines of the worker taken into the back end's.
    #[cfg(test)]
    pub(super) fn adopted(&self) -> u32 {
        self.warm_adopted
    }

    /// Pipelines of the worker dropped as the game had made its own.
    #[cfg(test)]
    pub(super) fn late(&self) -> u32 {
        self.warm_late
    }

    /// Pipelines the worker made.
    #[cfg(test)]
    pub(super) fn made(&self) -> u32 {
        self.warm_made
    }

    /// A shader pair translated on the render thread.
    pub(super) fn linked(&mut self, took: Duration) {
        self.frame_links += 1;
        self.frame_time += took;
    }

    /// Closes a frame: counts what its first uses cost, and logs the
    /// frames where that was a hitch.
    fn end_frame(&mut self) {
        self.presents += 1;
        let (p, l, t) = (self.frame_pipes, self.frame_links, self.frame_time);
        (self.frame_pipes, self.frame_links, self.frame_time) = (0, 0, Duration::ZERO);
        if p + l == 0 {
            return;
        }
        self.frames += 1;
        self.pipes += p;
        self.links += l;
        self.time += t;
        self.worst = self.worst.max(t);
        if t >= HITCH {
            self.hitches += 1;
            if self.logged < MAX_LOG_LINES {
                self.logged += 1;
                crate::log::note(&format!(
                    "gfx wgpu: first use: present {}: {p} pipelines, {l} shader pairs, {:.1} ms; {}",
                    self.presents,
                    t.as_secs_f64() * 1e3,
                    self.summary()
                ));
            }
        }
    }

    /// The totals, as one line.
    pub(super) fn summary(&self) -> String {
        format!(
            "totals: {} pipelines, {} shader pairs in {} frames, {:.1} ms, {} frames over {} ms \
             (worst {:.1} ms); warm-up: {} made, {} adopted, {} late, {} failed",
            self.pipes,
            self.links,
            self.frames,
            self.time.as_secs_f64() * 1e3,
            self.hitches,
            HITCH.as_millis(),
            self.worst.as_secs_f64() * 1e3,
            self.warm_made,
            self.warm_adopted,
            self.warm_late,
            self.warm_failed,
        )
    }
}

/// One pipeline the worker made.
struct Built {
    pair: (u64, u64),
    linked: Arc<Linked>,
    recipe: Recipe,
    pipeline: w::RenderPipeline,
}

/// What the worker sends: pipelines made, and a count of recipes it could
/// not make.
enum Msg {
    Built(Box<Built>),
    Failed,
}

/// The disk caches and the worker of one device.
pub(super) struct Warm {
    list_path: std::path::PathBuf,
    list_key: u64,
    /// The list as it was read, then what was added to it this session
    /// goes in front.
    old: Vec<Recipe>,
    session: List,
    saved: usize,
    driver_path: Option<(std::path::PathBuf, u64)>,
    driver_saved_at: u32,
    rx: Option<Receiver<Msg>>,
    stop: Arc<AtomicBool>,
    last_save: Instant,
}

impl Drop for Warm {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Wgpu {
    /// Opens the disk caches for the device just made: the driver's cache
    /// (when the device has the feature) and the warm-up list; starts the
    /// worker. Nothing here may fail the device: a file that cannot be
    /// used is left out.
    pub(super) fn open_caches(&mut self, info: &w::AdapterInfo) {
        // a device opened again: what the last one recorded is kept first
        self.save_caches(true);
        self.warm = None;
        if !pipecache::enabled(self.cache_dir.is_some()) {
            return;
        }
        let Some(dir) = self.cache_dir.clone().or_else(pipecache::dir) else {
            return;
        };
        let Some(dev) = self.dev.as_mut() else {
            return;
        };
        let device = dev.device.clone();
        let tag = format!("{:?}", info.backend).to_lowercase();
        let driver_path = if device.features().contains(w::Features::PIPELINE_CACHE) {
            let key = pipecache::driver_identity(info);
            let name = format!("driver-{tag}-{key:016x}.bin");
            pipecache::prune_driver_files(&dir, &tag, &name);
            let path = dir.join(name);
            let data = pipecache::read_file(&path).and_then(|b| {
                pipecache::unwrap(pipecache::KIND_DRIVER, key, &b).map(<[u8]>::to_vec)
            });
            let loaded = data.as_ref().map(Vec::len);
            // SAFETY: the data is the driver cache wgpu gave out on this
            // adapter and driver, behind our header and checksum; wgpu
            // checks its own header too and, with `fallback`, starts an
            // empty cache for data it does not take.
            let cache = unsafe {
                device.create_pipeline_cache(&w::PipelineCacheDescriptor {
                    label: Some("ffx-rust"),
                    data: data.as_deref(),
                    fallback: true,
                })
            };
            crate::log::note(&format!(
                "gfx wgpu: driver pipeline cache {} ({})",
                path.display(),
                loaded.map_or("none yet".to_owned(), |n| format!("{n} bytes read"))
            ));
            dev.pipeline_cache = Some(Arc::new(cache));
            Some((path, key))
        } else {
            None
        };
        let list_key = pipecache::warm_identity(info);
        let list_path = dir.join(format!("warmup-{tag}-{list_key:016x}.bin"));
        let old = pipecache::read_file(&list_path)
            .and_then(|b| {
                pipecache::unwrap(pipecache::KIND_WARMUP, list_key, &b).and_then(List::decode)
            })
            .map(|l| l.recipes)
            .unwrap_or_default();
        let stop = Arc::new(AtomicBool::new(false));
        let warm_up = !old.is_empty() && self.warmup.unwrap_or_else(pipecache::warmup_enabled);
        let rx = warm_up.then(|| {
            crate::log::note(&format!(
                "gfx wgpu: warm-up of {} pipelines from {}",
                old.len(),
                list_path.display()
            ));
            spawn_worker(
                device,
                dev.pipeline_cache.clone(),
                old.clone(),
                stop.clone(),
            )
        });
        self.warm = Some(Warm {
            list_path,
            list_key,
            saved: 0,
            old,
            session: List::default(),
            driver_path,
            driver_saved_at: 0,
            rx,
            stop,
            last_save: Instant::now(),
        });
    }

    /// Notes a pipeline the render thread made, for the next session's
    /// warm-up.
    #[allow(clippy::too_many_arguments)] // the pipeline's inputs
    pub(super) fn record_pipeline(
        &mut self,
        linked: &Linked,
        cfg: &Cfg,
        strides: &[u32; VERTEX_SLOTS],
        colors: &[Option<w::TextureFormat>],
        depth_format: Option<w::TextureFormat>,
        samples: u32,
        indexed: bool,
    ) {
        // a depth-reading variant (`Linked::depth_slots`) is made at first use
        if linked.depth_slots != [0; 2] {
            return;
        }
        let Some(warm) = self.warm.as_mut() else {
            return;
        };
        warm.session.add(Recipe {
            vs: linked.vs_code.clone(),
            ps: linked.ps_code.clone(),
            elements: cfg.elements.clone(),
            blend: cfg.blend.as_ref().map(|b| b.0.clone()),
            depth: cfg.depth.as_ref().map(|b| b.0.clone()),
            raster: cfg.raster.as_ref().map(|b| b.0.clone()),
            topology: cfg.topology,
            index_code: cfg.index_code,
            sample_mask: cfg.sample_mask,
            strides: strides.to_vec(),
            colors: colors.to_vec(),
            depth_format,
            samples,
            indexed,
        });
    }

    /// What the render thread does between frames for this: counts the
    /// frame's first uses, takes in what the worker made, and writes the
    /// caches now and then.
    pub(super) fn frame_end(&mut self) {
        self.stats.end_frame();
        self.adopt_warm();
        let due = self.warm.as_ref().is_some_and(|w| {
            w.last_save.elapsed() >= SAVE_EVERY
                && (w.session.recipes.len() != w.saved
                    || (w.driver_path.is_some() && self.stats.pipes != w.driver_saved_at))
        });
        if due {
            self.save_caches(false);
        }
    }

    /// Takes the pipelines the worker made into the back end's, those the
    /// game has not made already.
    fn adopt_warm(&mut self) {
        for _ in 0..32 {
            let msg = match self.warm.as_ref().and_then(|w| w.rx.as_ref()) {
                Some(rx) => rx.try_recv(),
                None => return,
            };
            match msg {
                Ok(Msg::Built(b)) => self.adopt(*b),
                Ok(Msg::Failed) => self.stats.warm_failed += 1,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    if let Some(w) = self.warm.as_mut() {
                        w.rx = None;
                    }
                    crate::log::note(&format!("gfx wgpu: warm-up done; {}", self.stats.summary()));
                    return;
                }
            }
        }
    }

    fn adopt(&mut self, built: Built) {
        self.stats.warm_made += 1;
        let Built {
            pair,
            linked,
            recipe,
            pipeline,
        } = built;
        let key = (pair.0, pair.1, [0; 2]);
        let usable = match self.linked.get(&key) {
            None => {
                self.linked.insert(key, Some(linked.clone()));
                true
            }
            // the game linked this pair first: the worker's pipelines
            // are over another layout object, and can't be used
            Some(l) => l.as_ref().is_some_and(|l| l.serial == linked.serial),
        };
        if !usable {
            self.stats.warm_late += 1;
            return;
        }
        // the game will use it as if it had made it: the next list keeps it
        // up front
        if let Some(w) = self.warm.as_mut() {
            w.session.add(recipe.clone());
        }
        let cfg = self.cfg_of(&recipe);
        let mut strides = [0u32; VERTEX_SLOTS];
        for (d, s) in strides.iter_mut().zip(&recipe.strides) {
            *d = *s;
        }
        let Some(key) = pipeline_key(
            &linked,
            &cfg,
            strides,
            &recipe.colors,
            recipe.depth_format,
            recipe.samples,
            recipe.indexed,
        ) else {
            return;
        };
        if self.pipelines.contains_key(&key) {
            self.stats.warm_late += 1;
            return;
        }
        self.pipelines.insert(key, Some(Arc::new(pipeline)));
        self.stats.warm_adopted += 1;
    }

    /// The bound state of a recipe, with its descriptions interned as the
    /// game's would be.
    fn cfg_of(&mut self, r: &Recipe) -> Cfg {
        let blend = r.blend.as_ref().map(|d| (d.clone(), self.intern(0, d)));
        let depth = r.depth.as_ref().map(|d| (d.clone(), self.intern(1, d)));
        let raster = r.raster.as_ref().map(|d| (d.clone(), self.intern(2, d)));
        // no layout object is key 0 (as in `cfg_from_bound`)
        let layout_key = if r.elements.is_empty() {
            0
        } else {
            self.intern(4, format!("{:?}", r.elements).as_bytes())
        };
        Cfg {
            blend,
            depth,
            raster,
            elements: r.elements.clone(),
            layout_key,
            topology: r.topology,
            index_code: r.index_code,
            sample_mask: r.sample_mask,
        }
    }

    /// Writes the warm-up list and the driver's cache (on worker threads,
    /// unless `wait`: the device is going away).
    pub(super) fn save_caches(&mut self, wait: bool) {
        let pipes = self.stats.first_uses();
        let Some(warm) = self.warm.as_mut() else {
            return;
        };
        warm.last_save = Instant::now();
        let mut jobs: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
        if warm.session.recipes.len() != warm.saved {
            warm.saved = warm.session.recipes.len();
            // this session's pipelines first, then the older ones the
            // list has room for
            let mut all = List::default();
            for r in warm.session.recipes.iter().chain(&warm.old) {
                all.add(r.clone());
            }
            let (path, key) = (warm.list_path.clone(), warm.list_key);
            let ticket = pipecache::ticket();
            jobs.push(Box::new(move || {
                let bytes = pipecache::wrap(pipecache::KIND_WARMUP, key, &all.encode());
                if let Err(e) = pipecache::write_ordered(&path, ticket, &bytes) {
                    crate::log::note(&format!("gfx wgpu: warm-up list not saved: {e}"));
                }
            }));
        }
        if let (Some((path, key)), Some(cache)) = (
            warm.driver_path.clone(),
            self.dev.as_ref().and_then(|d| d.pipeline_cache.clone()),
        ) && pipes != warm.driver_saved_at
        {
            warm.driver_saved_at = pipes;
            let ticket = pipecache::ticket();
            jobs.push(Box::new(move || {
                if let Some(data) = cache.get_data()
                    && !data.is_empty()
                {
                    let bytes = pipecache::wrap(pipecache::KIND_DRIVER, key, &data);
                    if let Err(e) = pipecache::write_ordered(&path, ticket, &bytes) {
                        crate::log::note(&format!("gfx wgpu: driver cache not saved: {e}"));
                    }
                }
            }));
        }
        for job in jobs {
            if wait {
                job();
            } else {
                std::thread::spawn(job);
            }
        }
    }
}

impl Drop for Wgpu {
    fn drop(&mut self) {
        self.save_caches(true);
        if self.stats.frames > 0 {
            crate::log::note(&format!("gfx wgpu: first use: {}", self.stats.summary()));
        }
    }
}

/// The worker: shaders and pipelines of the list, in its order, until it
/// ends or the render thread lets go of the channel.
fn spawn_worker(
    device: w::Device,
    cache: Option<Arc<w::PipelineCache>>,
    recipes: Vec<Recipe>,
    stop: Arc<AtomicBool>,
) -> Receiver<Msg> {
    let (tx, rx) = channel();
    let spawned = std::thread::Builder::new()
        .name("ffx-warmup".into())
        .spawn(move || {
            let mut linked_of: std::collections::HashMap<(u64, u64), Option<Arc<Linked>>> =
                std::collections::HashMap::new();
            let mut serial = WORKER_SERIALS;
            let started = Instant::now();
            let mut made = 0u32;
            for recipe in recipes {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let pair = (
                    ffx_dxbc::hash(&recipe.vs),
                    recipe.ps.as_ref().map_or(0, |p| ffx_dxbc::hash(p)),
                );
                let linked = linked_of
                    .entry(pair)
                    .or_insert_with(|| {
                        serial += 1;
                        link_shaders(&device, &recipe.vs, recipe.ps.as_ref(), serial, [0; 2])
                            .ok()
                            .map(Arc::new)
                    })
                    .clone();
                let sent = match linked {
                    None => tx.send(Msg::Failed),
                    Some(linked) => {
                        let mut strides = [0u32; VERTEX_SLOTS];
                        for (d, s) in strides.iter_mut().zip(&recipe.strides) {
                            *d = *s;
                        }
                        let cfg = Cfg {
                            blend: recipe.blend.clone().map(|d| (d, 0)),
                            depth: recipe.depth.clone().map(|d| (d, 0)),
                            raster: recipe.raster.clone().map(|d| (d, 0)),
                            elements: recipe.elements.clone(),
                            layout_key: 0,
                            topology: recipe.topology,
                            index_code: recipe.index_code,
                            sample_mask: recipe.sample_mask,
                        };
                        let c = compile_pipeline(
                            &device,
                            cache.as_deref(),
                            &linked,
                            &cfg,
                            strides,
                            &recipe.colors,
                            recipe.depth_format,
                            recipe.samples,
                            recipe.indexed,
                        );
                        match c.pipeline {
                            Ok(pipeline) => {
                                made += 1;
                                tx.send(Msg::Built(Box::new(Built {
                                    pair,
                                    linked,
                                    recipe,
                                    pipeline,
                                })))
                            }
                            Err(_) => tx.send(Msg::Failed),
                        }
                    }
                };
                if sent.is_err() {
                    return;
                }
                // leave the driver to the render thread between pipelines
                std::thread::yield_now();
            }
            crate::log::note(&format!(
                "gfx wgpu: warm-up worker made {made} pipelines in {:.0} ms",
                started.elapsed().as_secs_f64() * 1e3
            ));
        });
    if let Err(e) = spawned {
        crate::log::note(&format!("gfx wgpu: no warm-up worker: {e}"));
    }
    rx
}
