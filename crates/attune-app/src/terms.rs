//! The terms meetings are recognized with (names, products, jargon): the
//! person's terms for every meeting, which Settings edits and the app saves
//! (`settings.json`), and each project's own, which its editor sets
//! (`attune_core::projects::Project::terms`). A meeting filed in a project
//! takes the project's first, so they are the ones kept when the two pass
//! the terms' limits, then the rest. The engine factory reads them as
//! Record is pressed; an import reads them as it starts. Shared as
//! [`crate::capture::CaptureChoice`] is.

use std::sync::{Arc, Mutex};

use attune_core::terms::Terms;
use uuid::Uuid;

/// The terms for every meeting, shared by Settings, the window and the
/// engine factory, and how to find a project's.
#[derive(Clone, Default)]
pub struct MeetingTerms {
    inner: Arc<Mutex<(u64, Terms)>>,
    on_change: Option<Arc<Save>>,
    projects: Option<Arc<ProjectTerms>>,
}

/// Saves the terms for every meeting.
type Save = dyn Fn(&Terms) + Send + Sync;
/// A project's terms by its ID; `None` for a project no longer there.
type ProjectTerms = dyn Fn(Uuid) -> Option<Terms> + Send + Sync;

impl MeetingTerms {
    /// `terms` for every meeting, as saved.
    pub fn new(terms: Terms) -> Self {
        MeetingTerms {
            inner: Arc::new(Mutex::new((0, terms))),
            ..MeetingTerms::default()
        }
    }

    /// Calls `save` with the terms for every meeting each time the person
    /// changes them.
    pub fn saving(mut self, save: impl Fn(&Terms) + Send + Sync + 'static) -> Self {
        self.on_change = Some(Arc::new(save));
        self
    }

    /// Finds a project's terms with `lookup` (the library's latest
    /// projects).
    pub fn with_projects(
        mut self,
        lookup: impl Fn(Uuid) -> Option<Terms> + Send + Sync + 'static,
    ) -> Self {
        self.projects = Some(Arc::new(lookup));
        self
    }

    /// The terms for every meeting, at their revision, which moves on each
    /// change.
    pub fn every_meeting(&self) -> (u64, Terms) {
        self.lock().clone()
    }

    /// Sets the terms for every meeting, and saves them when they changed.
    pub fn set(&self, terms: Terms) {
        let changed = {
            let mut inner = self.lock();
            (inner.1 != terms).then(|| {
                inner.0 += 1;
                inner.1 = terms.clone();
            })
        };
        if let (Some(()), Some(save)) = (changed, &self.on_change) {
            save(&terms);
        }
    }

    /// The terms a meeting filed in `project` is recognized with: the
    /// project's, then those for every meeting, each once, within the
    /// terms' limits.
    pub fn for_meeting(&self, project: Option<Uuid>) -> Terms {
        let own = project
            .zip(self.projects.as_ref())
            .and_then(|(id, lookup)| lookup(id))
            .unwrap_or_default();
        let every = self.lock().1.clone();
        Terms::new(own.as_slice().iter().chain(every.as_slice()))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (u64, Terms)> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_meeting_takes_its_projects_terms_first_then_every_meetings_once() {
        let saved = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&saved);
        let pilot = Uuid::new_v4();
        let terms = MeetingTerms::new(Terms::parse("Nordvik, Tallybook"))
            .saving(move |terms| log.lock().unwrap().push(terms.clone()))
            .with_projects(move |id| (id == pilot).then(|| Terms::parse("Ledgerline, tallybook")));
        assert_eq!(terms.for_meeting(None).as_slice(), ["Nordvik", "Tallybook"]);
        assert_eq!(
            terms.for_meeting(Some(pilot)).as_slice(),
            ["Ledgerline", "tallybook", "Nordvik"],
            "the project's first, a term already there once"
        );
        assert_eq!(
            terms.for_meeting(Some(Uuid::new_v4())).as_slice(),
            ["Nordvik", "Tallybook"],
            "a project no longer there has none"
        );
        terms.set(Terms::parse("Nordvik, Tallybook"));
        assert!(
            saved.lock().unwrap().is_empty(),
            "the same terms are no change"
        );
        terms.set(Terms::parse("Brightwater"));
        assert_eq!(terms.every_meeting(), (1, Terms::parse("Brightwater")));
        assert_eq!(*saved.lock().unwrap(), [Terms::parse("Brightwater")]);
    }

    #[test]
    fn a_projects_terms_are_kept_when_the_two_pass_the_limit() {
        let pilot = Uuid::new_v4();
        let many: Vec<String> = (0..Terms::MAX_TERMS).map(|n| format!("Term{n}")).collect();
        let terms = MeetingTerms::new(Terms::new(&many))
            .with_projects(move |id| (id == pilot).then(|| Terms::parse("Ledgerline")));
        let meeting = terms.for_meeting(Some(pilot));
        assert_eq!(meeting.as_slice().len(), Terms::MAX_TERMS);
        assert_eq!(meeting.as_slice()[0], "Ledgerline");
        assert!(
            !meeting
                .as_slice()
                .contains(&format!("Term{}", Terms::MAX_TERMS - 1))
        );
    }
}
