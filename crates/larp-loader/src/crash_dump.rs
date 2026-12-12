//! A memory dump of the process when an exception nobody handles is about
//! to end it, next to the crash log, so a crash can be studied in a
//! debugger (WinDbg, Visual Studio) and not from its registers alone.
//!
//! `LARP_CRASH_DUMP`:
//! - unset or `small` (the default): threads and their stacks, the memory
//!   their registers and stacks point at, the modules' data sections (the
//!   title's globals among them) and the address space's layout. About
//!   250 MB on 1.0.2.1 in the world.
//! - `full`: all of the process's memory, as large as the process (often
//!   over 10 GB).
//! - `0`: none.
//!
//! The dump is written by a thread of its own, `larp-crash-dump`, made when
//! the crash log is set up ([`prepare`]) and parked until a crash wakes it:
//! at crash time no thread is started, so no `DllMain` runs under the
//! loader lock and the faulting thread allocates nothing, and the dump gets
//! a fresh stack (the faulting thread may have none left). The faulting
//! thread waits for it a bounded time ([`Kind::wait_ms`]) and then goes on to
//! the title's filter either way, so a crash that left a lock held ends the
//! process, perhaps without a dump, rather than hanging it. That thread is
//! in the dump too, as one more thread, in `MiniDumpWriteDump`; the
//! exception's thread is the one that faulted. It is written as `….dmp.part` and named `….dmp` only once it is whole,
//! so a process ended while writing (the title's watchdog, during a long
//! `full` dump) leaves no cut-off file that looks like a dump. The newest
//! [`KEEP`] completed dumps are kept. Interrupted writes can leave parts behind.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};

use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, EXCEPTION_POINTERS, EXCEPTION_RECORD, MINIDUMP_EXCEPTION_INFORMATION, MINIDUMP_TYPE, MiniDumpWithDataSegs,
    MiniDumpWithFullMemory, MiniDumpWithFullMemoryInfo, MiniDumpWithHandleData,
    MiniDumpWithIndirectlyReferencedMemory, MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules,
    MiniDumpWriteDump,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, INFINITE, SetEvent,
    WaitForSingleObject,
};

/// Dumps kept in the folder; the oldest beyond these are deleted.
const KEEP: usize = 3;
/// The file names' start, to find our dumps among other files.
const PREFIX: &str = "crash-";
/// A dump being written, until it is whole.
const PART: &str = ".part";
/// The dump thread's stack.
const STACK: usize = 1 << 20;

/// What `LARP_CRASH_DUMP` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Off,
    Small,
    Full,
}

impl Kind {
    /// From the variable's value; anything unknown is the default.
    pub(crate) fn parse(value: Option<&str>) -> Kind {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("0" | "off" | "none") => Kind::Off,
            Some("full") => Kind::Full,
            _ => Kind::Small,
        }
    }

    /// How long the faulting thread waits for the dump: a `small` one took
    /// seconds on a real crash, a `full` one of a large process minutes; a
    /// lock the crash left held is never freed, so neither waits forever.
    fn wait_ms(self) -> u32 {
        match self {
            Kind::Full => 20 * 60 * 1000,
            _ => 2 * 60 * 1000,
        }
    }

    fn from_env() -> Kind {
        Kind::parse(std::env::var("LARP_CRASH_DUMP").ok().as_deref())
    }

    fn flags(self) -> MINIDUMP_TYPE {
        let common = MiniDumpWithThreadInfo
            | MiniDumpWithUnloadedModules
            | MiniDumpWithHandleData
            | MiniDumpWithFullMemoryInfo;
        match self {
            Kind::Full => common | MiniDumpWithFullMemory,
            _ => common | MiniDumpWithDataSegs | MiniDumpWithIndirectlyReferencedMemory,
        }
    }
}

/// A Win32 event, auto-reset; never closed (it lives for the process).
#[derive(Clone, Copy)]
struct Event(HANDLE);
// SAFETY: an event handle may be used from any thread.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Result<Event, String> {
        // SAFETY: no name, no security attributes: a fresh unnamed event.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if handle.is_null() {
            return Err(format!("CreateEventW: {}", std::io::Error::last_os_error()));
        }
        Ok(Event(handle))
    }

    fn set(self) {
        // SAFETY: our own live event.
        unsafe { SetEvent(self.0) };
    }

    /// Whether it was set within `ms`.
    fn wait(self, ms: u32) -> bool {
        // SAFETY: as above.
        unsafe { WaitForSingleObject(self.0, ms) == WAIT_OBJECT_0 }
    }
}

