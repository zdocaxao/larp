//! `LARP_THREAD_CPU=1`: at every report line, the processor time each of
//! the process's threads ran since the line before, the busiest first, by
//! thread and by name (threads of one name together, a pool's workers), and
//! how busy the machine's processors were, whoever ran on them. A snapshot
//! of the process's threads and a time query for each, every few seconds:
//! nothing is counted while a frame runs.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    ALL_PROCESSOR_GROUPS, GetActiveProcessorCount, GetCurrentProcessId, GetSystemTimes, GetThreadDescription,
    GetCurrentProcess, GetCurrentThreadId, GetProcessAffinityMask, GetThreadTimes, OpenThread,
    SetThreadAffinityMask, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
};

/// What a thread was seen doing, shown beside its name in the report.
#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Role {
    Submit = 1,
    Present = 2,
    Record = 4,
    Queue = 8,
    FrameWait = 16,
    Audio = 32,
}

const ROLE_NAMES: [&str; 6] = ["submits", "presents", "binds draws", "queue calls", "frame wait", "audio"];

/// A title thread calls the console's audio units (DSP, decoder) on this
/// thread (`LARP_THREAD_CPU=1`, `LARP_AUDIO_PRIORITY`).
#[inline]
pub fn audio_thread() {
    if on() || audio_priority_mode().is_some() {
        role_always(Role::Audio);
    }
}

thread_local! {
    static ROLES: Cell<u8> = const { Cell::new(0) };
}

/// The roles of every thread seen in one, by thread id.
static ROLE_OF: Mutex<Option<HashMap<u32, u8>>> = Mutex::new(None);

/// Notes that this thread does `r` (`LARP_THREAD_CPU=1`): a thread-local
/// check, and a lock the first time only.
#[inline]
pub(crate) fn role(r: Role) {
    if !on() && record_priority_mode().is_none() {
        return;
    }
    role_always(r);
}

fn role_always(r: Role) {
    ROLES.with(|c| {
        let had = c.get();
        if had & r as u8 == 0 {
            c.set(had | r as u8);
            // SAFETY: a plain query.
            let id = unsafe { GetCurrentThreadId() };
            ROLE_OF.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(id, had | r as u8);
        }
    });
}

fn roles_text(bits: u8) -> String {
    let names: Vec<&str> = ROLE_NAMES.iter().enumerate().filter(|(i, _)| bits >> i & 1 != 0).map(|(_, n)| *n).collect();
    if names.is_empty() { String::new() } else { format!(" [{}]", names.join(", ")) }
}

/// `LARP_D3D_BACKGROUND`: what is done with the D3D12 runtime's background
/// threads ("D3D Background Thread N", the driver's shader recompiles at
/// idle priority, which take the hardware threads beside the title's):
/// `off`, the runtime asked to stop that work and the threads held to one
/// processor; `ab`, that and their usual state by turns, one report line
/// each; anything else, nothing.
fn background_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LARP_D3D_BACKGROUND").as_deref().map(str::trim) {
        Ok("off") => 1,
        Ok("ab") => 2,
        _ => 0,
    })
}

/// Whether the background threads are held now (`LARP_D3D_BACKGROUND`).
static HELD: AtomicBool = AtomicBool::new(false);

const BACKGROUND: &str = "D3D Background Thread";

