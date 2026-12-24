use gpui::{App, Context, Global, Window};

/// Whether motion follows the OS or an in-app override.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MotionPreference {
    #[default]
    System,
    Reduced,
    Full,
}

impl Global for MotionPreference {}

/// Follows the OS setting. `war_ui::init` calls this.
pub fn init(cx: &mut App) {
    set_preference(MotionPreference::System, cx);
}

pub fn preference(cx: &App) -> MotionPreference {
    cx.try_global().copied().unwrap_or_default()
}

pub fn set_preference(preference: MotionPreference, cx: &mut App) {
    cx.set_global(preference);
    sync(cx);
}

/// Re-reads the OS setting whenever this window gains or loses focus, which covers a trip to System Settings.
/// Call once from the root view's constructor.
pub fn watch<T: 'static>(window: &mut Window, cx: &mut Context<T>) {
    cx.observe_window_activation(window, |_, _, cx| sync(cx))
        .detach();
}

fn sync(cx: &mut App) {
    // GPUI redraws only when the value changes.
    cx.set_reduce_motion(match preference(cx) {
        MotionPreference::System => system_reduces_motion(),
        MotionPreference::Reduced => true,
        MotionPreference::Full => false,
    });
}

/// The OS "Reduce motion" accessibility setting. Always `false` off macOS.
pub fn system_reduces_motion() -> bool {
    #[cfg(target_os = "macos")]
    return objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
    #[cfg(not(target_os = "macos"))]
    false
}
