use super::*;

impl Presentation {
    /// Builds a rehearsal timing summary for this presentation session (`WF-8`).
    pub fn rehearsal_summary(&self) -> RehearsalSummary {
        let mut slide_secs = BTreeMap::new();
        for idx in 0..self.sizes.len() {
            let secs = self.slide_elapsed_item(DeckItem::Pdf(idx)).floor() as u64;
            slide_secs.insert(idx + 1, secs);
        }
        for &item in self.slide_timings.keys() {
            if let DeckItem::Pdf(idx) = item {
                let secs = self.slide_elapsed_item(item).floor() as u64;
                slide_secs.entry(idx + 1).or_insert(secs);
            }
        }
        let sum_slides: u64 = slide_secs.values().copied().sum();
        let timer_secs = self.timer.elapsed().floor() as u64;
        RehearsalSummary {
            total_secs: timer_secs.max(sum_slides),
            target_minutes: self.store.target_minutes,
            slide_secs,
        }
    }

    pub(crate) fn record_rehearsal_summary(&mut self) {
        self.record_current_slide_time();
        let summary = self.rehearsal_summary();
        let has_timing = summary.total_secs > 0 || summary.slide_secs.values().any(|&s| s > 0);
        if has_timing && self.store.last_rehearsal.as_ref() != Some(&summary) {
            self.store.last_rehearsal = Some(summary);
            self.mark_store_dirty();
        }
    }

    /// Flushes elapsed seconds on `self.page` into `slide_timings` (keyed by `DeckItem`, `BUG-087`)
    /// while the timer is running.
    pub(crate) fn record_current_slide_time(&mut self) {
        if self.timer.running {
            let dt = self.slide_entered_at.elapsed().as_secs_f64();
            if dt > 0.0
                && let Some(item) = self.deck_item(self.page)
            {
                *self.slide_timings.entry(item).or_insert(0.0) += dt;
            }
        }
        self.slide_entered_at = Instant::now();
    }

    pub(crate) fn toggle_timer(&mut self) {
        self.record_current_slide_time();
        self.timer.toggle();
        self.slide_entered_at = Instant::now();
    }

    pub(crate) fn reset_timer(&mut self) {
        self.timer.reset();
        self.slide_timings.clear();
        self.slide_entered_at = Instant::now();
    }

    /// What the header's timer reads, counting up or down by the talk length (`v4.9.0`).
    pub(crate) fn timer_readout(&self) -> super::data::TimerReadout {
        super::data::timer_readout(
            self.timer.elapsed(),
            self.store.target_minutes,
            self.store.countdown,
        )
    }

    /// Switches the timer between counting up and counting down. A countdown needs a talk length:
    /// without one the length picker opens instead of silently doing nothing.
    pub(crate) fn toggle_timer_mode(&mut self) {
        if self.store.countdown {
            self.store.countdown = false;
            self.mark_store_dirty();
        } else if self.store.target_minutes.is_some_and(|m| m > 0) {
            self.store.countdown = true;
            self.mark_store_dirty();
        } else {
            self.target_menu_open = true;
            self.export_menu_open = false;
            self.view_menu_open = false;
            self.sections_menu_open = false;
        }
    }

    /// Total seconds spent on a logical `DeckItem` during this session (`BUG-087`).
    pub(crate) fn slide_elapsed_item(&self, item: DeckItem) -> f64 {
        let saved = self.slide_timings.get(&item).copied().unwrap_or(0.0);
        if self.deck_item(self.page) == Some(item) && self.timer.running {
            saved + self.slide_entered_at.elapsed().as_secs_f64()
        } else {
            saved
        }
    }

    /// Total seconds spent on 1-based deck `slide_num` during this session.
    pub(crate) fn slide_elapsed(&self, slide_num: usize) -> f64 {
        self.deck_item(slide_num)
            .map_or(0.0, |item| self.slide_elapsed_item(item))
    }

    /// Top `limit` slides by cumulative rehearsal time (only includes slides with >= 1s).
    pub(crate) fn slowest_slides(&self, limit: usize) -> Vec<(usize, f64)> {
        let total = self.total();
        let mut list: Vec<(usize, f64)> = (1..=total)
            .filter_map(|s| {
                let t = self.slide_elapsed(s);
                (t >= 1.0).then_some((s, t))
            })
            .collect();
        list.sort_by(|a, b| b.1.total_cmp(&a.1));
        list.truncate(limit);
        list
    }
}
