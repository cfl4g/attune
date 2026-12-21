//! Search across meetings: type, and every meeting where all the words
//! appear in one field (its title, speakers, a note, a section of its
//! current summary or a passage) lists its hits (the library's search). A
//! hit opens its meeting at the passage; a note's opens it at the note's
//! time with the Notes tab showing the note, and a summary's with the
//! Summary tab showing.
//!
//! The search runs when the typed words or the library change, never while
//! the view runs; the results are a lazy list.

use std::borrow::Cow;

use attune_agents::AskScope;
use attune_core::library::{Field, LibrarySnapshot};
use attune_core::transcript::{MeetingId, PassageId};
use rune::{El, GrowthSpec, ScrollSpec, TextEdit, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, TextInput};
use rune_theme_opencode::icons;

use super::dates::{self, Calendar};
use super::{Tab, Ui, keys};
use crate::style::{Paint, Pressable, metrics, row_time};

/// One row of the results.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// A meeting that matched: its title and when it was.
    Meeting {
        id: MeetingId,
        title: String,
        when: String,
    },
    /// Where in it: the passage (none for its title, speakers or summary),
    /// what the hit is ("Grace · 04:07", "Title", "Note · 04:07",
    /// "Summary · Overview") and the words around it; the side panel's tab
    /// it shows in, for a note or the summary.
    Hit {
        id: MeetingId,
        n: usize,
        at: Option<PassageId>,
        label: String,
        snippet: String,
        tab: Option<Tab>,
    },
}

#[derive(Default)]
pub(super) struct SearchPage {
    pub query: TextEdit,
    /// The words `rows` were found for, and the library revision searched.
    applied: String,
    searched: Option<u64>,
    rows: Vec<Found>,
}

impl SearchPage {
    /// Searches again when the typed words or the library changed. True
    /// when it did.
    pub(super) fn refresh(&mut self, catalog: &LibrarySnapshot, calendar: &Calendar) -> bool {
        if self.query.text == self.applied && self.searched == Some(catalog.revision) {
            return false;
        }
        self.applied = self.query.text.clone();
        self.searched = Some(catalog.revision);
        self.rows.clear();
        for result in catalog.search(&self.applied) {
            let Some(meeting) = catalog.meeting(result.meeting) else {
                continue;
            };
            let id = meeting.id;
            self.rows.push(Found::Meeting {
                id,
                title: meeting.display_title().to_string(),
                when: dates::long_date(calendar.local(meeting.created_at)),
            });
            for (n, hit) in result.hits.into_iter().enumerate() {
                let tab = match hit.field {
                    Field::Note { .. } => Some(Tab::Notes),
                    Field::Summary { .. } => Some(Tab::Summary),
                    _ => None,
                };
                let (at, label) = match hit.field {
                    Field::Title => (None, "Title".to_string()),
                    Field::Speakers => (None, "Speakers".to_string()),
                    Field::Passage { id, start, speaker } => (
                        Some(id),
                        format!("{speaker} · {}", row_time(start.as_secs_f64())),
                    ),
                    Field::Note { at, passage } => (
                        passage,
                        format!(
                            "Note · {}",
                            at.map_or_else(
                                || crate::notes::AFTER.to_string(),
                                |at| row_time(at.as_secs_f64())
                            )
                        ),
                    ),
                    Field::Summary { section } => (None, format!("Summary \u{b7} {section}")),
                };
                self.rows.push(Found::Hit {
                    id,
                    n,
                    at,
                    label,
                    snippet: hit.snippet,
                    tab,
                });
            }
        }
        true
    }
}

impl Ui {
    /// Opens a hit's meeting at `at`; a note's or a summary's with its
    /// tab showing.
    fn open_found(&mut self, id: MeetingId, at: Option<PassageId>, tab: Option<Tab>) {
        self.open_meeting(id, at);
        if let Some(tab) = tab {
            self.side_panel = true;
            self.pick_tab(tab);
        }
    }

    /// The search's results, top to bottom.
    pub fn found(&self) -> &[Found] {
        &self.search.rows
    }

    /// What is typed in the search field.
    pub fn search_query(&self) -> &TextEdit {
        &self.search.query
    }
}

pub(super) fn page(ui: &Ui, p: Paint) -> El {
    let field = TextInput::new(&ui.search.query)
        .label("Search meetings")
        .placeholder("Search titles, speakers, notes, summaries and transcripts")
        .leading_icon(&icons::MAGNIFYING_GLASS)
        .width(Some(480.0))
        .on_edit(|ui: &mut Ui| &mut ui.search.query)
        .build(p.k)
        .key(keys::SEARCH_FIELD);
    col()
        .key("search")
        .w_full()
        .h_full()
        .child(
            row()
                .key("search-header")
                .w_full()
                .h(metrics::PANE_HEADER_H)
                .px(metrics::GUTTER)
                .center_y()
                .child(
                    text("Search")
                        .key("search-title")
                        .role("heading")
                        .level(1)
                        .font(p.k.ty.body_medium)
                        .color(p.strong()),
                ),
        )
        .child(row().w_full().px(metrics::GUTTER).pb(14.0).child(field))
        .children(ui.labs.ask().then(|| ask_section(ui, p)))
        .child(el().h(p.hair).w_full().fill(p.k.c.border_weak))
        .child(results(ui, p))
}

