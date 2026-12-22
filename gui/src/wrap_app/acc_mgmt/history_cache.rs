//! [`HistoryCache`] — per-envelope memoisation of history rows (Phase 6c
//! step 1). The Envelopes screen asks for rows on every frame; the cache
//! reloads only when the selected envelope or the account revision changes.
//! Pure logic (the loader is injected), unit tested in this module.

use app::history::HistoryRow;

/// Cached history rows for one envelope at one account revision.
#[derive(Debug, Clone, Default)]
pub struct HistoryCache {
    /// Envelope the cached rows belong to (empty = nothing loaded).
    envelope_id: String,
    /// Account revision the cached rows were loaded at.
    revision: u64,
    /// Whether a load has succeeded for the current key (an empty history is
    /// still a valid load, so this flag — not `rows.is_empty()` — decides).
    loaded: bool,
    rows: Vec<HistoryRow>,
}

impl HistoryCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the rows for `envelope_id` at `revision`, calling `loader`
    /// only when the envelope or the revision changed since the last load.
    /// A loader error is passed through unchanged and leaves the cache
    /// untouched (the previous rows stay valid for the status bar flow).
    pub fn get_or_refresh<F>(
        &mut self,
        envelope_id: &str,
        revision: u64,
        loader: F,
    ) -> Result<&[HistoryRow], String>
    where
        F: FnOnce(&str) -> Result<Vec<HistoryRow>, String>,
    {
        let stale = !self.loaded
            || self.envelope_id != envelope_id
            || self.revision != revision;
        if stale {
            let rows = loader(envelope_id)?;
            self.envelope_id = envelope_id.to_string();
            self.revision = revision;
            self.loaded = true;
            self.rows = rows;
        }
        Ok(&self.rows)
    }

    /// Drop the cache (e.g. after deleting the selected envelope).
    pub fn invalidate(&mut self) {
        self.loaded = false;
        self.rows.clear();
        self.envelope_id.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use app::history::HistoryKind;
    use app::money::Money;

    fn row(id: &str) -> HistoryRow {
        HistoryRow {
            transaction_id: id.to_string(),
            kind: HistoryKind::Bank,
            date: chrono::NaiveDate::from_ymd_opt(2024, 2, 1).expect("valid date"),
            description: "Store run".to_string(),
            amount: Money::from_minor_units(-100),
            balance_after: Money::from_minor_units(-100),
            note: None,
            actor: None,
            at: None,
            split_count: 1,
            total_amount: None,
            counterparty: None,
        }
    }

    /// Loader that counts how often it ran and always returns one row.
    struct CountingLoader {
        calls: usize,
    }

    impl CountingLoader {
        fn call(&mut self, id: &str) -> Result<Vec<HistoryRow>, String> {
            self.calls += 1;
            Ok(vec![row(id)])
        }
    }

    #[test]
    fn first_call_loads() {
        let mut cache = HistoryCache::new();
        let mut loader = CountingLoader { calls: 0 };
        let rows = cache
            .get_or_refresh("groceries", 0, |id| loader.call(id))
            .expect("load");
        assert_eq!(rows.len(), 1);
        assert_eq!(loader.calls, 1);
    }

    #[test]
    fn same_envelope_and_revision_uses_cache() {
        let mut cache = HistoryCache::new();
        let mut loader = CountingLoader { calls: 0 };
        for _ in 0..5 {
            cache
                .get_or_refresh("groceries", 7, |id| loader.call(id))
                .expect("load");
        }
        assert_eq!(loader.calls, 1, "repeated frames must not reload");
    }

    #[test]
    fn revision_change_reloads() {
        let mut cache = HistoryCache::new();
        let mut loader = CountingLoader { calls: 0 };
        cache
            .get_or_refresh("groceries", 1, |id| loader.call(id))
            .expect("load");
        cache
            .get_or_refresh("groceries", 2, |id| loader.call(id))
            .expect("load");
        assert_eq!(loader.calls, 2, "revision bump must reload");
    }

    #[test]
    fn envelope_change_reloads_even_at_same_revision() {
        let mut cache = HistoryCache::new();
        let mut loader = CountingLoader { calls: 0 };
        cache
            .get_or_refresh("groceries", 3, |id| loader.call(id))
            .expect("load");
        cache
            .get_or_refresh("gas", 3, |id| loader.call(id))
            .expect("load");
        assert_eq!(loader.calls, 2, "switching envelopes must reload");
        // …and back again reloads too.
        cache
            .get_or_refresh("groceries", 3, |id| loader.call(id))
            .expect("load");
        assert_eq!(loader.calls, 3);
    }

    #[test]
    fn empty_history_is_cached_not_reloaded() {
        let mut cache = HistoryCache::new();
        let mut calls = 0usize;
        for _ in 0..3 {
            let rows: &[HistoryRow] = cache
                .get_or_refresh("groceries", 0, |_id| {
                    calls += 1;
                    Ok(vec![])
                })
                .expect("load");
            assert!(rows.is_empty());
        }
        assert_eq!(calls, 1, "a legitimately empty history stays cached");
    }

    #[test]
    fn loader_error_is_passed_through_and_cache_stays_stale() {
        let mut cache = HistoryCache::new();
        let err = cache
            .get_or_refresh("groceries", 1, |_id| Err("envelope gone".to_string()))
            .expect_err("error passes through");
        assert_eq!(err, "envelope gone");
        // Still stale: the next successful call loads.
        let mut loader = CountingLoader { calls: 0 };
        cache
            .get_or_refresh("groceries", 1, |id| loader.call(id))
            .expect("load");
        assert_eq!(loader.calls, 1);
    }

    #[test]
    fn invalidate_forces_reload() {
        let mut cache = HistoryCache::new();
        let mut loader = CountingLoader { calls: 0 };
        cache
            .get_or_refresh("groceries", 1, |id| loader.call(id))
            .expect("load");
        cache.invalidate();
        cache
            .get_or_refresh("groceries", 1, |id| loader.call(id))
            .expect("load");
        assert_eq!(loader.calls, 2);
    }
}