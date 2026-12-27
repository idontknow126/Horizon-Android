//! Compiled Vulkan pipelines kept between launches, for drivers that keep no
//! cache of their own (Android's).
//!
//! wgpu only accepts bytes that its own `get_data` returned, and a driver may
//! crash on anything else, or on a cache it wrote itself. So a [`Store`]:
//! - frames the bytes with a magic, a version, lengths, a key (GPU, driver, ABI
//!   and app build) and a SHA-256; whatever does not match is no cache at all;
//! - keeps a marker file down whenever the driver works with the cache. One found
//!   at launch means the process died there: the cache is deleted and that launch
//!   runs without, and after `MAX_STRIKES` of them the build never uses it again.
//!
//! The folder must be private to the app: the checksum finds damage, not forgery.

use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

const MAGIC: &[u8; 8] = b"HZPLCACH";
const VERSION: u32 = 1;
/// Magic, version, key length, data length, SHA-256.
const HEADER: usize = 8 + 4 + 4 + 8 + 32;
/// The largest cache kept: it stays in memory while the device lives.
const MAX_DATA: usize = 16 << 20;
const MAX_KEY: usize = 4096;
/// More than one, as Android also kills healthy processes while they load.
const MAX_STRIKES: u32 = 3;
const FILE: &str = "pipelines.bin";
const TEMPORARY: &str = "pipelines.tmp";
const MARKER: &str = "pipelines.pending";
const STRIKES: &str = "pipelines.strikes";
/// The marker's text once a stored cache was given to the driver.
const LOADED: &str = "loaded";

fn checksum(key: &[u8], data: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update((key.len() as u64).to_le_bytes())
        .chain_update(key)
        .chain_update(data)
        .finalize()
        .into()
}

fn encode(key: &str, data: &[u8]) -> Vec<u8> {
    let key = key.as_bytes();
    let mut out = Vec::with_capacity(HEADER + key.len() + data.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&(key.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    out.extend_from_slice(&checksum(key, data));
    out.extend_from_slice(key);
    out.extend_from_slice(data);
    out
}

/// The data `encode` framed under the same `key`, or `None`.
fn decode<'a>(bytes: &'a [u8], key: &str) -> Option<&'a [u8]> {
    let (magic, rest) = bytes.split_first_chunk::<8>()?;
    let (version, rest) = rest.split_first_chunk::<4>()?;
    let (key_len, rest) = rest.split_first_chunk::<4>()?;
    let (data_len, rest) = rest.split_first_chunk::<8>()?;
    let (sum, rest) = rest.split_first_chunk::<32>()?;
    if magic != MAGIC || u32::from_le_bytes(*version) != VERSION {
        return None;
    }
    let (found, data) = rest.split_at_checked(u32::from_le_bytes(*key_len) as usize)?;
    (found == key.as_bytes()
        && u64::from_le_bytes(*data_len) == data.len() as u64
        && !data.is_empty()
        && data.len() <= MAX_DATA
        && checksum(found, data) == *sum)
        .then_some(data)
}

/// What tells whether a cache is worth writing over the stored one: a cache only
/// grows while its driver accepts it, and starts over when the driver does not.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    len: usize,
    /// Vulkan's own header (vendor, device and the driver's cache UUID), after wgpu's.
    driver: [u8; 32],
}
impl Shape {
    fn of(data: &[u8]) -> Self {
        let mut driver = [0; 32];
        if let Some(header) = data.get(64..96) {
            driver.copy_from_slice(header);
        }
        Self {
            len: data.len(),
            driver,
        }
    }
    fn improves(&self, stored: Option<Self>) -> bool {
        stored.is_none_or(|stored| self.driver != stored.driver || self.len > stored.len)
    }
}

/// Bytes that passed `decode`, so this app's own `get_data` output.
struct Blob(Vec<u8>);

#[derive(Default)]
struct State {
    /// The driver may be working with the cache; the marker is down while not 0.
    uses: usize,
    /// Off until the next launch.
    blocked: bool,
    /// A stored cache was given to the driver in this process.
    loaded: bool,
    /// The stored cache that matches this process's key.
    stored: Option<Shape>,
}