/// Holds the D3D12 runtime's background work (`hold`) or lets it run as
/// usual: the runtime's background processing mode, and the affinity of
/// its threads among `threads`.
fn background(hold: bool, threads: &HashMap<u32, (u64, String)>) {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED, D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK,
        D3D12_MEASUREMENTS_ACTION_KEEP_ALL, ID3D12Device6,
    };
    use windows::core::Interface;
    static SAID: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
    if let Some(host) = crate::host::host_if_initialized() {
        let mode = if hold { D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK } else { D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED };
        let done = host
            .device
            .cast::<ID3D12Device6>()
            // SAFETY: a mode and an action, no event or out value.
            .and_then(|d| unsafe { d.SetBackgroundProcessingMode(mode, D3D12_MEASUREMENTS_ACTION_KEEP_ALL, None, None) });
        SAID[usize::from(hold)].call_once(|| match &done {
            Ok(()) => tracing::info!(hold, "threads: the D3D12 runtime's background processing mode set"),
            Err(e) => tracing::info!(hold, "threads: the D3D12 runtime's background processing mode not set ({e}; stopping the work needs Windows' developer mode)"),
        });
    }
    let (mut allowed, mut system) = (0usize, 0usize);
    // SAFETY: our own process and two valid out pointers.
    if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system) } == 0 || allowed == 0 {
        return;
    }
    // Held: the process's last processor alone.
    let mask = if hold { 1usize << (usize::BITS - 1 - allowed.leading_zeros()) } else { allowed };
    let idle = hold && background_idle_next();
    let mut set = 0;
    for (&id, (_, name)) in threads {
        if !name.starts_with(BACKGROUND) {
            continue;
        }
        // SAFETY: a thread of ours opened to set its affinity and priority,
        // then closed.
        unsafe {
            let thread = OpenThread(THREAD_SET_LIMITED_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION, 0, id);
            if !thread.is_null() {
                set += usize::from(SetThreadAffinityMask(thread, mask) != 0);
                if background_idle_mode() != 0 {
                    windows_sys::Win32::System::Threading::SetThreadPriority(thread, if idle { -15 } else { 0 });
                }
                CloseHandle(thread);
            }
        }
    }
    HELD.store(hold, Relaxed);
    tracing::info!(
        "threads: D3D background threads {}{} from now ({set} threads' processors set)",
        if hold { "held to one processor" } else { "free" },
        if idle { " at idle priority" } else { "" }
    );
}

/// `LARP_D3D_BACKGROUND_IDLE=1|ab`: the held background threads also run
/// at idle priority (the title's threads take their processor first);
/// `ab`, that and their usual priority by turns, two report lines each.
fn background_idle_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LARP_D3D_BACKGROUND_IDLE").as_deref().map(str::trim) {
        Ok("1") => 1,
        Ok("ab") => 2,
        _ => 0,
    })
}

/// Lines the idle priority has been decided for, and whether it is on now.
static IDLE_LINES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static IDLE_NOW: AtomicBool = AtomicBool::new(false);

/// Says what the line above had, and decides the next line.
fn background_idle_next() -> bool {
    let next = match background_idle_mode() {
        1 => true,
        2 => (IDLE_LINES.fetch_add(1, Relaxed) / 2) % 2 == 0,
        _ => false,
    };
    if background_idle_mode() == 2 {
        let was = IDLE_NOW.swap(next, Relaxed);
        tracing::info!(
            "threads: D3D background threads at {} priority for the line above (LARP_D3D_BACKGROUND_IDLE)",
            if was { "idle" } else { "their usual" }
        );
    }
    next
}

/// Without the thread report (`LARP_THREAD_CPU`): `LARP_D3D_BACKGROUND`
/// at each report line all the same, with the threads' names kept here.
fn background_line_without_report() {
    static NAMES: Mutex<Option<HashMap<u32, (u64, String)>>> = Mutex::new(None);
    let mode = background_mode();
    if mode == 0 || on() {
        return;
    }
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let now = threads(names.as_ref().unwrap_or(&HashMap::new()));
    let hold = mode == 1 || !HELD.load(Relaxed);
    background(hold, &now);
    *names = Some(now);
}

