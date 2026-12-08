//! Generic multi-edit-safe incremental per-line state cache (`ED-10`, `WR-9`, `BUG-116`).
//!
//! Stores `states[n]`, the lexer/scanner state at the *start* of line `n`. When edits occur,
//! [`LineStateCache::patch`] splices `states`, shifts the furthest unconverged edit frontier
//! (`dirty_until_min`), and runs a bounded synchronous convergence pass of at most [`MAX_SYNC`]
//! lines. Lazy viewport queries via [`LineStateCache::state_at`] cap catch-up work to
//! [`MAX_CATCHUP_PER_FRAME`] lines per frame and return `needs_repaint = true` when more catch-up
//! remains, preventing single-frame stalls on large documents.

/// Maximum lines advanced synchronously inside [`LineStateCache::patch`].
pub const MAX_SYNC: usize = 64;

/// Maximum catch-up lines advanced per frame inside [`LineStateCache::state_at`].
pub const MAX_CATCHUP_PER_FRAME: usize = 512;

/// Per-line start-state cache with multi-edit convergence tracking and bounded frame catch-up.
///
/// Invariant:
/// - When `states` is non-empty, `states[0] == S::default()`.
/// - If `dirty_from == None`, every transition `i -> i + 1` in `states` is up to date.
/// - If `dirty_from == Some(d)`, then `d + 1 < states.len()`, every transition `i < d` is up to
///   date, and every transition `i >= dirty_until_min` is up to date; only transitions in
///   `d..dirty_until_min` may be stale.
#[derive(Clone, Debug)]
pub struct LineStateCache<S> {
    states: Vec<S>,
    dirty_from: Option<usize>,
    dirty_until_min: usize,
    frame_budget: Option<usize>,
    frame_needs_repaint: bool,
}

impl<S> Default for LineStateCache<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> LineStateCache<S> {
    pub fn new() -> Self {
        Self {
            states: Vec::new(),
            dirty_from: None,
            dirty_until_min: 0,
            frame_budget: None,
            frame_needs_repaint: false,
        }
    }

    /// Number of line start states currently cached.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.states.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// Lowest line index whose transition `k -> k + 1` is still dirty, if any.
    #[cfg(test)]
    pub fn dirty_from(&self) -> Option<usize> {
        self.dirty_from
    }

    /// Exclusive upper bound on potentially dirty transition indices (shifted across edits).
    #[cfg(test)]
    pub fn dirty_until_min(&self) -> usize {
        self.dirty_until_min
    }

    /// Whether a `state_at` query in the current frame hit the catch-up budget before converging
    /// through the requested line.
    pub fn needs_repaint(&self) -> bool {
        self.frame_needs_repaint
    }

    /// Resets the shared per-frame catch-up budget ([`MAX_CATCHUP_PER_FRAME`] lines total across
    /// all [`LineStateCache::state_at`] calls in this frame) and clears [`Self::needs_repaint`].
    pub fn begin_frame(&mut self) {
        self.frame_budget = Some(MAX_CATCHUP_PER_FRAME);
        self.frame_needs_repaint = false;
    }

    /// Drops all cached states and dirty markers.
    pub fn clear(&mut self) {
        self.states.clear();
        self.dirty_from = None;
        self.dirty_until_min = 0;
        self.frame_needs_repaint = false;
    }

    /// Discards cached states strictly after line `n` (fallback when line-count deltas are unknown).
    pub fn invalidate_from(&mut self, n: usize) {
        self.states.truncate(n.saturating_add(1));
        if let Some(d) = self.dirty_from {
            if d + 1 >= self.states.len() {
                self.dirty_from = None;
                self.dirty_until_min = 0;
            } else {
                self.dirty_until_min = self.dirty_until_min.min(self.states.len());
            }
        }
        self.frame_needs_repaint = false;
    }
}

