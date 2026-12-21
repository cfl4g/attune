//! What the person chose on the new-meeting screen for the next meeting,
//! beyond its type, terms ([`crate::terms`]) and capture
//! ([`crate::capture`]): its title, location, context, project, and whether
//! the Live Map is on. The window changes it, the engine factory reads it as
//! Record is pressed, and the app saves the Live Map switch (`settings.json`).
//! Shared as the capture choice is.

use std::sync::{Arc, Mutex};

use uuid::Uuid;

/// The next meeting's choices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// As typed; empty is untitled.
    pub title: String,
    pub location: String,
    pub context: String,
    pub project: Option<Uuid>,
    pub live_map: bool,
}

impl Default for Plan {
    fn default() -> Self {
        Plan {
            title: String::new(),
            location: String::new(),
            context: String::new(),
            project: None,
            live_map: true,
        }
    }
}

/// The plan, shared by the window and the engine factory.
#[derive(Clone, Default)]
pub struct NextMeeting {
    plan: Arc<Mutex<Plan>>,
    on_change: Option<Arc<Save>>,
}

/// Saves the Live Map switch.
type Save = dyn Fn(bool) + Send + Sync;

impl NextMeeting {
    /// Starts with the Live Map switch as saved.
    pub fn new(live_map: bool) -> Self {
        NextMeeting {
            plan: Arc::new(Mutex::new(Plan {
                live_map,
                ..Plan::default()
            })),
            on_change: None,
        }
    }

    /// Calls `save` with the Live Map switch each time the person changes it.
    pub fn saving(mut self, save: impl Fn(bool) + Send + Sync + 'static) -> Self {
        self.on_change = Some(Arc::new(save));
        self
    }

    pub fn get(&self) -> Plan {
        self.lock().clone()
    }

    /// Changes the plan; saves the Live Map switch when it changed.
    pub fn update(&self, change: impl FnOnce(&mut Plan)) {
        let switched = {
            let mut plan = self.lock();
            let before = plan.live_map;
            change(&mut plan);
            (plan.live_map != before).then_some(plan.live_map)
        };
        if let (Some(live_map), Some(save)) = (switched, &self.on_change) {
            save(live_map);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Plan> {
        self.plan.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_meeting_saves_its_live_map_switch_only_when_it_changes() {
        let saved = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&saved);
        let next = NextMeeting::new(true).saving(move |live_map| {
            log.lock().unwrap().push(live_map);
        });
        next.update(|plan| plan.title = "Planning".into());
        next.update(|plan| plan.live_map = false);
        next.update(|plan| plan.live_map = false);
        assert_eq!(*saved.lock().unwrap(), [false]);
        assert_eq!(next.get().title, "Planning");
    }
}