/// What the last launch left behind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// It died while the driver worked with the cache.
    pub interrupted: bool,
    /// And a stored cache had been given to the driver, so that is the likely cause.
    pub loaded: bool,
}

/// The cache's files, for one process.
pub struct Store {
    dir: PathBuf,
    build: String,
    state: Mutex<State>,
    writing: Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Store {
    /// Opens the store in `dir` once per launch, before any device: a marker found
    /// here is an earlier process's.
    pub fn open(dir: &Path, build: &str) -> (Arc<Self>, Found) {
        let store = Self {
            dir: dir.to_owned(),
            build: build.to_owned(),
            state: Mutex::default(),
            writing: Mutex::default(),
        };
        let marker = store.dir.join(MARKER);
        let mut found = Found::default();
        let mut blocked = fs::create_dir_all(dir).is_err();
        // Anything but "not there" counts: a marker that can't be read is still one.
        if fs::symlink_metadata(&marker).map_or_else(
            |error| error.kind() != std::io::ErrorKind::NotFound,
            |_| true,
        ) {
            found.interrupted = true;
            found.loaded = fs::read_to_string(&marker).is_ok_and(|text| text == LOADED);
            blocked = true;
            store.strike();
            let _ = fs::remove_file(store.dir.join(FILE));
            // Last, so dying before this line repeats it.
            let _ = fs::remove_file(&marker);
        }
        lock(&store.state).blocked = blocked || store.strikes() >= MAX_STRIKES;
        (Arc::new(store), found)
    }

    /// Whether this launch may use a cache.
    pub fn usable(&self) -> bool {
        !lock(&self.state).blocked
    }

    /// How many launches of this build died with the cache in use.
    fn strikes(&self) -> u32 {
        fs::read_to_string(self.dir.join(STRIKES))
            .ok()
            .and_then(|text| {
                let (count, build) = text.split_once('\n')?;
                (build == self.build).then(|| count.parse().ok())?
            })
            .unwrap_or(0)
    }
    fn strike(&self) {
        let count = self.strikes().saturating_add(1);
        let _ = fs::write(self.dir.join(STRIKES), format!("{count}\n{}", self.build));
    }

    /// Puts the marker down for as long as the returned guard lives. `None`: no
    /// cache in this launch, or the marker can't be written.
    fn begin(self: &Arc<Self>, loading: bool) -> Option<Use> {
        let mut state = lock(&self.state);
        if state.blocked {
            return None;
        }
        let loaded = state.loaded || loading;
        if state.uses == 0 || loaded != state.loaded {
            let written = fs::File::create(self.dir.join(MARKER)).and_then(|mut file| {
                file.write_all(if loaded { LOADED } else { "new" }.as_bytes())?;
                // A driver crash can take the whole phone down.
                file.sync_all()
            });
            if written.is_err() {
                if state.uses == 0 {
                    let _ = fs::remove_file(self.dir.join(MARKER));
                }
                return None;
            }
        }
        state.loaded = loaded;
        state.uses += 1;
        Some(Use(self.clone()))
    }
    /// Another use while the marker is already down.
    fn join(self: &Arc<Self>) -> Option<Use> {
        let mut state = lock(&self.state);
        if state.blocked || state.uses == 0 {
            return None;
        }
        state.uses += 1;
        Some(Use(self.clone()))
    }

    fn read(&self, key: &str) -> Option<Blob> {
        let limit = (HEADER + MAX_KEY + MAX_DATA) as u64;
        let mut bytes = Vec::new();
        fs::File::open(self.dir.join(FILE))
            .ok()
            .filter(|file| {
                file.metadata()
                    .is_ok_and(|m| m.is_file() && m.len() <= limit)
            })?
            .take(limit)
            .read_to_end(&mut bytes)
            .ok()?;
        let start = bytes.len() - decode(&bytes, key)?.len();
        bytes.drain(..start);
        lock(&self.state).stored = Some(Shape::of(&bytes));
        Some(Blob(bytes))
    }

    /// Stores `data` if it holds more than the stored cache; whether it did.
    fn write(&self, key: &str, data: &[u8]) -> std::io::Result<bool> {
        let _writing = lock(&self.writing);
        let shape = Shape::of(data);
        {
            let state = lock(&self.state);
            // Too large: the smaller one already stored stays.
            if state.blocked
                || data.is_empty()
                || data.len() > MAX_DATA
                || key.len() > MAX_KEY
                || !shape.improves(state.stored)
            {
                return Ok(false);
            }
        }
        let temporary = self.dir.join(TEMPORARY);
        fs::write(&temporary, encode(key, data))
            .and_then(|()| fs::rename(&temporary, self.dir.join(FILE)))
            .inspect_err(|_| {
                let _ = fs::remove_file(&temporary);
            })?;
        lock(&self.state).stored = Some(shape);
        Ok(true)
    }

    /// The process crashed in native code at `at`, maybe long after the cache was
    /// loaded: a cache older than that is deleted, and this launch stores none.
    pub fn crashed(&self, at: Duration) {
        let _writing = lock(&self.writing);
        let file = self.dir.join(FILE);
        let older = fs::metadata(&file)
            .and_then(|m| m.modified())
            .is_ok_and(|written| written <= SystemTime::UNIX_EPOCH + at);
        if older {
            lock(&self.state).blocked = true;
            let _ = fs::remove_file(file);
        }
    }
}

/// The driver works with the cache; dropping the last one takes the marker away.
pub struct Use(Arc<Store>);
impl Drop for Use {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.uses -= 1;
        if state.uses == 0 {
            let _ = fs::remove_file(self.0.dir.join(MARKER));
        }
    }
}

