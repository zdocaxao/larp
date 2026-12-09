//! Stream a single run directly when the input already proves its order and disjointness.

/// Destination and source identity, byte offsets, length and accounting class.
pub(super) type Info = (usize, usize, u64, u64, u64, usize);

pub(super) enum Runs {
    Direct(usize),
    Indexed(Vec<Vec<usize>>),
}

// If already in emission order and disjoint, the input itself is the sole run.
// The destination offset must still increase across source changes.
fn linear(n: usize, info: &impl Fn(usize) -> Info) -> bool {
    let mut prev = None;
    for i in 0..n {
        let (dst, src, at, _, len, _) = info(i);
        let Some(end) = at.checked_add(len) else {
            return false;
        };
        if len == 0 || prev.is_some_and(|(d, s, e)| dst < d || (dst == d && (src < s || at < e))) {
            return false;
        }
        prev = Some((dst, src, end));
    }
    n != 0
}

pub(super) fn prepare(
    n: usize,
    info: impl Fn(usize) -> Info,
    fallback: impl FnOnce() -> Vec<Vec<usize>>,
) -> Runs {
    if linear(n, &info) {
        Runs::Direct(n)
    } else {
        Runs::Indexed(fallback())
    }
}

impl Runs {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Direct(_) => 1,
            Self::Indexed(r) => r.len(),
        }
    }
    /// With a single run: its copies in the order [`Runs::emit`] sends them,
    /// to be sent in pieces on several lists at once ([`send`] each piece).
    /// The copies of a run write no byte twice, so the pieces may run in
    /// any order, side by side.
    pub(super) fn single_order(&self, info: impl Fn(usize) -> Info, batch: bool) -> Option<Vec<usize>> {
        match self {
            Self::Direct(n) => Some((0..*n).collect()),
            Self::Indexed(r) if r.len() == 1 => {
                let mut run = r[0].clone();
                if batch && run.len() > 2 {
                    sort_by_place(&mut run, &info);
                }
                Some(run)
            }
            Self::Indexed(_) => None,
        }
    }

    pub(super) fn emit(
        &mut self,
        k: usize,
        info: impl Fn(usize) -> Info,
        batch: bool,
        copy: impl FnMut(usize, u64),
    ) {
        match self {
            Self::Direct(n) => send(0..*n, info, batch, copy),
            Self::Indexed(r) => emit(&mut r[k], info, batch, copy),
        }
    }
}

fn emit(
    run: &mut [usize],
    info: impl Fn(usize) -> Info,
    batch: bool,
    copy: impl FnMut(usize, u64),
) {
    if batch && run.len() > 2 {
        sort_by_place(run, &info);
    }
    send(run.iter().copied(), info, batch, copy);
}

/// Sorts a run's copies by destination, source and destination offset,
/// their keys read once each into one array (not at every comparison: a
/// key is read through the copy's buffers, thousands of copies a send).
fn sort_by_place(run: &mut [usize], info: &impl Fn(usize) -> Info) {
    let mut keyed: Vec<(usize, usize, u64, usize)> = run
        .iter()
        .map(|&i| {
            let c = info(i);
            (c.0, c.1, c.2, i)
        })
        .collect();
    keyed.sort_unstable();
    for (slot, k) in run.iter_mut().zip(&keyed) {
        *slot = k.3;
    }
}