impl<S: Clone + Default + PartialEq> LineStateCache<S> {
    /// Applies a line-range edit spanning `from .. old_lines - tail` (replaced by
    /// `from .. new_lines - tail`), splices cached tail states, shifts `dirty_until_min`, and runs
    /// up to [`MAX_SYNC`] lines of synchronous convergence.
    ///
    /// `advance(k, &mut st)` transforms the start state of line `k` into the start state of line
    /// `k + 1`.
    pub fn patch(
        &mut self,
        from: usize,
        old_lines: usize,
        new_lines: usize,
        tail: usize,
        mut advance: impl FnMut(usize, &mut S),
    ) {
        if new_lines == 0 {
            self.clear();
            return;
        }
        if self.states.is_empty() {
            return;
        }
        if from.saturating_add(tail) > old_lines || from.saturating_add(tail) > new_lines {
            self.invalidate_from(from);
            self.states.truncate(new_lines);
            return;
        }
        let old_end = old_lines - tail;
        let new_end = new_lines - tail;

        if old_end == from && new_end == from {
            // No-op edit (empty range replaced by empty range).
            if self.states.len() > new_lines {
                self.states.truncate(new_lines);
                self.clamp_dirty();
            }
            return;
        }

        if new_end > from {
            if from >= self.states.len() {
                self.states.truncate(new_lines);
                self.clamp_dirty();
                return;
            }
            let edit_from = if old_end == from {
                // Pure insertion of `new_end - from` lines before `from`.
                let inserted = new_end - from;
                self.states.splice(
                    from..from,
                    std::iter::repeat_with(S::default).take(inserted),
                );
                from.saturating_sub(1)
            } else {
                if old_end >= self.states.len() {
                    self.states.truncate((from + 1).min(new_lines));
                    self.clamp_dirty();
                    return;
                }
                let inserted = new_end - (from + 1);
                self.states.splice(
                    from + 1..old_end,
                    std::iter::repeat_with(S::default).take(inserted),
                );
                from
            };
            if self.states.len() > new_lines {
                self.states.truncate(new_lines);
            }
            let shifted_u = if self.dirty_from.is_some() {
                if self.dirty_until_min <= old_end {
                    new_end
                } else {
                    new_end + (self.dirty_until_min - old_end)
                }
            } else {
                new_end
            };
            let new_d = self.dirty_from.map_or(edit_from, |d| d.min(edit_from));
            if new_d + 1 >= self.states.len() {
                self.dirty_from = None;
                self.dirty_until_min = 0;
                return;
            }
            self.dirty_from = Some(new_d);
            self.dirty_until_min = shifted_u.max(new_end).min(self.states.len());
        } else if from == 0 {
            // Pure deletion starting at line 0 (`new_end == 0`).
            if old_end >= self.states.len() {
                self.clear();
                return;
            }
            self.states.drain(0..old_end);
            if self.states.len() > new_lines {
                self.states.truncate(new_lines);
            }
            self.states[0] = S::default();
            if self.states.len() <= 1 {
                self.dirty_from = None;
                self.dirty_until_min = 0;
                return;
            }
            let shifted_u = if self.dirty_from.is_some() && self.dirty_until_min > old_end {
                self.dirty_until_min - old_end
            } else {
                1
            };
            self.dirty_from = Some(0);
            self.dirty_until_min = shifted_u.max(1).min(self.states.len());
        } else {
            // Pure deletion of `from..old_end` with `from > 0` (`new_end == from`).
            if from >= self.states.len() {
                self.states.truncate(new_lines);
                return;
            }
            if old_end >= self.states.len() {
                self.states.truncate(from.min(new_lines));
                self.clamp_dirty();
                return;
            }
            self.states.drain(from..old_end);
            if self.states.len() > new_lines {
                self.states.truncate(new_lines);
            }
            let edit_from = from - 1;
            let shifted_u = if self.dirty_from.is_some() {
                if self.dirty_until_min <= old_end {
                    from
                } else {
                    from + (self.dirty_until_min - old_end)
                }
            } else {
                from
            };
            let new_d = self.dirty_from.map_or(edit_from, |d| d.min(edit_from));
            if new_d + 1 >= self.states.len() {
                self.dirty_from = None;
                self.dirty_until_min = 0;
                return;
            }
            self.dirty_from = Some(new_d);
            self.dirty_until_min = shifted_u.max(from).min(self.states.len());
        }

        // Bounded synchronous convergence pass (up to MAX_SYNC lines).
        self.advance_dirty(usize::MAX, MAX_SYNC, &mut advance);
    }

