//! The sidebar: New meeting, Search, Projects and Recents: 28 pt rows
//! 4 pt apart on the window's deep background, the selected row filled
//! with `layer_02`, a press selecting on the pointer's down.
//!
//! Projects are Attune's and the Swift Attune's: a row per project,
//! which a press opens to list its meetings (closed at first, so a long
//! project does not push Recents away). New project (the section's +)
//! names one in a field over the list. A
//! project's menu (the secondary press) starts a meeting in it, edits or
//! deletes it; a meeting's renames it in its row, moves it to another
//! project (or a new one), as its page's project menu does, or to the Trash
//! ([`super::project`]). Every meeting is also in Recents.
//!
//! Projects and Recents are one lazy list, so a library of years of
//! meetings builds only the rows in view. The rows are worked out when the
//! library publishes, the day changes or a project opens, never while the
//! view runs.

use std::borrow::Cow;

use std::collections::HashSet;

use attune_core::library::{LibrarySnapshot, MeetingSummary};
use attune_core::session::Phase;
use attune_core::transcript::MeetingId;
use rune::{El, GrowthSpec, Icon, Key, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, TextInput};
use rune_theme_opencode::icons;
use uuid::Uuid;

use super::dates::{self, Calendar};
use super::{Page, Ui, keys};
use crate::style::{Paint, Pressable, metrics, motion};

