//! The title's `Sleep`, passed to the host with the call's place in the
//! title noted for the frame's waits (`larp_gpu::framewaits`): its
//! polls sleep where its render thread ends a frame and where one of its
//! pools has run out, and only the place tells those apart.
//!
//! The optional `LARP_WAIT_SPIN_US` setting lets all title-imported non-alertable single-object waits poll briefly
//! before blocking; it has no caller-RVA filter. It is off by default; see the FAQ before enabling it.
#![allow(non_snake_case)]

use std::hint::spin_loop;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    WaitForSingleObject as host_wait_for_single_object,
    WaitForSingleObjectEx as host_wait_for_single_object_ex,
};

use larp_core::config::parse_saturating_u128;

use crate::{HleModule, hle_export, runtime};

/// `Sleep(ms)`: the return address is the place, and it is on the stack
/// only here, before any frame of ours.
#[unsafe(naked)]
extern "system" fn Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from)
}

/// `Sleep(ms)` called from `caller`.
extern "system" fn sleep_from(ms: u32, caller: usize) {
    // An offset past the image's end is a caller above the title, and
    // reads as one.
    let place = runtime::main_image()
        .and_then(|base| caller.checked_sub(base))
        .unwrap_or(0);
    if larp_gpu::threadcpu::on() {
        note_place(place);
    }
    if ms > 0
        && let Some(us) = shortened(place)
    {
        larp_gpu::framewaits::title_sleep(place, ms, || std::thread::sleep(Duration::from_micros(us)));
        return;
    }
    // SAFETY: plain wait.
    larp_gpu::framewaits::title_sleep(place, ms, || unsafe {
        windows_sys::Win32::System::Threading::Sleep(ms)
    });
}

/// `LARP_SLEEP_SHORT=<1|ab>:<us>:<place>[,<place>...]`: the title's
/// `Sleep(ms)` from those places (hex offsets in its image, as the frame's
/// waits name them) sleeps `us` microseconds instead; `ab` switches it on
/// and off at each report line. A test of whether the title's frame waits
/// on those polls.
struct Short {
    ab: bool,
    us: u64,
    places: Vec<usize>,
}

fn short_plan() -> Option<&'static Short> {
    static PLAN: OnceLock<Option<Short>> = OnceLock::new();
    PLAN.get_or_init(|| {
        let raw = std::env::var("LARP_SLEEP_SHORT").ok()?;
        let plan = parse_short(&raw);
        match &plan {
            Some(p) => {
                tracing::info!(us = p.us, ab = p.ab, places = ?p.places.iter().map(|a| format!("+{a:#x}")).collect::<Vec<_>>(), "LARP_SLEEP_SHORT: the title's Sleep from these places shortened");
                if p.ab {
                    larp_gpu::threadcpu::on_line_ended(short_line);
                }
            }
            None => tracing::warn!("LARP_SLEEP_SHORT={raw:?} not understood (<1|ab>:<us>:<place>[,<place>...])"),
        }
        plan
    })
    .as_ref()
}

fn parse_short(raw: &str) -> Option<Short> {
    let mut parts = raw.trim().splitn(3, ':');
    let ab = match parts.next()?.trim() {
        "1" => false,
        "ab" => true,
        _ => return None,
    };
    let us: u64 = parts.next()?.trim().parse().ok()?;
    let places: Vec<usize> = parts
        .next()?
        .split(',')
        .map(|p| usize::from_str_radix(p.trim().trim_start_matches('+').trim_start_matches("0x"), 16).ok())
        .collect::<Option<_>>()?;
    (us > 0 && us <= 100_000 && !places.is_empty()).then_some(Short { ab, us, places })
}

/// Whether the places are shortened now (`ab`: for this report line).
static SHORT_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

fn short_line() {
    let was = SHORT_NOW.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
    tracing::info!(
        "title sleeps: the chosen places' Sleep {} for the line above (LARP_SLEEP_SHORT)",
        if was { "shortened" } else { "as asked" }
    );
}

/// The microseconds the title's `Sleep` from `place` sleeps instead, if
/// it is shortened now.
fn shortened(place: usize) -> Option<u64> {
    let plan = short_plan()?;
    if plan.ab && !SHORT_NOW.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    plan.places.contains(&place).then_some(plan.us)
}

