//! `LARP_CAUSAL=<place>:<us>[,<place>:<us>...]`: a test of which of the
//! layer's places the title's frame waits on. At each report line the next
//! place in turn is made slower by its microseconds, with a line of none
//! between each two: a place on the frame's critical path lengthens the
//! frame by about what it was given, one off it by nothing.
//!
//! Places: `present` (a sleep inside the title's present), `close` (a
//! sleep at each `Close` of a title list, on the threads that record
//! them), `bind` (a spin at each draw's or dispatch's bind, on those
//! threads), `submit` (a sleep at each submission the layer makes).

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Point {
    Present,
    Close,
    Bind,
    Submit,
}

const NAMES: [(&str, Point); 4] = [
    ("present", Point::Present),
    ("close", Point::Close),
    ("bind", Point::Bind),
    ("submit", Point::Submit),
];

fn name(p: Point) -> &'static str {
    NAMES.iter().find(|n| n.1 == p).map_or("?", |n| n.0)
}

/// The turn: `None` lines between the places.
fn parse(raw: &str) -> Option<Vec<Option<(Point, u64)>>> {
    let mut turn = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (place, us) = part.split_once(':')?;
        let point = NAMES.iter().find(|n| n.0 == place.trim())?.1;
        let us: u64 = us.trim().parse().ok()?;
        if us == 0 || us > 200_000 {
            return None;
        }
        turn.push(None);
        turn.push(Some((point, us)));
    }
    (!turn.is_empty()).then_some(turn)
}

fn turn() -> Option<&'static [Option<(Point, u64)>]> {
    static TURN: OnceLock<Option<Vec<Option<(Point, u64)>>>> = OnceLock::new();
    TURN.get_or_init(|| {
        let raw = std::env::var("LARP_CAUSAL").ok()?;
        let turn = parse(&raw);
        match &turn {
            Some(t) => {
                tracing::info!("LARP_CAUSAL: places made slower in turn, a line of none between: {raw}");
                let _ = t;
                crate::threadcpu::on_line_ended(line_ended);
            }
            None => tracing::warn!("LARP_CAUSAL={raw:?} not understood (<present|close|bind|submit>:<us>,...)"),
        }
        turn
    })
    .as_deref()
}

/// The turn's line now.
static AT: AtomicUsize = AtomicUsize::new(0);
/// Since the last line: the nanoseconds added and the times.
static ADDED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static SAID: Mutex<()> = Mutex::new(());

fn line_ended() {
    let Some(turn) = turn() else { return };
    let _said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    let at = AT.load(Relaxed);
    let [ns, n] = ADDED.each_ref().map(|c| c.swap(0, Relaxed));
    match turn[at % turn.len()] {
        None => tracing::info!("causal: none made slower for the line above (LARP_CAUSAL)"),
        Some((point, us)) => tracing::info!(
            "causal: {} made slower for the line above (LARP_CAUSAL), {us} us each, {n} times, {:.1} ms added in all",
            name(point),
            ns as f64 / 1e6
        ),
    }
    AT.store(at.wrapping_add(1), Relaxed);
}

/// The layer is at `point`: slower if it is this line's place.
#[inline]
pub(crate) fn at(point: Point) {
    let Some(turn) = turn() else { return };
    let Some((p, us)) = turn[AT.load(Relaxed) % turn.len()] else { return };
    if p != point {
        return;
    }
    let began = Instant::now();
    let wait = Duration::from_micros(us);
    if point == Point::Bind {
        while began.elapsed() < wait {
            std::hint::spin_loop();
        }
    } else {
        std::thread::sleep(wait);
    }
    ADDED[0].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    ADDED[1].fetch_add(1, Relaxed);
}

#[test]
fn causal_turn_puts_a_line_of_none_between_places() {
    let t = parse("present:20000, bind:4").unwrap();
    assert_eq!(t, vec![None, Some((Point::Present, 20000)), None, Some((Point::Bind, 4))]);
    assert!(parse("present").is_none());
    assert!(parse("draw:5").is_none());
    assert!(parse("close:0").is_none());
    assert!(parse("").is_none());
}
