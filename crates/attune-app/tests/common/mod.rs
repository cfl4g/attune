//! Helpers the app's integration tests share: a screen in a headless
//! runtime, and readings of its element tree.

#![allow(dead_code, reason = "each test file uses some of these")]

use attune_app::offscreen;
use attune_app::scenes::{self, SCENES};
use attune_app::screen::{SIZE, Ui, on_key, poll};
use rune::ElementInfo;
use rune::Runtime;

/// One frame at 120 Hz.
pub const FRAME: f64 = 1.0 / 120.0;

/// The screen in scene `name`, dark, settled, with the window's `poll`.
pub fn scene(name: &str) -> Runtime<Ui> {
    scene_in(name, true)
}

/// The screen in scene `name`, light or dark, settled, with the window's
/// `poll`: what its first frames do (a scene that opens scrolled scrolls)
/// has landed.
pub fn scene_in(name: &str, dark: bool) -> Runtime<Ui> {
    scene_sized(name, SIZE, dark)
}

/// The screen in scene `name` in a window of `size`, settled.
pub fn scene_sized(name: &str, size: (f32, f32), dark: bool) -> Runtime<Ui> {
    let mut ui = scenes::initial();
    let (_, apply) = SCENES
        .iter()
        .find(|(scene, _)| *scene == name)
        .unwrap_or_else(|| panic!("no scene {name}"));
    apply(&mut ui);
    let mut rt = with_poll(offscreen::runtime_in(ui, size, dark));
    // Frames, not `settle_all`: settling everything returns a following
    // list to its end even after a scene scrolled it up.
    settle(&mut rt);
    rt
}

pub fn with_poll(mut rt: Runtime<Ui>) -> Runtime<Ui> {
    rt.poll = Some(poll);
    rt.on_key = Some(on_key);
    rt.frame(0.0);
    rt
}

/// Every element with this key.
pub fn keyed<'a>(elements: &'a [ElementInfo], key: &str) -> Vec<&'a ElementInfo> {
    elements
        .iter()
        .filter(|e| e.key.as_deref() == Some(key))
        .collect()
}

/// The text of the one element with this key. One leaving (a name
/// cross-fading into a new one) is gone, as Rune's own lookups by key
/// count it.
pub fn text_of(rt: &Runtime<Ui>, key: &str) -> Option<String> {
    let elements = rt.elements();
    let mut found = keyed(&elements, key);
    found.retain(|e| !e.exiting);
    assert!(found.len() <= 1, "{} elements keyed {key}", found.len());
    found.first().and_then(|e| e.text.clone())
}

/// Every text on screen.
pub fn texts(rt: &Runtime<Ui>) -> Vec<String> {
    rt.elements().into_iter().filter_map(|e| e.text).collect()
}

/// Keys of the transcript rows that are built, top to bottom.
pub fn row_keys(rt: &Runtime<Ui>) -> Vec<String> {
    let mut rows: Vec<(f32, String)> = rt
        .elements()
        .into_iter()
        .filter_map(|e| {
            let key = e.key?;
            key.starts_with("passage-").then_some((e.rect[1], key))
        })
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter().map(|(_, key)| key).collect()
}

/// Keys of the rows at least partly inside the transcript's viewport.
pub fn visible_rows(rt: &Runtime<Ui>) -> Vec<String> {
    visible_rows_in(rt, attune_app::screen::keys::TRANSCRIPT)
}

/// Keys of the rows at least partly inside the viewport keyed `list`.
pub fn visible_rows_in(rt: &Runtime<Ui>, list: &str) -> Vec<String> {
    let elements = rt.elements();
    let viewport = keyed(&elements, list)[0].rect;
    let (top, bottom) = (viewport[1], viewport[1] + viewport[3]);
    let mut rows: Vec<(f32, String)> = elements
        .iter()
        .filter_map(|e| {
            let key = e.key.clone()?;
            let (y, h) = (e.rect[1], e.rect[3]);
            (key.starts_with("passage-") && y + h > top && y < bottom).then_some((y, key))
        })
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter().map(|(_, key)| key).collect()
}

/// Presses and releases the element with this key.
pub fn click(rt: &mut Runtime<Ui>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key} to click"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

/// Runs frames until motion lands.
pub fn settle(rt: &mut Runtime<Ui>) {
    for _ in 0..60 {
        rt.frame(FRAME);
    }
}

/// Presses and releases the element with this key, without settling.
pub fn click_once(rt: &mut Runtime<Ui>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing keyed {key} to click"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
}