/// Whether `LARP_THREAD_CPU=1`.
pub fn on() -> bool {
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

/// What else is done at each report line, right after the frame-rate line
/// (`larp-hle`: a title setting measured by turns, `LARP_SETTING_AB`).
static ON_LINE: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

/// Adds what is done at each report line, after the frame-rate line.
pub fn on_line_ended(f: fn()) {
    ON_LINE.lock().unwrap_or_else(|e| e.into_inner()).push(f);
}

pub(crate) fn line_ended() {
    let all = ON_LINE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for f in all {
        f();
    }
    // The priorities asked for, with or without the report of threads.
    background_line_without_report();
    if audio_priority_mode().is_some() || submit_priority_mode().is_some() || record_priority_mode().is_some() {
        let roles = ROLE_OF.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
        audio_priority_line(&roles);
        submit_priority_line(&roles);
        record_priority_line(&roles);
    }
}

/// `LARP_RECORD_PRIORITY=[ab]<render>[,<others>]`: the priority (-2 to 2)
/// of the title's render thread (the thread that closes the most lists:
/// the causal test, `LARP_CAUSAL`, found the frame waits on its lists
/// one after another) and of its other recording threads; `ab`: those and
/// 0 by turns, one report line each.
fn record_priority_mode() -> Option<(bool, i32, i32)> {
    static MODE: OnceLock<Option<(bool, i32, i32)>> = OnceLock::new();
    *MODE.get_or_init(|| {
        let text = std::env::var("LARP_RECORD_PRIORITY").ok()?;
        let parsed = parse_record_priority(&text);
        match parsed {
            Some((ab, render, others)) => {
                tracing::info!(render, others, ab, "threads: the title's recording threads' priority (LARP_RECORD_PRIORITY)");
            }
            None => tracing::warn!("LARP_RECORD_PRIORITY={text:?} not understood ([ab]<render>[,<others>])"),
        }
        parsed
    })
}

fn parse_record_priority(text: &str) -> Option<(bool, i32, i32)> {
    let text = text.trim();
    let (ab, rest) = match text.strip_prefix("ab") {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let mut parts = rest.split(',');
    let render = parts.next()?.trim().parse::<i32>().ok()?.clamp(-2, 2);
    let others = match parts.next() {
        Some(o) => o.trim().parse::<i32>().ok()?.clamp(-2, 2),
        None => 0,
    };
    parts.next().is_none().then_some((ab, render, others))
}

thread_local! {
    /// This thread's list closes not yet added to [`CLOSES`].
    static CLOSED: Cell<u32> = const { Cell::new(0) };
}

/// Since the last report line: list closes by thread, in steps of 16.
static CLOSES: Mutex<Option<HashMap<u32, u64>>> = Mutex::new(None);

/// A title list was closed on this thread.
#[inline]
pub(crate) fn list_closed() {
    if record_priority_mode().is_none() {
        return;
    }
    CLOSED.with(|c| {
        let n = c.get() + 1;
        if n < 16 {
            c.set(n);
            return;
        }
        c.set(0);
        // SAFETY: a plain query.
        let id = unsafe { GetCurrentThreadId() };
        *CLOSES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).entry(id).or_default() += 16;
    });
}

/// The render thread now, and the priorities the recording threads have.
static RECORD_NOW: Mutex<(u32, i32, i32)> = Mutex::new((0, 0, 0));

fn record_priority_line(roles: &HashMap<u32, u8>) {
    use windows_sys::Win32::System::Threading::SetThreadPriority;
    let Some((ab, render, others)) = record_priority_mode() else {
        return;
    };
    let closes = CLOSES.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let total: u64 = closes.values().sum();
    let busiest = closes.iter().max_by_key(|c| *c.1).map(|(&id, &n)| (id, n));
    let mut now = RECORD_NOW.lock().unwrap_or_else(|e| e.into_inner());
    let (had_render, had_r, had_o) = *now;
    let (next_r, next_o) = if ab && (had_r, had_o) != (0, 0) { (0, 0) } else { (render, others) };
    let render_id = busiest.map_or(had_render, |b| b.0);
    let set_one = |id: u32, p: i32| -> bool {
        // SAFETY: a thread of ours opened to set its priority, then closed.
        unsafe {
            let thread = OpenThread(THREAD_SET_LIMITED_INFORMATION, 0, id);
            if thread.is_null() {
                return false;
            }
            let ok = SetThreadPriority(thread, p) != 0;
            CloseHandle(thread);
            ok
        }
    };
    let mut set = 0usize;
    for (&id, &bits) in roles {
        if bits & Role::Record as u8 == 0 {
            continue;
        }
        let p = if id == render_id { next_r } else { next_o };
        set += usize::from(set_one(id, p));
    }
    if render_id != 0 && roles.get(&render_id).is_none_or(|b| b & Role::Record as u8 == 0) {
        set += usize::from(set_one(render_id, next_r));
    }
    if had_render != 0 && had_render != render_id && roles.get(&had_render).is_none_or(|b| b & Role::Record as u8 == 0) {
        set_one(had_render, 0);
    }
    *now = (render_id, next_r, next_o);
    let share = busiest.map_or(0.0, |b| b.1 as f64 * 100.0 / total.max(1) as f64);
    tracing::info!(
        "threads: recording threads had {} for the line above (LARP_RECORD_PRIORITY); the render thread #{render_id} closed {share:.0}% of the lists; render {next_r}, others {next_o} from now, {set} set",
        if (had_r, had_o) == (0, 0) { "normal priority".to_owned() } else { format!("priority render {had_r} others {had_o}") },
    );
}

#[test]
fn record_priority_reads_render_and_others() {
    assert_eq!(parse_record_priority("ab2"), Some((true, 2, 0)));
    assert_eq!(parse_record_priority("ab2,1"), Some((true, 2, 1)));
    assert_eq!(parse_record_priority("1"), Some((false, 1, 0)));
    assert_eq!(parse_record_priority("ab9,-9"), Some((true, 2, -2)));
    assert_eq!(parse_record_priority("x"), None);
    assert_eq!(parse_record_priority("ab1,2,3"), None);
}

/// At a report line over `frames` frames of `draws` draws each: what each
/// thread ran since the line before, and the submit path's places.
pub(crate) fn report(frames: f64, draws: f64) {
    if !on() {
        return;
    }
    crate::submitzones::account_line(frames);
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
    let roles = ROLE_OF.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let busiest: Vec<String> = ran
        .iter()
        .take(18)
        .filter(|r| pct(r.1) >= 1.0)
        .map(|&(id, t, name)| {
            format!(
                "{}{} #{id} {:.0}%",
                if name.is_empty() { "(no name)" } else { name },
                roles_text(roles.get(&id).copied().unwrap_or(0)),
                pct(t)
            )
        })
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
    // The threads that bound draws, together.
    let (mut binders, mut bound) = (0, 0);
    for &(id, t, _) in &ran {
        if roles.get(&id).is_some_and(|r| r & Role::Record as u8 != 0) {
            (binders, bound) = (binders + 1, bound + t);
        }
    }
    tracing::info!("  threads that bind draws: {binders}, {:.0}% together", pct(bound));
    if sample_on() {
        let busy: Vec<u32> = ran.iter().filter(|r| r.2 != "larp-sampler" && pct(r.1) >= 5.0).take(40).map(|r| r.0).collect();
        sample_report(&busy, now, draws >= 1500.0);
    }
    let mode = background_mode();
    if mode != 0 {
        let used: u64 = ran.iter().filter(|r| r.2.starts_with(BACKGROUND)).map(|r| r.1).sum();
        let held = HELD.load(Relaxed);
        tracing::info!(
            "threads: D3D background threads were {} for the line above (LARP_D3D_BACKGROUND), {:.0}% together",
            if held { "held" } else { "free" },
            pct(used)
        );
        let hold = mode == 1 || !held;
        background(hold, now);
    }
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

// `LARP_AUDIO_PRIORITY`: the priority of the title's threads that call the
// console's audio units (the mixer: the DSP's reverb, the decoder's Opus,
// most of a processor when the city is busy). A number (-2 to 2) sets it;
// `ab` gives them 1 (above normal) and 0 by turns, one report line each.

/// `Some((ab, priority))` when `LARP_AUDIO_PRIORITY` is set.
fn audio_priority_mode() -> Option<(bool, i32)> {
    static MODE: OnceLock<Option<(bool, i32)>> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LARP_AUDIO_PRIORITY").as_deref().map(str::trim) {
        Ok("ab") => Some((true, 1)),
        Ok(v) => v.parse::<i32>().ok().map(|p| (false, p.clamp(-2, 2))),
        Err(_) => None,
    })
}