    /// Returns `(state_at_start_of_line_n, needs_repaint)`, advancing at most
    /// [`MAX_CATCHUP_PER_FRAME`] lines per frame (shared across all calls since
    /// [`Self::begin_frame`], or per call when `begin_frame` is not used).
    pub fn state_at(&mut self, n: usize, mut advance: impl FnMut(usize, &mut S)) -> (S, bool) {
        if self.states.is_empty() {
            self.states.push(S::default());
        }
        let mut budget = self.frame_budget.unwrap_or(MAX_CATCHUP_PER_FRAME);
        let used_dirty = self.advance_dirty(n, budget, &mut advance);
        budget -= used_dirty;
        if self.dirty_from.is_none() && self.states.len() <= n {
            let mut used_extend = 0;
            while self.states.len() <= n && used_extend < budget {
                let k = self.states.len() - 1;
                let mut st = self.states[k].clone();
                advance(k, &mut st);
                self.states.push(st);
                used_extend += 1;
            }
            budget -= used_extend;
        }
        if let Some(rem) = &mut self.frame_budget {
            *rem = budget;
        }
        let dirty_blocking = self.dirty_from.is_some_and(|d| d < n);
        let incomplete = dirty_blocking || self.states.len() <= n;
        if self.frame_budget.is_some() {
            if incomplete {
                self.frame_needs_repaint = true;
            }
        } else {
            self.frame_needs_repaint = incomplete;
        }
        let state = if n < self.states.len() {
            self.states[n].clone()
        } else {
            S::default()
        };
        (state, incomplete)
    }

    /// Advances without a per-frame cap until line `n`'s start state is exact.
    /// Intended for tests: production callers must use [`Self::state_at`] so a jump to a far
    /// line can't stall a frame (`E-14`).
    #[cfg(test)]
    pub fn state_at_exact(&mut self, n: usize, mut advance: impl FnMut(usize, &mut S)) -> S {
        if self.states.is_empty() {
            self.states.push(S::default());
        }
        self.advance_dirty(n, usize::MAX, &mut advance);
        while self.states.len() <= n {
            let k = self.states.len() - 1;
            let mut st = self.states[k].clone();
            advance(k, &mut st);
            self.states.push(st);
        }
        self.states[n].clone()
    }

    fn clamp_dirty(&mut self) {
        if let Some(d) = self.dirty_from {
            if d + 1 >= self.states.len() {
                self.dirty_from = None;
                self.dirty_until_min = 0;
            } else {
                self.dirty_until_min = self.dirty_until_min.min(self.states.len());
            }
        }
    }

