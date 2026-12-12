use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result};

use crate::Converter;

/// Identifies one conversion result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey(blake3::Hash);

impl CacheKey {
    pub fn new(converter: &dyn Converter, input: &[u8]) -> Self {
        Self::from_parts(converter, &[input])
    }

    /// Streams `parts` directly into the BLAKE3 hasher without concatenating into a temporary buffer.
    pub fn from_parts(converter: &dyn Converter, parts: &[&[u8]]) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(converter.id().as_bytes());
        h.update(&[0]);
        h.update(&converter.version().to_le_bytes());
        for part in parts {
            h.update(part);
        }
        CacheKey(h.finalize())
    }

    pub fn to_hex(&self) -> String {
        self.0.to_hex().to_string()
    }
}

const WRITER_QUEUE_CAP: usize = 512;

enum WriteJob {
    Entry {
        path: PathBuf,
        bytes: Arc<[u8]>,
        replace: bool,
    },
    Flush(SyncSender<()>),
}

const PENDING_BYTES: usize = 32 << 20;

#[derive(Debug, Default)]
struct Pending {
    entries: HashMap<PathBuf, Arc<[u8]>>,
    bytes: usize,
}

#[derive(Debug)]
struct CacheInner {
    root: PathBuf,
    pending: Arc<Mutex<Pending>>,
    writer: OnceLock<Option<SyncSender<WriteJob>>>,
}

impl CacheInner {
    fn new(root: PathBuf) -> Self {
        Self { root, pending: Arc::default(), writer: OnceLock::new() }
    }
}

/// Content-addressed store under the user's cache directory.
#[derive(Debug, Clone)]
pub struct Cache {
    inner: Arc<CacheInner>,
}