/// The priority given to the audio threads now (`LARP_AUDIO_PRIORITY`).
static AUDIO_PRIORITY: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Gives `priority` to the threads seen in a role of `mask`; how many took it.
fn set_priority(roles: &HashMap<u32, u8>, mask: u8, priority: i32) -> usize {
    use windows_sys::Win32::System::Threading::SetThreadPriority;
    let mut set = 0;
    for (&id, &bits) in roles {
        if bits & mask == 0 {
            continue;
        }
        // SAFETY: a thread of ours opened to set its priority, then closed.
        unsafe {
            let thread = OpenThread(THREAD_SET_LIMITED_INFORMATION, 0, id);
            if !thread.is_null() {
                set += usize::from(SetThreadPriority(thread, priority) != 0);
                CloseHandle(thread);
            }
        }
    }
    set
}

/// At a report line: says what the audio threads had for the line above and
/// gives them what they have next (every line: a thread seen since takes it).
fn audio_priority_line(roles: &HashMap<u32, u8>) {
    let Some((ab, priority)) = audio_priority_mode() else {
        return;
    };
    let had = AUDIO_PRIORITY.load(Relaxed);
    let next = if ab && had != 0 { 0 } else { priority };
    let set = set_priority(roles, Role::Audio as u8, next);
    AUDIO_PRIORITY.store(next, Relaxed);
    if ab || had != next {
        tracing::info!("threads: audio threads had priority {had} for the line above (LARP_AUDIO_PRIORITY); {next} from now, {set} set");
    }
}

