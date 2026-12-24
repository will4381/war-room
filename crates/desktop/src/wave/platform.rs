//! GPUI's own platform with one change: windows show their frames through [`super::draw`].
//!
//! `PlatformWindow::draw` is the only public place that sees a finished `Scene`. Everything else goes to the real
//! platform unchanged. That includes the methods with a default body: one that is missing here would do nothing,
//! without an error. So compare the lists with every new version of GPUI, as docs/wave.md says.

use std::{
    any::Any,
    ffi::{OsString, c_void},
    path::{Path, PathBuf},
    ptr::NonNull,
    rc::Rc,
    sync::Arc,
};

use futures_channel::oneshot;
use gpui::*;
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
};

/// The platform to start the app with.
pub fn platform(inner: Rc<dyn Platform>) -> Rc<dyn Platform> {
    Rc::new(Through { platform: inner })
}

struct Through {
    platform: Rc<dyn Platform>,
}

struct Framed {
    id: WindowId,
    window: Box<dyn PlatformWindow>,
}

macro_rules! forward {
    ($to:ident, &self: $(fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)*) => {
        $(fn $name(&self, $($arg: $ty),*) $(-> $ret)? {
            self.$to.$name($($arg),*)
        })*
    };
    ($to:ident, &mut self: $(fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)*) => {
        $(fn $name(&mut self, $($arg: $ty),*) $(-> $ret)? {
            self.$to.$name($($arg),*)
        })*
    };
}

impl Platform for Through {
    fn open_window(
        &self,
        handle: AnyWindowHandle,
        options: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        let window = self.platform.open_window(handle, options)?;
        Ok(Box::new(Framed {
            id: handle.window_id(),
            window,
        }))
    }

    forward! {
        platform, &self:
        fn platform_info() -> PlatformInfo;
        fn background_executor() -> BackgroundExecutor;
        fn foreground_executor() -> ForegroundExecutor;
        fn text_system() -> Arc<dyn PlatformTextSystem>;
        fn run(on_finish_launching: Box<dyn FnOnce()>);
        fn quit();
        fn set_initial_windowing(request: WindowingRequest);
        fn request_windowing(request: WindowingRequest) -> Task<Result<()>>;
        fn restart(binary_path: Option<PathBuf>, arguments: Vec<OsString>);
        fn activate(ignoring_other_apps: bool);
        fn set_activation_policy(policy: ActivationPolicy);
        fn hide();
        fn hide_other_apps();
        fn unhide_other_apps();
        fn displays() -> Vec<Rc<dyn PlatformDisplay>>;
        fn primary_display() -> Option<Rc<dyn PlatformDisplay>>;
        fn on_displays_changed(callback: Box<dyn FnMut()>);
        fn active_window() -> Option<AnyWindowHandle>;
        fn window_stack() -> Option<Vec<AnyWindowHandle>>;
        fn is_screen_capture_supported() -> bool;
        fn screen_capture_sources() -> oneshot::Receiver<Result<Vec<Rc<dyn ScreenCaptureSource>>>>;
        fn window_appearance() -> WindowAppearance;
        fn set_window_appearance(appearance: Option<WindowAppearance>);
        fn button_layout() -> Option<WindowButtonLayout>;
        fn text_scale_factor() -> f32;
        fn on_text_scale_factor_change(callback: Box<dyn FnMut()>);
        fn open_url(url: &str);
        fn on_open_urls(callback: Box<dyn FnMut(Vec<String>)>);
        fn register_url_scheme(url: &str) -> Task<Result<()>>;
        fn prompt_for_paths(options: PathPromptOptions) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>>;
        fn prompt_for_new_path(
            directory: &Path, suggested_name: Option<&str>
        ) -> oneshot::Receiver<Result<Option<PathBuf>>>;
        fn can_select_mixed_files_and_dirs() -> bool;
        fn reveal_path(path: &Path);
        fn open_with_system(path: &Path);
        fn on_quit(callback: Box<dyn FnMut() -> bool>);
        fn on_reopen(callback: Box<dyn FnMut()>);
        fn on_system_sleep(callback: Box<dyn FnMut()>);
        fn on_system_wake(callback: Box<dyn FnMut()>);
        fn on_app_lifecycle(callback: Box<dyn FnMut(AppLifecyclePhase)>);
        fn on_memory_warning(callback: Box<dyn FnMut()>);
        fn gestures() -> Option<Rc<dyn PlatformGestures>>;
        fn set_menus(menus: Vec<Menu>, keymap: &Keymap);
        fn get_menus() -> Option<Vec<OwnedMenu>>;
        fn set_dock_menu(menu: Vec<MenuItem>, keymap: &Keymap);
        fn perform_dock_menu_action(action: usize);
        fn add_recent_document(path: &Path);
        fn on_app_menu_action(callback: Box<dyn FnMut(&dyn Action)>);
        fn on_will_open_app_menu(callback: Box<dyn FnMut()>);
        fn on_validate_app_menu_command(callback: Box<dyn FnMut(&dyn Action) -> bool>);
        fn debug_state() -> serde_json::Value;
        fn thermal_state() -> ThermalState;
        fn on_thermal_state_change(callback: Box<dyn FnMut()>);
        fn prevent_idle_sleep(reason: &str) -> Task<Result<ActivityGuard>>;
        fn power_mode() -> PowerMode;
        fn on_power_mode_change(callback: Box<dyn FnMut()>);
        fn set_app_identity(identifier: &str, name: &str);
        fn show_system_notification(notification: SystemNotification);
        fn dismiss_system_notification(tag: &str) -> Task<()>;
        fn on_system_notification_response(callback: Box<dyn FnMut(SystemNotificationResponse)>);
        fn compositor_name() -> &'static str;
        fn graphical_environment() -> Option<GraphicalEnvironment>;
        fn app_path() -> Result<PathBuf>;
        fn path_for_auxiliary_executable(name: &str) -> Result<PathBuf>;
        fn set_cursor_style(style: CursorStyle);
        fn hide_cursor_until_mouse_moves();
        fn is_cursor_visible() -> bool;
        fn should_auto_hide_scrollbars() -> bool;
        fn read_from_clipboard() -> Option<ClipboardItem>;
        fn write_to_clipboard(item: ClipboardItem);
        fn read_from_clipboard_async() -> Task<Result<Option<ClipboardItem>, ClipboardReadError>>;
        fn read_from_find_pasteboard() -> Option<ClipboardItem>;
        fn write_to_find_pasteboard(item: ClipboardItem);
        fn write_credentials(url: &str, username: &str, password: &[u8]) -> Task<Result<()>>;
        fn write_credentials_if_not_exists(url: &str, username: &str, password: &[u8]) -> Task<Result<bool>>;
        fn read_credentials(url: &str) -> Task<Result<Option<(String, Vec<u8>)>>>;
        fn delete_credentials(url: &str) -> Task<Result<()>>;
        fn keyboard_layout() -> Box<dyn PlatformKeyboardLayout>;
        fn keyboard_mapper() -> Rc<dyn PlatformKeyboardMapper>;
        fn on_keyboard_layout_change(callback: Box<dyn FnMut()>);
    }
}