/// One row of the list under Search.
#[derive(Clone, Debug, PartialEq)]
pub enum Recent {
    /// A section: Pinned, Projects, Recents.
    Section(&'static str),
    /// A project, how many meetings it has, and whether it lists them.
    Project {
        id: Uuid,
        name: String,
        meetings: usize,
        open: bool,
    },
    /// A collapsible date header: Today, Yesterday, Previous 7 Days,
    /// Previous 30 Days, or a past month.
    Group {
        label: String,
        count: usize,
        open: bool,
    },
    /// A collapsible footer for archived meetings (shown only when non-empty).
    ArchivedHeader { count: usize, open: bool },
    /// A meeting: its title and the local time it began; `in_project`
    /// under its open project.
    Meeting {
        id: MeetingId,
        title: String,
        time: String,
        in_project: bool,
    },
}

/// Date groups open by default in Recents (the last 7 days). Older groups
/// (`Previous 30 Days` and past months) start collapsed to keep the sidebar
/// focused.
pub(super) fn is_recent_group(label: &str) -> bool {
    matches!(label, "Today" | "Yesterday" | "Previous 7 Days")
}

/// The rows for `catalog`: Pinned (when non-empty), Projects, Recents (with
/// collapsible older date groups and filed meetings older than 7 days living
/// in their Project), and Archived (when non-empty).
pub(super) fn recents(
    catalog: &LibrarySnapshot,
    calendar: &Calendar,
    today: i64,
    open_projects: &HashSet<Uuid>,
    toggled_groups: &HashSet<String>,
    archived_open: bool,
) -> Vec<Recent> {
    let mut rows = Vec::new();
    let meeting = |meeting: &MeetingSummary, in_project| Recent::Meeting {
        id: meeting.id,
        title: meeting.display_title().to_string(),
        time: dates::time_of_day(calendar.local(meeting.created_at)),
        in_project,
    };

    // 1. Pinned (only when at least one non-archived meeting is pinned).
    let pinned: Vec<&MeetingSummary> = catalog
        .meetings
        .iter()
        .filter(|m| m.pinned && !m.archived)
        .collect();
    if !pinned.is_empty() {
        rows.push(Recent::Section("Pinned"));
        rows.extend(pinned.into_iter().map(|m| meeting(m, false)));
    }

    // 2. Projects (always there, with New project; excludes archived).
    rows.push(Recent::Section("Projects"));
    for project in catalog.projects.iter() {
        let members: Vec<&MeetingSummary> = catalog
            .meetings
            .iter()
            .filter(|m| !m.archived && m.project == Some(project.id))
            .collect();
        let is_open = open_projects.contains(&project.id);
        rows.push(Recent::Project {
            id: project.id,
            name: project.name.clone(),
            meetings: members.len(),
            open: is_open,
        });
        if is_open {
            rows.extend(members.into_iter().map(|m| meeting(m, true)));
        }
    }

    // 3. Recents: non-archived, non-pinned; meetings filed in a project stay
    // in Recents for the first 7 days and then live in their Project.
    rows.push(Recent::Section("Recents"));
    let mut groups: Vec<(String, Vec<&MeetingSummary>)> = Vec::new();
    for summary in catalog.meetings.iter() {
        if summary.archived || summary.pinned {
            continue;
        }
        let group = dates::group(calendar.local(summary.created_at), today);
        if summary.project.is_some() && !is_recent_group(&group) {
            continue;
        }
        if let Some((_, items)) = groups.last_mut().filter(|(label, _)| label == &group) {
            items.push(summary);
        } else {
            groups.push((group, vec![summary]));
        }
    }
    for (label, items) in groups {
        let open = is_recent_group(&label) ^ toggled_groups.contains(&label);
        rows.push(Recent::Group {
            label,
            count: items.len(),
            open,
        });
        if open {
            rows.extend(items.into_iter().map(|m| meeting(m, false)));
        }
    }

    // 4. Archived (collapsed by default; shown only when non-empty).
    let archived: Vec<&MeetingSummary> = catalog.meetings.iter().filter(|m| m.archived).collect();
    if !archived.is_empty() {
        rows.push(Recent::ArchivedHeader {
            count: archived.len(),
            open: archived_open,
        });
        if archived_open {
            rows.extend(archived.into_iter().map(|m| meeting(m, false)));
        }
    }

    rows
}

pub(super) fn sidebar(ui: &Ui, p: Paint) -> El {
    let (live_title, live_icon, dot) = live_row(ui, p);
    let marks = ui.marks.get();
    let open_actions = ui.open_actions_count();
    let nav = col()
        .key("nav")
        .role("list")
        .focus_group()
        .children(marks.nav.map(|at| selection(p, "nav-selection", at)))
        .child(nav_row(
            p,
            keys::NEW_MEETING,
            live_title,
            live_icon,
            dot.map(NavBadge::Dot),
            ui.page == Page::Live,
            Ui::new_meeting,
        ))
        .child(nav_row(
            p,
            keys::ACTIONS,
            "Actions",
            &crate::icons::LIST_CHECKS,
            (open_actions > 0).then_some(NavBadge::Count(open_actions)),
            ui.page == Page::Actions,
            Ui::show_actions,
        ))
        .child(nav_row(
            p,
            keys::SEARCH,
            "Search",
            &icons::MAGNIFYING_GLASS,
            None,
            ui.page == Page::Search,
            Ui::show_search,
        ));
    let resize_handle = el()
        .key("sidebar-resize-handle")
        .absolute(ui.sidebar_w - 3.0, 0.0)
        .w(6.0)
        .h_full()
        .cursor(rune::Cursor::ResizeColumn)
        .hover(p.k.c.border_weak)
        .on_drag(
            |ui: &mut Ui, drag: &mut rune::Drag, _tx: &mut Tx| match drag.phase {
                rune::Phase::Down => {
                    if drag.clicks >= 2 {
                        ui.set_sidebar_w(metrics::SIDEBAR_W);
                        ui.save_sidebar_w();
                        drag.data = ui.sidebar_w;
                    } else {
                        drag.data = ui.sidebar_w;
                    }
                }
                rune::Phase::Move => {
                    ui.set_sidebar_w(drag.data + drag.dx);
                }
                rune::Phase::Up => {
                    if drag.cancelled() {
                        ui.set_sidebar_w(drag.data);
                    } else {
                        ui.save_sidebar_w();
                    }
                }
            },
        );
    col()
        .key(keys::SIDEBAR)
        .role("navigation")
        .w(ui.sidebar_w)
        .h_full()
        .pt(12.0 - metrics::NAV_ROW_GAP / 2.0)
        .pl(10.0)
        .pr(6.0)
        .child(nav)
        .children(ui.new_project.as_ref().map(|name| new_project(name, p)))
        .child(recents_list(ui, p))
        .child(resize_handle)
}

/// New project's name: Return makes it, Escape (or an empty name) does not.
fn new_project(name: &rune::TextEdit, p: Paint) -> El {
    TextInput::new(name)
        .label("New project name")
        .placeholder("Project name")
        .leading_icon(&icons::FOLDER)
        .width(None)
        .on_edit(|ui: &mut Ui| ui.new_project.get_or_insert_with(rune::TextEdit::default))
        .on_key(|ui: &mut Ui, event, _| match event.key {
            Key::Enter => {
                ui.create_project();
                true
            }
            Key::Escape => {
                ui.cancel_new_project();
                true
            }
            _ => false,
        })
        .build(p.k)
        .key(keys::NEW_PROJECT_FIELD)
        .mt(8.0)
}

/// New meeting, or the meeting under way while the session records one,
/// with the live screen's red or orange dot.
fn live_row(ui: &Ui, p: Paint) -> (&'static str, &'static Icon, Option<rune::Color>) {
    match ui.snapshot.phase {
        Phase::Preparing => ("Preparing", &icons::EDIT, Some(p.recording())),
        Phase::Recording => ("Recording", &icons::EDIT, Some(p.recording())),
        Phase::Paused => ("Paused", &icons::EDIT, Some(p.paused())),
        Phase::Stopping | Phase::Finalizing => ("Saving", &icons::EDIT, None),
        Phase::Idle | Phase::Saved | Phase::Failed(_) => ("New meeting", &icons::EDIT, None),
    }
}

fn recents_list(ui: &Ui, p: Paint) -> El {
    let content: El = if ui.catalog.meetings.is_empty() {
        let words = if ui.catalog.loaded {
            "Meetings you record appear here."
        } else {
            "Loading…"
        };
        text(words)
            .key("recents-empty")
            .font(p.k.ty.small)
            .color(p.faint())
            .wrap()
            .px(6.0)
            .py(6.0)
    } else {
        let selected = match ui.page {
            Page::Meeting(id) => Some(id),
            Page::Live | Page::Search | Page::Actions => None,
        };
        col()
            .key("recent-rows")
            .w_full()
            .role("list")
            .growth(GrowthSpec::default())
            .virtual_rows(
                ui.recents.len(),
                metrics::NAV_ROW_H + metrics::NAV_ROW_GAP,
                recent_key,
                recent_row,
            )
            // Rows change only when the library publishes, the day turns or
            // another meeting is selected.
            .virtual_rows_version((
                ui.catalog.revision,
                ui.recents_day,
                selected,
                ui.recents_version,
            ))
    };
    // A row's place is its slot, half a gap above and below its fill.
    let fill = |at: [f32; 4]| {
        [
            at[0],
            at[1] + metrics::NAV_ROW_GAP / 2.0,
            at[2],
            at[3] - metrics::NAV_ROW_GAP,
        ]
    };
    let marks = ui.marks.get();
    col()
        .key(keys::RECENTS)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .pb(8.0)
        .children(
            marks
                .recent
                .map(|at| selection(p, "recent-selection", fill(at))),
        )
        .children(
            marks
                .in_project
                .map(|at| selection(p, "in-project-selection", fill(at))),
        )
        .child(content)
}

/// The selected row's fill, under the row at `at` in its list: one element
/// that springs from row to row as the selection moves.
fn selection(p: Paint, key: &str, at: [f32; 4]) -> El {
    p.pill_depth(
        el().key(key)
            .absolute(at[0], at[1])
            .size(at[2], at[3])
            .radius(p.k.radius.md)
            .fill(p.card_fill())
            .border(p.hair, p.k.c.border_weak)
            .motion(motion::GLIDE)
            .transition(p.swap_transition())
            .a11y_hidden(),
    )
}

fn recent_key(ui: &Ui, index: usize) -> Cow<'_, str> {
    match &ui.recents[index] {
        Recent::Section(title) => format!("section-{}", title.to_lowercase()).into(),
        Recent::Project { id, .. } => format!("project-{id}").into(),
        Recent::Group { label, .. } => format!("group-{label}").into(),
        Recent::ArchivedHeader { .. } => "section-archived".into(),
        Recent::Meeting {
            id,
            in_project: false,
            ..
        } => format!("recent-{}", id.0).into(),
        Recent::Meeting { id, .. } => format!("in-project-{}", id.0).into(),
    }
}