/// With the thread report on: for the first calls from each place, the
/// title's return addresses on the stack above it and its code around
/// them, to the log (the place's loop and what it polls).
fn note_place(place: usize) {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static SEEN: Mutex<Option<HashMap<usize, (u32, Vec<Vec<usize>>)>>> = Mutex::new(None);
    let Some(base) = runtime::main_image() else { return };
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let (tries, chains) = seen.get_or_insert_with(HashMap::new).entry(place).or_default();
        if chains.len() >= 3 || *tries >= 64 {
            return;
        }
        *tries += 1;
    }
    let size = runtime::image_size(base);
    let chain = title_chain(base, size);
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let (_, chains) = seen.get_or_insert_with(HashMap::new).entry(place).or_default();
        if chains.len() >= 3 || chains.contains(&chain) {
            return;
        }
        chains.push(chain.clone());
    }
    let offsets: Vec<String> = chain.iter().map(|a| format!("+{:#x}", a - base)).collect();
    let code = |from: usize, len: usize| -> String {
        let mut bytes = vec![0u8; len];
        let mut read = 0usize;
        // SAFETY: our own process; a range the kernel copies or refuses.
        let ok = unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                from as *const _,
                bytes.as_mut_ptr().cast(),
                len,
                &mut read,
            )
        } != 0;
        if !ok {
            return "unreadable".to_owned();
        }
        bytes[..read].iter().map(|b| format!("{b:02x}")).collect()
    };
    let at = base + place;
    tracing::info!(
        "title sleep place +{place:#x}: return addresses into the title above it {}; code at +{:#x}: {}",
        offsets.join(" "),
        place.saturating_sub(0x200),
        code(at.saturating_sub(0x200), 0x240),
    );
    for &ret in chain.iter().skip(1).take(4) {
        tracing::info!("title sleep place +{place:#x}: code before +{:#x}: {}", ret - base, code(ret - 0x80, 0x90));
    }
}

/// Return addresses into the title's image on this thread's stack, the
/// nearest first: values in the image whose bytes before are a call.
fn title_chain(base: usize, size: usize) -> Vec<usize> {
    let mut low = 0usize;
    let mut high = 0usize;
    // SAFETY: out values.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits(&mut low, &mut high) };
    let here = 0usize;
    let mut at = (&raw const here as usize) & !7;
    let end = high.min(at + 0x8000);
    let mut out = Vec::new();
    let calls = |ret: usize| -> bool {
        if ret < base + 8 {
            return false;
        }
        let mut b = [0u8; 7];
        let mut read = 0usize;
        // SAFETY: our own process; a range the kernel copies or refuses.
        let ok = unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                (ret - 7) as *const _,
                b.as_mut_ptr().cast(),
                7,
                &mut read,
            )
        } != 0;
        if !ok || read != 7 {
            return false;
        }
        b[2] == 0xe8                                              // call rel32
            || (b[1] == 0xff && b[2] == 0x15)                     // call [rip+disp32]
            || (b[5] == 0xff && (b[6] & 0xf8) == 0xd0)            // call reg
            || (b[4] == 0xff && (b[5] & 0xf8) == 0x50)            // call [reg+disp8]
            || (b[1] == 0xff && (b[2] & 0xf8) == 0x90)            // call [reg+disp32]
            || (b[3] == 0xff && (b[4] & 0xf8) == 0x50)            // call [reg+sib+disp8]
            || (b[0] == 0xff && (b[1] & 0xf8) == 0x90)            // call [reg+sib+disp32]
            || (b[5] == 0xff && (b[6] & 0xf8) == 0x10)            // call [reg]
    };
    while at + 8 <= end && out.len() < 10 {
        // SAFETY: a word of this thread's own stack, below its top.
        let v = unsafe { std::ptr::read(at as *const usize) };
        if (base..base + size).contains(&v) && calls(v) {
            out.push(v);
        }
        at += 8;
    }
    out
}

/// Maximum spin window accepted from the environment. Longer windows
/// have already shown diminishing returns and can steal time from workers.
const MAX_WAIT_SPIN_US: u32 = 200;

/// Poll cadence while the title's wait is in its short spin window.
const WAIT_POLL_INTERVAL: Duration = Duration::from_micros(1);

