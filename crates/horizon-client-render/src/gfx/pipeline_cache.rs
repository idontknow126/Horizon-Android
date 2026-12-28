//! The renderers' side of the pipelines kept between launches
//! (`horizon_hdr::pipeline_cache` holds the files and what makes them safe).
//!
//! Off unless `configure` named a folder, which only Android does: desktop
//! drivers keep caches of their own. A pipeline gets the cache (`of`) only while
//! a `begin` guard lives: a renderer or shader pack takes one before it creates
//! its pipelines and gives it back once frames drawn with them finished.
pub(crate) use horizon_hdr::pipeline_cache::{DeviceCache, Handle, Use};
use horizon_hdr::pipeline_cache::{Found, Store};
use std::{
    path::Path,
    sync::{Arc, Mutex, OnceLock, PoisonError, Weak},
    time::{Duration, Instant},
};

static STORE: OnceLock<Arc<Store>> = OnceLock::new();
/// The last native crash, which may be known before the store is open.
static CRASH: Mutex<Option<Duration>> = Mutex::new(None);
/// The caches of the devices still open; the renderers own them.
static DEVICES: Mutex<Vec<Weak<DeviceCache>>> = Mutex::new(Vec::new());

/// Keeps compiled pipelines in `dir`, private to the app, for this `build` of it.
/// Once, before the first renderer. Says what the last launch left there.
pub fn configure(dir: &Path, build: &str) -> Found {
    let (store, found) = Store::open(dir, build);
    if found.interrupted {
        log::warn!(
            "Horizon renderer: the last launch died while the driver used stored pipelines \
             (loaded: {}); compiling them again",
            found.loaded
        );
    } else if !store.usable() {
        log::warn!("Horizon renderer: stored pipelines are off for this build");
    }
    let crash = CRASH.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(at) = *crash {
        store.crashed(at);
    }
    let _ = STORE.set(store);
    found
}
/// The process crashed in native code at `at` (since the Unix epoch): a cache
/// stored before that may be why, so it is not used again.
pub fn crashed(at: Duration) {
    let mut crash = CRASH.lock().unwrap_or_else(PoisonError::into_inner);
    *crash = Some(at);
    if let Some(store) = STORE.get() {
        store.crashed(at);
    }
}

/// What to ask of a device for `open`: nothing the adapter did not report.
pub(super) fn features(adapter: &wgpu::Adapter) -> wgpu::Features {
    if STORE.get().is_some_and(|store| store.usable())
        && adapter.get_info().backend == wgpu::Backend::Vulkan
    {
        adapter.features() & wgpu::Features::PIPELINE_CACHE
    } else {
        wgpu::Features::empty()
    }
}
/// The cache of a device just opened, and the guard for its first renderer.
pub(super) fn open(
    device: &wgpu::Device,
    info: &wgpu::AdapterInfo,
) -> (Option<Arc<DeviceCache>>, Option<Use>) {
    let Some((cache, used)) = STORE
        .get()
        .and_then(|store| DeviceCache::open(store, device, info))
    else {
        return (None, None);
    };
    log::info!(
        "Horizon renderer: keeping compiled pipelines ({} KiB stored)",
        cache.stored_bytes() / 1024
    );
    let cache = Arc::new(cache);
    let mut devices = DEVICES.lock().unwrap_or_else(PoisonError::into_inner);
    devices.retain(|device| device.strong_count() > 0);
    devices.push(Arc::downgrade(&cache));
    (Some(cache), Some(used))
}
fn find(device: &wgpu::Device) -> Option<Arc<DeviceCache>> {
    STORE.get()?;
    // Collected first: an `Arc` that turns out to be the last one closes its device.
    let open: Vec<_> = DEVICES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    open.into_iter().find(|cache| cache.is_for(device))
}
/// Lets `of` answer until the guard is dropped.
pub(crate) fn begin(device: &wgpu::Device) -> Option<Use> {
    find(device)?.begin()
}
/// The cache for a pipeline about to be created, `Handle::NONE` outside `begin`.
pub(crate) fn of(device: &wgpu::Device) -> Handle {
    find(device).map_or(Handle::NONE, |cache| cache.handle())
}

/// Frames drawn with new pipelines before the driver is trusted with them.
const FRAMES: u8 = 3;
/// How long after that the cache is stored: other pipelines may follow.
const SETTLE: Duration = Duration::from_secs(5);

/// A renderer's guards, and when to store what it compiled.
#[derive(Default)]
pub(super) struct Settling {
    pub cache: Option<Arc<DeviceCache>>,
    uses: Vec<(Use, u8)>,
    save_at: Option<Instant>,
}
impl Settling {
    pub fn new(cache: Option<Arc<DeviceCache>>, used: Option<Use>) -> Self {
        let mut settling = Self {
            cache,
            ..Self::default()
        };
        settling.hold(used);
        settling
    }
    /// Keeps `used` until `FRAMES` more frames are drawn.
    pub fn hold(&mut self, used: Option<Use>) {
        self.uses.extend(used.map(|used| (used, FRAMES)));
    }
    /// After each frame's submission.
    pub fn submitted(&mut self, queue: &wgpu::Queue) {
        if !self.uses.is_empty() {
            for (_, frames) in &mut self.uses {
                *frames -= 1;
            }
            let done: Vec<_> = self
                .uses
                .extract_if(.., |(_, frames)| *frames == 0)
                .collect();
            if !done.is_empty() {
                queue.on_submitted_work_done(move || drop(done));
                self.save_at = Some(Instant::now() + SETTLE);
            }
        } else if self.save_at.is_some_and(|at| Instant::now() >= at) {
            self.save_at = None;
            let Some(cache) = self.cache.clone() else {
                return;
            };
            let saving = std::thread::Builder::new()
                .name("Pipeline cache".into())
                .spawn(move || match cache.save() {
                    Ok(Some(bytes)) => log::info!(
                        "Horizon renderer: stored {} KiB of compiled pipelines",
                        bytes / 1024
                    ),
                    Ok(None) => {}
                    Err(error) => log::warn!("Horizon renderer: storing pipelines: {error}"),
                });
            if let Err(error) = saving {
                log::warn!("Horizon renderer: storing pipelines: {error}");
            }
        }
    }
}