/// The filter may return before the worker runs. Keep only the primary
/// exception and fixed-size context, never pointers into the filter's stack.
#[derive(Default)]
struct Snapshot {
    thread: u32,
    present: bool,
    record: EXCEPTION_RECORD,
    context: CONTEXT,
}

// SAFETY: the chain is detached before publication. ExceptionAddress is
// diagnostic data only. No raw pointer is dereferenced across threads.
unsafe impl Send for Snapshot {}

/// The parked dump thread and what passes between it and the faulting one.
struct Worker {
    kind: Kind,
    /// Set by the faulting thread: write the dump.
    ask: Event,
    /// Set by the dump thread: written, or not.
    done: Event,
    request: Mutex<Snapshot>,
    result: Mutex<Option<Result<(PathBuf, u64), String>>>,
}

impl Worker {
    fn new(kind: Kind) -> Result<Self, String> {
        Ok(Self {
            kind,
            ask: Event::new()?,
            done: Event::new()?,
            request: Mutex::default(),
            result: Mutex::new(None),
        })
    }

    /// Makes the dump thread for `folder`, parked until [`Worker::dump`].
    /// Never freed: it lives for the process.
    fn start(folder: PathBuf, kind: Kind) -> Result<&'static Worker, String> {
        let worker: &'static Worker = Box::leak(Box::new(Worker::new(kind)?));
        std::thread::Builder::new()
            .name("larp-crash-dump".into())
            .stack_size(STACK)
            .spawn(move || {
                loop {
                    if !worker.ask.wait(INFINITE) {
                        return;
                    }
                    let mut saved = worker.take_request();
                    let pointers = EXCEPTION_POINTERS {
                        ExceptionRecord: &mut saved.record,
                        ContextRecord: &mut saved.context,
                    };
                    let info = if saved.present { &raw const pointers } else { std::ptr::null() };
                    // SAFETY: both records and the pointer pair live on this
                    // worker's stack until the synchronous dump call returns.
                    let result = unsafe { write_to(&folder, worker.kind, saved.thread, info) };
                    *worker.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
                    worker.done.set();
                }
            })
            .map_err(|e| format!("no thread for the dump: {e}"))?;
        Ok(worker)
    }

    fn take_request(&self) -> Snapshot {
        std::mem::take(&mut *self.request.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Has the dump thread write the dump of exception `info` on thread
    /// `thread`, and waits for it at most `wait_ms`.
    ///
    /// # Safety
    /// `info` and both records are null or readable until this returns.
    unsafe fn dump(&self, thread: u32, info: *const EXCEPTION_POINTERS, wait_ms: u32) -> Result<(PathBuf, u64), String> {
        {
            let mut saved = self.request.try_lock().map_err(|_| "dump request busy")?;
            saved.thread = thread;
            // SAFETY: the caller keeps the exception and records readable
            // during this copy. No borrowed data survives the lock release.
            if let Some(pair) = unsafe { info.as_ref() }
                && !pair.ExceptionRecord.is_null() && !pair.ContextRecord.is_null()
            {
                // SAFETY: both non-null records are valid by the contract above.
                unsafe {
                    saved.record = *pair.ExceptionRecord;
                    saved.context = *pair.ContextRecord;
                }
                saved.record.ExceptionRecord = std::ptr::null_mut();
                // The optional x64 XSTATE area follows CONTEXT and was not copied.
                #[cfg(target_arch = "x86_64")]
                { saved.context.ContextFlags &= !0x40; }
                saved.present = true;
            }
        }
        self.ask.set();
        if !self.done.wait(wait_ms) {
            return Err(format!(
                "the dump was not written within {} s (a lock the crash left held?); left to finish if it can",
                wait_ms / 1000
            ));
        }
        self.result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .unwrap_or_else(|| Err("the dump's thread gave no result".into()))
    }
}

/// The dump thread, or why there is none.
static WORKER: OnceLock<Result<&'static Worker, String>> = OnceLock::new();

/// Makes the dump thread, parked, for dumps into `folder`, as
/// `LARP_CRASH_DUMP` says; call once, before title code runs.
pub(crate) fn prepare(folder: &Path) {
    WORKER.get_or_init(|| match Kind::from_env() {
        Kind::Off => Err("off (LARP_CRASH_DUMP=0)".into()),
        kind => Worker::start(folder.to_path_buf(), kind),
    });
}

/// Writes a dump for the exception `info` on the thread [`prepare`] made,
/// once per process (a second fault while dumping, or the title's filter
/// after ours, writes none). Returns the file and its size, or why there is
/// none.
///
/// # Safety
/// `info` is null or comes from the system, for an exception being
/// dispatched on this thread.
pub(crate) unsafe fn write(info: *const EXCEPTION_POINTERS) -> Result<(PathBuf, u64), String> {
    static DONE: AtomicBool = AtomicBool::new(false);
    let worker = match WORKER.get() {
        Some(Ok(worker)) => *worker,
        Some(Err(why)) => return Err(why.clone()),
        None => return Err("no crash log set up".into()),
    };
    if DONE.swap(true, Ordering::AcqRel) {
        return Err("one already written by this process".into());
    }
    // The dump names the faulting thread: this one.
    // SAFETY: no arguments.
    let thread = unsafe { GetCurrentThreadId() };
    // SAFETY: forwarded from the caller; the exception is being dispatched
    // on this thread, which waits in `dump`.
    unsafe { worker.dump(thread, info, worker.kind.wait_ms()) }
}

/// Writes the dump of exception `info` on thread `thread` into `folder`.
///
/// # Safety
/// See [`write`]; `info`, if not null, stays valid while this runs.
unsafe fn write_to(
    folder: &Path,
    kind: Kind,
    thread: u32,
    info: *const EXCEPTION_POINTERS,
) -> Result<(PathBuf, u64), String> {
    use std::os::windows::io::AsRawHandle;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // SAFETY: no arguments.
    let pid = unsafe { GetCurrentProcessId() };
    let path = folder.join(format!("{PREFIX}{now}-{pid}.dmp"));
    let part = folder.join(format!("{PREFIX}{now}-{pid}.dmp{PART}"));
    let file = std::fs::File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    let exception = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: thread,
        ExceptionPointers: info.cast_mut(),
        ClientPointers: 0,
    };
    // SAFETY: our own process and an open file; the exception's pointers
    // are in this process (ClientPointers 0) and live while this runs.
    let ok = unsafe {
        MiniDumpWriteDump(
            GetCurrentProcess(),
            pid,
            file.as_raw_handle(),
            kind.flags(),
            if info.is_null() { std::ptr::null() } else { &exception },
            std::ptr::null(),
            std::ptr::null(),
        )
    } != 0;
    if !ok {
        let error = std::io::Error::last_os_error();
        drop(file);
        let _ = std::fs::remove_file(&part);
        return Err(format!("MiniDumpWriteDump: {error}"));
    }
    let size = file.metadata().map_or(0, |m| m.len());
    drop(file);
    std::fs::rename(&part, &path).map_err(|e| format!("{} to {}: {e}", part.display(), path.display()))?;
    prune(folder, KEEP);
    Ok((path, size))
}