// Fold adjacent source and destination spans only within the same barrier
// interval and accounting class. Never read the next descriptor twice.
pub(super) fn send(
    indices: impl Iterator<Item = usize>,
    info: impl Fn(usize) -> Info,
    batch: bool,
    mut copy: impl FnMut(usize, u64),
) {
    if !batch {
        for i in indices {
            copy(i, info(i).4)
        }
        return;
    }
    let mut it = indices;
    let Some(mut first) = it.next() else { return };
    let mut current = info(first);
    for i in it {
        let next = info(i);
        let (dst, src, at, off, len, class) = current;
        if (dst, src, class) == (next.0, next.1, next.5)
            && at.checked_add(len) == Some(next.2)
            && off.checked_add(len) == Some(next.3)
            && let Some(total) = len.checked_add(next.4)
        {
            current.4 = total;
        } else {
            copy(first, len);
            first = i;
            current = next;
        }
    }
    copy(first, current.4);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sequence(v: &[Info], fast: bool, batch: bool) -> Vec<Vec<(usize, u64)>> {
        let fallback = || super::super::copy_runs_core(v.len(), |i| (v[i].0, v[i].2, v[i].4));
        let mut p = if fast {
            prepare(v.len(), |i| v[i], fallback)
        } else {
            Runs::Indexed(fallback())
        };
        (0..p.len())
            .map(|k| {
                let mut ops = vec![];
                p.emit(k, |i| v[i], batch, |i, n| ops.push((i, n)));
                ops
            })
            .collect()
    }

    /// The bytes each copy sends: (destination, its offset) to the
    /// (source, its offset) they come from.
    fn bytes(v: &[Info], ops: &[(usize, u64)]) -> std::collections::BTreeMap<(usize, u64), (usize, u64)> {
        let mut out = std::collections::BTreeMap::new();
        for &(i, len) in ops {
            let (dst, src, at, off, _, _) = v[i];
            for b in 0..len {
                assert!(out.insert((dst, at + b), (src, off + b)).is_none(), "a byte written twice in a run");
            }
        }
        out
    }

    #[test]
    fn a_single_run_sent_in_pieces_sends_the_same_bytes() {
        let mut seed = 77u64;
        for trial in 0..600 {
            let mut v = vec![];
            for i in 0..1 + trial % 300 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let d = (seed >> 61) as usize % 2;
                let len = 1 + (seed >> 40) % 9;
                // Disjoint in each destination; sometimes out of order.
                let at = if trial % 3 == 0 { (i as u64) * 16 } else { ((i as u64 * 7919) % 4096) * 16 };
                v.push((d, 3, at, i as u64 * 16, len, i % 2));
            }
            let fallback = || super::super::copy_runs_core(v.len(), |i| (v[i].0, v[i].2, v[i].4));
            for fast in [true, false] {
                let mut runs = if fast { prepare(v.len(), |i| v[i], fallback) } else { Runs::Indexed(fallback()) };
                for batch in [false, true] {
                    let Some(order) = runs.single_order(|i| v[i], batch) else { continue };
                    let mut whole = vec![];
                    runs.emit(0, |i| v[i], batch, |i, n| whole.push((i, n)));
                    for pieces in [2, 3, 4] {
                        let mut parts = vec![];
                        for piece in order.chunks(order.len().div_ceil(pieces).max(1)) {
                            send(piece.iter().copied(), |i| v[i], batch, |i, n| parts.push((i, n)));
                        }
                        assert_eq!(bytes(&v, &whole), bytes(&v, &parts), "trial {trial}");
                    }
                }
            }
        }
    }

    #[test]
    fn direct_only_for_disjoint_writes_in_emission_order() {
        let mut v = vec![
            (1, 1, 0, 0, 4, 0),
            (1, 1, 4, 4, 4, 0),
            (1, 1, 8, 8, 4, 1),
            (2, 1, 0, 0, 4, 0),
        ];
        assert!(linear(v.len(), &|i| v[i]));
        assert_eq!(sequence(&v, true, true), [vec![(0, 8), (2, 4), (3, 4)]]);
        assert_eq!(sequence(&v, true, false), sequence(&v, false, false));
        for bad in [
            (1, 1, 3, 4, 4, 0),
            (1, 0, 4, 4, 4, 0),
            (0, 1, 4, 4, 4, 0),
            (1, 1, 4, 4, 0, 0),
            (1, 1, u64::MAX, 4, 4, 0),
        ] {
            v[1] = bad;
            assert!(!linear(v.len(), &|i| v[i]));
        }
        assert_eq!(prepare(0, |_| unreachable!(), Vec::new).len(), 0);
    }

    #[test]
    fn direct_and_indexed_emission_agree() {
        let mut seed = 391u64;
        for trial in 0..1200 {
            let mut v = vec![];
            for i in 0..trial % 97 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let d = (seed >> 60) as usize % 3;
                let pos = match trial % 4 {
                    0 => i * 8,
                    1 => ((seed >> 30) % 4) * 7,
                    2 => 0,
                    _ => (seed >> 31) % 48,
                };
                let len = if trial % 4 == 3 { 1 + seed % 20 } else { 7 };
                v.push((d, 2, pos, i * 32, len, i as usize % 2));
            }
            for batch in [false, true] {
                assert_eq!(sequence(&v, true, batch), sequence(&v, false, batch));
            }
        }
    }

    #[test]
    fn direct_emission_preserves_order_and_source_gaps() {
        let mut v = Vec::new();
        for i in 0..512u64 {
            v.push((
                (i / 128) as usize,
                (i / 32) as usize,
                i * 4,
                i * 4 + i / 7,
                4,
                (i / 9) as usize % 2,
            ));
        }
        assert!(linear(v.len(), &|i| v[i]));
        for batch in [false, true] {
            assert_eq!(sequence(&v, true, batch), sequence(&v, false, batch));
        }
        // A source change does not allow overlap in the same destination.
        v[32].2 = v[31].2;
        assert!(!linear(v.len(), &|i| v[i]));
    }
}