impl Cache {
    /// Opens (creating) a cache at `root`. Refuses locations inside the repo.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        larp_core::ensure_outside_repo(&root)?;
        std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        Ok(Cache {
            inner: Arc::new(CacheInner::new(root)),
        })
    }

    pub fn path_for(&self, key: &CacheKey) -> PathBuf {
        let hex = key.0.to_hex();
        self.inner.root.join(&hex[..2]).join(&hex[2..])
    }

    /// Best effort at exit. Never block on admission to a stalled writer.
    pub fn flush(&self) {
        self.flush_for(std::time::Duration::from_secs(2));
    }

    /// Test barrier across crates. Wait for prior write attempts, including failed ones.
    /// Never use this unbounded wait on the exit path.
    #[doc(hidden)]
    pub fn wait_for_writes_for_test(&self) {
        let sender = self.inner.writer.get().and_then(Option::as_ref).expect("cache writer");
        let (tx, rx) = sync_channel(1);
        sender.send(WriteJob::Flush(tx)).expect("queue write barrier");
        rx.recv().expect("writer acknowledged prior jobs");
    }

    fn flush_for(&self, timeout: std::time::Duration) {
        let Some(Some(sender)) = self.inner.writer.get() else { return };
        let start = std::time::Instant::now();
        let (tx, rx) = sync_channel(1);
        let mut barrier = WriteJob::Flush(tx);
        loop {
            match sender.try_send(barrier) {
                Ok(()) => {
                    let _ = rx.recv_timeout(timeout.saturating_sub(start.elapsed()));
                    return;
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return,
                Err(std::sync::mpsc::TrySendError::Full(job)) => barrier = job,
            }
            if start.elapsed() >= timeout {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Returns a cached value for `key` (single-open read, or in-memory pending
    /// write) or computes `(value, encoded_bytes)` once, returning `value`
    /// directly from memory while persisting `encoded_bytes` on a bounded
    /// background writer. Returns `(value, hit)`.
    pub fn get_or_insert_with<T>(
        &self,
        key: &CacheKey,
        decode: impl Fn(&[u8]) -> Option<T>,
        convert: impl FnOnce() -> Result<(T, Vec<u8>)>,
    ) -> Result<(T, bool)> {
        let path = self.path_for(key);
        let try_pending = || -> Option<T> {
            let arc = self
                .inner
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entries.get(&path)
                .cloned()?;
            decode(&arc)
        };
        let read_disk = || -> (Option<T>, bool) {
            match std::fs::read(&path) {
                Ok(bytes) => match decode(&bytes) {
                    Some(value) => (Some(value), false),
                    None => (None, true),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, false),
                Err(_) => (None, true),
            }
        };
        {
            let _looking = larp_tracy::zone!("cache: look up");
            if let Some(value) = try_pending() {
                tracing::trace!(key = %key.0.to_hex(), "cache: pending hit");
                return Ok((value, true));
            }
            if let (Some(value), _) = read_disk() {
                tracing::trace!(key = %key.0.to_hex(), "cache: hit");
                return Ok((value, true));
            }
        }
        // Skip the registry on hits; coalesce only concurrent misses for this path.
        let flight = Flight::new(&path);
        let _guard = flight.lock().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(value) = try_pending() {
            return Ok((value, true));
        }
        let (found, replace) = read_disk();
        if let Some(value) = found {
            return Ok((value, true));
        }
        let (value, output) = convert()?;

        self.enqueue_write(path.clone(), output, replace);
        Ok((value, false))
    }

    fn enqueue_write(&self, path: PathBuf, output: Vec<u8>, replace: bool) {
        let Some(sender) = self.inner.writer.get_or_init(|| spawn_writer(&self.inner)) else { return };
        let mut pending = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
        if output.len() > PENDING_BYTES - pending.bytes || pending.entries.contains_key(&path) {
            return;
        }
        // The retained slice has exactly output.len() bytes, regardless of Vec capacity.
        let bytes: Arc<[u8]> = output.into();
        let job = WriteJob::Entry { path: path.clone(), bytes: bytes.clone(), replace };
        if sender.try_send(job).is_ok() {
            pending.bytes += bytes.len();
            pending.entries.insert(path, bytes);
        }
    }

    /// Returns the cached output for `input`, converting it first if needed.
    pub fn get_or_convert(&self, converter: &dyn Converter, input: &[u8]) -> Result<PathBuf> {
        let looking = larp_tracy::zone!("cache: look up");
        let key = CacheKey::new(converter, input);
        let path = self.path_for(&key);
        let found = is_usable(&path);
        drop(looking);
        if found {
            tracing::trace!(converter = converter.id(), key = %key.to_hex(), "cache: hit");
            return Ok(path);
        }
        // Skip the registry on hits; coalesce only concurrent misses for this path.
        let flight = Flight::new(&path);
        let _guard = flight.lock().lock().unwrap_or_else(|e| e.into_inner());
        if is_usable(&path) {
            return Ok(path.clone());
        }
        // A zero-length entry can only be torn: converter output is renamed
        // into place after a full write, and is never empty. Drop it so the
        // rename below publishes fresh output instead of the empty file
        // serving as a hit forever.
        if is_empty_file(&path) {
            let _ = std::fs::remove_file(&path);
        }
        let output = converter
            .convert(input)
            .with_context(|| format!("converter {} v{}", converter.id(), converter.version()))?;
        let _zone = larp_tracy::zone!("cache: write");
        let dir = path.parent().expect("hashed path has a parent");
        std::fs::create_dir_all(dir)?;
        // Write-then-rename so readers never see partial output. A stale
        // `.tmp-*` leftover from a previously crashed process must not
        // poison the conversion: retry with a fresh name on AlreadyExists.
        let tmp;
        let mut file = loop {
            let candidate = tempfile_in(dir);
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => {
                    tmp = candidate;
                    break file;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        };
        // Sync before publishing so a crash cannot leave a renamed entry
        // whose contents never reached disk.
        let written = file.write_all(&output).and_then(|()| file.sync_all());
        drop(file);
        let published = written.and_then(|()| std::fs::rename(&tmp, &path));
        if published.is_err() {
            let _ = std::fs::remove_file(&tmp);
            // A concurrent process may have published the same key while we
            // converted. If the destination now exists, treat it as a hit.
            if is_usable(&path) {
                return Ok(path.clone());
            }
        }
        published?;
        Ok(path.clone())
    }
}

// Only the cache owns the sender. Dropping its last handle disconnects the
// channel and leaves the worker to drain any accepted jobs without joining.
fn spawn_writer(inner: &CacheInner) -> Option<SyncSender<WriteJob>> {
    let (sender, rx) = sync_channel(WRITER_QUEUE_CAP);
    let pending = inner.pending.clone();
    std::thread::Builder::new().name("larp-pipeline-cache".into()).spawn(move || {
        for job in rx {
            match job {
                WriteJob::Entry { path, bytes, replace } => {
                    if let Err(e) = write_entry(&path, &bytes, replace) {
                        tracing::warn!(error = %e, path = %path.display(), "cache: background write failed");
                    }
                    let mut state = pending.lock().unwrap_or_else(|e| e.into_inner());
                    state.entries.remove(&path);
                    state.bytes -= bytes.len();
                }
                WriteJob::Flush(done) => { let _ = done.send(()); }
            }
        }
    }).ok()?;
    Some(sender)
}

fn write_entry(path: &Path, output: &[u8], replace: bool) -> Result<()> {
    if !replace && is_usable(path) {
        return Ok(());
    }
    let dir = path.parent().expect("hashed path has a parent");
    std::fs::create_dir_all(dir)?;
    // Write-then-rename so readers never see partial output. A stale
    // `.tmp-*` leftover from a previously crashed process must not
    // poison the conversion: retry with a fresh name on AlreadyExists.
    let tmp;
    let mut file = loop {
        let candidate = tempfile_in(dir);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                tmp = candidate;
                break file;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let written = file.write_all(output).and_then(|()| file.sync_all());
    drop(file);
    let published = written.and_then(|()| std::fs::rename(&tmp, path));
    if published.is_err() {
        let _ = std::fs::remove_file(&tmp);
        // A concurrent process may have published the same key while we
        // converted. If the destination now exists, treat it as a hit.
        if !replace && is_usable(path) {
            return Ok(());
        }
    }
    published?;
    Ok(())
}

/// Whether `path` holds usable cache output: an existing non-empty file.
/// A zero-length file is torn output (entries are published by renaming a
/// fully written temp file, and converter output is never empty), so it
/// must not satisfy a hit.
fn is_usable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn is_empty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == 0)
}

type FlightMap = HashMap<PathBuf, Arc<Mutex<()>>>;

fn flights() -> &'static Mutex<FlightMap> {
    static FLIGHTS: OnceLock<Mutex<FlightMap>> = OnceLock::new();
    FLIGHTS.get_or_init(Mutex::default)
}

struct Flight<'a> {
    path: &'a Path,
    lock: Option<Arc<Mutex<()>>>,
}

impl<'a> Flight<'a> {
    fn new(path: &'a Path) -> Self {
        let mut active = flights().lock().unwrap_or_else(|e| e.into_inner());
        let lock = match active.get(path) {
            Some(lock) => Arc::clone(lock),
            None => Arc::clone(active.entry(path.to_path_buf()).or_default()),
        };
        Self {
            path,
            lock: Some(lock),
        }
    }

    fn lock(&self) -> &Mutex<()> {
        self.lock.as_deref().expect("live flight")
    }
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut active = flights().lock().unwrap_or_else(|e| e.into_inner());
        // Release our Arc under the registry lock, otherwise two departing callers
        // could both see a remaining caller and neither remove the entry.
        drop(self.lock.take());
        if active
            .get(self.path)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            active.remove(self.path);
        }
    }
}

