//! The person's own alert rules, as they write them in Settings: each a
//! name, a condition in their own words, a level and whether it is on. The
//! Settings window changes them, the new-meeting card shows those that are
//! on beside the meeting type's, and the app saves them (`settings.json`).
//! Shared as [`crate::terms::MeetingTerms`] is, between the two windows: a
//! change wakes whoever subscribed, as [`crate::updates::Updates`] does.

use std::sync::{Arc, Mutex};

use attune_core::alerts::Rule;

use crate::settings::OwnRule;

/// The rules, shared by the Settings window and the main window.
#[derive(Clone, Default)]
pub struct OwnRules {
    inner: Arc<Mutex<Inner>>,
    on_change: Option<Arc<Save>>,
}

/// Saves every rule.
type Save = dyn Fn(&[OwnRule]) + Send + Sync;

#[derive(Default)]
struct Inner {
    rules: Vec<OwnRule>,
    /// Counts changes, so a window tells whether it has the latest.
    revision: u64,
    listeners: Vec<Box<dyn Fn() + Send>>,
}

impl OwnRules {
    /// The rules saved.
    pub fn new(rules: Vec<OwnRule>) -> Self {
        OwnRules {
            inner: Arc::new(Mutex::new(Inner {
                rules,
                ..Inner::default()
            })),
            on_change: None,
        }
    }

    /// Calls `save` with every rule each time the person changes one.
    pub fn saving(mut self, save: impl Fn(&[OwnRule]) + Send + Sync + 'static) -> Self {
        self.on_change = Some(Arc::new(save));
        self
    }

    /// The rules, and the revision they are at.
    pub fn get(&self) -> (u64, Vec<OwnRule>) {
        let inner = self.lock();
        (inner.revision, inner.rules.clone())
    }

    /// The rules that are on and have a condition: those a meeting runs.
    pub fn running(&self) -> Vec<Rule> {
        running(&self.lock().rules)
    }

    /// Replaces the rules; saves them and tells the listeners when they
    /// changed.
    pub fn set(&self, rules: Vec<OwnRule>) {
        let changed = {
            let mut inner = self.lock();
            if inner.rules == rules {
                return;
            }
            inner.rules = rules.clone();
            inner.revision += 1;
            for listener in &inner.listeners {
                listener();
            }
            rules
        };
        if let Some(save) = &self.on_change {
            save(&changed);
        }
    }

    /// Calls `listener` each time the rules change, on the thread that
    /// changed them.
    pub fn subscribe(&self, listener: impl Fn() + Send + 'static) {
        self.lock().listeners.push(Box::new(listener));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Of `rules`, those a meeting runs: on, with a condition.
pub fn running(rules: &[OwnRule]) -> Vec<Rule> {
    rules
        .iter()
        .filter(|own| own.on && !own.rule.is_blank())
        .map(|own| own.rule.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use attune_core::alerts::Level;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn own_rules_save_and_tell_a_change_once_and_run_only_those_on() {
        let saved = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&saved);
        let rules =
            OwnRules::default().saving(move |rules| log.lock().unwrap().push(rules.to_vec()));
        let told = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&told);
        rules.subscribe(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let own = |name: &str, when: &str, on: bool| OwnRule {
            rule: Rule::new(name, when, Level::Normal),
            on,
        };
        let list = vec![
            own("Competitor", "a competitor comes up", true),
            own("Off", "turned off", false),
            own("Unwritten", "", true),
        ];
        rules.set(list.clone());
        rules.set(list.clone());
        assert_eq!(
            told.load(Ordering::SeqCst),
            1,
            "the same rules again are no change"
        );
        assert_eq!(
            saved.lock().unwrap().as_slice(),
            std::slice::from_ref(&list)
        );
        assert_eq!(rules.get(), (1, list));
        assert_eq!(
            rules.running(),
            [Rule::new(
                "Competitor",
                "a competitor comes up",
                Level::Normal
            )]
        );
    }
}