/// Parse the opt-in spin window, keeping malformed values and unset values off.
/// Parsed saturating (see [`larp_core::config::parse_saturating_u128`]) so a
/// value past `u32::MAX` -- or past `u128::MAX` -- clamps to the cap like
/// any other too-large value, instead of failing to parse and reading as
/// off. The cap is applied before narrowing to `u32`.
fn parse_wait_spin_us(raw: Option<&str>) -> u32 {
    let parsed = raw.and_then(parse_saturating_u128).unwrap_or(0);
    parsed.min(u128::from(MAX_WAIT_SPIN_US)) as u32
}

/// `LARP_WAIT_SPIN_US=ab:<us>`: the spin window on and off by turns, a
/// report line each ([`spin_line`]), to measure it against the same scenes.
fn spin_ab() -> Option<u32> {
    static AB: OnceLock<Option<u32>> = OnceLock::new();
    *AB.get_or_init(|| {
        let raw = std::env::var("LARP_WAIT_SPIN_US").ok()?;
        let us = raw.trim().strip_prefix("ab:")?.trim().parse::<u32>().ok()?.min(MAX_WAIT_SPIN_US);
        tracing::info!(spin_us = us, "title waits: LARP_WAIT_SPIN_US by turns, a report line each");
        larp_gpu::threadcpu::on_line_ended(spin_line);
        Some(us)
    })
}

static SPIN_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Since the last report line: the title's single-object waits that could
/// spin, those that ended while spinning, and those that blocked after it.
static SPIN_COUNTS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn spin_line() {
    use std::sync::atomic::Ordering::Relaxed;
    let [waits, spun, blocked] = SPIN_COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    let on = SPIN_ON.fetch_xor(true, Relaxed);
    tracing::info!(
        "title waits for the line above: spin {} (LARP_WAIT_SPIN_US); {waits} waits, {spun} ended while spinning, {blocked} blocked",
        if on { "on" } else { "off" },
    );
}

/// The spin window is fixed at module initialization, before title imports are resolved.
fn wait_spin_us() -> u32 {
    if let Some(us) = spin_ab() {
        return if SPIN_ON.load(std::sync::atomic::Ordering::Relaxed) { us } else { 0 };
    }
    static SPIN_US: OnceLock<u32> = OnceLock::new();
    *SPIN_US.get_or_init(|| {
        let raw = std::env::var("LARP_WAIT_SPIN_US").ok();
        let requested = raw.as_deref().and_then(parse_saturating_u128);
        let spin_us = parse_wait_spin_us(raw.as_deref());

        if let Some(requested) = requested {
            if requested > u128::from(MAX_WAIT_SPIN_US) {
                tracing::warn!(
                    requested_us = requested.min(u128::from(u64::MAX)) as u64,
                    max_us = MAX_WAIT_SPIN_US,
                    "LARP_WAIT_SPIN_US was clamped"
                );
            }
        } else if raw.is_some() {
            tracing::warn!("invalid LARP_WAIT_SPIN_US; wait polling remains disabled");
        }

        if spin_us != 0 {
            tracing::info!(
                spin_us,
                "opt-in title wait polling enabled (non-alertable single-object waits)"
            );
        }
        spin_us
    })
}

/// Poll a waitable object briefly before making the requested blocking wait.
///
/// A zero-timeout wait is not a peek: if the object is signaled, the call
/// performs the normal acquisition/auto-reset and that result belongs to
/// the caller. Only WAIT_TIMEOUT is safe to retry. If the object is signaled
/// after the last poll, it remains signaled for the final blocking wait.
///
/// A finite timeout can be extended by the spin window plus one in-flight poll;
/// INFINITE remains infinite because internal WAIT_TIMEOUT results are never returned.
#[inline]
fn wait_with_spin(timeout_ms: u32, spin_us: u32, mut wait: impl FnMut(u32) -> u32) -> u32 {
    use std::sync::atomic::Ordering::Relaxed;
    if timeout_ms != 0 {
        SPIN_COUNTS[0].fetch_add(1, Relaxed);
    }
    if timeout_ms == 0 || spin_us == 0 {
        return wait(timeout_ms);
    }

    let deadline = Instant::now() + Duration::from_micros(u64::from(spin_us));
    let mut first_poll = true;
    loop {
        if !first_poll && Instant::now() >= deadline {
            break;
        }
        first_poll = false;

        let result = wait(0);
        if result != WAIT_TIMEOUT {
            SPIN_COUNTS[1].fetch_add(1, Relaxed);
            return result;
        }

        let now = Instant::now();
        if now >= deadline {
            break;
        }

        let next_poll = now + WAIT_POLL_INTERVAL;
        while {
            let now = Instant::now();
            now < next_poll && now < deadline
        } {
            spin_loop();
        }
    }

    SPIN_COUNTS[2].fetch_add(1, Relaxed);
    wait(timeout_ms)
}

