//! The meeting types a new meeting can take: the built-in ones, read only,
//! and the person's own, which they make by duplicating a type and edit in
//! the Meeting Types window ([`crate::types_window`]). The new-meeting card
//! lists them all, and the app saves the person's own (`settings.json`).
//! Shared between the two windows as [`crate::rules::OwnRules`] is: a
//! change wakes whoever subscribed.
//!
//! A meeting keeps the type it ran with in its brief, so editing or
//! deleting one here never changes a meeting already made
//! (`attune_core::meeting_types`).

use std::sync::{Arc, Mutex};

use attune_core::meeting_types::MeetingType;

/// The person's own types, shared by the Meeting Types window and the main
/// window.
#[derive(Clone, Default)]
pub struct MeetingTypes {
    inner: Arc<Mutex<Inner>>,
    on_change: Option<Arc<Save>>,
}

/// Saves every type of the person's.
type Save = dyn Fn(&[MeetingType]) + Send + Sync;

#[derive(Default)]
struct Inner {
    own: Vec<MeetingType>,
    /// Counts changes, so a window tells whether it has the latest.
    revision: u64,
    listeners: Vec<Box<dyn Fn() + Send>>,
}

impl MeetingTypes {
    /// The person's types as saved: one with a built-in's ID, or an ID an
    /// earlier one has, is left out, so an ID names one type.
    pub fn new(own: Vec<MeetingType>) -> Self {
        MeetingTypes {
            inner: Arc::new(Mutex::new(Inner {
                own: distinct(own),
                ..Inner::default()
            })),
            on_change: None,
        }
    }

    /// Calls `save` with every type of the person's each time they change
    /// one.
    pub fn saving(mut self, save: impl Fn(&[MeetingType]) + Send + Sync + 'static) -> Self {
        self.on_change = Some(Arc::new(save));
        self
    }

    /// The person's types, and the revision they are at.
    pub fn own(&self) -> (u64, Vec<MeetingType>) {
        let inner = self.lock();
        (inner.revision, inner.own.clone())
    }

    /// Every type, as the type picker lists them: the built-in ones, then
    /// the person's in the order they made them.
    pub fn all(&self) -> Vec<MeetingType> {
        let mut all = MeetingType::built_in();
        all.extend(self.lock().own.iter().cloned());
        all
    }

    /// The type `id` names, built in or the person's; `None` for one no
    /// longer there.
    pub fn find(&self, id: &str) -> Option<MeetingType> {
        if MeetingType::is_built_in_id(id) {
            return Some(MeetingType::from_id(id));
        }
        self.lock().own.iter().find(|t| t.id == id).cloned()
    }

    /// Replaces the person's types; saves them and tells the listeners when
    /// they changed.
    pub fn set(&self, own: Vec<MeetingType>) {
        let own = distinct(own);
        {
            let mut inner = self.lock();
            if inner.own == own {
                return;
            }
            inner.own = own.clone();
            inner.revision += 1;
            for listener in &inner.listeners {
                listener();
            }
        }
        if let Some(save) = &self.on_change {
            save(&own);
        }
    }

    /// Calls `listener` each time the types change, on the thread that
    /// changed them.
    pub fn subscribe(&self, listener: impl Fn() + Send + 'static) {
        self.lock().listeners.push(Box::new(listener));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `own` without a type a built-in's ID or an earlier one's names.
fn distinct(own: Vec<MeetingType>) -> Vec<MeetingType> {
    let mut seen = std::collections::HashSet::new();
    own.into_iter()
        .filter(|t| !t.is_built_in() && seen.insert(t.id.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn own(id: &str, name: &str) -> MeetingType {
        MeetingType::new(id.into(), name, Vec::new(), Vec::new(), Vec::new())
    }

    #[test]
    fn types_list_the_built_ins_then_the_persons_and_save_and_tell_a_change_once() {
        let saved = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&saved);
        let types = MeetingTypes::new(vec![own("a", "Retro")])
            .saving(move |own| log.lock().unwrap().push(own.to_vec()));
        let told = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&told);
        types.subscribe(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let names: Vec<String> = types.all().into_iter().map(|t| t.name).collect();
        assert_eq!(
            names,
            [
                "General",
                "1:1",
                "HR conversation",
                "Sales call",
                "Interview",
                "Team sync",
                "Project review",
                "Retro",
            ]
        );
        let list = vec![own("a", "Retrospective"), own("b", "Board")];
        types.set(list.clone());
        types.set(list.clone());
        assert_eq!(
            told.load(Ordering::SeqCst),
            1,
            "the same types again are no change"
        );
        assert_eq!(
            saved.lock().unwrap().as_slice(),
            std::slice::from_ref(&list)
        );
        assert_eq!(types.own(), (1, list));
        assert_eq!(types.find("a").unwrap().name, "Retrospective");
        assert_eq!(types.find("sales-call").unwrap().name, "Sales call");
        assert_eq!(types.find("gone"), None);
    }

    #[test]
    fn a_saved_type_with_a_built_in_or_repeated_id_is_left_out() {
        let types = MeetingTypes::new(vec![
            own("sales-call", "Not the sales call"),
            own("a", "First"),
            own("a", "Second"),
        ]);
        let names: Vec<String> = types.own().1.into_iter().map(|t| t.name).collect();
        assert_eq!(names, ["First"]);
        assert_eq!(types.find("sales-call").unwrap().name, "Sales call");
    }
}