/// `LARP_SUBMIT_PRIORITY`: the priority of the title's threads that submit
/// to its queues and present (a number, -2 to 2), or `ab<n>`: `n` and 0 by
/// turns, one report line each. The submitting thread runs a third of the
/// time and waits the rest; under load (most processors busy) a wait's end
/// waits for a processor, and the card for the submission.
fn submit_priority_mode() -> Option<(bool, i32)> {
    static MODE: OnceLock<Option<(bool, i32)>> = OnceLock::new();
    *MODE.get_or_init(|| {
        let text = std::env::var("LARP_SUBMIT_PRIORITY").ok()?;
        let text = text.trim();
        let (ab, n) = match text.strip_prefix("ab") {
            Some(n) => (true, n),
            None => (false, text),
        };
        let n = n.parse::<i32>().ok()?.clamp(-2, 2);
        tracing::info!(priority = n, ab, "threads: the title's submitting threads' priority (LARP_SUBMIT_PRIORITY)");
        Some((ab, n))
    })
}

static SUBMIT_PRIORITY: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Notes this thread submits or presents (`r`), for `LARP_SUBMIT_PRIORITY`
/// as for the report.
#[inline]
pub(crate) fn submit_thread(r: Role) {
    if on() || submit_priority_mode().is_some() {
        role_always(r);
    }
}

fn submit_priority_line(roles: &HashMap<u32, u8>) {
    let Some((ab, priority)) = submit_priority_mode() else {
        return;
    };
    let had = SUBMIT_PRIORITY.load(Relaxed);
    let next = if ab && had != 0 { 0 } else { priority };
    let set = set_priority(roles, Role::Submit as u8 | Role::Present as u8, next);
    SUBMIT_PRIORITY.store(next, Relaxed);
    if ab || had != next {
        tracing::info!("threads: submitting threads had priority {had} for the line above (LARP_SUBMIT_PRIORITY); {next} from now, {set} set");
    }
}

// Sampling (`LARP_THREAD_SAMPLE=1`, with `LARP_THREAD_CPU=1`).
//
// A thread of the layer's own stops each thread that ran over 5% of a
// processor in the last report, a few at a time, about a thousand stops a
// second in all, reads its instruction pointer and lets it go on at once:
// nothing is taken while a thread stands stopped but two kernel calls, so
// no lock it may hold is waited for. Each report line tells the busiest
// threads' samples by module; every sixth line writes every place sampled
// more than once since the start, by thread, with the host's modules, to
// `logs/samples.txt` beside the layer's folder, to be looked up in the
// build's symbols.

/// Whether `LARP_THREAD_SAMPLE=1`.
fn sample_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| on() && std::env::var("LARP_THREAD_SAMPLE").is_ok_and(|v| v.trim() == "1"))
}

/// The threads to sample (from the last report).
static TARGETS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Threads stopped at each tick of the sampler.
const AT_A_TICK: usize = 6;

#[derive(Default)]
struct Samples {
    /// Since the last report line, by thread: instruction pointers.
    line: HashMap<u32, Vec<u64>>,
    /// Since the start, lines of play only, by thread and instruction pointer.
    all: HashMap<(u32, u64), u32>,
    /// Since the start, samples by thread.
    count: HashMap<u32, u64>,
    /// Since the last report line, of samples in the system's library
    /// (a wait, most of them): the first three return addresses into the
    /// layer found on the stack, by thread.
    line_under: HashMap<u32, Vec<[u64; 3]>>,
    /// Since the start, lines of play only: those addresses, by thread.
    under: HashMap<(u32, u64), u32>,
    /// Since the last report line, by thread and [`SLICE_MS`] slice of the
    /// frame after the present: samples waiting in a kernel call, in the
    /// layer, in the title's image, elsewhere.
    line_slices: HashMap<(u32, u8), [u32; 4]>,
    /// Since the start, lines of play only: those.
    slices: HashMap<(u32, u8), [u32; 4]>,
    /// Since the start, lines of play only: the three return addresses
    /// together, by thread and the sample's kind (as in `line_slices`).
    chains: HashMap<(u32, u8, [u64; 3]), u32>,
    /// Since the last report line: those.
    line_chains: HashMap<(u32, u8, [u64; 3]), u32>,
}