/// One device's cache.
pub struct DeviceCache {
    store: Arc<Store>,
    key: String,
    device: wgpu::Device,
    cache: wgpu::PipelineCache,
}

/// The cache for one pipeline's creation, with the marker down until it is dropped.
pub struct Handle(Option<(wgpu::PipelineCache, Use)>);
impl Handle {
    pub const NONE: Self = Self(None);
    /// For a pipeline descriptor's `cache`.
    pub fn get(&self) -> Option<&wgpu::PipelineCache> {
        self.0.as_ref().map(|(cache, _)| cache)
    }
}

impl DeviceCache {
    /// A cache for `device`, from the stored one when it is this driver's. `None`
    /// without `Features::PIPELINE_CACHE` or when anything goes wrong. The marker
    /// is down until the returned guard is dropped.
    pub fn open(
        store: &Arc<Store>,
        device: &wgpu::Device,
        info: &wgpu::AdapterInfo,
    ) -> Option<(Self, Use)> {
        if !device.features().contains(wgpu::Features::PIPELINE_CACHE) || !store.usable() {
            return None;
        }
        let key = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            wgpu::util::pipeline_cache_key(info)?,
            info.name,
            info.driver,
            info.driver_info,
            std::env::consts::ARCH,
            store.build,
        );
        let blob = store.read(&key);
        let used = store.begin(blob.is_some())?;
        let cache = create(device, blob.as_ref()).or_else(|| {
            // Refused by wgpu: start over.
            blob.as_ref().and_then(|_| create(device, None))
        })?;
        Some((
            Self {
                store: store.clone(),
                key,
                device: device.clone(),
                cache,
            },
            used,
        ))
    }
    pub fn is_for(&self, device: &wgpu::Device) -> bool {
        self.device == *device
    }
    /// The size of the stored cache this process knows of.
    pub fn stored_bytes(&self) -> usize {
        lock(&self.store.state).stored.map_or(0, |shape| shape.len)
    }
    /// Lets pipelines use the cache until the guard is dropped, after their first frames.
    pub fn begin(&self) -> Option<Use> {
        self.store.begin(false)
    }
    /// The cache while a `begin` guard is alive, otherwise none: the driver never
    /// gets it without the marker.
    pub fn handle(&self) -> Handle {
        Handle(self.store.join().map(|used| (self.cache.clone(), used)))
    }
    /// Stores what the driver compiled, if that is more than what is stored; the
    /// bytes written. Reads it all back from the driver: not for the render thread.
    pub fn save(&self) -> std::io::Result<Option<usize>> {
        let Some(used) = self.begin() else {
            return Ok(None);
        };
        let data = self.cache.get_data();
        drop(used);
        let written = match &data {
            Some(data) => self.store.write(&self.key, data)?.then_some(data.len()),
            None => None,
        };
        self.store.survived();
        Ok(written)
    }
}