impl PlatformWindow for Framed {
    fn draw(&self, scene: &Scene) {
        super::draw(
            Some(self.id),
            scene,
            || self.window.sprite_atlas(),
            |scene| self.window.draw(scene),
        );
    }

    unsafe fn attach_native_view(
        &self,
        id: NativeViewId,
        view: NonNull<c_void>,
    ) -> Option<Box<dyn Any>> {
        // SAFETY: The caller keeps the promise that the real window asks for.
        unsafe { self.window.attach_native_view(id, view) }
    }

    forward! {
        window, &self:
        fn bounds() -> Bounds<Pixels>;
        fn is_maximized() -> bool;
        fn window_bounds() -> WindowBounds;
        fn content_size() -> Size<Pixels>;
        fn visual_viewport_bounds() -> Bounds<Pixels>;
        fn on_visual_viewport_changed(callback: Box<dyn FnMut()>);
        fn prepare_frame() -> bool;
        fn scale_factor() -> f32;
        fn appearance() -> WindowAppearance;
        fn display() -> Option<Rc<dyn PlatformDisplay>>;
        fn mouse_position() -> Point<Pixels>;
        fn modifiers() -> Modifiers;
        fn capslock() -> Capslock;
        fn prompt(
            level: PromptLevel, msg: &str, detail: Option<&str>, answers: &[PromptButton]
        ) -> Option<oneshot::Receiver<usize>>;
        fn activate();
        fn request_attention();
        fn is_active() -> bool;
        fn visibility() -> WindowVisibility;
        fn is_hovered() -> bool;
        fn background_appearance() -> WindowBackgroundAppearance;
        fn set_background_appearance(background_appearance: WindowBackgroundAppearance);
        fn minimize();
        fn zoom();
        fn toggle_fullscreen();
        fn is_fullscreen() -> bool;
        fn debug_state() -> serde_json::Value;
        fn frame_waker() -> Option<Rc<dyn Fn()>>;
        fn on_request_frame(callback: Box<dyn FnMut(RequestFrameOptions)>);
        fn on_input(callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>);
        fn on_active_status_change(callback: Box<dyn FnMut(bool)>);
        fn on_visibility_change(callback: Box<dyn FnMut(WindowVisibility)>);
        fn on_hover_status_change(callback: Box<dyn FnMut(bool)>);
        fn on_resize(callback: Box<dyn FnMut(Size<Pixels>, f32)>);
        fn on_moved(callback: Box<dyn FnMut()>);
        fn on_display_changed(callback: Box<dyn FnMut()>);
        fn on_should_close(callback: Box<dyn FnMut() -> bool>);
        fn on_hit_test_window_control(callback: Box<dyn FnMut() -> Option<WindowControlArea>>);
        fn on_close(callback: Box<dyn FnOnce()>);
        fn set_focused_native_view(id: Option<NativeViewId>);
        fn on_hit_test_native_view(callback: Box<dyn FnMut(Point<Pixels>) -> Option<NativeViewId>>);
        fn on_native_view_focused(callback: Box<dyn FnMut(NativeViewId)>);
        fn on_key_down_before_native_view(callback: Box<dyn FnMut(KeyDownEvent) -> bool>);
        fn on_appearance_changed(callback: Box<dyn FnMut()>);
        fn on_button_layout_changed(callback: Box<dyn FnMut()>);
        fn schedule_frame();
        fn sprite_atlas() -> Arc<dyn PlatformAtlas>;
        fn is_subpixel_rendering_supported() -> bool;
        fn get_title() -> String;
        fn tabbed_windows() -> Option<Vec<SystemWindowTab>>;
        fn tab_bar_visible() -> bool;
        fn set_document_path(path: Option<&Path>);
        fn can_preview_files() -> bool;
        fn preview_file(path: &Path, dismiss_keystrokes: Vec<KeybindingKeystroke>);
        fn toggle_simple_fullscreen();
        fn is_simple_fullscreen() -> bool;
        fn set_traffic_light_position(position: Point<Pixels>);
        fn set_native_titlebar_visibility(visible: bool);
        fn show_character_palette();
        fn titlebar_double_click(is_resizable: bool, is_minimizable: bool);
        fn on_move_tab_to_new_window(callback: Box<dyn FnMut()>);
        fn on_merge_all_windows(callback: Box<dyn FnMut()>);
        fn on_select_previous_tab(callback: Box<dyn FnMut()>);
        fn on_select_next_tab(callback: Box<dyn FnMut()>);
        fn on_toggle_tab_bar(callback: Box<dyn FnMut()>);
        fn merge_all_windows();
        fn move_tab_to_new_window();
        fn toggle_window_tab_overview();
        fn set_tabbing_identifier(identifier: Option<String>);
        fn native_window_state() -> Option<Vec<u8>>;
        fn restore_native_window_state(state: &[u8]);
        fn inner_window_bounds() -> WindowBounds;
        fn request_decorations(decorations: WindowDecorations);
        fn show_window_menu(position: Point<Pixels>);
        fn start_window_move();
        fn can_start_external_drag() -> bool;
        fn start_external_drag(payload: &ExternalDragPayload) -> bool;
        fn start_window_resize(edge: ResizeEdge);
        fn set_exclusive_zone(zone: Pixels);
        fn set_input_region(region: Option<&[Bounds<Pixels>]>);
        fn window_decorations() -> Decorations;
        fn window_controls() -> WindowControls;
        fn set_client_inset(inset: Pixels);
        fn set_client_corner_radii(radii: Corners<Pixels>);
        fn gpu_specs() -> Option<GpuSpecs>;
        fn update_ime_position(bounds: Bounds<Pixels>);
        fn insets() -> WindowInsets;
        fn on_insets_changed(callback: Box<dyn FnMut(WindowInsets)>);
        fn set_back_handler(callback: Box<dyn FnMut()>);
        fn set_back_enabled(enabled: bool);
        fn show_soft_keyboard();
        fn hide_soft_keyboard();
        fn text_input_state_changed(change: TextInputStateChange);
        fn play_system_bell();
        fn a11y_init(callbacks: A11yCallbacks);
        fn a11y_tree_update(tree_update: accesskit::TreeUpdate);
        fn a11y_update_window_bounds();
    }

    forward! {
        window, &mut self:
        fn resize(size: Size<Pixels>);
        fn set_input_handler(input_handler: PlatformInputHandler);
        fn take_input_handler() -> Option<PlatformInputHandler>;
        fn set_text_input_configuration(configuration: TextInputConfiguration);
        fn set_title(title: &str);
        fn set_edited(edited: bool);
        fn set_app_id(app_id: &str);
        fn map_window() -> Result<()>;
    }
}

impl HasWindowHandle for Framed {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        self.window.window_handle()
    }
}

impl HasDisplayHandle for Framed {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.window.display_handle()
    }
}