/// The slices of the frame the samples are counted by, and their
/// milliseconds (the last: later).
const SLICES: u64 = 16;
const SLICE_MS: u64 = 5;

/// An image's base and end (`ntdll.dll`; the layer's own).
fn image_of(name: Option<&str>) -> (u64, u64) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::ProcessStatus::{GetModuleInformation, MODULEINFO};
    let wide: Option<Vec<u16>> = name.map(|n| n.encode_utf16().chain([0]).collect());
    // SAFETY: a loaded image and a sized out value.
    unsafe {
        let module = GetModuleHandleW(wide.as_ref().map_or(std::ptr::null(), |w| w.as_ptr()));
        let mut info: MODULEINFO = std::mem::zeroed();
        if module.is_null() || GetModuleInformation(GetCurrentProcess(), module, &mut info, size_of::<MODULEINFO>() as u32) == 0 {
            return (0, 0);
        }
        let base = info.lpBaseOfDll as u64;
        (base, base + u64::from(info.SizeOfImage))
    }
}

static SAMPLES: Mutex<Option<Samples>> = Mutex::new(None);

/// The host's modules of the process: base, end, name; by base.
fn modules() -> Vec<(u64, u64, String)> {
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::ProcessStatus::{EnumProcessModules, GetModuleBaseNameW, GetModuleInformation, MODULEINFO};
    let mut out = Vec::new();
    // SAFETY: our own process, sized buffers and out values.
    unsafe {
        let process = GetCurrentProcess();
        let mut handles: Vec<HMODULE> = vec![std::ptr::null_mut(); 1024];
        let mut needed = 0u32;
        if EnumProcessModules(process, handles.as_mut_ptr(), (handles.len() * size_of::<HMODULE>()) as u32, &mut needed) == 0 {
            return out;
        }
        handles.truncate((needed as usize / size_of::<HMODULE>()).min(handles.len()));
        for &m in &handles {
            let mut info: MODULEINFO = std::mem::zeroed();
            if GetModuleInformation(process, m, &mut info, size_of::<MODULEINFO>() as u32) == 0 {
                continue;
            }
            let mut name = [0u16; 260];
            let n = GetModuleBaseNameW(process, m, name.as_mut_ptr(), name.len() as u32) as usize;
            let base = info.lpBaseOfDll as u64;
            out.push((base, base + u64::from(info.SizeOfImage), String::from_utf16_lossy(&name[..n.min(name.len())])));
        }
    }
    out.sort_by_key(|m| m.0);
    out
}

fn module_of(modules: &[(u64, u64, String)], at: u64) -> Option<&(u64, u64, String)> {
    let i = modules.partition_point(|m| m.0 <= at);
    modules[..i].last().filter(|m| at < m.1)
}

/// The code section (`.text`) of the image at `base`: start and end.
fn text_of(base: u64) -> (u64, u64) {
    if base == 0 {
        return (0, 0);
    }
    // SAFETY: a mapped image keeps its headers: `e_lfanew` at 0x3c, the
    // file header's section count at +6 and optional header size at +20,
    // and 40-byte section headers after the optional header.
    unsafe {
        let nt = base + u64::from(((base + 0x3c) as *const u32).read_unaligned());
        let sections = u64::from(((nt + 6) as *const u16).read_unaligned());
        let optional = u64::from(((nt + 20) as *const u16).read_unaligned());
        let first = nt + 24 + optional;
        for i in 0..sections.min(96) {
            let h = first + i * 40;
            let name = (h as *const [u8; 8]).read_unaligned();
            if name.starts_with(b".text") {
                let size = u64::from(((h + 8) as *const u32).read_unaligned());
                let at = u64::from(((h + 12) as *const u32).read_unaligned());
                return (base + at, base + at + size);
            }
        }
    }
    (0, 0)
}

