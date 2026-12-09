//! `LARP_THREAD_CPU=1`: at every report line, the processor time each of
//! the process's threads ran since the line before, the busiest first, by
//! thread and by name (threads of one name together, a pool's workers), and
//! how busy the machine's processors were, whoever ran on them. A snapshot
//! of the process's threads and a time query for each, every few seconds:
//! nothing is counted while a frame runs.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    ALL_PROCESSOR_GROUPS, GetActiveProcessorCount, GetCurrentProcessId, GetSystemTimes, GetThreadDescription,
    GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
};

/// Whether `LARP_THREAD_CPU=1`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_THREAD_CPU").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("threads: LARP_THREAD_CPU=1, each thread's processor time at every report line");
        }
        on
    })
}

struct Seen {
    at: Instant,
    /// By thread id: its processor time so far (100 ns units) and its name.
    threads: HashMap<u32, (u64, String)>,
    /// The machine's idle, kernel (idle in it) and user time so far.
    machine: (u64, u64, u64),
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

fn units(t: FILETIME) -> u64 {
    u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)
}

fn machine_times() -> (u64, u64, u64) {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut idle, mut kernel, mut user) = (zero, zero, zero);
    // SAFETY: three valid out pointers.
    unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    (units(idle), units(kernel), units(user))
}

/// A thread's name, or "" if it has none.
///
/// # Safety
/// `thread` is an open handle with query rights.
unsafe fn name_of(thread: windows_sys::Win32::Foundation::HANDLE) -> String {
    let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: the caller's handle and a valid out pointer; the text is
    // freed with LocalFree, as the call says.
    unsafe {
        if GetThreadDescription(thread, &mut text) < 0 || text.is_null() {
            return String::new();
        }
        let mut n = 0;
        while *text.add(n) != 0 && n < 256 {
            n += 1;
        }
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
        LocalFree(text.cast());
        name
    }
}

/// Every thread of the process: id, processor time so far, and the name
/// (taken anew only where `known` has none for the id).
fn threads(known: &HashMap<u32, (u64, String)>) -> HashMap<u32, (u64, String)> {
    let mut all = HashMap::with_capacity(known.len() + 16);
    // SAFETY: a snapshot of every thread walked with a sized entry; each
    // thread of ours opened for queries and closed.
    unsafe {
        let me = GetCurrentProcessId();
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
            return all;
        }
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..std::mem::zeroed() };
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == me {
                let id = entry.th32ThreadID;
                let thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id);
                if !thread.is_null() {
                    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
                    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
                    if GetThreadTimes(thread, &mut created, &mut exited, &mut kernel, &mut user) != 0 {
                        let name = match known.get(&id) {
                            Some((_, name)) if !name.is_empty() => name.clone(),
                            _ => name_of(thread),
                        };
                        all.insert(id, (units(kernel) + units(user), name));
                    }
                    CloseHandle(thread);
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    all
}

/// A name with its digits taken out: a pool's workers under one name.
fn kind(name: &str) -> String {
    if name.is_empty() {
        return "(no name)".into();
    }
    let kind: String = name.chars().filter(|c| !c.is_ascii_digit()).collect();
    kind.trim_end_matches([' ', '#', '-', '_', '.']).to_owned()
}

/// At a report line: what each thread ran since the line before.
pub(crate) fn report() {
    if !on() {
        return;
    }
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let known = seen.as_ref().map(|s| &s.threads);
    let empty = HashMap::new();
    let now = threads(known.unwrap_or(&empty));
    let machine = machine_times();
    let at = Instant::now();
    let Some(before) = seen.replace(Seen { at, threads: now, machine }) else {
        return;
    };
    let now = &seen.as_ref().expect("just put").threads;
    let wall = at.duration_since(before.at).as_secs_f64();
    if wall <= 0.0 {
        return;
    }
    // SAFETY: a plain query.
    let processors = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.max(1);
    // Percent of one processor over the wall time.
    let pct = |units: u64| units as f64 / 1e7 / wall * 100.0;
    let mut ran: Vec<(u32, u64, &str)> = now
        .iter()
        .map(|(&id, (t, name))| (id, t.saturating_sub(before.threads.get(&id).map_or(0, |b| b.0)), name.as_str()))
        .collect();
    let all: u64 = ran.iter().map(|r| r.1).sum();
    ran.sort_by_key(|r| std::cmp::Reverse(r.1));
    let (idle, kernel, user) = machine;
    let (idle, busy) = {
        let idle = idle.saturating_sub(before.machine.0);
        let total = kernel.saturating_sub(before.machine.1) + user.saturating_sub(before.machine.2);
        (idle, total.saturating_sub(idle))
    };
    let machine_pct = if idle + busy > 0 { busy as f64 * 100.0 / (idle + busy) as f64 } else { 0.0 };
    tracing::info!(
        "threads: the process ran {:.0}% of one processor over {wall:.1} s ({:.1} of {processors} processors busy with it); \
         the machine's processors {machine_pct:.0}% busy; {} threads, {} of them over 5%",
        pct(all),
        pct(all) / 100.0,
        ran.len(),
        ran.iter().filter(|r| pct(r.1) > 5.0).count(),
    );
    let busiest: Vec<String> = ran
        .iter()
        .take(18)
        .filter(|r| pct(r.1) >= 1.0)
        .map(|&(id, t, name)| format!("{} #{id} {:.0}%", if name.is_empty() { "(no name)" } else { name }, pct(t)))
        .collect();
    tracing::info!("  threads by processor time: {}", busiest.join(", "));
    let mut kinds: Vec<(String, u64, usize, usize)> = Vec::new();
    for &(_, t, name) in &ran {
        let k = kind(name);
        match kinds.iter_mut().find(|x| x.0 == k) {
            Some(x) => (x.1, x.2, x.3) = (x.1 + t, x.2 + 1, x.3 + usize::from(pct(t) >= 1.0)),
            None => kinds.push((k, t, 1, usize::from(pct(t) >= 1.0))),
        }
    }
    kinds.sort_by_key(|k| std::cmp::Reverse(k.1));
    let by_kind: Vec<String> = kinds
        .iter()
        .take(14)
        .filter(|k| pct(k.1) >= 1.0)
        .map(|(k, t, n, working)| format!("{k} x{n} ({working} working) {:.0}%", pct(*t)))
        .collect();
    tracing::info!("  threads by name: {}", by_kind.join(", "));
}

#[cfg(test)]
#[test]
fn a_pools_workers_share_a_kind() {
    assert_eq!(kind("larp pipeline worker 3"), "larp pipeline worker");
    assert_eq!(kind("larp pipeline worker 12"), "larp pipeline worker");
    assert_eq!(kind(""), "(no name)");
    assert_eq!(kind("RenderThread"), "RenderThread");
}

#[cfg(test)]
#[test]
fn reports_this_process_threads_with_their_times() {
    let all = threads(&HashMap::new());
    // SAFETY: a plain query.
    let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    assert!(all.contains_key(&me), "the calling thread is among the process's threads");
}