fn ask_section(ui: &Ui, p: Paint) -> El {
    let scope = match &ui.ask_scope_project {
        Some(pid) => AskScope::Project(pid.clone()),
        None => AskScope::All,
    };
    let mut scopes = row().w_full().gap(6.0).flex_wrap().center_y();
    let all_active = ui.ask_scope_project.is_none();
    scopes = scopes.child(
        Button::new("All meetings")
            .variant(if all_active {
                ButtonVariant::Neutral
            } else {
                ButtonVariant::GhostMuted
            })
            .control_size(ControlSize::Small)
            .on_press(|ui: &mut Ui| {
                ui.ask_scope_project = None;
            })
            .build(p.k)
            .pressable()
            .key("ask-scope-all"),
    );
    for project in ui.catalog.projects.iter() {
        let pid = project.id.to_string();
        let active = ui.ask_scope_project.as_deref() == Some(pid.as_str());
        let pid_click = pid.clone();
        scopes = scopes.child(
            Button::new(project.name.clone())
                .variant(if active {
                    ButtonVariant::Neutral
                } else {
                    ButtonVariant::GhostMuted
                })
                .control_size(ControlSize::Small)
                .on_press(move |ui: &mut Ui| {
                    ui.ask_scope_project = Some(pid_click.clone());
                })
                .build(p.k)
                .pressable()
                .key(format!("ask-scope-project-{pid}")),
        );
    }

    let snap = ui.ask_snapshot();
    let has_turns = snap.scope.as_ref() == Some(&scope) && !snap.turns.is_empty();
    let mut section = col()
        .key("search-ask")
        .w_full()
        .px(metrics::GUTTER)
        .pb(12.0)
        .gap(8.0)
        .child(scopes)
        .child(super::panel::ask_field(ui, p, scope.clone()));
    if has_turns {
        section = section.child(
            col()
                .w_full()
                .max_h(260.0)
                .gap(8.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .children(super::panel::ask_tab(ui, p, scope)),
        );
    }
    section
}

fn results(ui: &Ui, p: Paint) -> El {
    let blank = ui.search.applied.trim().is_empty();
    if blank || ui.search.rows.is_empty() {
        let (title, detail) = if !ui.catalog.loaded {
            ("Loading meetings…", "")
        } else if blank {
            ("Search your meetings", "")
        } else {
            ("No meetings match", "Every word must appear in one place.")
        };
        return col()
            .key(keys::EMPTY)
            .w_full()
            .grow(1.0)
            .center()
            .gap(6.0)
            .pb(40.0)
            .child(
                text(title)
                    .key("empty-title")
                    .font(p.k.ty.body_medium)
                    .color(p.text()),
            )
            .children((!detail.is_empty()).then(|| {
                text(detail)
                    .key("empty-detail")
                    .font(p.k.ty.ui)
                    .color(p.muted())
            }));
    }
    let rows = col()
        .key("found")
        .w_full()
        .role("list")
        .growth(GrowthSpec::default())
        .virtual_rows(ui.search.rows.len(), 52.0, found_key, found_row)
        .virtual_rows_version((ui.search.searched, ui.search.applied.as_str()));
    col()
        .key(keys::RESULTS)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .pt(4.0)
        .pb(16.0)
        .child(rows)
}

fn found_key(ui: &Ui, index: usize) -> Cow<'_, str> {
    match &ui.search.rows[index] {
        Found::Meeting { id, .. } => format!("result-{}", id.0).into(),
        Found::Hit { id, n, .. } => format!("hit-{}-{n}", id.0).into(),
    }
}

fn found_row(ui: &Ui, index: usize) -> El {
    let p = ui.paint();
    let c = &p.k.c;
    let item = match &ui.search.rows[index] {
        Found::Meeting { id, title, when } => {
            let id = *id;
            row()
                .role("button")
                .label(title.clone())
                .description(when.clone())
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(12.0)
                .center_y()
                .radius(p.k.radius.md)
                .hover(c.hover)
                .press(c.pressed)
                .focusable(true)
                .focus_ring(2.0, -2.0, c.border_focus)
                .on_press(move |ui: &mut Ui| ui.open_meeting(id, None))
                .pressable()
                .child(
                    text(title.clone())
                        .key(format!("result-title-{}", id.0))
                        .font(p.k.ty.ui_medium)
                        .color(p.strong())
                        .shrink()
                        .truncate()
                        .a11y_hidden(),
                )
                .child(
                    text(when.clone())
                        .key(format!("result-when-{}", id.0))
                        .font(p.k.ty.small)
                        .color(p.faint())
                        .truncate()
                        .a11y_hidden(),
                )
                .mt(if index == 0 { 4.0 } else { 14.0 })
        }
        Found::Hit {
            id,
            at,
            label,
            snippet,
            tab,
            ..
        } => {
            let (id, at, tab) = (*id, *at, *tab);
            col()
                .role("button")
                .label(snippet.clone())
                .description(label.clone())
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(2.0)
                .radius(p.k.radius.md)
                .hover(c.hover)
                .press(c.pressed)
                .focusable(true)
                .focus_ring(2.0, -2.0, c.border_focus)
                .on_press(move |ui: &mut Ui| ui.open_found(id, at, tab))
                .pressable()
                .child(
                    text(label.clone())
                        .key(format!("hit-label-{}-{index}", id.0))
                        .font(p.k.ty.small_medium)
                        .color(p.muted())
                        .a11y_hidden(),
                )
                .child(
                    text(snippet.clone())
                        .key(format!("hit-snippet-{}-{index}", id.0))
                        .font(p.k.ty.ui)
                        .color(p.text())
                        .wrap()
                        .a11y_hidden(),
                )
        }
    };
    // The results' reading column, as wide as the transcript's at most.
    row()
        .w_full()
        .px(metrics::GUTTER - 8.0)
        .justify_center()
        .child(col().w_full().max_w(metrics::COLUMN_MAX).child(item))
}
