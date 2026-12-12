use std::cell::Cell;
use std::thread::LocalKey;

struct Restore<'a, T: Copy> {
    cell: &'a Cell<T>,
    value: T,
}

impl<T: Copy> Drop for Restore<'_, T> {
    fn drop(&mut self) {
        self.cell.set(self.value);
    }
}

/// Runs a closure with a thread-local cell temporarily set, restoring its
/// previous value even when the closure unwinds.
pub(crate) fn with_cell<T: Copy + 'static, R>(
    key: &'static LocalKey<Cell<T>>,
    value: T,
    f: impl FnOnce() -> R,
) -> R {
    key.with(|cell| {
        let previous = cell.replace(value);
        let _restore = Restore {
            cell,
            value: previous,
        };
        f()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        static FLAG: Cell<bool> = const { Cell::new(false) };
    }

    #[test]
    fn restores_the_previous_value_after_unwind() {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_cell(&FLAG, true, || panic!("test unwind"));
        }));
        assert!(result.is_err());
        assert!(!FLAG.get());
    }

    #[test]
    fn restores_nested_values_after_unwind() {
        with_cell(&FLAG, true, || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                with_cell(&FLAG, false, || panic!("nested test unwind"));
            }));
            assert!(result.is_err());
            assert!(FLAG.get());
        });
        assert!(!FLAG.get());
    }
}
