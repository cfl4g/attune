//! Icons the theme lacks, drawn on its 24 point grid.

use rune::Icon;

/// Pause: two bars.
pub static PAUSE: Icon = Icon {
    name: "attune-pause",
    view: 24.0,
    body: r#"<rect x="6" y="5" width="4" height="14" rx="1.2" fill="currentColor"/><rect x="14" y="5" width="4" height="14" rx="1.2" fill="currentColor"/>"#,
};

/// Resume: a play triangle.
pub static PLAY: Icon = Icon {
    name: "attune-play",
    view: 24.0,
    body: r#"<path d="M8 5.6v12.8a1 1 0 0 0 1.5.86l10.2-6.4a1 1 0 0 0 0-1.72L9.5 4.74A1 1 0 0 0 8 5.6z" fill="currentColor"/>"#,
};

/// Stop: a rounded square.
pub static STOP: Icon = Icon {
    name: "attune-stop",
    view: 24.0,
    body: r#"<rect x="6" y="6" width="12" height="12" rx="2" fill="currentColor"/>"#,
};

/// The microphone, for what a meeting records.
pub static MIC: Icon = Icon {
    name: "attune-mic",
    view: 24.0,
    body: r#"<path d="M12 3a3 3 0 0 0-3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3z" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/><path d="M19 11a7 7 0 0 1-14 0M12 18v3" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// The final pass waiting: a clock.
pub static CLOCK: Icon = Icon {
    name: "attune-clock",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="8.5" fill="none" stroke="currentColor" stroke-width="1.75"/><path d="M12 7.5V12l3 2" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// "You" in the speaker beam: a person, head and shoulders (Lucide's
/// `user-round`).
pub static PERSON: Icon = Icon {
    name: "attune-person",
    view: 24.0,
    body: r#"<circle cx="12" cy="8" r="4.5" fill="none" stroke="currentColor" stroke-width="1.75"/><path d="M20 21a8 8 0 0 0-16 0" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// The mini window: a window with a smaller one in its corner, on Lucide's
/// grid as `PERSON`.
pub static MINI_WINDOW: Icon = Icon {
    name: "attune-mini-window",
    view: 24.0,
    body: r#"<rect x="3" y="5" width="18" height="14" rx="2" fill="none" stroke="currentColor" stroke-width="1.75"/><rect x="12" y="12" width="6" height="4" rx="1" fill="currentColor"/>"#,
};

/// The side panel's Map tab: a folded map.
pub static MAP: Icon = Icon {
    name: "attune-map",
    view: 24.0,
    body: r#"<path d="M9 4.5 3.75 6.5v13l5.25-2 6 2 5.25-2v-13l-5.25 2-6-2zM9 4.5v13M15 6.5v13" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// The side panel's Loops tab: two arrows going round.
pub static LOOPS: Icon = Icon {
    name: "attune-loops",
    view: 24.0,
    body: r#"<path d="M19 12a7 7 0 0 1-12.2 4.7M5 12a7 7 0 0 1 12.2-4.7" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/><path d="M17.5 3.8v3.7h-3.7M6.5 20.2v-3.7h3.7" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Work under way: a ring three quarters drawn.
pub static ACTIVITY: Icon = Icon {
    name: "attune-activity",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="8" fill="none" stroke="currentColor" stroke-opacity="0.3" stroke-width="2"/><path d="M12 4a8 8 0 1 1-8 8" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/>"#,
};

/// From Calendar: a page of a calendar, its rings on top.
pub static CALENDAR: Icon = Icon {
    name: "attune-calendar",
    view: 24.0,
    body: r#"<rect x="4" y="5.5" width="16" height="14.5" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.75"/><path d="M4 10h16M8.5 3.5v4M15.5 3.5v4" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/>"#,
};

/// General settings: three horizontal sliders, rounded Lucide grid.
pub static SLIDERS: Icon = Icon {
    name: "attune-sliders",
    view: 24.0,
    body: r#"<path d="M4 7h4M12 7h8M4 12h10M18 12h2M4 17h6M14 17h6" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/><circle cx="10" cy="7" r="2" fill="none" stroke="currentColor" stroke-width="1.75"/><circle cx="16" cy="12" r="2" fill="none" stroke="currentColor" stroke-width="1.75"/><circle cx="12" cy="17" r="2" fill="none" stroke="currentColor" stroke-width="1.75"/>"#,
};

/// Vocabulary / Terms: a small book with a bookmark line.
pub static BOOK: Icon = Icon {
    name: "attune-book",
    view: 24.0,
    body: r#"<path d="M5 5.5A2.5 2.5 0 0 1 7.5 3H19v16.5H7.5A2.5 2.5 0 0 0 5 22V5.5z" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/><path d="M5 19.5A2.5 2.5 0 0 1 7.5 17H19M9 8h6M9 11.5h4" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/>"#,
};

/// Alerts / Notifications: a rounded bell.
pub static BELL: Icon = Icon {
    name: "attune-bell",
    view: 24.0,
    body: r#"<path d="M6 9.5a6 6 0 0 1 12 0c0 5 2 6.5 2 6.5H4s2-1.5 2-6.5z" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/><path d="M10.3 20a2 2 0 0 0 3.4 0" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/>"#,
};

/// Live background alerts: a ringing bell with subtle sound arcs.
pub static BELL_RING: Icon = Icon {
    name: "attune-bell-ring",
    view: 24.0,
    body: r#"<path d="M6.5 10a5.5 5.5 0 0 1 11 0c0 4.5 1.8 6 1.8 6H4.7s1.8-1.5 1.8-6z" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/><path d="M10.3 20a2 2 0 0 0 3.4 0M4 5.5a9.5 9.5 0 0 1 2.2-2.2M20 5.5a9.5 9.5 0 0 0-2.2-2.2" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/>"#,
};

/// Models: a rounded processor chip.
pub static CPU: Icon = Icon {
    name: "attune-cpu",
    view: 24.0,
    body: r#"<rect x="6" y="6" width="12" height="12" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.75"/><rect x="9.5" y="9.5" width="5" height="5" rx="1" fill="none" stroke="currentColor" stroke-width="1.75"/><path d="M9 3v3M15 3v3M9 18v3M15 18v3M3 9h3M3 15h3M18 9h3M18 15h3" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/>"#,
};

/// Call detection: a rounded handset.
pub static PHONE: Icon = Icon {
    name: "attune-phone",
    view: 24.0,
    body: r#"<path d="M6.5 4.5h3l1.5 4-2 1.5a11 11 0 0 0 5 5l1.5-2 4 1.5v3a2 2 0 0 1-2 2A15.5 15.5 0 0 1 4.5 6.5a2 2 0 0 1 2-2z" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Launch at login: a power ring and vertical stem.
pub static POWER: Icon = Icon {
    name: "attune-power",
    view: 24.0,
    body: r#"<path d="M12 3.5v8M7.2 6.4a7.5 7.5 0 1 0 9.6 0" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/>"#,
};

/// Transcript cleanup / AI summary: a four-point sparkle with a smaller twin.
pub static SPARKLES: Icon = Icon {
    name: "attune-sparkles",
    view: 24.0,
    body: r#"<path d="M10.5 4 12 8.5 16.5 10 12 11.5 10.5 16 9 11.5 4.5 10 9 8.5z" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/><path d="M17.5 14.5 18.4 17 21 17.9 18.4 18.8 17.5 21.3 16.6 18.8 14 17.9 16.6 17z" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Recall from past meetings: a counter-clockwise history clock.
pub static HISTORY: Icon = Icon {
    name: "attune-history",
    view: 24.0,
    body: r#"<path d="M4.5 12a7.5 7.5 0 1 0 2.2-5.3L4.5 9" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/><path d="M4.5 4.5V9H9M12 8v4l2.8 1.8" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Participant sentiment: a calm pulse wave.
pub static PULSE: Icon = Icon {
    name: "attune-pulse",
    view: 24.0,
    body: r#"<path d="M3.5 12h4l2.2-6 4.6 12 2.2-6h4" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Talk-balance nudge: a balanced scale.
pub static SCALE: Icon = Icon {
    name: "attune-scale",
    view: 24.0,
    body: r#"<path d="M12 4v16M8 20h8M5 8h14" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/><path d="M6.5 8 4 14h5L6.5 8zM17.5 8 15 14h5l-2.5-6z" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Automatic speaker naming: a person with a check mark.
pub static USER_CHECK: Icon = Icon {
    name: "attune-user-check",
    view: 24.0,
    body: r#"<circle cx="9.5" cy="8" r="3.8" fill="none" stroke="currentColor" stroke-width="1.75"/><path d="M3.5 20a6.5 6.5 0 0 1 12 0M15.5 12.5l2 2 3.5-4" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Speakers: two silhouettes.
pub static USERS: Icon = Icon {
    name: "attune-users",
    view: 24.0,
    body: r#"<circle cx="9.5" cy="8.5" r="3.5" fill="none" stroke="currentColor" stroke-width="1.75"/><path d="M3.5 19.5a6 6 0 0 1 12 0" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/><path d="M16 5.5a3 3 0 0 1 0 6M20.5 19.5a5 5 0 0 0-3.2-4.7" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/>"#,
};

/// Speech model: five vertical audio bars.
pub static WAVEFORM: Icon = Icon {
    name: "attune-waveform",
    view: 24.0,
    body: r#"<path d="M4.5 10v4M8.25 7v10M12 4.5v15M15.75 8v8M19.5 10v4" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round"/>"#,
};

/// Fast live model: a rounded lightning bolt.
pub static BOLT: Icon = Icon {
    name: "attune-bolt",
    view: 24.0,
    body: r#"<path d="M13 3.5 5.5 13h6l-1 7.5L18.5 11h-6z" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Attune's A mark, for the Settings about footer.
pub static ATTUNE_MARK: Icon = Icon {
    name: "attune-mark",
    view: 24.0,
    body: r#"<path d="M12 4.5 5 19.5M12 4.5l7 15M8.2 14.5h7.6" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Biometrics / heart rate: a heart with a subtle pulse line.
pub static HEART: Icon = Icon {
    name: "attune-heart",
    view: 24.0,
    body: r#"<path d="M19.5 13.5 12 20.5l-7.5-7a5.1 5.1 0 0 1 7.5-6.9 5.1 5.1 0 0 1 7.5 6.9z" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Actions list: two check marks with lines beside them (Lucide `list-checks`).
pub static LIST_CHECKS: Icon = Icon {
    name: "attune-list-checks",
    view: 24.0,
    body: r#"<path d="M3.5 7.5 5.5 9.5 9 6M3.5 16.5 5.5 18.5 9 15M12.5 7.5h8M12.5 12h8M12.5 16.5h8" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Link an extracted outcome to an existing tracked action (Lucide `link-2`).
pub static LINK: Icon = Icon {
    name: "attune-link",
    view: 24.0,
    body: r#"<path d="M9 17H7A5 5 0 0 1 7 7h2M15 7h2a5 5 0 1 1 0 10h-2M8 12h8" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