/// Whether `a` is a return address into `code`: in it, and the bytes
/// before it a call (direct, through a register or through memory).
fn return_into(code: (u64, u64), a: u64) -> bool {
    if a < code.0 + 7 || a >= code.1 {
        return false;
    }
    // SAFETY: seven bytes of the layer's own mapped code section.
    let b = unsafe { ((a - 7) as *const [u8; 7]).read_unaligned() };
    b[2] == 0xe8
        || (b[1] == 0xff && b[2] == 0x15)
        || (b[5] == 0xff && (b[6] & 0xf8) == 0xd0)
        || (b[5] == 0xff && (b[6] & 0xf8) == 0x10)
        || (b[4] == 0xff && (b[5] & 0xf8) == 0x50)
        || (b[3] == 0xff && (b[4] & 0xf8) == 0x50)
        || (b[1] == 0xff && (b[2] & 0xf8) == 0x90)
        || (b[0] == 0xff && (b[1] & 0xf8) == 0x90)
}

#[repr(C, align(16))]
struct Context(windows_sys::Win32::System::Diagnostics::Debug::CONTEXT);

fn start_sampler() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("larp-sampler".into()).spawn(sampler);
    });
}

fn sampler() {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT_CONTROL_AMD64, GetThreadContext, ReadProcessMemory};
    use windows_sys::Win32::System::Threading::{ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME};
    let mut handles: HashMap<u32, HANDLE> = HashMap::new();
    // SAFETY: a plain value, filled by the kernel.
    let mut context: Box<Context> = Box::new(unsafe { std::mem::zeroed() });
    let mut taken: Vec<(u32, u64, [u64; 3], usize)> = Vec::with_capacity(AT_A_TICK);
    let mut next = 0usize;
    let (ntdll, ntdll_end) = image_of(Some("ntdll.dll"));
    let (own, own_end) = image_of(None);
    let code = text_of(own);
    let mut title = (0u64, 0u64);
    let mut ticks = 0u64;
    let mut stack = [0u64; 256];
    loop {
        if title.0 == 0 && ticks % 1000 == 0 {
            title = modules()
                .into_iter()
                .filter(|m| m.2.starts_with("larp-image-"))
                .max_by_key(|m| m.1 - m.0)
                .map_or((0, 0), |m| (m.0, m.1));
        }
        ticks += 1;
        std::thread::sleep(std::time::Duration::from_micros(1000));
        let targets: Vec<u32> = TARGETS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if targets.is_empty() {
            continue;
        }
        taken.clear();
        for _ in 0..AT_A_TICK.min(targets.len()) {
            let id = targets[next % targets.len()];
            next = next.wrapping_add(1);
            let thread = *handles.entry(id).or_insert_with(|| {
                // SAFETY: a thread of ours, opened to stop it and read where it is.
                unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION, 0, id) }
            });
            if thread.is_null() {
                continue;
            }
            context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
            let mut read = 0usize;
            // SAFETY: the thread is stopped for two kernel calls (the second,
            // in the system's library only, copies its stack through the
            // kernel, which fails rather than faults) and let go.
            let rip = unsafe {
                if SuspendThread(thread) == u32::MAX {
                    continue;
                }
                let got = GetThreadContext(thread, &mut context.0) != 0;
                if got {
                    let rsp = context.0.Rsp;
                    if ReadProcessMemory(GetCurrentProcess(), rsp as *const _, stack.as_mut_ptr().cast(), size_of_val(&stack), &mut read) == 0 {
                        read = 0;
                    }
                }
                ResumeThread(thread);
                if !got {
                    continue;
                }
                context.0.Rip
            };
            let mut under = [0u64; 3];
            for (slot, a) in under.iter_mut().zip(stack[..read / 8].iter().copied().filter(|&a| return_into(code, a))) {
                *slot = a;
            }
            // A thread stopped just past a `syscall` in the system's library
            // waits in the kernel.
            let class = if (ntdll + 2..ntdll_end).contains(&rip) {
                // SAFETY: two bytes of the system library's mapped image.
                let before = unsafe { std::ptr::read_unaligned((rip - 2) as *const [u8; 2]) };
                if before == [0x0f, 0x05] { 0 } else { 3 }
            } else if (own..own_end).contains(&rip) {
                1
            } else if (title.0..title.1).contains(&rip) {
                2
            } else {
                3
            };
            taken.push((id, rip, under, class));
        }
        if taken.is_empty() {
            continue;
        }
        let slice = (crate::framewaits::since_present_ns() / 1_000_000 / SLICE_MS).min(SLICES - 1) as u8;
        let mut samples = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
        let s = samples.get_or_insert_with(Samples::default);
        for &(id, rip, under, class) in &taken {
            s.line.entry(id).or_default().push(rip);
            if under[0] != 0 {
                if class == 0 {
                    s.line_under.entry(id).or_default().push(under);
                }
                *s.line_chains.entry((id, class as u8, under)).or_default() += 1;
            }
            s.line_slices.entry((id, slice)).or_default()[class] += 1;
        }
    }
}

