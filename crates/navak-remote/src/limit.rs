//! Rate limits and lockouts, by key (a device id, a peer address, or `pairing` for all
//! pairing codes together).
//!
//! Calls are counted in fixed windows: simple, and a burst of twice the limit at a window
//! edge is harmless for a person on a phone. Failures (wrong token, wrong pairing code)
//! lock the key after [`LimitConfig::max_failures`] within [`LimitConfig::failure_window`];
//! a success clears the count.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use crate::clock::{MINUTE, Millis};

/// Limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitConfig {
    /// Calls accepted per key in one [`Self::call_window`].
    pub calls_per_window: u32,
    /// Length of a call window.
    pub call_window: Millis,
    /// Failures that lock a key.
    pub max_failures: u32,
    /// Failures older than this are forgotten.
    pub failure_window: Millis,
    /// How long a lock lasts.
    pub lockout: Millis,
    /// Keys remembered at most; older entries without a lock are dropped first.
    pub max_keys: usize,
}

impl Default for LimitConfig {
    fn default() -> Self {
        Self {
            calls_per_window: 30,
            call_window: 10_000,
            max_failures: 5,
            failure_window: 15 * MINUTE,
            lockout: 15 * MINUTE,
            max_keys: 4096,
        }
    }
}

#[derive(Debug, Default, Clone)]
struct Entry {
    window_start: Millis,
    calls: u32,
    first_failure: Millis,
    failures: u32,
    locked_until: Millis,
    touched: Millis,
}

/// Counts calls and failures per key.
#[derive(Debug)]
pub struct Limiter {
    config: LimitConfig,
    entries: Mutex<HashMap<String, Entry>>,
}

impl Limiter {
    /// A limiter with `config`.
    pub fn new(config: LimitConfig) -> Self {
        Self {
            config,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The limits in use.
    pub fn config(&self) -> LimitConfig {
        self.config
    }

    /// `Err(until)` while `key` is locked.
    pub fn check_lock(&self, key: &str, now: Millis) -> Result<(), Millis> {
        let entries = self.lock();
        match entries.get(key) {
            Some(e) if e.locked_until > now => Err(e.locked_until),
            _ => Ok(()),
        }
    }

    /// Count one call for `key`; `Err(retry_at)` when over the limit or locked.
    pub fn allow_call(&self, key: &str, now: Millis) -> Result<(), Millis> {
        let config = self.config;
        let mut entries = self.lock();
        let entry = Self::entry(&mut entries, &config, key, now);
        if entry.locked_until > now {
            return Err(entry.locked_until);
        }
        if now.saturating_sub(entry.window_start) >= config.call_window {
            entry.window_start = now;
            entry.calls = 0;
        }
        if entry.calls >= config.calls_per_window {
            return Err(entry.window_start.saturating_add(config.call_window));
        }
        entry.calls += 1;
        Ok(())
    }

    /// Count one failure for `key`. Returns the end of the lock if this failure (or an
    /// earlier one) locked the key.
    pub fn record_failure(&self, key: &str, now: Millis) -> Option<Millis> {
        let config = self.config;
        let mut entries = self.lock();
        let entry = Self::entry(&mut entries, &config, key, now);
        if entry.locked_until > now {
            return Some(entry.locked_until);
        }
        if entry.failures == 0 || now.saturating_sub(entry.first_failure) > config.failure_window {
            entry.first_failure = now;
            entry.failures = 0;
        }
        entry.failures += 1;
        if entry.failures >= config.max_failures {
            entry.locked_until = now.saturating_add(config.lockout);
            entry.failures = 0;
            return Some(entry.locked_until);
        }
        None
    }

    /// Forget the failures of `key` (it authenticated). A running lock stays.
    pub fn record_success(&self, key: &str) {
        if let Some(entry) = self.lock().get_mut(key) {
            entry.failures = 0;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn entry<'a>(
        entries: &'a mut HashMap<String, Entry>,
        config: &LimitConfig,
        key: &str,
        now: Millis,
    ) -> &'a mut Entry {
        if !entries.contains_key(key) && entries.len() >= config.max_keys {
            Self::evict(entries, config, now);
        }
        // A new key's first window starts now, not at the epoch.
        let entry = entries.entry(key.to_owned()).or_insert_with(|| Entry {
            window_start: now,
            ..Entry::default()
        });
        entry.touched = now;
        entry
    }

    /// Make room: drop entries with nothing left to remember, then the least recently
    /// touched unlocked ones. Locked keys are kept so that rotating keys cannot unlock one.
    fn evict(entries: &mut HashMap<String, Entry>, config: &LimitConfig, now: Millis) {
        entries.retain(|_, e| {
            e.locked_until > now
                || (e.failures > 0 && now.saturating_sub(e.first_failure) <= config.failure_window)
                || now.saturating_sub(e.window_start) < config.call_window
        });
        while entries.len() >= config.max_keys {
            let oldest = entries
                .iter()
                .filter(|(_, e)| e.locked_until <= now)
                .min_by_key(|(_, e)| e.touched)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    entries.remove(&k);
                }
                None => break,
            }
        }
    }
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new(LimitConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small() -> Limiter {
        Limiter::new(LimitConfig {
            calls_per_window: 3,
            call_window: 1000,
            max_failures: 3,
            failure_window: 10_000,
            lockout: 5000,
            max_keys: 4,
        })
    }

    #[test]
    fn calls_over_the_limit_should_wait_for_the_next_window() {
        let l = small();
        for _ in 0..3 {
            l.allow_call("d", 100).unwrap();
        }
        assert_eq!(l.allow_call("d", 500), Err(1100));
        // Another key has its own budget.
        l.allow_call("e", 500).unwrap();
        l.allow_call("d", 1100).unwrap();
    }

    #[test]
    fn failures_should_lock_and_the_lock_should_end() {
        let l = small();
        assert_eq!(l.record_failure("p", 0), None);
        assert_eq!(l.record_failure("p", 1), None);
        assert_eq!(l.record_failure("p", 2), Some(5002));
        assert_eq!(l.check_lock("p", 3000), Err(5002));
        assert_eq!(l.allow_call("p", 3000), Err(5002));
        // A success while locked does not lift the lock.
        l.record_success("p");
        assert_eq!(l.check_lock("p", 3000), Err(5002));
        assert_eq!(l.check_lock("p", 5002), Ok(()));
        l.allow_call("p", 5002).unwrap();
    }

    #[test]
    fn a_success_should_reset_the_failure_count() {
        let l = small();
        l.record_failure("p", 0);
        l.record_failure("p", 1);
        l.record_success("p");
        assert_eq!(l.record_failure("p", 2), None);
        assert_eq!(l.record_failure("p", 3), None);
        assert!(l.record_failure("p", 4).is_some());
    }

    #[test]
    fn old_failures_should_be_forgotten() {
        let l = small();
        l.record_failure("p", 0);
        l.record_failure("p", 1);
        assert_eq!(l.record_failure("p", 20_000), None);
        assert_eq!(l.check_lock("p", 20_001), Ok(()));
    }

    #[test]
    fn many_keys_should_not_drop_a_lock() {
        let l = small();
        for t in 0..3 {
            l.record_failure("victim", t);
        }
        for i in 0..20 {
            let _ = l.allow_call(&format!("k{i}"), 10 + i);
        }
        assert!(l.check_lock("victim", 100).is_err());
        assert!(l.lock().len() <= 4);
    }
}