fn recent_row(ui: &Ui, index: usize) -> El {
    let p = ui.paint();
    match &ui.recents[index] {
        // A section's header over the day groups, above Today.
        Recent::Section(title) => {
            let heading = text(*title)
                .role("heading")
                .level(2)
                .font(p.k.ty.ui_medium)
                .color(p.muted())
                .grow(1.0);
            let mut section = row()
                .w_full()
                .pl(6.0)
                .pt(if index == 0 { 14.0 } else { 18.0 })
                .center_y()
                .child(heading);
            if *title == "Projects" {
                section = section.child(
                    IconButton::new(&icons::PLUS)
                        .variant(IconButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .label("New project")
                        .help("New project")
                        .on_press(|ui: &mut Ui| ui.start_new_project())
                        .build(p.k)
                        .pressable()
                        .key(keys::NEW_PROJECT),
                );
            }
            section
        }
        Recent::Project {
            id,
            name,
            meetings,
            open,
        } => {
            let id = *id;
            let c = &p.k.c;
            let item = row()
                .role("button")
                .label(name.clone())
                .a11y_value(if *open { "Open" } else { "Closed" })
                .h(metrics::NAV_ROW_H)
                .px(6.0)
                .gap(8.0)
                .center_y()
                .radius(p.k.radius.sm)
                .hover(c.hover)
                .press(c.pressed)
                .focusable(true)
                .child(
                    icon(
                        if *open {
                            &icons::CHEVRON_DOWN
                        } else {
                            &icons::CHEVRON_RIGHT
                        },
                        14.0,
                    )
                    .color(c.icon_muted)
                    .a11y_hidden(),
                )
                .child(icon(&icons::FOLDER, 16.0).color(c.icon_muted).a11y_hidden())
                .child(
                    text(name.clone())
                        .key(format!("project-name-{id}"))
                        .font(p.k.ty.ui)
                        .color(c.text_muted)
                        .grow(1.0)
                        .shrink()
                        .truncate()
                        .a11y_hidden(),
                )
                .child(
                    text(meetings.to_string())
                        .key(format!("project-count-{id}"))
                        .font(p.tabular(p.k.ty.small))
                        .color(p.faint())
                        .a11y_hidden(),
                );
            col()
                .py(metrics::NAV_ROW_GAP / 2.0)
                .role("none")
                // A toggle: on the press only, never on the pointer's down
                // too; its menu on the secondary press.
                .child(
                    item.on_press(move |ui: &mut Ui| ui.toggle_project(id))
                        .pressable()
                        .on_secondary_press(move |ui: &mut Ui, press, tx| {
                            ui.project_menu(id, press, tx)
                        }),
                )
        }
        Recent::Group { label, count, open } => {
            let label_for_press = label.clone();
            let c = &p.k.c;
            let top = if matches!(
                ui.recents.get(index.wrapping_sub(1)),
                Some(Recent::Section(_))
            ) {
                4.0
            } else {
                10.0
            };
            let item = row()
                .role("button")
                .label(label.clone())
                .a11y_value(if *open { "Open" } else { "Closed" })
                .h(24.0)
                .px(6.0)
                .gap(4.0)
                .center_y()
                .radius(p.k.radius.sm)
                .hover(c.hover)
                .press(c.pressed)
                .focusable(true)
                .child(
                    icon(
                        if *open {
                            &icons::CHEVRON_DOWN
                        } else {
                            &icons::CHEVRON_RIGHT
                        },
                        12.0,
                    )
                    .color(p.faint())
                    .a11y_hidden(),
                )
                .child(
                    text(label.clone())
                        .font(p.k.ty.small_medium)
                        .color(p.faint())
                        .grow(1.0)
                        .shrink()
                        .truncate()
                        .a11y_hidden(),
                )
                .child(
                    text(count.to_string())
                        .font(p.tabular(p.k.ty.small))
                        .color(p.faint())
                        .a11y_hidden(),
                )
                .on_press(move |ui: &mut Ui| ui.toggle_group(label_for_press.clone()))
                .pressable();
            col().pt(top).pb(2.0).role("none").child(item)
        }
        Recent::ArchivedHeader { count, open } => {
            let c = &p.k.c;
            let item = row()
                .role("button")
                .label("Archived")
                .a11y_value(if *open { "Open" } else { "Closed" })
                .h(metrics::NAV_ROW_H)
                .px(6.0)
                .gap(6.0)
                .center_y()
                .radius(p.k.radius.sm)
                .hover(c.hover)
                .press(c.pressed)
                .focusable(true)
                .child(
                    icon(
                        if *open {
                            &icons::CHEVRON_DOWN
                        } else {
                            &icons::CHEVRON_RIGHT
                        },
                        14.0,
                    )
                    .color(c.icon_muted)
                    .a11y_hidden(),
                )
                .child(
                    text("Archived")
                        .font(p.k.ty.ui_medium)
                        .color(p.muted())
                        .grow(1.0)
                        .shrink()
                        .truncate()
                        .a11y_hidden(),
                )
                .child(
                    text(count.to_string())
                        .font(p.tabular(p.k.ty.small))
                        .color(p.faint())
                        .a11y_hidden(),
                )
                .on_press(|ui: &mut Ui| ui.toggle_archived())
                .pressable();
            col().pt(14.0).pb(2.0).role("none").child(item)
        }
        Recent::Meeting {
            id,
            title,
            time,
            in_project,
        } => {
            let id = *id;
            let in_project = *in_project;
            let indent = if in_project { 28.0 } else { 6.0 };
            let on = ui.page == Page::Meeting(id);
            let c = &p.k.c;
            // The lazy list keys the row `recent-<id>`.
            let item = row()
                .role("listitem")
                .label(title.clone())
                .description(time.clone())
                .h(metrics::NAV_ROW_H)
                .pl(indent)
                .pr(6.0)
                .gap(8.0)
                .center_y()
                .radius(p.k.radius.sm)
                .hover(c.hover)
                .press(c.pressed)
                .focusable(true)
                .focus_selected(on)
                .child(if ui.retitling == Some((id, in_project)) {
                    title_field(ui, p)
                } else {
                    text(title.clone())
                        .key(format!("recent-title-{}", id.0))
                        .font(p.k.ty.ui)
                        .color(if on { c.text_base } else { c.text_muted })
                        .grow(1.0)
                        .shrink()
                        .truncate()
                        .a11y_hidden()
                })
                .child(
                    text(time.clone())
                        .key(format!("recent-time-{}", id.0))
                        .font(p.tabular(p.k.ty.small))
                        .color(p.faint())
                        .a11y_hidden(),
                );
            // Rows pad inside rather than spacing with gaps, as virtual
            // rows need: half the gap above and below each.
            col().py(metrics::NAV_ROW_GAP / 2.0).role("none").child(
                select_on_down(item, move |ui: &mut Ui| ui.open_meeting(id, None))
                    .on_secondary_press(move |ui: &mut Ui, press, tx| {
                        ui.meeting_menu(id, in_project, press, tx)
                    }),
            )
        }
    }
}

/// Rename: the meeting's title in a field in its row, every word selected.
/// Return saves it, Escape keeps the title it had.
fn title_field(ui: &Ui, p: Paint) -> El {
    TextInput::new(&ui.meeting_title)
        .label("Meeting title")
        .placeholder("Untitled meeting")
        .height(metrics::NAV_ROW_H - 4.0)
        .width(None)
        .on_edit(|ui: &mut Ui| &mut ui.meeting_title)
        .on_key(|ui: &mut Ui, event, _| match event.key {
            Key::Enter => {
                ui.finish_retitle();
                true
            }
            Key::Escape => {
                ui.cancel_retitle();
                true
            }
            _ => false,
        })
        .build(p.k)
        .key(keys::RENAME_MEETING)
        .grow(1.0)
        .shrink()
}

enum NavBadge {
    Dot(rune::Color),
    Count(usize),
}

/// A navigation row: an icon and its title, filled while its page shows.
fn nav_row(
    p: Paint,
    key: &str,
    title: &str,
    glyph: &'static Icon,
    badge: Option<NavBadge>,
    on: bool,
    select: fn(&mut Ui),
) -> El {
    let c = &p.k.c;
    let mut item = row()
        .key(key)
        .role("listitem")
        .label(title)
        .h(metrics::NAV_ROW_H)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(p.k.radius.sm)
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_selected(on)
        .child(
            icon(glyph, 16.0)
                .key(format!("{key}-icon"))
                .color(if on { c.icon_base } else { c.icon_muted })
                .a11y_hidden(),
        )
        .child(
            text(title)
                .key(format!("{key}-label"))
                .font(p.k.ty.ui)
                .color(if on { c.text_base } else { c.text_muted })
                .grow(1.0)
                .shrink()
                .truncate()
                .a11y_hidden(),
        );
    match badge {
        Some(NavBadge::Dot(dot)) => {
            item = item.child(
                el().key(format!("{key}-dot"))
                    .size(7.0, 7.0)
                    .radius(3.5)
                    .fill(dot)
                    .a11y_hidden(),
            );
        }
        Some(NavBadge::Count(count)) => {
            item = item.child(
                text(count.to_string())
                    .key(format!("{key}-count"))
                    .font(p.tabular(p.k.ty.small))
                    .color(p.faint())
                    .a11y_hidden(),
            );
        }
        None => {}
    }
    col()
        .py(metrics::NAV_ROW_GAP / 2.0)
        .role("none")
        .child(select_on_down(item, select))
}

/// Selects on the pointer's press, as a native sidebar does; the keyboard
/// (Space, Return) selects through the press. The change animates: the
/// selection glides to the row and the page cross-fades, starting on the
/// next frame.
fn select_on_down(item: El, select: impl Fn(&mut Ui) + 'static) -> El {
    let select = std::rc::Rc::new(select);
    let on_down = select.clone();
    item.on_drag(move |ui: &mut Ui, drag: &mut rune::Drag, tx: &mut Tx| {
        if drag.phase == rune::Phase::Down {
            // A drag's commits land at once unless asked otherwise.
            tx.animated();
            on_down(ui);
        }
    })
    .on_press(move |ui: &mut Ui| select(ui))
    .pressable()
}