/// At a report line: the threads to sample next (`targets`, the busiest
/// first), where the busiest were since the line before by module, and
/// every sixth line the file of places.
fn sample_report(targets: &[u32], names: &HashMap<u32, (u64, String)>, playing: bool) {
    static LINES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    *TARGETS.lock().unwrap_or_else(|e| e.into_inner()) = targets.to_vec();
    start_sampler();
    let modules = modules();
    let mut samples = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = samples.as_mut() else {
        return;
    };
    let name = |id: u32| names.get(&id).map_or("", |n| n.1.as_str()).to_owned();
    let line = std::mem::take(&mut s.line);
    let line_under = std::mem::take(&mut s.line_under);
    let line_slices = std::mem::take(&mut s.line_slices);
    let line_chains = std::mem::take(&mut s.line_chains);
    // Only lines of play are kept (a world drawn: menus and loading left out).
    if playing {
        for (key, counts) in line_slices {
            let all = s.slices.entry(key).or_default();
            for (a, n) in all.iter_mut().zip(counts) {
                *a += n;
            }
        }
        for (&id, all) in &line_under {
            for under in all {
                for &a in under.iter().filter(|a| **a != 0) {
                    *s.under.entry((id, a)).or_default() += 1;
                }
            }
        }
        for (key, n) in line_chains {
            *s.chains.entry(key).or_default() += n;
        }
        for (&id, rips) in &line {
            for &rip in rips {
                *s.all.entry((id, rip)).or_default() += 1;
            }
            *s.count.entry(id).or_default() += rips.len() as u64;
        }
    }
    for &id in targets.iter().take(3) {
        let Some(rips) = line.get(&id) else {
            continue;
        };
        let mut by: Vec<(String, usize)> = Vec::new();
        for rip in rips {
            let m = module_of(&modules, *rip).map_or_else(|| "no host module".to_owned(), |m| m.2.clone());
            match by.iter_mut().find(|b| b.0 == m) {
                Some(b) => b.1 += 1,
                None => by.push((m, 1)),
            }
        }
        by.sort_by_key(|b| std::cmp::Reverse(b.1));
        let text: Vec<String> = by.iter().take(8).map(|(m, n)| format!("{m} {:.0}%", *n as f64 * 100.0 / rips.len() as f64)).collect();
        tracing::info!("  samples of {} #{id} ({} samples): {}", name(id), rips.len(), text.join(", "));
    }
    if LINES.fetch_add(1, Relaxed) % 6 != 5 {
        return;
    }
    let Some(path) = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.parent()?.join("logs").join("samples.txt"))) else {
        return;
    };
    let mut text = String::with_capacity(1 << 20);
    use std::fmt::Write as _;
    for (base, end, m) in &modules {
        let _ = writeln!(text, "module {base:x} {:x} {m}", end - base);
    }
    for (&id, &total) in &s.count {
        let roles = ROLE_OF.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|r| r.get(&id).copied()).unwrap_or(0);
        let _ = writeln!(text, "thread {id} {total} {}{}", name(id), roles_text(roles));
    }
    for (&(id, rip), &n) in &s.all {
        let _ = writeln!(text, "{id} {rip:x} {n}");
    }
    for (&(id, a), &n) in &s.under {
        let _ = writeln!(text, "under {id} {a:x} {n}");
    }
    for (&(id, class, [a, b, c]), &n) in &s.chains {
        let _ = writeln!(text, "chain {id} {a:x} {b:x} {c:x} {n} {class}");
    }
    for (&(id, slice), c) in &s.slices {
        let _ = writeln!(text, "slice {id} {slice} {} {} {} {}", c[0], c[1], c[2], c[3]);
    }
    match std::fs::write(&path, text) {
        Ok(()) => tracing::info!("  sampling: places written to {}", path.display()),
        Err(e) => tracing::info!("  sampling: places not written to {}: {e}", path.display()),
    }
}