impl Store {
    /// A stored cache was loaded, drawn with and read back: earlier strikes were
    /// something else. One that dies on the way here keeps them.
    fn survived(&self) {
        if lock(&self.state).loaded {
            let _ = fs::remove_file(self.dir.join(STRIKES));
        }
    }
}

fn create(device: &wgpu::Device, blob: Option<&Blob>) -> Option<wgpu::PipelineCache> {
    // An error outside a scope would be a panic.
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    // Safety: a `Blob` came from this app's private file, written by `Store::write`
    // from `PipelineCache::get_data`, and its checksum, GPU, driver and build match.
    // wgpu and the driver check their own headers after that.
    let cache = unsafe {
        device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
            label: Some("Horizon pipeline cache"),
            data: blob.map(|blob| blob.0.as_slice()),
            fallback: true,
        })
    };
    let errors = [validation, internal, memory].map(|scope| pollster::block_on(scope.pop()));
    errors.iter().all(Option::is_none).then_some(cache)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "horizon-pipelines-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            Self(path)
        }
        fn launch(&self, build: &str) -> (Arc<Store>, Found) {
            Store::open(&self.0, build)
        }
        fn has(&self, name: &str) -> bool {
            self.0.join(name).exists()
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    /// The process dies with the marker down: no destructor runs.
    fn die(used: Use) {
        std::mem::forget(used);
    }
    fn data(len: usize, driver: u8) -> Vec<u8> {
        (0..len)
            .map(|i| {
                if (64..96).contains(&i) {
                    driver
                } else {
                    i as u8
                }
            })
            .collect()
    }

    #[test]
    fn every_damaged_byte_and_every_truncation_is_no_cache() {
        let good = encode("gpu", &data(200, 1));
        assert_eq!(decode(&good, "gpu"), Some(data(200, 1).as_slice()));
        for i in 0..good.len() {
            assert_eq!(decode(&good[..i], "gpu"), None, "cut at {i}");
            for bit in 0..8 {
                let mut bad = good.clone();
                bad[i] ^= 1 << bit;
                assert_eq!(decode(&bad, "gpu"), None, "bit {bit} of byte {i}");
            }
        }
        let mut long = good.clone();
        long.push(0);
        assert_eq!(decode(&long, "gpu"), None);
        // Lengths no file can hold.
        let mut huge = good;
        huge[12..16].fill(0xff);
        huge[16..24].fill(0xff);
        assert_eq!(decode(&huge, "gpu"), None);
        assert_eq!(decode(&[], "gpu"), None);
    }

    #[test]
    fn another_gpu_driver_or_build_does_not_read_the_file() {
        let home = Folder::new();
        let (store, _) = home.launch("1");
        assert!(store.read("gpu").is_none());
        assert!(store.write("gpu", &data(200, 1)).unwrap());
        let (store, found) = home.launch("1");
        assert_eq!(found, Found::default());
        assert!(store.read("other gpu").is_none());
        assert!(store.read("gp").is_none());
        // The key and the data can't trade bytes either.
        let mut bytes = encode("gpu", b"xdata");
        bytes[12] = 4;
        bytes[16] = 4;
        assert_eq!(decode(&bytes, "gpux"), None);
        // An unmatched file is replaced, whatever its size.
        assert!(store.write("other gpu", &data(100, 1)).unwrap());
        assert_eq!(store.read("other gpu").unwrap().0, data(100, 1));
        assert!(!home.has(TEMPORARY));
    }

    #[test]
    fn only_a_larger_cache_or_a_new_drivers_replaces_the_stored_one() {
        let home = Folder::new();
        home.launch("1").0.write("gpu", &data(200, 1)).unwrap();
        let (store, _) = home.launch("1");
        store.read("gpu").unwrap();
        assert!(!store.write("gpu", &data(200, 1)).unwrap());
        assert!(!store.write("gpu", &data(150, 1)).unwrap());
        assert!(!store.write("gpu", &[]).unwrap());
        assert!(store.write("gpu", &data(201, 1)).unwrap());
        assert!(store.write("gpu", &data(150, 2)).unwrap());
        assert_eq!(store.read("gpu").unwrap().0, data(150, 2));
    }

    #[test]
    fn an_oversized_cache_is_neither_written_nor_read() {
        let home = Folder::new();
        let (store, _) = home.launch("1");
        assert!(store.write("gpu", &data(MAX_DATA, 1)).unwrap());
        assert!(!store.write("gpu", &data(MAX_DATA + 1, 1)).unwrap());
        assert_eq!(store.read("gpu").unwrap().0.len(), MAX_DATA);
        fs::write(home.0.join(FILE), encode("gpu", &data(MAX_DATA + 1, 1))).unwrap();
        assert!(home.launch("1").0.read("gpu").is_none());
        // Refused by its size alone, before it is read.
        fs::File::create(home.0.join(FILE))
            .unwrap()
            .set_len(1 << 40)
            .unwrap();
        assert!(home.launch("1").0.read("gpu").is_none());
    }

    #[test]
    fn the_marker_is_down_exactly_while_something_uses_the_cache() {
        let home = Folder::new();
        let (store, _) = home.launch("1");
        assert!(store.join().is_none());
        let first = store.begin(false).unwrap();
        let second = store.join().unwrap();
        drop(first);
        assert!(home.has(MARKER));
        let third = store.begin(true).unwrap();
        assert_eq!(fs::read_to_string(home.0.join(MARKER)).unwrap(), LOADED);
        drop(second);
        drop(third);
        assert!(!home.has(MARKER));
        assert!(store.join().is_none());
        assert_eq!(home.launch("1").1, Found::default());
    }

    #[test]
    fn dying_with_the_cache_in_use_deletes_it_and_skips_one_launch() {
        let home = Folder::new();
        let (store, _) = home.launch("1");
        store.write("gpu", &data(200, 1)).unwrap();
        die(store.begin(true).unwrap());

        let (store, found) = home.launch("1");
        assert!(found.interrupted && found.loaded);
        assert!(!store.usable() && store.begin(false).is_none());
        assert!(!store.write("gpu", &data(300, 1)).unwrap());
        assert!(!home.has(FILE) && !home.has(MARKER));

        let (store, found) = home.launch("1");
        assert_eq!(found, Found::default());
        assert!(store.usable() && store.read("gpu").is_none());
        die(store.begin(false).unwrap());
        let (_, found) = home.launch("1");
        assert!(found.interrupted && !found.loaded);
    }

    #[test]
    fn repeated_deaths_turn_the_cache_off_until_the_next_build() {
        let home = Folder::new();
        for _ in 0..MAX_STRIKES {
            let (store, _) = home.launch("1");
            die(store.begin(false).unwrap());
            assert!(!home.launch("1").0.usable());
        }
        assert!(!home.launch("1").0.usable());
        assert!(!home.launch("1").0.usable());
        assert!(home.launch("2").0.usable());
    }

    #[test]
    fn only_a_launch_that_loaded_a_cache_forgets_the_strikes() {
        let home = Folder::new();
        die(home.launch("1").0.begin(false).unwrap());
        home.launch("1");
        let (store, _) = home.launch("1");
        drop(store.begin(false).unwrap());
        store.survived();
        assert_eq!(store.strikes(), 1);
        drop(store.begin(true).unwrap());
        store.survived();
        assert_eq!(store.strikes(), 0);
    }

    #[test]
    fn a_later_native_crash_deletes_only_an_older_cache() {
        let home = Folder::new();
        let (store, _) = home.launch("1");
        store.write("gpu", &data(200, 1)).unwrap();
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap();
        store.crashed(now - Duration::from_secs(60));
        assert!(store.usable() && home.has(FILE));
        store.crashed(now + Duration::from_secs(60));
        assert!(!store.usable() && !home.has(FILE));
        assert!(!store.write("gpu", &data(300, 1)).unwrap());
        assert!(home.launch("1").0.usable());
    }

    #[test]
    fn a_folder_that_cannot_be_written_means_no_cache() {
        let home = Folder::new();
        fs::write(&home.0, "a file").unwrap();
        let (store, _) = home.launch("1");
        assert!(!store.usable() && store.begin(false).is_none());
        fs::remove_file(&home.0).unwrap();
        // The marker's name is taken: nothing may reach the driver.
        let (store, _) = home.launch("1");
        fs::create_dir(home.0.join(MARKER)).unwrap();
        assert!(store.begin(false).is_none() && store.join().is_none());
    }
}
