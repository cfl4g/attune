//! Renders drawn the way the window draws them, for golden screenshots and
//! headless checks: sRGB blending into a non-sRGB target. Text uses Rune's
//! `FontSmoothing::On` with host `AppleFontSmoothing` preference ignored, which
//! is pure outline arithmetic with `coverage_exponent = 1.0` on every OS (unlike
//! `FontSmoothing::Off`, which applies `LINUX_GAMMA` on Linux and `1.0` on
//! macOS), so a golden made on a Mac matches a Linux render within the
//! comparison's tolerance.

use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use rune::text::{FontConfig, TextSystem};
use rune::{Cx, El, Env, FontSmoothing, Runtime};

use crate::screen::{self, Ui};

/// Device pixels per point in goldens: a Retina display.
pub const SCALE: f32 = 2.0;

/// The screen in a headless runtime, dark, at `size`, settled and drawn once.
pub fn runtime(ui: Ui, size: (f32, f32)) -> Runtime<Ui> {
    runtime_of(ui, screen::view, size, true)
}

/// The screen in a headless runtime in light or dark.
pub fn runtime_in(ui: Ui, size: (f32, f32), dark: bool) -> Runtime<Ui> {
    runtime_of(ui, screen::view, size, dark)
}

pub fn runtime_of<S: 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    size: (f32, f32),
    dark: bool,
) -> Runtime<S> {
    // The window's bundled faces (`spec()`), with OS system-font discovery
    // disabled so keyboard symbols (⇧, ⌘) resolve from the bundled Inter face
    // rather than diverging OS fallback fonts.
    let mut text = TextSystem::with_config(
        FontConfig::new()
            .fonts(rune_theme_opencode::FONTS)
            .families(
                rune_theme_opencode::FAMILIES.0,
                rune_theme_opencode::FAMILIES.1,
            )
            .system_fonts(false),
    );
    text.set_respect_user_font_smoothing(false);
    text.set_font_smoothing(FontSmoothing::On);
    let mut rt = Runtime::with_text(state, view, size, Env::new(dark, SCALE), text);
    rt.set_srgb_blend(true);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

/// One GPU device for every render in this process, used one render at a
/// time: parallel Vulkan devices crash Mesa. `None` without an adapter.
pub fn gpu() -> Option<std::sync::MutexGuard<'static, Gpu>> {
    static GPU: std::sync::OnceLock<Option<std::sync::Mutex<Gpu>>> = std::sync::OnceLock::new();
    GPU.get_or_init(|| {
        Gpu::try_new(Gpu::instance(), None)
            .ok()
            .map(std::sync::Mutex::new)
    })
    .as_ref()
    .map(|gpu| {
        gpu.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    })
}

/// `rt`'s current frame as RGBA pixels at [`SCALE`].
pub fn draw<S: 'static>(gpu: &Gpu, rt: &mut Runtime<S>, size: (f32, f32)) -> (u32, u32, Vec<u8>) {
    let (width, height) = ((size.0 * SCALE) as u32, (size.1 * SCALE) as u32);
    let format = OFFSCREEN_FORMAT.remove_srgb_suffix();
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.set_srgb_blend(true);
    let target = Offscreen::with_format(&gpu.device, width, height, format);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    renderer.set_fade_stops(rt.fade_stops());
    renderer.set_effect_backdrops(rt.effect_backdrops());
    renderer.set_spatial_nodes(rt.spatial_nodes());
    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &mut rt.text.atlas,
        &rt.instances,
        (width, height),
    );
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, rt.clear_color());
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    (width, height, target.read(&gpu.device))
}