    fn advance_dirty(
        &mut self,
        target_line: usize,
        budget: usize,
        advance: &mut impl FnMut(usize, &mut S),
    ) -> usize {
        let mut used = 0;
        while used < budget {
            let Some(k) = self.dirty_from else {
                break;
            };
            if k >= target_line {
                break;
            }
            if k + 1 >= self.states.len() {
                self.dirty_from = None;
                self.dirty_until_min = 0;
                break;
            }
            let mut st = self.states[k].clone();
            advance(k, &mut st);
            used += 1;
            if self.states[k + 1] == st {
                if k + 1 >= self.dirty_until_min {
                    self.dirty_from = None;
                    self.dirty_until_min = 0;
                    break;
                }
                self.dirty_from = Some(k + 1);
            } else {
                self.states[k + 1] = st;
                self.dirty_from = Some(k + 1);
                if self.dirty_until_min < k + 2 {
                    self.dirty_until_min = (k + 2).min(self.states.len());
                }
            }
            if k + 2 >= self.states.len() {
                self.dirty_from = None;
                self.dirty_until_min = 0;
                break;
            }
        }
        used
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Simple toggle model: `"OPEN"` sets state=true, `"CLOSE"` sets state=false, else unchanged.
    fn step(lines: &[String], k: usize, st: &mut bool) {
        match lines[k].as_str() {
            "OPEN" => *st = true,
            "CLOSE" => *st = false,
            _ => {}
        }
    }

    fn oracle(lines: &[String]) -> Vec<bool> {
        let mut out = Vec::with_capacity(lines.len());
        let mut st = false;
        for (k, _) in lines.iter().enumerate() {
            out.push(st);
            step(lines, k, &mut st);
        }
        out
    }

    #[test]
    fn converging_edit_stops_after_one_line() {
        let mut lines = vec!["plain".to_owned(); 500];
        let mut cache = LineStateCache::<bool>::new();
        assert!(!cache.state_at_exact(499, |k, s| step(&lines, k, s)));
        assert_eq!(cache.len(), 500);
        assert_eq!(cache.dirty_from(), None);

        // Edit line 10 without changing exit state -> converges in 1 step!
        lines[10] = "still plain".to_owned();
        let calls = Cell::new(0usize);
        cache.patch(10, 500, 500, 489, |k, s| {
            calls.set(calls.get() + 1);
            step(&lines, k, s);
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(cache.dirty_from(), None);
        assert!(!cache.state_at_exact(499, |k, s| step(&lines, k, s)));
    }

    #[test]
    fn non_converging_edit_caps_sync_work_at_max_sync() {
        let mut lines = vec!["plain".to_owned(); 300];
        let mut cache = LineStateCache::<bool>::new();
        cache.state_at_exact(299, |k, s| step(&lines, k, s));

        // Open state at line 100 (never closes).
        lines[100] = "OPEN".to_owned();
        let calls = Cell::new(0usize);
        cache.patch(100, 300, 300, 199, |k, s| {
            calls.set(calls.get() + 1);
            step(&lines, k, s);
        });
        assert_eq!(calls.get(), MAX_SYNC);
        assert_eq!(cache.dirty_from(), Some(100 + MAX_SYNC));
        assert!(cache.dirty_until_min() > 100 + MAX_SYNC);
        assert!(!cache.is_empty());

        // Lines up to 100 + MAX_SYNC are already exact without further work.
        let calls2 = Cell::new(0usize);
        let (st, repaint) = cache.state_at(100 + MAX_SYNC, |k, s| {
            calls2.set(calls2.get() + 1);
            step(&lines, k, s);
        });
        assert!(st);
        assert!(!repaint);
        assert_eq!(calls2.get(), 0);

        // Querying line 250 advances the remaining lines lazily and returns exact `true`.
        let (st2, repaint2) = cache.state_at(250, |k, s| step(&lines, k, s));
        assert!(st2);
        assert!(!repaint2);
    }

    #[test]
    fn ed10_multi_edit_unconverged_at_100_then_converged_at_50_does_not_drop_frontier() {
        let mut lines = vec!["plain".to_owned(); 300];
        let mut cache = LineStateCache::<bool>::new();
        cache.state_at_exact(299, |k, s| step(&lines, k, s));

        // Edit 1 at line 100: non-converging OPEN; sync stops at 164 leaving 165..300 stale.
        lines[100] = "OPEN".to_owned();
        cache.patch(100, 300, 300, 199, |k, s| step(&lines, k, s));
        assert_eq!(cache.dirty_from(), Some(164));

        // Edit 2 at line 50: trivial edit that matches states[51] immediately!
        // Because dirty_until_min >= 165, dirty_from MUST NOT clear prematurely at line 51.
        lines[50] = "edited".to_owned();
        cache.patch(50, 300, 300, 249, |k, s| step(&lines, k, s));
        assert!(
            cache.dirty_from().is_some(),
            "converging edit at line 50 must not clear unconverged frontier at line 164"
        );

        // Verify every single line matches the ground-truth oracle!
        let expected = oracle(&lines);
        for (n, &exp) in expected.iter().enumerate() {
            assert_eq!(
                cache.state_at_exact(n, |k, s| step(&lines, k, s)),
                exp,
                "mismatch at line {n}"
            );
        }
    }

    #[test]
    fn multi_edit_dirty_until_min_shifts_on_line_inserts_and_deletes() {
        let mut lines = vec!["plain".to_owned(); 300];
        let mut cache = LineStateCache::<bool>::new();
        cache.state_at_exact(299, |k, s| step(&lines, k, s));

        // Edit 1: non-converging OPEN at line 100 -> dirty_from = 164, dirty_until_min = 165.
        lines[100] = "OPEN".to_owned();
        cache.patch(100, 300, 300, 199, |k, s| step(&lines, k, s));
        assert_eq!(cache.dirty_from(), Some(164));

        // Edit 2: insert 15 lines at line 20 (old_lines=300, new_lines=315, tail=279).
        let old_len = lines.len();
        lines.splice(20..21, vec!["ins".to_owned(); 16]);
        let new_len = lines.len();
        cache.patch(20, old_len, new_len, old_len - 21, |k, s| {
            step(&lines, k, s)
        });
        // Old frontier 164 shifted to 179 (+15), so dirty_until_min must still be >= 180.
        assert!(cache.dirty_from().is_some());
        assert!(cache.dirty_until_min() >= 180);

        // Edit 3: delete 10 lines at line 10..20 (pure deletion: old_end=20, new_end=10 == from).
        let old_len2 = lines.len();
        lines.drain(10..20);
        let new_len2 = lines.len();
        cache.patch(10, old_len2, new_len2, old_len2 - 20, |k, s| {
            step(&lines, k, s)
        });

        let expected = oracle(&lines);
        for (n, &exp) in expected.iter().enumerate() {
            assert_eq!(
                cache.state_at_exact(n, |k, s| step(&lines, k, s)),
                exp,
                "mismatch after insert+delete at line {n}"
            );
        }
    }

    #[test]
    fn frame_catchup_budget_caps_work_at_512_lines_and_requests_repaint() {
        let mut lines = vec!["plain".to_owned(); 16_000];
        let mut cache = LineStateCache::<bool>::new();
        // Warm cache across all 16k lines first.
        assert!(!cache.state_at_exact(15_999, |k, s| step(&lines, k, s)));

        // Non-converging edit at line 50.
        lines[50] = "OPEN".to_owned();
        cache.patch(50, 16_000, 16_000, 15_949, |k, s| step(&lines, k, s));
        assert_eq!(cache.dirty_from(), Some(50 + MAX_SYNC));

        // Frame 1: jump to line 15,000 and query 40 visible lines with a shared frame budget.
        cache.begin_frame();
        let frame_calls = Cell::new(0usize);
        for line in 14_960..15_000 {
            let (_, needs_repaint) = cache.state_at(line, |k, s| {
                frame_calls.set(frame_calls.get() + 1);
                step(&lines, k, s);
            });
            assert!(needs_repaint);
        }
        assert_eq!(frame_calls.get(), MAX_CATCHUP_PER_FRAME);
        assert!(cache.needs_repaint());

        // Advance frame by frame until converged at line 15,000.
        let mut frames = 1usize;
        loop {
            cache.begin_frame();
            let calls = Cell::new(0usize);
            let (st, needs_repaint) = cache.state_at(15_000, |k, s| {
                calls.set(calls.get() + 1);
                step(&lines, k, s);
            });
            assert!(calls.get() <= MAX_CATCHUP_PER_FRAME);
            frames += 1;
            if !needs_repaint {
                assert!(st, "line 15,000 must observe OPEN from line 50");
                assert!(!cache.needs_repaint());
                break;
            }
            assert!(frames < 40, "expected convergence within ~30 frames");
        }
        assert!(
            frames >= 25,
            "expected multi-frame progressive catch-up, got {frames}"
        );
    }

    #[test]
    fn pure_deletion_at_line_zero_resets_start_state_cleanly() {
        let mut lines = vec![
            "OPEN".to_owned(),
            "a".to_owned(),
            "b".to_owned(),
            "c".to_owned(),
        ];
        let mut cache = LineStateCache::<bool>::new();
        assert!(cache.state_at_exact(3, |k, s| step(&lines, k, s)));

        // Delete line 0 ("OPEN"): remaining lines 0..3 should all be `false`.
        lines.drain(0..1);
        cache.patch(0, 4, 3, 3, |k, s| step(&lines, k, s));
        for n in 0..3 {
            assert!(!cache.state_at_exact(n, |k, s| step(&lines, k, s)));
        }
    }

    #[test]
    fn pure_insertion_at_line_zero_middle_and_eof_matches_oracle() {
        // 1. Pure insertion at line 0 (`from = 0`, `old_end = 0`, `new_end > 0`).
        let mut lines = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let mut cache = LineStateCache::<bool>::new();
        assert!(!cache.state_at_exact(2, |k, s| step(&lines, k, s)));

        let old_len = lines.len();
        lines.splice(0..0, ["OPEN".to_owned(), "x".to_owned()]);
        let new_len = lines.len();
        cache.patch(0, old_len, new_len, old_len, |k, s| step(&lines, k, s));
        let expected = oracle(&lines);
        for (n, &exp) in expected.iter().enumerate() {
            assert_eq!(
                cache.state_at_exact(n, |k, s| step(&lines, k, s)),
                exp,
                "pure insertion at line 0 mismatch at line {n}"
            );
        }

        // 2. Pure insertion in the middle (`0 < from < old_lines`, `old_end == from`, `new_end > from`)
        //    including shifting an unconverged dirty frontier in the tail.
        let mut big = vec!["plain".to_owned(); 300];
        let mut big_cache = LineStateCache::<bool>::new();
        big_cache.state_at_exact(299, |k, s| step(&big, k, s));

        // Create an unconverged frontier at line 164 (OPEN at line 100).
        big[100] = "OPEN".to_owned();
        big_cache.patch(100, 300, 300, 199, |k, s| step(&big, k, s));
        assert_eq!(big_cache.dirty_from(), Some(164));

        // Purely insert 5 lines before line 20 (`old_end == 20 == from`, `new_end == 25`).
        let old_big = big.len();
        big.splice(
            20..20,
            [
                "OPEN".to_owned(),
                "mid1".to_owned(),
                "CLOSE".to_owned(),
                "mid2".to_owned(),
                "mid3".to_owned(),
            ],
        );
        let new_big = big.len();
        big_cache.patch(20, old_big, new_big, old_big - 20, |k, s| step(&big, k, s));
        assert!(
            big_cache.dirty_from().is_some(),
            "pure insertion before unconverged tail frontier must preserve dirty_from"
        );
        assert!(
            big_cache.dirty_until_min() >= 170,
            "dirty_until_min must shift by +5 across pure insertion, got {}",
            big_cache.dirty_until_min()
        );
        let exp_big = oracle(&big);
        for (n, &exp) in exp_big.iter().enumerate() {
            assert_eq!(
                big_cache.state_at_exact(n, |k, s| step(&big, k, s)),
                exp,
                "pure insertion in middle mismatch at line {n}"
            );
        }

        // Also test pure insertion in the middle that changes state (`OPEN` inserted before line 3).
        let mut mid = vec![
            "a".to_owned(),
            "b".to_owned(),
            "c".to_owned(),
            "d".to_owned(),
        ];
        let mut mid_cache = LineStateCache::<bool>::new();
        mid_cache.state_at_exact(3, |k, s| step(&mid, k, s));
        let old_mid = mid.len();
        mid.splice(2..2, ["OPEN".to_owned(), "inside".to_owned()]);
        mid_cache.patch(2, old_mid, mid.len(), old_mid - 2, |k, s| step(&mid, k, s));
        let exp_mid = oracle(&mid);
        for (n, &exp) in exp_mid.iter().enumerate() {
            assert_eq!(
                mid_cache.state_at_exact(n, |k, s| step(&mid, k, s)),
                exp,
                "state-changing middle pure insertion mismatch at line {n}"
            );
        }

        // 3. Pure insertion at EOF (`from == old_lines`, `tail == 0`, `old_end == from`).
        let mut eof = vec!["a".to_owned(), "OPEN".to_owned(), "b".to_owned()];
        let mut eof_cache = LineStateCache::<bool>::new();
        assert!(eof_cache.state_at_exact(2, |k, s| step(&eof, k, s)));
        let old_eof = eof.len();
        eof.extend(["CLOSE".to_owned(), "after".to_owned()]);
        eof_cache.patch(old_eof, old_eof, eof.len(), 0, |k, s| step(&eof, k, s));
        let exp_eof = oracle(&eof);
        for (n, &exp) in exp_eof.iter().enumerate() {
            assert_eq!(
                eof_cache.state_at_exact(n, |k, s| step(&eof, k, s)),
                exp,
                "pure insertion at EOF mismatch at line {n}"
            );
        }
    }
}