static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn tempfile_in(dir: &Path) -> PathBuf {
    use std::sync::atomic::Ordering;
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".tmp-{}-{n}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Barrier, Condvar};
    use std::time::Duration;

    struct TestDir(Cache);

    impl TestDir {
        fn new() -> Self {
            let root = tempfile_in(&std::env::temp_dir());
            std::fs::create_dir(&root).unwrap();
            Self(Cache { inner: Arc::new(CacheInner::new(root)) })
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0.inner.root);
        }
    }

    struct TestConverter<F>(F);

    impl<F: Fn(&[u8]) -> Result<Vec<u8>> + Send + Sync> Converter for TestConverter<F> {
        fn id(&self) -> &'static str {
            "test.cache"
        }
        fn version(&self) -> u32 {
            1
        }
        fn convert(&self, input: &[u8]) -> Result<Vec<u8>> {
            (self.0)(input)
        }
    }

    #[test]
    fn one_cold_conversion_for_concurrent_requests() {
        const WORKERS: usize = 16;
        let dir = TestDir::new();
        let cache = &dir.0;
        let start = Barrier::new(WORKERS);
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            calls.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(50));
            Ok(input.iter().rev().copied().collect())
        });
        std::thread::scope(|scope| {
            for _ in 0..WORKERS {
                let (start, converter) = (&start, &converter);
                scope.spawn(move || {
                    start.wait();
                    let path = cache.get_or_convert(converter, b"test").unwrap();
                    assert_eq!(std::fs::read(path).unwrap(), b"tset");
                });
            }
        });
        let warm = cache.get_or_convert(&converter, b"test").unwrap();
        assert_eq!(std::fs::read(&warm).unwrap(), b"tset");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(!flights().lock().unwrap().contains_key(&warm));
    }

    #[test]
    fn different_keys_can_convert_in_parallel() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let entered = (Mutex::new(0usize), Condvar::new());
        let converter = TestConverter(|input: &[u8]| {
            let (count, ready) = &entered;
            let mut count = count.lock().unwrap();
            *count += 1;
            ready.notify_all();
            let (_count, deadline) = ready
                .wait_timeout_while(count, Duration::from_secs(3), |n| *n < 2)
                .unwrap();
            assert!(!deadline.timed_out(), "independent keys were serialized");
            Ok(input.to_vec())
        });
        std::thread::scope(|scope| {
            for input in [b"one", b"two"] {
                let converter = &converter;
                scope.spawn(move || {
                    let path = cache.get_or_convert(converter, input).unwrap();
                    assert_eq!(std::fs::read(path).unwrap(), input);
                });
            }
        });
    }

    struct KeyHelper;

    impl Converter for KeyHelper {
        fn id(&self) -> &'static str {
            "test.cache"
        }
        fn version(&self) -> u32 {
            1
        }
        fn convert(&self, _input: &[u8]) -> Result<Vec<u8>> {
            unreachable!("KeyHelper only computes cache keys")
        }
    }

    #[test]
    fn concurrent_publisher_final_file_is_accepted() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let published = b"published-by-concurrent-process".to_vec();
        let published_for_closure = published.clone();
        // Stands in for a concurrent process that published the same key and
        // still holds the file open without sharing, so our rename cannot
        // replace it and fails even though the destination exists.
        let holder: Arc<Mutex<Option<std::fs::File>>> = Arc::new(Mutex::new(None));
        #[cfg(windows)]
        let holder_for_closure = Arc::clone(&holder);
        let converter = TestConverter(move |input: &[u8]| {
            let key = CacheKey::new(&KeyHelper, input);
            let dest = cache.path_for(&key);
            std::fs::create_dir_all(dest.parent().expect("hashed path has a parent")).unwrap();
            std::fs::write(&dest, &published_for_closure).unwrap();
            // Compile-time gate: `std::os::windows` does not exist on other
            // targets, so a runtime `cfg!(windows)` would not compile there.
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .share_mode(0)
                    .open(&dest)
                    .unwrap();
                *holder_for_closure.lock().unwrap() = Some(file);
            }
            Ok(published_for_closure.clone())
        });
        let path = cache.get_or_convert(&converter, b"race").unwrap();
        drop(holder.lock().unwrap().take());
        assert_eq!(std::fs::read(&path).unwrap(), published);
    }

    #[test]
    fn stale_tmp_file_does_not_poison_conversion() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let converter = TestConverter(|input: &[u8]| Ok(input.to_vec()));
        let key = CacheKey::new(&converter, b"stale-tmp");
        let path = cache.path_for(&key);
        let out_dir = path.parent().unwrap();
        std::fs::create_dir_all(out_dir).unwrap();
        // Occupy the next batch of temp names this process would generate so
        // the write path is guaranteed to hit a stale `.tmp-*` file.
        let base = TMP_COUNTER.load(Ordering::Relaxed);
        for i in base..base + 64 {
            let stale = out_dir.join(format!(".tmp-{}-{i}", std::process::id()));
            std::fs::write(&stale, b"junk").unwrap();
        }
        let published = cache
            .get_or_convert(&converter, b"stale-tmp")
            .expect("stale .tmp file must not fail the conversion");
        assert_eq!(std::fs::read(&published).unwrap(), b"stale-tmp");
    }

    #[test]
    fn failed_conversion_can_be_retried() {
        let dir = TestDir::new();
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            anyhow::ensure!(calls.fetch_add(1, Ordering::Relaxed) != 0, "first attempt");
            Ok(input.to_vec())
        });
        assert!(dir.0.get_or_convert(&converter, b"retry").is_err());
        let path = dir.0.get_or_convert(&converter, b"retry").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"retry");
        assert!(!flights().lock().unwrap().contains_key(&path));
    }

    #[test]
    fn zero_length_entry_is_reconverted() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(input.iter().rev().copied().collect())
        });
        let key = CacheKey::new(&converter, b"torn");
        let path = cache.path_for(&key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"").unwrap();
        let published = cache.get_or_convert(&converter, b"torn").unwrap();
        assert_eq!(std::fs::read(&published).unwrap(), b"nrot");
        assert_eq!(
            calls.load(Ordering::Relaxed),
            1,
            "empty entry must reconvert"
        );
        // The repaired entry now hits without reconverting again.
        let warm = cache.get_or_convert(&converter, b"torn").unwrap();
        assert_eq!(std::fs::read(&warm).unwrap(), b"nrot");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }
    #[test]
    fn cache_key_from_parts_matches_concat_exact() {
        let build = [0xA5u8; 32];
        let wave = [1u8];
        let diag = [0u8];
        let rules = [0x5Au8; 32];
        let container = b"DXBC-some-synthetic-shader-payload-0123456789";
        let concat = [&build[..], &wave[..], &diag[..], &rules[..], &container[..]].concat();
        assert_eq!(
            CacheKey::from_parts(&KeyHelper, &[&build, &wave, &diag, &rules, container]),
            CacheKey::new(&KeyHelper, &concat)
        );
        assert_eq!(
            CacheKey::from_parts(&KeyHelper, &[b"", b"abc", b"", b"def"]),
            CacheKey::new(&KeyHelper, b"abcdef")
        );
    }

    #[test]
    fn get_or_insert_with_returns_in_memory_and_flushes_to_disk() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let calls = AtomicUsize::new(0);
        let key = CacheKey::from_parts(&KeyHelper, &[b"part-a", b"part-b"]);

        let (val, hit) = cache
            .get_or_insert_with(
                &key,
                |b| std::str::from_utf8(b).ok().map(str::to_owned),
                || {
                    calls.fetch_add(1, Ordering::Relaxed);
                    Ok(("decoded-in-memory".to_owned(), b"decoded-in-memory".to_vec()))
                },
            )
            .unwrap();
        assert!(!hit);
        assert_eq!(val, "decoded-in-memory");
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        // Immediate second lookup is served from pending memory or disk without recomputing.
        let (val2, hit2) = cache
            .get_or_insert_with(
                &key,
                |b| std::str::from_utf8(b).ok().map(str::to_owned),
                || -> Result<(String, Vec<u8>)> { panic!("must not re-run convert on hit") },
            )
            .unwrap();
        assert!(hit2);
        assert_eq!(val2, "decoded-in-memory");

        cache.wait_for_writes_for_test();
        assert_eq!(cache.inner.pending.lock().unwrap().bytes, 0);
        let path = cache.path_for(&key);
        assert_eq!(std::fs::read(&path).unwrap(), b"decoded-in-memory");

        // Fresh Cache instance on the same root reads persisted file from disk.
        let reopened = Cache {
            inner: Arc::new(CacheInner::new(dir.0.inner.root.clone())),
        };
        let (val3, hit3) = reopened
            .get_or_insert_with(
                &key,
                |b| std::str::from_utf8(b).ok().map(str::to_owned),
                || -> Result<(String, Vec<u8>)> { panic!("must hit disk after flush") },
            )
            .unwrap();
        assert!(hit3);
        assert_eq!(val3, "decoded-in-memory");

        // Invalidated entry (decode returns None) triggers convert and atomically replaces disk file.
        let (val4, hit4) = reopened
            .get_or_insert_with(
                &key,
                |b| (b != b"decoded-in-memory").then(|| String::from_utf8(b.to_vec()).unwrap()),
                || Ok(("v2-updated".to_owned(), b"v2-updated".to_vec())),
            )
            .unwrap();
        assert!(!hit4);
        assert_eq!(val4, "v2-updated");
        reopened.wait_for_writes_for_test();
        assert_eq!(std::fs::read(&path).unwrap(), b"v2-updated");
    }

    #[test]
    fn stalled_writer_bounds_admission_flush_and_last_owner_drop() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let (sender, receiver) = sync_channel(1);
        assert!(cache.inner.writer.set(Some(sender)).is_ok());
        cache.enqueue_write("held".into(), vec![1; 16], false);
        std::thread::scope(|scope| {
            for i in 0..16 {
                scope.spawn(move || cache.enqueue_write(i.to_string().into(), vec![2; 32], false));
            }
        });
        let state = cache.inner.pending.lock().unwrap();
        assert_eq!((state.entries.len(), state.bytes), (1, 16));
        drop(state);
        cache.flush_for(Duration::ZERO);
        let held = receiver.try_recv().unwrap();
        // Queue space is now available but not enough byte budget.
        cache.enqueue_write("excess".into(), vec![0; PENDING_BYTES], false);
        assert_eq!(cache.inner.pending.lock().unwrap().bytes, 16);
        cache.flush_for(Duration::ZERO);
        drop(dir);
        let WriteJob::Flush(ack) = receiver.try_recv().unwrap() else { panic!("expected barrier") };
        assert!(ack.send(()).is_err(), "flush must have stopped waiting");
        assert!(receiver.recv().is_err());
        drop(held);
    }

    #[test]
    fn persistence_failure_does_not_discard_successful_conversion() {
        let dir = TestDir::new();
        let key = CacheKey::new(&KeyHelper, b"blocked");
        let path = dir.0.path_for(&key);
        std::fs::write(path.parent().unwrap(), b"not a directory").unwrap();
        let result = dir.0.get_or_insert_with(&key, |_| None, || Ok((42, vec![1]))).unwrap();
        assert_eq!(result, (42, false));
        dir.0.wait_for_writes_for_test();
        assert_eq!(dir.0.inner.pending.lock().unwrap().bytes, 0);
    }
}
