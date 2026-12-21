//! The summary formats a meeting can take: the four built-in ones, read only,
//! and the person's own, which they create or duplicate and edit in the
//! Summary Formats window ([`crate::formats_window`]). The setup card and the
//! Summary tab list them all, and the app saves the person's own
//! (`settings.json`). Shared between windows as
//! [`crate::meeting_types::MeetingTypes`] is: a change wakes every subscriber.
//!
//! Each meeting keeps its chosen format snapshot in `outcomes.json`, so
//! editing or deleting a format here never alters meetings already written
//! (`attune_core::summary_formats`).

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use attune_core::summary_formats::{CustomSummaryFormat, SummaryFormat};

/// The person's custom summary formats, shared by the Summary Formats window
/// and the main window.
#[derive(Clone, Default)]
pub struct SummaryFormats {
    inner: Arc<Mutex<Inner>>,
    on_change: Option<Arc<Save>>,
}

/// Saves every custom format of the person's.
type Save = dyn Fn(&[CustomSummaryFormat]) + Send + Sync;

#[derive(Default)]
struct Inner {
    own: Vec<CustomSummaryFormat>,
    /// Counts changes, so a window tells whether it has the latest.
    revision: u64,
    listeners: Vec<Box<dyn Fn() + Send>>,
}

impl SummaryFormats {
    /// The person's custom formats as saved: any entry with a built-in ID or
    /// an ID an earlier entry already took is dropped, so each ID names one
    /// format.
    pub fn new(own: Vec<CustomSummaryFormat>) -> Self {
        SummaryFormats {
            inner: Arc::new(Mutex::new(Inner {
                own: distinct(own),
                ..Inner::default()
            })),
            on_change: None,
        }
    }

    /// Calls `save` with every custom format each time the person changes one.
    pub fn saving(mut self, save: impl Fn(&[CustomSummaryFormat]) + Send + Sync + 'static) -> Self {
        self.on_change = Some(Arc::new(save));
        self
    }

    /// The person's custom formats, and the revision they are at.
    pub fn own(&self) -> (u64, Vec<CustomSummaryFormat>) {
        let inner = self.lock();
        (inner.revision, inner.own.clone())
    }

    /// Every format in picker order: the built-in ones, then the person's own
    /// in creation order.
    pub fn all(&self) -> Vec<SummaryFormat> {
        let mut all = SummaryFormat::built_in();
        all.extend(self.lock().own.iter().cloned().map(SummaryFormat::Custom));
        all
    }

    /// The format `id` names, built in or custom; `None` if it is no longer
    /// there.
    pub fn find(&self, id: &str) -> Option<SummaryFormat> {
        if let Some(built_in) = SummaryFormat::from_built_in_id(id) {
            return Some(built_in);
        }
        self.lock()
            .own
            .iter()
            .find(|f| f.id == id)
            .cloned()
            .map(SummaryFormat::Custom)
    }

    /// Replaces the person's custom formats; saves them and wakes listeners
    /// when they changed.
    pub fn set(&self, own: Vec<CustomSummaryFormat>) {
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

    /// Calls `listener` each time the custom formats change, on the thread
    /// that changed them.
    pub fn subscribe(&self, listener: impl Fn() + Send + 'static) {
        self.lock().listeners.push(Box::new(listener));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Drops entries with a built-in ID or a repeated ID.
fn distinct(own: Vec<CustomSummaryFormat>) -> Vec<CustomSummaryFormat> {
    let mut seen = HashSet::new();
    own.into_iter()
        .filter(|f| !SummaryFormat::is_built_in_id(&f.id) && seen.insert(f.id.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use attune_core::summary_formats::{IncludedOutcomes, SummaryLength};

    use super::*;

    fn own(id: &str, name: &str) -> CustomSummaryFormat {
        CustomSummaryFormat::new(
            id.into(),
            name,
            SummaryLength::Standard,
            "",
            Vec::new(),
            IncludedOutcomes::default(),
        )
    }

    #[test]
    fn formats_list_built_ins_then_custom_and_save_and_notify_once_per_change() {
        let saved = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&saved);
        let formats = SummaryFormats::new(vec![own("a", "Board memo")])
            .saving(move |own| log.lock().unwrap().push(own.to_vec()));
        let told = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&told);
        formats.subscribe(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let names: Vec<String> = formats
            .all()
            .into_iter()
            .map(|f| f.name().to_string())
            .collect();
        assert_eq!(
            names,
            [
                "Standard",
                "Brief",
                "Detailed",
                "Decisions and actions",
                "Board memo",
            ]
        );
        let list = vec![own("a", "Board update"), own("b", "Client email")];
        formats.set(list.clone());
        formats.set(list.clone());
        assert_eq!(
            told.load(Ordering::SeqCst),
            1,
            "unchanged formats do not notify again"
        );
        assert_eq!(
            saved.lock().unwrap().as_slice(),
            std::slice::from_ref(&list)
        );
        assert_eq!(formats.own(), (1, list));
        assert_eq!(formats.find("a").unwrap().name(), "Board update");
        assert_eq!(formats.find("brief"), Some(SummaryFormat::Brief));
        assert_eq!(formats.find("gone"), None);
    }

    #[test]
    fn saved_formats_with_built_in_or_duplicate_ids_are_dropped() {
        let formats = SummaryFormats::new(vec![
            own("brief", "Not brief"),
            own("a", "First"),
            own("a", "Second"),
        ]);
        let names: Vec<String> = formats.own().1.into_iter().map(|f| f.name).collect();
        assert_eq!(names, ["First"]);
        assert_eq!(formats.find("brief"), Some(SummaryFormat::Brief));
    }
}