/// Deletes all but the newest `keep` of our dumps in `folder` (by name,
/// which starts with the time). Another process may still be writing a part.
fn prune(folder: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let mut dumps: Vec<(u64, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let stem = name.strip_prefix(PREFIX)?;
            let (time, pid) = stem.strip_suffix(".dmp")?.split_once('-')?;
            let time = time.parse::<u64>().ok()?;
            pid.parse::<u32>().ok()?;
            Some((time, e.path()))
        })
        .collect();
    dumps.sort();
    let excess = dumps.len().saturating_sub(keep);
    for (_, path) in dumps.into_iter().take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A lock around DbgHelp cannot stop other tests from unmapping memory
    // while MiniDumpWriteDump reads it (ERROR_PARTIAL_COPY). Give each real
    // dump its own process with only the selected test running.
    fn ran_in_child() -> bool {
        const CHILD: &str = "DUMP_TEST_CHILD";
        let thread = std::thread::current();
        let name = thread.name().expect("named test thread");
        if std::env::var(CHILD).as_deref() == Ok(name) {
            return false;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--test-threads=1"])
            .env(CHILD, name)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{name}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        true
    }

    #[test]
    fn kinds() {
        assert_eq!(Kind::parse(None), Kind::Small);
        assert_eq!(Kind::parse(Some("small")), Kind::Small);
        assert_eq!(Kind::parse(Some(" FULL ")), Kind::Full);
        assert_eq!(Kind::parse(Some("0")), Kind::Off);
        assert_eq!(Kind::parse(Some("off")), Kind::Off);
        assert_eq!(Kind::parse(Some("what")), Kind::Small);
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("larp-dump-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A small dump of this test process, with no exception: a real
    /// minidump file ("MDMP").
    #[test]
    fn writes_a_minidump() {
        if ran_in_child() {
            return;
        }
        let dir = folder("write");
        // SAFETY: no exception pointers.
        let (path, size) = unsafe { write_to(&dir, Kind::Small, GetCurrentThreadId(), std::ptr::null()) }.unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], b"MDMP");
        assert_eq!(size, bytes.len() as u64);
        assert_eq!(path.extension().unwrap(), "dmp");
        // Named whole: no part left.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// On the parked thread, naming this one, as often as asked.
    #[test]
    fn writes_on_its_own_thread() {
        if ran_in_child() {
            return;
        }
        let dir = folder("thread");
        let worker = Worker::start(dir.clone(), Kind::Small).unwrap();
        for _ in 0..2 {
            // SAFETY: no exception pointers.
            let (path, _) = unsafe { worker.dump(GetCurrentThreadId(), std::ptr::null(), 60_000) }.unwrap();
            assert_eq!(&std::fs::read(&path).unwrap()[..4], b"MDMP");
            std::fs::remove_file(path).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delayed_worker_owns_exception_after_timeout() {
        let worker = Worker::new(Kind::Small).unwrap();
        {
            let mut nested = EXCEPTION_RECORD::default();
            let mut record = EXCEPTION_RECORD {
                ExceptionCode: -42,
                ExceptionRecord: &mut nested,
                ..Default::default()
            };
            let mut context = CONTEXT { Rip: 123, ContextFlags: 0x100041, ..Default::default() };
            let info = EXCEPTION_POINTERS { ExceptionRecord: &mut record, ContextRecord: &mut context };
            // SAFETY: the pair and both records are live until dump returns.
            assert!(unsafe { worker.dump(7, &info, 0) }.unwrap_err().contains("not written within"));
        }
        // Start the reader only after all of the filter's locals are gone.
        std::thread::spawn(move || {
            assert!(worker.ask.wait(0));
            let saved = worker.take_request();
            assert!(saved.present);
            assert_eq!(saved.thread, 7);
            assert_eq!(saved.record.ExceptionCode, -42);
            assert!(saved.record.ExceptionRecord.is_null());
            assert_eq!(saved.context.Rip, 123);
            assert_eq!(saved.context.ContextFlags, 0x100001);
        }).join().unwrap();
    }

    /// A dump not done in time: the faulting thread goes on, and the dump
    /// thread still finishes and names its file.
    #[test]
    fn waits_a_bounded_time() {
        if ran_in_child() {
            return;
        }
        let dir = folder("bounded");
        let worker = Worker::start(dir.clone(), Kind::Small).unwrap();
        // The worker must publish its result before signaling done.
        let gate = worker.result.lock().unwrap();
        // SAFETY: no exception pointers.
        let waited = unsafe { worker.dump(GetCurrentThreadId(), std::ptr::null(), 0) };
        assert!(waited.unwrap_err().contains("not written within 0 s"));
        drop(gate);
        assert!(worker.done.wait(60_000));
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(names.len() == 1 && names[0].ends_with(".dmp"), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_preserves_live_writer_part() {
        const PARENT: &str = "DUMP_TEST_PARENT_PID";
        if let Ok(pid) = std::env::var(PARENT) {
            let pid = pid.parse::<u32>().unwrap();
            prune(&std::env::temp_dir().join(format!("larp-dump-test-active-{pid}")), 0);
            return;
        }

        let dir = folder("active");
        let pid = std::process::id();
        let part = dir.join(format!("{PREFIX}10-{pid}.dmp{PART}"));
        let writer = std::fs::File::create(&part).unwrap();
        let old = dir.join(format!("{PREFIX}5-{pid}.dmp"));
        std::fs::write(&old, b"x").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash_dump::tests::prune_preserves_live_writer_part"])
            .env(PARENT, pid.to_string())
            .status()
            .unwrap();
        assert!(status.success());
        assert!(!old.exists(), "child did not prune the completed dump");
        drop(writer);
        std::fs::rename(part, dir.join(format!("{PREFIX}10-{pid}.dmp"))).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_the_newest() {
        let dir = folder("prune");
        for t in [10, 30, 20, 40] {
            std::fs::write(dir.join(format!("{PREFIX}{t}-1.dmp")), b"x").unwrap();
        }
        std::fs::write(dir.join("other.dmp"), b"x").unwrap();
        std::fs::write(dir.join("crash-notes.part"), b"x").unwrap();
        prune(&dir, 2);
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["crash-30-1.dmp", "crash-40-1.dmp", "crash-notes.part", "other.dmp"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
