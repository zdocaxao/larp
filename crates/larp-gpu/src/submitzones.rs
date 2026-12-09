//! The submit path's zones in the profiler (builds that are its client,
//! `larp_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;
use larp_tracy::Zone;

/// A place or stage that has a zone.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
    /// `LARP_THREAD_CPU=1`: the places this thread is in, innermost last,
    /// each with when its time was last counted ([`account_line`]).
    static TIMED: RefCell<Vec<(Place, Instant)>> = const { RefCell::new(Vec::new()) };
}

/// The places and stages there are.
const PLACES: usize = Place::FrameWait as usize + 1;

/// `LARP_THREAD_CPU=1`: wall time in each place or stage (nanoseconds) and
/// the times it was entered, on every thread, since the last report line.
static PLACE_NS: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];
static PLACE_N: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];

fn counted(top: &mut (Place, Instant), now: Instant) {
    PLACE_NS[top.0 as usize].fetch_add(now.duration_since(top.1).as_nanos() as u64, Relaxed);
    top.1 = now;
}

/// Counts the time of the place this thread is in and enters `place`.
fn timed_enter(place: Place) {
    let now = Instant::now();
    PLACE_N[place as usize].fetch_add(1, Relaxed);
    TIMED.with(|t| {
        let mut t = t.borrow_mut();
        if let Some(top) = t.last_mut() {
            counted(top, now);
        }
        t.push((place, now));
    });
    use crate::threadcpu::{Role, role};
    match place {
        Place::Lock => role(Role::Submit),
        Place::Present => role(Role::Present),
        Place::Queue => role(Role::Queue),
        Place::FrameWait => role(Role::FrameWait),
        _ => {}
    }
}

/// Counts the time of the place this thread leaves; the one around it
/// goes on.
fn timed_leave() {
    let now = Instant::now();
    TIMED.with(|t| {
        let mut t = t.borrow_mut();
        if let Some(mut top) = t.pop() {
            counted(&mut top, now);
        }
        if let Some(outer) = t.last_mut() {
            outer.1 = now;
        }
    });
}

fn label(place: Place) -> &'static str {
    match place {
        Place::Lock => "submit: the submission lock",
        Place::Plan => "submit: plan_card_order",
        Place::Blocked => "submit: late_blocked",
        Place::Sweep => "submit: sweep",
        Place::Begin => "submit: make_waiting",
        Place::AskOnce => "submit: the write-watch asking",
        Place::Steps => "submit: steps (copies, refreshes, fills)",
        Place::Preludes => "submit: preludes",
        Place::Flush => "submit: flushes",
        Place::Snapshots => "submit: snapshots",
        Place::PiecesSend => "submit: pieces_send",
        Place::TextureSend => "submit: texture_send",
        Place::SmallSend => "submit: small_send",
        Place::CardBefore => "submit: card_before",
        Place::Execute => "submit: execute and signal",
        Place::After => "submit: after the send",
        Place::Sync => "submit: waited-for submission",
        Place::Queue => "the title's ExecuteCommandLists",
        Place::Join => "execute_late: join the line",
        Place::Most => "execute_late: the wait under 256 lists",
        Place::Land => "land: lists reset",
        Place::Release => "release_held",
        Place::Present => "the title's present",
        Place::Signal => "the title's queue Signal",
        Place::Wait => "the title's queue Wait",
        Place::FrameWait => "frame event wait",
    }
}

const ALL: [Place; PLACES] = [
    Place::Lock,
    Place::Plan,
    Place::Blocked,
    Place::Sweep,
    Place::Begin,
    Place::AskOnce,
    Place::Steps,
    Place::Preludes,
    Place::Flush,
    Place::Snapshots,
    Place::PiecesSend,
    Place::TextureSend,
    Place::SmallSend,
    Place::CardBefore,
    Place::Execute,
    Place::After,
    Place::Sync,
    Place::Queue,
    Place::Join,
    Place::Most,
    Place::Land,
    Place::Release,
    Place::Present,
    Place::Signal,
    Place::Wait,
    Place::FrameWait,
];