/// Alertable waits are passed straight through so APC delivery remains exactly
/// the host API's responsibility.
#[inline]
fn wait_ex_with_spin(
    timeout_ms: u32,
    spin_us: u32,
    alertable: i32,
    mut wait: impl FnMut(u32, i32) -> u32,
) -> u32 {
    if alertable != 0 {
        return wait(timeout_ms, alertable);
    }

    wait_with_spin(timeout_ms, spin_us, |timeout| wait(timeout, alertable))
}

/// The title's WaitForSingleObject, with the optional poll-before-block path.
extern "system" fn WaitForSingleObject(handle: HANDLE, timeout_ms: u32) -> u32 {
    wait_with_spin(timeout_ms, wait_spin_us(), |timeout| unsafe {
        host_wait_for_single_object(handle, timeout)
    })
}

/// The title's WaitForSingleObjectEx; alertable waits are never polled.
extern "system" fn WaitForSingleObjectEx(handle: HANDLE, timeout_ms: u32, alertable: i32) -> u32 {
    wait_ex_with_spin(
        timeout_ms,
        wait_spin_us(),
        alertable,
        |timeout, alertable| unsafe { host_wait_for_single_object_ex(handle, timeout, alertable) },
    )
}

pub(crate) fn module() -> HleModule {
    let mut exports = vec![hle_export!(Sleep)];
    // Do not install wait hooks at all unless explicitly enabled. The default
    // path therefore adds no per-wait branch or atomic read.
    if wait_spin_us() != 0 {
        exports.push(hle_export!(WaitForSingleObject));
        exports.push(hle_export!(WaitForSingleObjectEx));
    }

    HleModule {
        name: "waits",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-synch-*"],
        exports,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, ReleaseMutex, SetEvent,
    };

    #[test]
    fn spin_setting_is_off_by_default_and_bounded() {
        assert_eq!(parse_wait_spin_us(None), 0);
        assert_eq!(parse_wait_spin_us(Some("0")), 0);
        assert_eq!(parse_wait_spin_us(Some(" 50 ")), 50);
        assert_eq!(parse_wait_spin_us(Some("200")), 200);
        assert_eq!(parse_wait_spin_us(Some("201")), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("4294967295")), MAX_WAIT_SPIN_US);
        // Past `u32::MAX`: clamps like the valid huge value above, not off.
        assert_eq!(parse_wait_spin_us(Some("4294967296")), MAX_WAIT_SPIN_US);
        // Past `u64::MAX`: still a positive overflow, so it saturates and
        // clamps to the cap instead of reading as off (`u64::MAX + 1`).
        assert_eq!(parse_wait_spin_us(Some("18446744073709551615")), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("18446744073709551616")), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("99999999999999999999999999")), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("not-a-number")), 0);
        assert_eq!(parse_wait_spin_us(Some("-1")), 0);
    }

    #[test]
    fn signaled_poll_result_is_returned_without_a_second_wait() {
        let mut calls = Vec::new();
        let result = wait_with_spin(100, 50, |timeout| {
            calls.push(timeout);
            WAIT_OBJECT_0
        });

        assert_eq!(result, WAIT_OBJECT_0);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn zero_timeout_is_not_extended_by_the_spin_window() {
        let mut calls = Vec::new();
        let result = wait_with_spin(0, 50, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn disabled_spin_uses_the_original_timeout_once() {
        let mut calls = Vec::new();
        let result = wait_with_spin(17, 0, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [17]);
    }

    #[test]
    fn final_wait_keeps_the_callers_original_timeout() {
        for original_timeout in [17, u32::MAX] {
            let mut calls = Vec::new();
            let result = wait_with_spin(original_timeout, 1, |timeout| {
                calls.push(timeout);
                if timeout == 0 {
                    WAIT_TIMEOUT
                } else {
                    WAIT_OBJECT_0
                }
            });

            assert_eq!(result, WAIT_OBJECT_0);
            assert_eq!(calls.first(), Some(&0));
            assert_eq!(calls.last(), Some(&original_timeout));
        }
    }

    #[test]
    fn non_timeout_statuses_are_returned_without_retrying() {
        for status in [0x80, u32::MAX] {
            let mut calls = 0;
            let result = wait_with_spin(17, 50, |_| {
                calls += 1;
                status
            });

            assert_eq!(result, status);
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn alertable_waits_bypass_polling() {
        let mut calls = Vec::new();
        let result = wait_ex_with_spin(17, 50, 1, |timeout, alertable| {
            calls.push((timeout, alertable));
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [(17, 1)]);
    }

    #[test]
    fn auto_reset_event_poll_consumes_the_signal_exactly_once() {
        // SAFETY: create and close an event owned by this test.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());
        // SAFETY: event is valid and owned by this test.
        assert_ne!(unsafe { SetEvent(event) }, 0);

        let result = wait_ex_with_spin(u32::MAX, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);

        // The successful poll was the caller's wait and consumed the auto-reset
        // signal; it must not be consumed a second time.
        // SAFETY: event remains valid until CloseHandle below.
        assert_eq!(
            unsafe { host_wait_for_single_object(event, 0) },
            WAIT_TIMEOUT
        );
        // SAFETY: close the handle created above.
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }

    #[test]
    fn abandoned_mutex_result_is_returned_and_ownership_is_granted_once() {
        // SAFETY: create and close a mutex owned by this test.
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, std::ptr::null()) };
        assert!(!mutex.is_null());

        let mutex_handle = mutex as usize;
        let owner = std::thread::spawn(move || {
            // SAFETY: the parent keeps the mutex handle open until this thread joins.
            assert_eq!(
                unsafe { host_wait_for_single_object(mutex_handle as HANDLE, u32::MAX) },
                WAIT_OBJECT_0
            );
            // Exiting while owning the mutex deliberately makes it abandoned.
        });
        owner.join().expect("mutex owner thread");

        let mut calls = Vec::new();
        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| {
            calls.push(timeout);
            // SAFETY: the mutex remains valid and is not owned by another thread.
            unsafe { host_wait_for_single_object_ex(mutex, timeout, alertable) }
        });

        assert_eq!(result, 0x80); // WAIT_ABANDONED_0
        assert_eq!(calls, [0]);
        // SAFETY: WAIT_ABANDONED granted ownership to this thread.
        assert_ne!(unsafe { ReleaseMutex(mutex) }, 0);
        // SAFETY: close the mutex created above.
        assert_ne!(unsafe { CloseHandle(mutex) }, 0);
    }

    #[test]
    fn signal_after_the_spin_window_is_seen_by_the_final_wait() {
        // SAFETY: create an event shared with the signaling test thread.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());

        let signal_handle = event as usize;
        let signaler = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            // SAFETY: the parent keeps the event alive until this thread joins.
            assert_ne!(unsafe { SetEvent(signal_handle as HANDLE) }, 0);
        });

        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);
        signaler.join().expect("event signaler thread");

        // SAFETY: close the handle created above after the signaler has joined.
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }
}

#[cfg(test)]
mod short_tests {
    use super::parse_short;

    #[test]
    fn sleep_short_reads_its_mode_microseconds_and_places() {
        let p = parse_short("ab:300:43ae2ad,+0x1e951bb").unwrap();
        assert!(p.ab);
        assert_eq!(p.us, 300);
        assert_eq!(p.places, vec![0x43ae2ad, 0x1e951bb]);
        assert!(!parse_short("1:250:10").unwrap().ab);
        assert!(parse_short("2:250:10").is_none());
        assert!(parse_short("ab:0:10").is_none());
        assert!(parse_short("ab:300:").is_none());
        assert!(parse_short("ab:300:zz").is_none());
    }
}
