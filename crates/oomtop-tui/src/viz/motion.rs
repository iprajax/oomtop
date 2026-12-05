//! Object constancy for reordered rows: given the previous and the next order of row keys and the time
//! since the change, where each row is drawn right now. Pure: no timers, no threads — the caller passes the
//! elapsed time and asks [`RowMotion::done`] whether another frame is needed.
//!
//! A row slides from its old index to its new one with an ease-out; a row that was not on screen before
//! appears in place. With `reduced` motion the transition is instantaneous.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::Duration;

/// Default length of a reorder transition.
pub const DEFAULT_DURATION: Duration = Duration::from_millis(150);

/// Cubic ease-out on `t` in 0..=1 (clamped; NaN counts as finished).
pub fn ease_out(t: f64) -> f64 {
    if t.is_nan() {
        return 1.0;
    }
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// One reorder transition over the rows of the next order.
#[derive(Debug, Clone, PartialEq)]
pub struct RowMotion {
    /// Per next-order row: `old index − new index` (0 for a row that stays or is new).
    delta: Vec<f64>,
    /// Per next-order row: it was not in the previous order.
    entering: Vec<bool>,
    duration: Duration,
    reduced: bool,
}

impl RowMotion {
    /// A transition from `prev` to `next` (row keys in display order) with the default duration.
    pub fn new<K: Eq + Hash>(prev: &[K], next: &[K]) -> Self {
        let old: HashMap<&K, usize> = prev.iter().enumerate().map(|(i, k)| (k, i)).collect();
        let mut delta = Vec::with_capacity(next.len());
        let mut entering = Vec::with_capacity(next.len());
        for (i, k) in next.iter().enumerate() {
            match old.get(k) {
                Some(o) => {
                    delta.push(*o as f64 - i as f64);
                    entering.push(false);
                }
                None => {
                    delta.push(0.0);
                    entering.push(true);
                }
            }
        }
        RowMotion {
            delta,
            entering,
            duration: DEFAULT_DURATION,
            reduced: false,
        }
    }

    /// Changes the duration (a zero duration is instantaneous).
    pub fn duration(mut self, d: Duration) -> Self {
        self.duration = d;
        self
    }

    /// Reduced motion: every row is at its final place from the first frame.
    pub fn reduced(mut self, on: bool) -> Self {
        self.reduced = on;
        self
    }

    pub fn len(&self) -> usize {
        self.delta.len()
    }

    pub fn is_empty(&self) -> bool {
        self.delta.is_empty()
    }

    /// Eased progress 0..=1 at `elapsed`.
    pub fn progress(&self, elapsed: Duration) -> f64 {
        if self.reduced || self.duration.is_zero() || elapsed >= self.duration {
            1.0
        } else {
            ease_out(elapsed.as_secs_f64() / self.duration.as_secs_f64())
        }
    }

    /// Offset in rows of next-order row `i` from its final place (positive = still below it).
    pub fn offset(&self, i: usize, elapsed: Duration) -> f64 {
        let d = self.delta.get(i).copied().unwrap_or(0.0);
        d * (1.0 - self.progress(elapsed))
    }

    /// Offsets of every row of the next order, see [`RowMotion::offset`].
    pub fn offsets(&self, elapsed: Duration) -> Vec<f64> {
        let rest = 1.0 - self.progress(elapsed);
        self.delta.iter().map(|d| d * rest).collect()
    }

    /// The row each next-order row is drawn on right now (final index + rounded offset).
    pub fn rows(&self, elapsed: Duration) -> Vec<i32> {
        let rest = 1.0 - self.progress(elapsed);
        self.delta
            .iter()
            .enumerate()
            .map(|(i, d)| i as i32 + (d * rest).round() as i32)
            .collect()
    }

    /// Next-order row `i` was not on screen before (it appears in place; mark it instead of sliding it).
    pub fn entering(&self, i: usize) -> bool {
        self.entering.get(i).copied().unwrap_or(false)
    }

    /// No further frame is needed: time is up, motion is reduced, or nothing moved.
    pub fn done(&self, elapsed: Duration) -> bool {
        self.reduced
            || self.duration.is_zero()
            || elapsed >= self.duration
            || self.delta.iter().all(|d| *d == 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_and_easing() {
        let m = RowMotion::new(&["a", "b", "c", "d"], &["c", "a", "b", "e"]);
        // at t = 0 every surviving row is still where it was
        assert_eq!(m.offsets(Duration::ZERO), vec![2.0, -1.0, -1.0, 0.0]);
        assert_eq!(m.rows(Duration::ZERO), vec![2, 0, 1, 3]);
        assert!(m.entering(3) && !m.entering(0));
        assert!(!m.done(Duration::ZERO));
        // at the end every row is at its final index
        assert_eq!(m.offsets(DEFAULT_DURATION), vec![0.0; 4]);
        assert_eq!(m.rows(Duration::from_secs(5)), vec![0, 1, 2, 3]);
        assert!(m.done(DEFAULT_DURATION));
        // ease-out: more than half of the way at half of the time, and monotonic
        let half = m.offset(0, DEFAULT_DURATION / 2);
        assert!(half > 0.0 && half < 1.0, "{half}");
        let mut last = f64::MAX;
        for ms in 0..=150 {
            let o = m.offset(0, Duration::from_millis(ms));
            assert!(o <= last && o >= 0.0);
            last = o;
        }
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert_eq!(ease_out(7.0), 1.0);
        assert_eq!(ease_out(f64::NAN), 1.0);
    }

    #[test]
    fn reduced_motion_and_no_change() {
        let m = RowMotion::new(&[1, 2, 3], &[3, 2, 1]).reduced(true);
        assert!(m.done(Duration::ZERO));
        assert_eq!(m.rows(Duration::ZERO), vec![0, 1, 2]);
        assert_eq!(m.offsets(Duration::ZERO), vec![0.0; 3]);
        let same = RowMotion::new(&[1, 2, 3], &[1, 2, 3]);
        assert!(same.done(Duration::ZERO), "nothing moved: no extra frames");
        let zero = RowMotion::new(&[1, 2], &[2, 1]).duration(Duration::ZERO);
        assert!(zero.done(Duration::ZERO));
        assert_eq!(zero.rows(Duration::ZERO), vec![0, 1]);
        let empty = RowMotion::new::<u8>(&[], &[]);
        assert!(empty.is_empty() && empty.done(Duration::ZERO));
        assert_eq!(empty.offset(9, Duration::ZERO), 0.0);
    }
}