/// `LARP_THREAD_CPU=1`, at a report line: the wall time of the submit
/// path's places and stages per frame, on all threads together (a place's
/// own time, not that of places entered inside it), the most first.
pub(crate) fn account_line(frames: f64) {
    if frames <= 0.0 {
        return;
    }
    let mut by: Vec<(Place, f64, f64)> = ALL
        .iter()
        .map(|&p| {
            let ns = PLACE_NS[p as usize].swap(0, Relaxed);
            let n = PLACE_N[p as usize].swap(0, Relaxed);
            (p, ns as f64 / 1e6 / frames, n as f64 / frames)
        })
        .collect();
    by.sort_by(|a, b| b.1.total_cmp(&a.1));
    let kinds = |i: usize| -> [f64; 3] { std::array::from_fn(|k| KIND_NS[i][k].swap(0, Relaxed) as f64 / 1e6 / frames) };
    let mut inside: Vec<[f64; 3]> = (0..=PLACES).map(kinds).collect();
    let text: Vec<String> = by
        .iter()
        .filter(|b| b.1 >= 0.05)
        .take(14)
        .map(|(p, ms, n)| {
            let [landings, lock, host] = inside[*p as usize];
            inside[*p as usize] = [0.0; 3];
            let mut of = Vec::new();
            if host >= 0.05 {
                of.push(format!("host calls {host:.2}"));
            }
            if landings >= 0.05 {
                of.push(format!("waiting for the card {landings:.2}"));
            }
            if lock >= 0.05 {
                of.push(format!("waiting for the lock {lock:.2}"));
            }
            let of = if of.is_empty() { String::new() } else { format!(" [{}]", of.join(", ")) };
            format!("{} {ms:.2} ms ({n:.0}x){of}", label(*p))
        })
        .collect();
    tracing::info!("  submit path per frame (wall, all threads): {}", text.join(", "));
    let [landings, lock, host] = inside[PLACES];
    tracing::info!(
        "  outside the submit path's places per frame (wall, all threads): host calls {host:.2} ms, waiting for the card {landings:.2} ms, for the lock {lock:.2} ms"
    );
}

fn of(place: Place) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    /// Entered in [`TIMED`] (`LARP_THREAD_CPU=1`).
    timed: bool,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    if matches!(place, Place::Present) {
        crate::threadcpu::submit_thread(crate::threadcpu::Role::Present);
    }
    let timed = crate::threadcpu::on();
    if timed {
        timed_enter(place);
    }
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, timed };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, timed }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    crate::threadcpu::submit_thread(crate::threadcpu::Role::Submit);
    let timed = crate::threadcpu::on();
    if timed {
        timed_enter(Place::Lock);
    }
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, timed };
    }
    let zone = larp_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, timed }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.timed {
            timed_leave();
        }
        if !larp_tracy::ON {
            return;
        }
        // Its last stage, then itself, then the stage it interrupted
        // goes on: zones end in the order they began.
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    if crate::threadcpu::on() {
        let now = Instant::now();
        PLACE_N[place as usize].fetch_add(1, Relaxed);
        TIMED.with(|t| {
            if let Some(top) = t.borrow_mut().last_mut() {
                counted(top, now);
                top.0 = place;
            }
        });
    }
    if !larp_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call until the guard goes: a zone, and with
/// `LARP_THREAD_CPU=1` its wall time counted under the place this thread
/// is in ([`account_line`]).
#[must_use]
pub(crate) struct Within {
    _zone: Zone,
    timed: Option<(Kind, Instant)>,
}

impl Drop for Within {
    fn drop(&mut self) {
        if let Some((kind, at)) = self.timed.take() {
            let ns = at.elapsed().as_nanos() as u64;
            let place = TIMED.with(|t| t.borrow().last().map_or(PLACES, |p| p.0 as usize));
            KIND_NS[place][kind as usize].fetch_add(ns, Relaxed);
        }
    }
}

/// `LARP_THREAD_CPU=1`: wall time of the waits and host calls (by
/// [`Kind`]) inside each place, and outside every place (the last row),
/// since the last report line, in nanoseconds.
static KIND_NS: [[AtomicU64; 3]; PLACES + 1] = [const { [const { AtomicU64::new(0) }; 3] }; PLACES + 1];

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Within {
    use larp_tracy::location as at;
    let timed = crate::threadcpu::on().then(|| (kind, Instant::now()));
    if !larp_tracy::connected() {
        return Within { _zone: Zone::off(), timed };
    }
    Within {
        _zone: Zone::at(match kind {
            Kind::Landings => at!("wait: landings or the card"),
            Kind::Lock => at!("wait: the submission lock"),
            Kind::Host => at!("host call"),
        }),
        timed,
    }
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}

#[cfg(test)]
#[test]
fn every_place_is_counted_under_its_own_number() {
    for (i, p) in ALL.iter().enumerate() {
        assert_eq!(*p as usize, i, "{}", label(*p));
    }
}
