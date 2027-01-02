mod groups;

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};

use smithay::{
    desktop::{
        LayerSurface, PopupKind, PopupManager, Space, WindowSurfaceType, find_popup_root_surface, layer_map_for_output,
    },
    input::{
        Seat, SeatState,
        keyboard::{Keycode, XkbConfig},
        pointer::CursorImageStatus,
    },
    output::Output,
    reexports::{
        calloop::{Interest, LoopHandle, LoopSignal, Mode, PostAction, generic::Generic},
        wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState,
        wayland_server::{
            Display, DisplayHandle,
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::{IsAlive, Logical, Point, Rectangle},
    wayland::{
        compositor::{CompositorClientState, CompositorState, with_states},
        cursor_shape::CursorShapeManagerState,
        fractional_scale::{FractionalScaleHandler, FractionalScaleManagerState, with_fractional_scale},
        output::OutputManagerState,
        pointer_constraints::PointerConstraintsState,
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        security_context::SecurityContextState,
        selection::{
            data_device::DataDeviceState, ext_data_control::DataControlState as ExtDataControlState,
            primary_selection::PrimarySelectionState, wlr_data_control::DataControlState as WlrDataControlState,
        },
        shell::kde::decoration::KdeDecorationState,
        shell::wlr_layer::{Layer as WlrLayer, WlrLayerShellState},
        shell::xdg::{
            ToplevelState, XdgShellState, XdgToplevelSurfaceData, decoration::XdgDecorationState,
            dialog::XdgDialogState,
        },
        shm::ShmState,
        socket::ListeningSocketSource,
        xdg_activation::XdgActivationState,
    },
};

use crate::{backend::tty::TtyData, window::GlideWindow};

#[allow(clippy::struct_field_names)]
pub struct Protocols {
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_dialog_state: XdgDialogState,
    pub cursor_shape_state: CursorShapeManagerState,
    pub xdg_decoration_state: XdgDecorationState,
    pub kde_decoration_state: KdeDecorationState,
    pub layer_shell_state: WlrLayerShellState,
    pub fractional_scale_state: FractionalScaleManagerState,
    pub viewporter_state: smithay::wayland::viewporter::ViewporterState,
    pub shm_state: ShmState,
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<GlideState>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub wlr_data_control_state: WlrDataControlState,
    pub ext_data_control_state: ExtDataControlState,
    pub foreign_toplevel_list_state: smithay::wayland::foreign_toplevel_list::ForeignToplevelListState,
    pub idle_notifier_state: smithay::wayland::idle_notify::IdleNotifierState<GlideState>,
    pub idle_inhibit_state: smithay::wayland::idle_inhibit::IdleInhibitManagerState,
    pub wlr_output_manager_state: crate::handlers::wlr_output_management::WlrOutputManagerState,
    pub ext_workspace_state: crate::handlers::ext_workspace::ExtWorkspaceManagerState,
    pub xdg_activation_state: XdgActivationState,
    pub security_context_state: SecurityContextState,
    pub relative_pointer_manager_state: RelativePointerManagerState,
    pub presentation_state: PresentationState,
    pub pointer_constraints_state: PointerConstraintsState,
    pub session_lock_state: smithay::wayland::session_lock::SessionLockManagerState,
    pub text_input_state: smithay::wayland::text_input::TextInputManagerState,
    pub input_method_state: smithay::wayland::input_method::InputMethodManagerState,
    pub virtual_keyboard_state: smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState,
    pub keyboard_shortcuts_inhibit_state: smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
    pub pointer_gestures_state: smithay::wayland::pointer_gestures::PointerGesturesState,
    pub wlr_output_power_state: crate::handlers::wlr_output_power::WlrOutputPowerState,
    pub wlr_gamma_control_state: crate::handlers::wlr_gamma_control::WlrGammaControlState,
    pub xdg_foreign_state: smithay::wayland::xdg_foreign::XdgForeignState,
    pub system_bell_state: smithay::wayland::xdg_system_bell::XdgSystemBellState,
    pub toplevel_icon_manager: smithay::wayland::xdg_toplevel_icon::XdgToplevelIconManager,
    pub background_effect_state: smithay::wayland::background_effect::BackgroundEffectState,
    pub single_pixel_buffer_state: smithay::wayland::single_pixel_buffer::SinglePixelBufferState,
    pub content_type_state: smithay::wayland::content_type::ContentTypeState,
}

impl Protocols {
    fn new(
        dh: &DisplayHandle, loop_handle: &LoopHandle<'static, GlideState>, seat_state: SeatState<GlideState>,
        clock_id: u32, gate: &Arc<crate::privilege::Gate>,
    ) -> Self {
        use glide_config::permissions::Access;
        use smithay::wayland::{
            foreign_toplevel_list::ForeignToplevelListState, idle_inhibit::IdleInhibitManagerState,
            idle_notify::IdleNotifierState, input_method::InputMethodManagerState,
            keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
            pointer_gestures::PointerGesturesState, session_lock::SessionLockManagerState,
            text_input::TextInputManagerState, viewporter::ViewporterState,
            virtual_keyboard::VirtualKeyboardManagerState,
        };
        use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode as KdeMode;
        use crate::handlers::{
            ext_workspace::ExtWorkspaceManagerState, wlr_gamma_control::WlrGammaControlState,
            wlr_output_management::WlrOutputManagerState, wlr_output_power::WlrOutputPowerState,
        };

        let compositor_state = CompositorState::new::<GlideState>(dh);
        let xdg_shell_state = XdgShellState::new::<GlideState>(dh);
        let xdg_dialog_state = XdgDialogState::new::<GlideState>(dh);
        let cursor_shape_state = CursorShapeManagerState::new::<GlideState>(dh);
        let xdg_decoration_state = XdgDecorationState::new::<GlideState>(dh);
        let kde_decoration_state = KdeDecorationState::new::<GlideState>(dh, KdeMode::Server);
        let layer_shell_state = WlrLayerShellState::new_with_filter::<GlideState, _>(dh, client_is_unrestricted);
        let fractional_scale_state = FractionalScaleManagerState::new::<GlideState>(dh);
        let viewporter_state = ViewporterState::new::<GlideState>(dh);
        let shm_state = ShmState::new::<GlideState>(dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<GlideState>(dh);
        let data_device_state = DataDeviceState::new::<GlideState>(dh);
        let primary_selection_state = PrimarySelectionState::new::<GlideState>(dh);
        let unrestricted = client_is_unrestricted;
        let guard = |access: Access| {
            let gate = Arc::clone(gate);
            move |client: &smithay::reexports::wayland_server::Client| gate.permits(access, client)
        };
        Self {
            compositor_state,
            xdg_shell_state,
            xdg_dialog_state,
            cursor_shape_state,
            xdg_decoration_state,
            kde_decoration_state,
            layer_shell_state,
            fractional_scale_state,
            viewporter_state,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            wlr_data_control_state: WlrDataControlState::new::<GlideState, _>(
                dh,
                Some(&primary_selection_state),
                guard(Access::Clipboard),
            ),
            ext_data_control_state: ExtDataControlState::new::<GlideState, _>(
                dh,
                Some(&primary_selection_state),
                guard(Access::Clipboard),
            ),
            primary_selection_state,
            foreign_toplevel_list_state: ForeignToplevelListState::new_with_filter::<GlideState>(dh, unrestricted),
            idle_notifier_state: IdleNotifierState::new(dh, loop_handle.clone()),
            idle_inhibit_state: IdleInhibitManagerState::new::<GlideState>(dh),
            wlr_output_manager_state: WlrOutputManagerState::new::<GlideState>(dh),
            ext_workspace_state: ExtWorkspaceManagerState::new::<GlideState>(dh),
            xdg_activation_state: XdgActivationState::new::<GlideState>(dh),
            security_context_state: SecurityContextState::new::<GlideState, _>(dh, unrestricted),
            relative_pointer_manager_state: RelativePointerManagerState::new::<GlideState>(dh),
            presentation_state: PresentationState::new::<GlideState>(dh, clock_id),
            pointer_constraints_state: PointerConstraintsState::new::<GlideState>(dh),
            text_input_state: TextInputManagerState::new::<GlideState>(dh),
            input_method_state: InputMethodManagerState::new::<GlideState, _>(dh, guard(Access::Input)),
            virtual_keyboard_state: VirtualKeyboardManagerState::new::<GlideState, _>(dh, guard(Access::Input)),
            keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState::new::<GlideState>(dh),
            pointer_gestures_state: PointerGesturesState::new::<GlideState>(dh),
            wlr_output_power_state: WlrOutputPowerState::new::<GlideState>(dh),
            wlr_gamma_control_state: WlrGammaControlState::new::<GlideState>(dh),
            session_lock_state: SessionLockManagerState::new::<GlideState, _>(dh, unrestricted),
            xdg_foreign_state: smithay::wayland::xdg_foreign::XdgForeignState::new::<GlideState>(dh),
            system_bell_state: smithay::wayland::xdg_system_bell::XdgSystemBellState::new::<GlideState>(dh),
            toplevel_icon_manager: smithay::wayland::xdg_toplevel_icon::XdgToplevelIconManager::new::<GlideState>(dh),
            background_effect_state: smithay::wayland::background_effect::BackgroundEffectState::new::<GlideState>(dh),
            single_pixel_buffer_state: smithay::wayland::single_pixel_buffer::SinglePixelBufferState::new::<GlideState>(
                dh,
            ),
            content_type_state: smithay::wayland::content_type::ContentTypeState::new::<GlideState>(dh),
        }
    }
}

pub struct SessionLock {
    pub surfaces: HashMap<Output, smithay::wayland::session_lock::LockSurface>,
    pub locker: Option<
        smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1,
    >,
    pub confirmation: Option<smithay::wayland::session_lock::SessionLocker>,
    pub queued: HashSet<Output>,
    pub presented: HashSet<Output>,
    pub confirm_timer: Option<smithay::reexports::calloop::RegistrationToken>,
}

impl SessionLock {
    #[must_use]
    pub fn new(confirmation: smithay::wayland::session_lock::SessionLocker) -> Self {
        Self {
            surfaces: HashMap::new(),
            locker: Some(confirmation.ext_session_lock().clone()),
            confirmation: Some(confirmation),
            queued: HashSet::new(),
            presented: HashSet::new(),
            confirm_timer: None,
        }
    }

    pub fn confirm(&mut self) {
        if let Some(confirmation) = self.confirmation.take() {
            confirmation.lock();
        }
    }

    pub fn frame_queued(&mut self, output: &Output) {
        if self.confirmation.is_some() {
            self.queued.insert(output.clone());
        }
    }

    pub fn frame_presented<'a>(&mut self, output: &Output, outputs: impl IntoIterator<Item = &'a Output>) {
        if self.queued.contains(output) {
            self.presented.insert(output.clone());
        }
        self.confirm_if_all_presented(outputs);
    }

    pub fn confirm_if_all_presented<'a>(&mut self, outputs: impl IntoIterator<Item = &'a Output>) {
        if self.confirmation.is_some() && outputs.into_iter().all(|output| self.presented.contains(output)) {
            self.confirm();
        }
    }

    pub fn forget_output(&mut self, output: &Output) {
        self.surfaces.remove(output);
        self.queued.remove(output);
        self.presented.remove(output);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionPolicy {
    pub configured_scale: f32,
    pub respect_system: bool,
}

impl Default for MotionPolicy {
    fn default() -> Self {
        Self { configured_scale: 1.0, respect_system: true }
    }
}

#[derive(Debug, Default)]
pub struct Gestures {
    pub target: crate::input::SwipeTarget,
    pub config: crate::config::GestureConfig,
    pub clients: crate::ipc::IpcSubscribers,
    pub practice: Option<crate::input::Practice>,
    pub holding: bool,
    pub app_switching: bool,
    pub pinch: Option<crate::input::PinchTracker>,
    pub shown_desktop: Vec<glide_layout::WindowId>,
    pub edge: Option<crate::input::EdgeSwipe>,
    pub touch_points: usize,
}

pub struct GlideState {
    pub backend_data: TtyData,

    pub start_time: std::time::Instant,
    pub clock: smithay::utils::Clock<smithay::utils::Monotonic>,
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,

    pub space: Space<GlideWindow>,
    pub loop_signal: LoopSignal,
    pub loop_handle: LoopHandle<'static, Self>,

    pub protocols: Protocols,
    pub popups: PopupManager,

    pub seat: Seat<Self>,

    pub layout: glide_layout::Layout,
    pub window_map: HashMap<glide_layout::WindowId, GlideWindow>,
    pub window_to_id: HashMap<GlideWindow, glide_layout::WindowId>,
    pub output_ids: HashMap<Output, glide_layout::OutputId>,
    pub keybinds: Vec<crate::input::ResolvedKeybind>,
    pub decoration_theme: crate::config::DecorationTheme,
    pub overview_theme: crate::config::OverviewTheme,
    pub background_color: crate::config::Color,
    pub wallpaper_fit: crate::config::WallpaperFit,

    pub cursor_status: CursorImageStatus,
    pub cursor_position_hint: Option<(WlSurface, Point<f64, Logical>)>,

    pub layer_focus: Option<LayerSurface>,

    pub overview: Option<crate::overview::OverviewUi>,
    pub touchpad_gesture: Option<crate::input::TouchpadGestureTracker>,
    pub workspace_swipe: Option<crate::input::WorkspaceSwipeState>,
    pub gestures: Gestures,

    pub suppressed_keys: Vec<Keycode>,

    pub foreign_toplevel_handles:
        HashMap<glide_layout::WindowId, smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle>,
    pub idle_inhibited_surfaces: HashSet<WlSurface>,
    pub windows_awaiting_open_animation: HashSet<glide_layout::WindowId>,
    pub snapshots: crate::snapshot::Snapshots,
    pub dock: crate::dock::Dock,
    pub app_directory: crate::app_index::AppDirectory,
    pub dock_keys: crate::dock_glue::DockKeyCache,
    pub launcher_entries: HashMap<String, crate::launcher_entry::EntryState>,
    pub topbar: crate::topbar::Topbar,
    pub notifications: crate::notifications::Notifications,
    pub media: Option<glide_media::MediaHandle>,
    pub media_art: crate::media_art::MediaArt,
    pub screenshot_flash: crate::screenshot_ui::Flash,
    pub app_menus: crate::app_menu::AppMenus,
    pub tray: crate::tray::TrayService,
    pub screencopy: crate::screencopy::ScreencopyState,
    pub launcher: Option<crate::launcher::Launcher>,
    pub launcher_theme: crate::launcher::LauncherTheme,
    pub launcher_icons: crate::icon::IconLoader,
    pub switcher: Option<crate::switcher::Switcher>,
    pub switcher_names: HashMap<String, Option<String>>,
    pub power_dialog: Option<crate::power_dialog::PowerDialog>,
    pub power_countdown: Option<smithay::reexports::calloop::RegistrationToken>,
    pub announced_focus: Option<Option<glide_layout::WindowId>>,
    pub ipc_subscribers: crate::ipc::IpcSubscribers,

    pub pending_screenshot: Option<Output>,
    pub active_slider_drag: Option<crate::topbar::Slot>,
    pub announced_workspace: Option<glide_layout::WorkspaceId>,
    pub synced_workspaces: Option<(Vec<glide_layout::WorkspaceId>, glide_layout::WorkspaceId)>,
    pub snap_preview: Option<crate::snap::SnapPreview>,
    pub snap_dwell: crate::snap::EdgeDwell,
    pub edge_snapping: bool,
    pub launcher_options: crate::launcher::search::Options,
    pub super_tap_enabled: bool,
    pub hot_corner: crate::snap::HotCorner,
    pub drag: crate::drag_assist::DragState,
    pub max_volume_pct: u8,
    pub shell_palette: (glide_theme::Appearance, glide_theme::Accent),
    pub night_light: crate::config::NightLightConfig,
    pub night_light_scheduled: Option<bool>,
    pub night_light_fade: (glide_ui::Tween, bool, Option<std::time::Instant>),
    pub motion: MotionPolicy,

    pub font_family: Option<String>,
    pub outputs_blanked: bool,
    pub idle: crate::idle::Idle,
    pub wake_guard: crate::idle::WakeGuard<smithay::backend::input::TouchSlot>,
    pub input_config: crate::config::InputConfig,
    pub smooth_wheel: crate::smooth_wheel::SmoothWheel,
    pub layout_memory: crate::layout_scope::LayoutMemory,
    pub input_devices: Vec<smithay::reexports::input::Device>,
    pub output_configs: Vec<crate::config::OutputConfig>,
    pub session_lock: Option<SessionLock>,
    pub applied_config: crate::config::AppliedConfig,
    pub greeter: Option<crate::greeter::GreeterUi>,
    pub greeter_handle: Option<crate::greeter::GreetdHandle>,
    pub lock_auth: Option<crate::greeter::pam::Authenticator>,
    lock_password: Option<zeroize::Zeroizing<String>>,
    pub session: SessionServices,
    pub handoff: Option<crate::handoff::Handoff>,
    pub shell_cursor: Option<smithay::input::pointer::CursorIcon>,
}

#[derive(Default)]
pub struct WakeTimer {
    deadline: Option<std::time::Instant>,
    token: Option<smithay::reexports::calloop::RegistrationToken>,
    fired: Option<std::time::Instant>,
    bars_fired: Option<std::time::Instant>,
}

impl WakeTimer {
    fn earliest_after(
        fired: Option<std::time::Instant>, wakes: impl Iterator<Item = std::time::Instant>,
    ) -> Option<std::time::Instant> {
        wakes.filter(|at| fired.is_none_or(|fired| *at > fired)).min()
    }

    fn waits_for(&self, deadline: Option<std::time::Instant>) -> bool {
        self.deadline == deadline
    }

    const fn fire(&mut self, bars_only: bool) {
        self.bars_fired = self.deadline.take();
        if !bars_only {
            self.fired = self.bars_fired;
        }
        self.token = None;
    }
}

#[derive(Default)]
pub struct SessionServices {
    pub momentum: crate::momentum::Momentum,
    pub config: crate::config::Config,
    pub password_prefs: glide_config::passwords::Prefs,
    pub pins: Option<Vec<crate::config::DockItemConfig>>,
    pub face_unlock: crate::face_unlock::FaceUnlock,
    pub presenter: Option<((f64, f64), std::time::Instant, smithay::output::Output)>,
    pub wake_timer: WakeTimer,
    pub clock: Option<smithay::reexports::calloop::RegistrationToken>,
    pub launcher_catalogue: Option<Arc<crate::launcher::catalogue::Catalogue>>,
    pub launcher_epoch: u64,
    pub launcher_loads: u32,
    pub logind: Option<crate::logind::Handle>,
    pub screensaver: Option<crate::screensaver::Handle>,
    pub shell_bus: Option<crate::shell_bus::Handle>,
    pub launch_intent: crate::focus_policy::LaunchIntents,
    pub last_user_input: Option<std::time::Instant>,
    pub last_client_press: Option<std::time::Instant>,
    pub last_key_press: Option<std::time::Instant>,
    pub activated_before_map: HashSet<glide_layout::WindowId>,
    pub mapped_layers: HashSet<WlSurface>,
    pub blank_fade: Option<std::time::Instant>,
    pub screenshot_waiters: Vec<std::os::unix::net::UnixStream>,
    pub picker: Option<crate::screen_picker::Picker>,
    pub shot: Option<crate::shot::Session>,
    pub shot_memory: crate::shot::model::Memory,
    pub window_capture: Option<crate::shot::WindowCapture>,
    pub last_screenshot: Option<std::path::PathBuf>,
    pub last_shot_png: Option<std::sync::Arc<[u8]>>,
    pub recording: Option<crate::recording::Session>,
    pub recordings_saving: Vec<(Output, crate::recording::SavedRecording)>,
    pub recording_report: Option<crate::recording::Report>,
    pub last_recording: Option<std::path::PathBuf>,
    pub screen_shares: Vec<crate::screen_share::Stream>,
    pub share_report: Option<crate::screen_share::Report>,
    pub next_share_id: u64,
    pub share_grants: Vec<crate::screen_share::Grant>,
    pub share_waiters: Vec<crate::screen_share::ShareWaiter>,
    pub share_picker: Option<crate::share_ui::SharePicker>,
    pub shot_preview: Option<crate::shot::FloatingPreview>,
    pub last_shot_output: Option<Output>,
    pub search_providers: Option<crate::launcher::providers::Handle>,
    pub search_providers_started: bool,
    pub launch_origin: Option<crate::launcher::LaunchOrigin>,
    pub quicklists: HashMap<String, crate::launcher_entry::Quicklist>,
    pub framed_pids: crate::framed::FramedClients,
    pub window_traits: crate::window_traits::WindowTraits,
    pub capture: Option<crate::screen_picker::Capture>,
    pub qr_scan: Option<crate::qr_scan::Scan>,
    pub end: crate::session_end::SessionEnd,
    pub battery_alert: crate::battery_alert::BatteryAlert,
    pub battery_saver: crate::battery_alert::Saver,
    pub qs_scan: crate::wifi_scan::Cadence,
    pub wifi_scan: crate::wifi_scan::Scanner,
    pub portal: crate::portal::Portal,
    pub prompts: crate::agent_prompt::Prompts,
    pub bell: Option<std::time::Instant>,
    pub volumes: crate::removable::Toasts,
    pub tiled_from: HashMap<glide_layout::WindowId, glide_layout::Rectangle>,
    pub osd: crate::osd::Osd,
    pub find_cursor: crate::find_cursor::Finder,
    pub overview_scroll: crate::system_info::ScrollAccumulator,
    pub swallowed_buttons: Vec<u32>,
    pub super_tap: crate::super_keys::SuperTap,
    pub lid: crate::lid::Lid,
    pub appearance_schedule: bool,
    pub lid_hidden: Vec<Output>,
    pub arrangement: crate::config::Arrangement,
    pub primary_output: Option<String>,
    pub mirrors: Vec<Output>,
    pub netbird: crate::netbird::Session,
    pub headset: crate::headset::Session,
    pub virtual_keymaps: crate::handlers::virtual_keyboard::VirtualKeymaps,
    pub text_field: Option<crate::focused_field::Field>,
    pub otp: Option<crate::otp::Code>,
    pub hang: crate::hang::Watch,
    pub sun: crate::sun::Sun,
    pub snap_grid: (u8, u8),
    pub wallpapers: crate::wallpapers::Wallpapers,
    pub keychain: crate::keychain::Keychain,
    pub autofill: Option<crate::autofill::Offer>,
    pub passwords: crate::passwords_applet::Session,
    pub clipboard: crate::clipboard_history::Session,
    pub asks: crate::agent_prompt::Asks,
    pub polkit: crate::polkit::Polkit,
    pub cast: crate::cast::Cast,
    pub gate: Arc<crate::privilege::Gate>,
    pub permission_prompts: crate::privilege::Pending,
}

impl GlideState {
    #[must_use]
    pub fn new(
        backend_data: TtyData, loop_handle: LoopHandle<'static, Self>, loop_signal: LoopSignal, display: Display<Self>,
    ) -> Self {
        let start_time = std::time::Instant::now();
        let clock = smithay::utils::Clock::new();

        let dh = display.handle();
        let mut seat_state = SeatState::new();
        let seat = Self::new_seat(&mut seat_state, &dh, backend_data.seat_name());

        let socket_name = Self::init_wayland_listener(display, &loop_handle);
        let gate = Arc::new(crate::privilege::Gate::load());
        let screencopy = crate::screencopy::ScreencopyState::new::<Self>(&dh, Arc::clone(&gate));
        let app_menus = crate::app_menu::AppMenus::new::<Self>(&dh);
        let protocols = Protocols::new(&dh, &loop_handle, seat_state, clock.id() as u32, &gate);

        Self {
            backend_data,
            start_time,
            clock,
            display_handle: dh,
            space: Space::default(),
            loop_signal,
            loop_handle,
            socket_name,
            protocols,
            popups: PopupManager::default(),
            seat,
            layout: glide_layout::Layout::new(),
            window_map: HashMap::new(),
            window_to_id: HashMap::new(),
            output_ids: HashMap::new(),
            keybinds: Vec::new(),
            decoration_theme: crate::config::DecorationTheme::default(),
            overview_theme: crate::config::OverviewTheme::default(),
            background_color: crate::config::GeneralConfig::default().background,
            wallpaper_fit: crate::config::WallpaperFit::default(),
            cursor_status: CursorImageStatus::default_named(),
            cursor_position_hint: None,
            layer_focus: None,
            overview: None,
            touchpad_gesture: None,
            workspace_swipe: None,
            gestures: Gestures::default(),
            suppressed_keys: Vec::new(),
            foreign_toplevel_handles: HashMap::new(),
            idle_inhibited_surfaces: HashSet::new(),
            windows_awaiting_open_animation: HashSet::new(),
            snapshots: crate::snapshot::Snapshots::default(),
            dock: crate::dock::Dock::new(&crate::config::DockConfig::default()),
            app_directory: crate::app_index::AppDirectory::default(),
            dock_keys: crate::dock_glue::DockKeyCache::default(),
            launcher_entries: HashMap::new(),
            topbar: crate::topbar::Topbar::new(crate::topbar::TopbarTheme::default()),
            media: None,
            media_art: crate::media_art::MediaArt::default(),
            screenshot_flash: crate::screenshot_ui::Flash::default(),
            app_menus,
            tray: crate::tray::TrayService::default(),
            notifications: crate::notifications::Notifications::new(),
            screencopy,
            launcher: None,
            launcher_theme: crate::launcher::LauncherTheme::default(),
            launcher_icons: crate::icon::IconLoader::default(),
            switcher: None,
            switcher_names: HashMap::new(),
            power_dialog: None,
            power_countdown: None,
            announced_focus: None,
            ipc_subscribers: crate::ipc::IpcSubscribers::default(),
            pending_screenshot: None,
            announced_workspace: None,
            synced_workspaces: None,
            snap_preview: None,
            snap_dwell: crate::snap::EdgeDwell::default(),
            edge_snapping: true,
            launcher_options: crate::launcher::search::Options::default(),
            super_tap_enabled: true,
            hot_corner: crate::snap::HotCorner::default(),
            drag: crate::drag_assist::DragState::default(),
            max_volume_pct: 100,
            shell_palette: (glide_theme::Appearance::Dark, glide_theme::Accent::Blue),
            night_light: crate::config::NightLightConfig::default(),
            night_light_scheduled: None,
            night_light_fade: (glide_ui::Tween::at(0.0), false, None),
            motion: MotionPolicy::default(),
            active_slider_drag: None,
            font_family: None,
            outputs_blanked: false,
            idle: crate::idle::Idle::new(std::time::Instant::now()),
            wake_guard: crate::idle::WakeGuard::default(),
            input_config: crate::config::InputConfig::default(),
            smooth_wheel: crate::smooth_wheel::SmoothWheel::default(),
            layout_memory: crate::layout_scope::LayoutMemory::default(),
            input_devices: Vec::new(),
            output_configs: Vec::new(),
            session_lock: None,
            applied_config: crate::config::AppliedConfig::default(),
            greeter: None,
            greeter_handle: None,
            lock_auth: None,
            lock_password: None,
            session: SessionServices { gate, ..SessionServices::default() },
            handoff: None,
            shell_cursor: None,
        }
    }

    fn new_seat(seat_state: &mut SeatState<Self>, dh: &DisplayHandle, name: String) -> Seat<Self> {
        let mut seat = seat_state.new_wl_seat(dh, name);
        seat.add_keyboard(XkbConfig::default(), 200, 25).expect("the default XKB keymap should always compile");
        seat.add_pointer();
        seat.add_touch();
        smithay::wayland::text_input::TextInputSeat::text_input(&seat).set_compositor_input_method(true);
        seat
    }

    fn init_wayland_listener(display: Display<Self>, loop_handle: &LoopHandle<'static, Self>) -> OsString {
        let listening_socket =
            ListeningSocketSource::new_auto().expect("failed to create a wayland-N socket in XDG_RUNTIME_DIR");

        let socket_name = listening_socket.socket_name().to_os_string();

        loop_handle
            .insert_source(listening_socket, move |client_stream, (), state| {
                let identity = crate::identity::Identity::of_stream(&client_stream);
                let client_state = ClientState { identity, ..ClientState::default() };
                if let Err(err) = state.display_handle.insert_client(client_stream, Arc::new(client_state)) {
                    tracing::warn!("dropping new wayland client: {err}");
                }
            })
            .expect("failed to register the wayland listening socket with the event loop");

        loop_handle
            .insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, display, state| {
                // SAFETY: the display is owned by this event source and never dropped while it is registered.
                let dispatched = unsafe { display.get_mut().dispatch_clients(state) };
                if let Err(err) = dispatched {
                    tracing::warn!("wayland client dispatch failed: {err}");
                }
                Ok(PostAction::Continue)
            })
            .expect("failed to register the wayland display with the event loop");

        socket_name
    }

    pub fn reconcile_space(&mut self) {
        self.cleanup_dead_windows();

        self.refresh_overview();
        self.refresh_dock();
        self.refresh_topbar();
        self.announce_workspace();
        self.sync_workspaces_if_changed();

        let visible: Vec<glide_layout::WindowState> = self.layout.visible_windows().collect();
        let visible_ids: HashSet<glide_layout::WindowId> = visible.iter().map(|state| state.id).collect();

        let focused = self.layout.focused_window().filter(|_| self.keyboard_layer().is_none());

        let mapped: Vec<GlideWindow> = self.space.elements().cloned().collect();
        for window in mapped {
            let hidden = self.window_to_id.get(&window).is_none_or(|id| !visible_ids.contains(id));
            if hidden {
                if let Some(mut decoration) = window.try_decoration_state_mut() {
                    decoration.header.dismiss_menu();
                }
                self.space.unmap_elem(&window);
            }
        }

        for (id, window) in &self.window_map {
            if visible_ids.contains(id) {
                continue;
            }
            if let Some(state) = self.layout.window_state(*id) {
                if state.mapped {
                    Self::configure_hidden_window(window, state);
                } else {
                    Self::apply_window_state(window, state, false, self.layout.work_area_for_window(*id));
                }
            }
        }

        for state in &visible {
            let Some(window) = self.window_map.get(&state.id).cloned() else {
                continue;
            };

            let is_focused = focused == Some(state.id);

            let content = state.content_geometry();
            let location = Point::from((content.loc.x, content.loc.y));

            self.space.map_element(window.clone(), location, false);
            let work_area = self.layout.work_area_for_window(state.id);
            Self::apply_window_state(&window, state, is_focused, work_area);

            let decoration_height = if state.fullscreen { 0 } else { state.insets.top };
            let framed = !state.fullscreen
                && decoration_height == 0
                && (window.frames_itself()
                    || (!self.session.framed_pids.is_empty()
                        && self.window_pid(&window).is_some_and(|pid| self.session.framed_pids.contains(pid))));
            window.sync_decoration(&self.decoration_theme, decoration_height, is_focused, state.maximized, framed);
        }

        self.apply_keyboard_focus();
        self.sync_surface_scales();
        self.refresh_idle_inhibit();
    }

    fn output_of_window(&self, id: glide_layout::WindowId) -> Option<&Output> {
        let area = logical_rect(self.layout.output_geometry_for_window(id));
        self.space.outputs().find(|output| self.space.output_geometry(output) == Some(area))
    }

    fn output_showing(&self, surface: &WlSurface) -> Option<Output> {
        let lock = self.session_lock.as_ref();
        self.toplevel_window_of(surface)
            .and_then(|id| self.output_of_window(id))
            .or_else(|| {
                self.space.outputs().find(|output| {
                    layer_map_for_output(output).layer_for_surface(surface, WindowSurfaceType::ALL).is_some()
                })
            })
            .or_else(|| lock?.surfaces.iter().find(|(_, lock)| lock.wl_surface() == surface).map(|(output, _)| output))
            .cloned()
            .or_else(|| self.pointer_output().map(|(output, _)| output))
    }

    pub(crate) fn sync_surface_scale(&self, surface: &WlSurface) {
        let Some(output) = self.output_showing(surface) else {
            return;
        };
        with_states(surface, |states| prefer_scale_of(&output, states));
    }

    pub(crate) fn sync_cursor_scale(&self) {
        if let smithay::input::pointer::CursorImageStatus::Surface(surface) = &self.cursor_status {
            self.sync_surface_scale(surface);
        }
    }

    pub(crate) fn sync_surface_scales(&self) {
        for (&id, window) in &self.window_map {
            if let Some(output) = self.output_of_window(id) {
                window.window().with_surfaces(|_, states| prefer_scale_of(output, states));
            }
        }
        for output in self.space.outputs() {
            for layer in layer_map_for_output(output).layers() {
                layer.with_surfaces(|_, states| prefer_scale_of(output, states));
            }
        }
        for (output, lock) in self.session_lock.iter().flat_map(|lock| &lock.surfaces) {
            smithay::desktop::utils::with_surfaces_surface_tree(lock.wl_surface(), |_, states| {
                prefer_scale_of(output, states);
            });
        }
        self.sync_cursor_scale();
    }

    pub fn cleanup_dead_windows(&mut self) {
        let dead: Vec<(glide_layout::WindowId, GlideWindow)> = self
            .window_map
            .iter()
            .filter(|(_, window)| !window.alive())
            .map(|(&id, window)| (id, window.clone()))
            .collect();

        if dead.is_empty() {
            return;
        }
        for (id, window) in dead {
            self.forget_window(id, &window);
        }

        self.idle_inhibited_surfaces.retain(smithay::utils::IsAlive::alive);
        self.refresh_idle_inhibit();

        self.suppressed_keys.clear();
        self.sync_workspaces_if_changed();
    }

    fn configure_hidden_window(window: &GlideWindow, state: &glide_layout::WindowState) {
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        if Self::update_pending_state(toplevel, state, false, None) && toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn apply_window_state(
        window: &GlideWindow, state: &glide_layout::WindowState, focused: bool, work_area: glide_layout::Rectangle,
    ) {
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let bounds = content_bounds(work_area, state.insets);
        let mut changed = false;
        toplevel.with_pending_state(|pending| {
            if pending.bounds != Some(bounds) {
                pending.bounds = Some(bounds);
                changed = true;
            }
        });
        if Self::update_pending_state(toplevel, state, focused, Some(work_area)) || changed {
            toplevel.send_pending_configure();
        }
    }

    fn update_pending_state(
        toplevel: &smithay::wayland::shell::xdg::ToplevelSurface, state: &glide_layout::WindowState, focused: bool,
        work_area: Option<glide_layout::Rectangle>,
    ) -> bool {
        let tiled = work_area
            .filter(|_| !state.maximized && !state.fullscreen)
            .map_or([false; 4], |area| tiled_edges(state.geometry, area));
        let mut changed = false;
        toplevel.with_pending_state(|pending| {
            changed |= set_state_flag(pending, XdgState::Activated, focused);
            changed |= set_state_flag(pending, XdgState::Maximized, state.maximized);
            changed |= set_state_flag(pending, XdgState::Fullscreen, state.fullscreen);
            for (flag, on) in [XdgState::TiledLeft, XdgState::TiledRight, XdgState::TiledTop, XdgState::TiledBottom]
                .into_iter()
                .zip(tiled)
            {
                changed |= set_state_flag(pending, flag, on);
            }

            let content = state.content_geometry();
            let size = state.is_placed.then(|| smithay::utils::Size::from((content.size.width, content.size.height)));
            if pending.size != size {
                pending.size = size;
                changed = true;
            }
        });
        changed
    }

    pub fn focus_lock_surface(&mut self) {
        let Some(lock) = self.session_lock.as_ref() else {
            return;
        };
        let target = self
            .space
            .outputs()
            .next()
            .and_then(|output| lock.surfaces.get(output))
            .or_else(|| lock.surfaces.values().next())
            .map(|surface| surface.wl_surface().clone());
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if keyboard.current_focus() != target {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            keyboard.set_focus(self, target, serial);
        }
    }

    #[must_use]
    pub const fn screen_locked(&self) -> bool {
        self.session_lock.is_some() || self.greeter.is_some()
    }

    #[must_use]
    pub fn desktop_hidden(&self) -> bool {
        self.session_lock.is_some()
            || self.greeter.as_ref().is_some_and(|greeter| !(greeter.is_lock() && greeter.is_translucent()))
    }

    pub fn apply_keyboard_focus(&mut self) {
        if self.session_lock.is_some() {
            self.focus_lock_surface();
            return;
        }
        if self.greeter.is_some() {
            if let Some(keyboard) = self.seat.get_keyboard()
                && keyboard.current_focus().is_some()
            {
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                keyboard.set_focus(self, None, serial);
            }
            return;
        }
        if self.layer_focus.as_ref().is_some_and(|layer| !self.layer_takes_keyboard(layer)) {
            self.layer_focus = None;
        }

        let layer = self.keyboard_layer();
        let focused_window = layer.is_none().then(|| self.layout.focused_window()).flatten();
        let target = layer.map(|layer| layer.wl_surface().clone()).or_else(|| {
            focused_window
                .filter(|&id| self.layout.is_mapped(id))
                .and_then(|id| self.window_map.get(&id))
                .map(|window| window_surface(window).clone())
        });

        let keyboard = self.seat.get_keyboard().expect("a keyboard was added in GlideState::new");
        let current_focus = keyboard.current_focus();
        let current_root = current_focus.as_ref().map(|surface| self.popup_root(surface));
        if keyboard.is_grabbed() && current_root.is_some() && current_root == target {
            self.sync_layout_scope();
            return;
        }
        if keyboard.is_grabbed()
            && let Some(root) = current_root.as_ref().filter(|root| current_focus.as_ref() != Some(*root))
        {
            self.end_popup_grab(root);
        }

        if self.announced_focus != Some(focused_window) {
            self.announced_focus = Some(focused_window);
            self.ipc_subscribers
                .broadcast(&glide_ipc::Event::FocusChanged { id: focused_window.map(glide_layout::WindowId::as_u64) });
        }
        if current_focus != target {
            self.suppressed_keys.clear();
            let client = |surface: Option<&WlSurface>| {
                surface.and_then(smithay::reexports::wayland_server::Resource::client).map(|client| client.id())
            };
            if client(current_root.as_ref()) != client(target.as_ref()) {
                let app = focused_window.and_then(|id| self.dock_key(id));
                tracing::info!(
                    app = app.as_deref().unwrap_or("-"),
                    layer = target.is_some() && focused_window.is_none(),
                    "keyboard focus moved to another client"
                );
            }
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            keyboard.set_focus(self, target, serial);
        }
        self.sync_layout_scope();
    }

    #[must_use]
    pub fn keyboard_layer(&self) -> Option<LayerSurface> {
        self.exclusive_layer_surface()
            .or_else(|| self.layer_focus.clone().filter(|layer| self.layer_takes_keyboard(layer)))
    }

    fn layer_takes_keyboard(&self, layer: &LayerSurface) -> bool {
        layer.alive() && layer.can_receive_keyboard_focus() && self.session.mapped_layers.contains(layer.wl_surface())
    }

    #[must_use]
    pub fn toplevel_window_of(&self, surface: &WlSurface) -> Option<glide_layout::WindowId> {
        let subsurface_root = |surface: &WlSurface| {
            let mut root = surface.clone();
            while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
                root = parent;
            }
            root
        };
        let root = subsurface_root(&self.popup_root(&subsurface_root(surface)));
        self.window_id_for_surface(&root)
    }

    fn popup_root(&self, surface: &WlSurface) -> WlSurface {
        self.popups
            .find_popup(surface)
            .and_then(|popup| find_popup_root_surface(&popup).ok())
            .unwrap_or_else(|| surface.clone())
    }

    fn end_popup_grab(&mut self, root: &WlSurface) {
        let popups: Vec<PopupKind> = PopupManager::popups_for_surface(root).map(|(popup, _)| popup).collect();
        for popup in popups.iter().rev() {
            let _ = PopupManager::dismiss_popup(root, popup);
        }
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.unset_grab(self);
        }
        if let Some(pointer) = self.seat.get_pointer()
            && pointer.is_grabbed()
            && pointer
                .grab_start_data()
                .and_then(|start| start.focus.map(|(focus, _)| focus))
                .and_then(|focus| {
                    smithay::wayland::seat::WaylandFocus::wl_surface(&focus).map(std::borrow::Cow::into_owned)
                })
                .is_some_and(|surface| self.popup_root(&surface) == *root)
        {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            pointer.unset_grab(self, serial, smithay::backend::input::InputTime::now());
        }
    }

    #[expect(clippy::needless_pass_by_value, reason = "window ownership matches track_window caller design")]
    pub fn track_window(&mut self, window: GlideWindow, parent: Option<glide_layout::WindowId>) {
        let id = glide_layout::WindowId::next();
        let size = layout_size(&window);
        if let Some(pointer) = self.seat.get_pointer() {
            let at = pointer.current_location().to_i32_floor::<i32>();
            self.layout.set_placement_anchor(glide_layout::Point::new(at.x, at.y));
        }

        self.layout.admit_window(id, size, parent);
        self.layout.set_window_insets(id, glide_layout::Insets::NONE);

        self.window_map.insert(id, window.clone());
        self.window_to_id.insert(window.clone(), id);
        self.layout.set_app(id, self.dock_key(id));
        self.windows_awaiting_open_animation.insert(id);
        self.ipc_subscribers.broadcast(&glide_ipc::Event::WindowOpened { id: id.as_u64() });

        let (title, app_id) =
            window.toplevel().map(|toplevel| toplevel_title_and_app_id(toplevel.wl_surface())).unwrap_or_default();
        let handle = self
            .protocols
            .foreign_toplevel_list_state
            .new_toplevel::<Self>(title.unwrap_or_default(), app_id.unwrap_or_default());
        self.foreign_toplevel_handles.insert(id, handle);

        self.reconcile_space();
    }

    pub fn untrack_window(&mut self, surface: &WlSurface) {
        if let Some(id) = self.window_id_for_surface(surface)
            && let Some(window) = self.window_map.remove(&id)
        {
            self.capture_closing_window(id, &window);
            self.forget_window(id, &window);
        }
        self.cleanup_dead_windows();
        self.reconcile_space();
    }

    fn forget_window(&mut self, id: glide_layout::WindowId, window: &GlideWindow) {
        self.space.unmap_elem(window);
        self.window_to_id.remove(window);
        self.window_map.remove(&id);
        self.windows_awaiting_open_animation.remove(&id);
        self.session.activated_before_map.remove(&id);
        self.session.tiled_from.remove(&id);
        self.forget_hung_window(id);
        self.layout_memory.retain(|key| *key != crate::layout_scope::ScopeKey::Window(id.as_u64()));
        if let Some(switcher) = self.switcher.as_mut() {
            switcher.remove(id);
        }
        if let Some(ref mut recording) = self.session.recording
            && !recording.on_window_closed(window)
        {
            self.stop_recording();
        }
        self.prune_window_from_shares(window);
        self.layout.remove_window(id);
        if let Some(handle) = self.foreign_toplevel_handles.remove(&id) {
            handle.send_closed();
            self.protocols.foreign_toplevel_list_state.remove_toplevel(&handle);
        }
        self.ipc_subscribers.broadcast(&glide_ipc::Event::WindowClosed { id: id.as_u64() });
        self.refresh_share_picker();
    }

    pub fn on_window_mapped(&mut self, id: glide_layout::WindowId) {
        let Some(window) = self.window_map.get(&id).cloned() else {
            return;
        };
        if crate::xembed::is_container(window.identity().0.as_deref(), self.window_pid(&window)) {
            self.forget_window(id, &window);
            return;
        }
        self.layout.set_app(id, self.dock_key(id));
        self.apply_window_traits(id);
        self.refresh_share_picker();
        let focused = self.layout.focused_window().filter(|&focused| focused != id && self.layout.is_mapped(focused));
        let client = |window: &GlideWindow| {
            window
                .toplevel()
                .and_then(|toplevel| smithay::reexports::wayland_server::Resource::client(toplevel.wl_surface()))
        };
        let pid = self.window_pid(&window);
        let bridged = pid.is_some_and(crate::force_quit::is_x11_bridge);
        let focused_window = focused.and_then(|focused| self.window_map.get(&focused));
        let same_client = !bridged
            && focused_window
                .and_then(client)
                .is_some_and(|other| client(&window).is_some_and(|mine| mine.id() == other.id()));
        let spawned_by_focused = !bridged
            && pid.zip(focused_window.and_then(|focused| self.window_pid(focused))).is_some_and(|(pid, parent)| {
                !crate::force_quit::is_x11_bridge(parent) && crate::dock_glue::descends_from(pid, parent)
            });
        let app = self.layout.window_state(id).and_then(|state| state.app.clone());
        let now = std::time::Instant::now();
        let asked = self.session.activated_before_map.remove(&id);
        let launched = asked
            || self.session.launch_intent.take_for_new_window(
                app.as_deref(),
                |spawned| {
                    !bridged
                        && pid
                            .zip(i32::try_from(spawned).ok())
                            .is_some_and(|(pid, spawned)| crate::dock_glue::descends_from(pid, spawned))
                },
                now,
            );
        let request = crate::focus_policy::NewWindow {
            anything_focused: focused.is_some(),
            child_of_focused: focused
                .is_some_and(|focused| self.layout.window_state(id).is_some_and(|state| state.parent == Some(focused))),
            same_client_as_focused: same_client || spawned_by_focused,
            launched,
            typing_elsewhere: crate::focus_policy::typing_recently(self.session.last_key_press, now),
            game_in_front: focused.is_some() && self.game_in_front(),
        };
        let focus = crate::focus_policy::takes_focus(request);
        tracing::info!(window = id.0, app = app.as_deref().unwrap_or("-"), focus, ?request, "window mapped");
        self.layout.map_window(id, focus);
        if !focus {
            self.demand_attention(id);
        }
        self.sync_ext_workspaces();
    }

    pub fn on_window_unmapped(&mut self, id: glide_layout::WindowId) {
        if let Some(window) = self.window_map.get(&id).cloned() {
            if let Some(ref mut recording) = self.session.recording
                && !recording.on_window_closed(&window)
            {
                self.stop_recording();
            }
            self.prune_window_from_shares(&window);
        }
        if self.layout.unmap_window(id) {
            tracing::info!(window = id.0, "window unmapped");
            if let Some(switcher) = self.switcher.as_mut() {
                switcher.remove(id);
            }
            self.reconcile_space();
        }
    }

    #[must_use]
    pub fn window_id(&self, window: &GlideWindow) -> Option<glide_layout::WindowId> {
        self.window_to_id.get(window).copied()
    }

    #[must_use]
    pub fn is_size_locked(&self, window: &GlideWindow) -> bool {
        self.window_id(window)
            .and_then(|id| self.layout.window_state(id))
            .is_some_and(|state| state.maximized || state.fullscreen)
    }

    #[must_use]
    pub fn mapped_window(&self, surface: &WlSurface) -> Option<GlideWindow> {
        self.space.elements().find(|window| window_surface(window) == surface).cloned()
    }

    #[must_use]
    pub fn window_id_for_surface(&self, surface: &WlSurface) -> Option<glide_layout::WindowId> {
        self.window_map.iter().find(|(_, window)| window_surface(window) == surface).map(|(&id, _)| id)
    }

    #[must_use]
    pub fn layer_for_surface(&self, surface: &WlSurface) -> Option<LayerSurface> {
        self.space
            .outputs()
            .find_map(|output| layer_map_for_output(output).layer_for_surface(surface, WindowSurfaceType::ALL).cloned())
    }

    #[must_use]
    pub fn exclusive_layer_surface(&self) -> Option<LayerSurface> {
        self.space.outputs().find_map(|output| {
            let map = layer_map_for_output(output);
            map.layers()
                .rev()
                .find(|layer| {
                    matches!(layer.layer(), WlrLayer::Top | WlrLayer::Overlay)
                        && self.session.mapped_layers.contains(layer.wl_surface())
                        && layer.layer_surface().with_cached_state(|state| {
                            state.keyboard_interactivity
                                == smithay::wayland::shell::wlr_layer::KeyboardInteractivity::Exclusive
                        })
                })
                .cloned()
        })
    }

    fn overview_place_at_pointer(&self) -> crate::overview::Place {
        let at = self.seat.get_pointer().map(|pointer| pointer.current_location().to_i32_round()).unwrap_or_default();
        let point = glide_geom::Point::new(at.x, at.y);
        crate::overview::Place {
            output: logical_rect(self.layout.output_geometry_at(point)),
            area: logical_rect(self.layout.work_area_at(point)),
        }
    }

    fn overview_place(&self) -> crate::overview::Place {
        let place = self.overview.as_ref().map(crate::overview::OverviewUi::place);
        let place = place.unwrap_or_else(|| self.overview_place_at_pointer());
        let live = self.layout.outputs().iter().find(|output| logical_rect(output.geometry).loc == place.output.loc);
        live.map_or(place, |output| crate::overview::Place {
            output: logical_rect(output.geometry),
            area: logical_rect(output.work_area),
        })
    }

    fn overview_entries(&self, place: crate::overview::Place) -> Vec<crate::overview::Entry> {
        self.layout
            .overview_windows()
            .into_iter()
            .filter(|state| self.window_map.contains_key(&state.id))
            .filter(|state| logical_rect(self.layout.output_geometry_for_window(state.id)) == place.output)
            .map(|state| crate::overview::Entry {
                id: state.id,
                frame: logical_rect(state.frame_geometry()),
                workspace: state.workspace_id,
                group: self.layout.group_of(state.id),
            })
            .collect()
    }

    #[must_use]
    pub fn overview_covers_dock(&self) -> bool {
        self.overview.as_ref().is_some_and(|ui| ui.place().output == self.output_rect())
    }

    fn widest_output(&self) -> Option<i32> {
        self.space
            .outputs()
            .filter_map(|output| self.space.output_geometry(output))
            .map(|geometry| geometry.size.w)
            .max()
    }

    fn overview_workspaces(&self) -> (Vec<glide_layout::WorkspaceId>, glide_layout::WorkspaceId, bool) {
        (self.layout.workspace_ids(), self.layout.active_workspace(), self.layout.fixed_workspaces().is_none())
    }

    fn new_overview(&mut self) -> Option<(crate::overview::OverviewUi, usize)> {
        if let Some(launcher) = self.launcher.as_mut() {
            launcher.begin_close();
        }
        self.follow_pointer_output();
        let place = self.overview_place_at_pointer();
        if !self.layout.open_overview() {
            return None;
        }
        self.session.overview_scroll = crate::system_info::ScrollAccumulator::default();
        let entries = self.overview_entries(place);
        let ui = crate::overview::OverviewUi::new(
            &entries,
            place,
            &self.overview_theme,
            self.layout.focused_window(),
            self.overview_workspaces(),
            self.overview_clusters(&entries),
        );
        Some((ui, entries.len()))
    }

    fn relayout_overview(&mut self) {
        if self.overview.is_none() {
            return;
        }
        let place = self.overview_place();
        let entries = self.overview_entries(place);
        let (workspaces, active, can_add) = self.overview_workspaces();
        let clusters = self.overview_clusters(&entries);
        if let Some(ui) = self.overview.as_mut() {
            ui.set_workspaces(workspaces, active, can_add);
            ui.set_clusters(clusters);
            ui.relayout(&entries, place);
        }
    }

    pub fn overview_switch_workspace(&mut self, workspace: glide_layout::WorkspaceId) {
        if workspace == self.layout.active_workspace() {
            return;
        }
        self.finish_workspace_swipe();
        self.layout.browse_workspace(glide_layout::WorkspaceTarget::Id(workspace));
        self.relayout_overview();
        self.reconcile_space();
        self.sync_ext_workspaces();
        self.queue_redraw();
    }

    pub fn overview_new_workspace(&mut self) {
        self.finish_workspace_swipe();
        if self.layout.browse_workspace(glide_layout::WorkspaceTarget::New) {
            self.relayout_overview();
            self.reconcile_space();
            self.sync_ext_workspaces();
            self.queue_redraw();
        }
    }

    pub fn overview_move_window(&mut self, id: glide_layout::WindowId, to: crate::overview::MoveTo) -> bool {
        let target = match to {
            crate::overview::MoveTo::Workspace(id) => glide_layout::WorkspaceTarget::Id(id),
            crate::overview::MoveTo::New => glide_layout::WorkspaceTarget::New,
            crate::overview::MoveTo::Cluster(cluster) => return self.overview_regroup(id, cluster),
        };
        self.finish_workspace_swipe();
        if !self.layout.move_window_to_workspace(id, target) {
            if let Some(ui) = self.overview.as_mut() {
                ui.abandon_move();
            }
            return false;
        }
        tracing::info!(window = ?id, ?to, "window moved from the overview");
        self.relayout_overview();
        self.reconcile_space();
        self.sync_ext_workspaces();
        self.queue_redraw();
        true
    }

    pub fn overview_reorder(&mut self, workspace: glide_layout::WorkspaceId, index: usize) {
        self.finish_workspace_swipe();
        if self.layout.move_workspace(workspace, index) {
            tracing::info!(?workspace, index, "workspace moved from the overview");
            self.relayout_overview();
            self.sync_ext_workspaces();
        }
        self.queue_redraw();
    }

    pub fn overview_send_hovered(&mut self, step: isize) {
        let Some(ui) = self.overview.as_mut() else {
            return;
        };
        let Some(id) = ui.hovered() else {
            return;
        };
        let to = match ui.neighbour(step) {
            Some(workspace) => crate::overview::MoveTo::Workspace(workspace),
            None if step > 0 && self.layout.fixed_workspaces().is_none() => crate::overview::MoveTo::New,
            None => return,
        };
        ui.prepare_move(id);
        self.overview_move_window(id, to);
    }

    pub fn overview_page(&mut self, step: isize) {
        if let Some(workspace) = self.overview.as_ref().and_then(|ui| ui.neighbour(step)) {
            self.overview_switch_workspace(workspace);
        }
    }

    pub fn overview_page_to(&mut self, index: usize) {
        if let Some(&workspace) = self.layout.workspace_ids().get(index) {
            self.overview_switch_workspace(workspace);
        }
    }

    pub fn tick_overview_drag(&mut self) {
        if let Some(workspace) = self.overview.as_mut().and_then(crate::overview::OverviewUi::drag_dwell) {
            self.overview_switch_workspace(workspace);
        }
    }

    pub fn open_overview(&mut self) {
        let Some((ui, previews)) = self.new_overview() else {
            return;
        };
        self.overview = Some(ui);
        tracing::info!(previews, "overview opened");
        self.reconcile_space();
    }

    pub fn begin_close_overview(&mut self, select: Option<glide_layout::WindowId>) -> bool {
        if !self.layout.overview_active() {
            return false;
        }
        if let Some(ui) = self.overview.as_mut() {
            if ui.is_closing() {
                return true;
            }
            ui.begin_close(select);
            let target_workspace = select
                .and_then(|id| self.layout.window_state(id))
                .map(|state| state.workspace_id)
                .filter(|ws| *ws != self.layout.active_workspace());
            tracing::info!(?select, ?target_workspace, "overview closing");
            if let Some(ws) = target_workspace {
                self.finish_workspace_swipe();
                self.layout.browse_workspace(glide_layout::WorkspaceTarget::Id(ws));
                self.relayout_overview();
            }
            true
        } else {
            self.close_overview()
        }
    }

    pub fn close_overview(&mut self) -> bool {
        let had_ui = self.overview.take().is_some();
        let closed = self.layout.close_overview();
        if had_ui || closed {
            tracing::info!(had_ui, closed, "overview closed");
        }
        closed
    }

    pub fn begin_interactive_overview(&mut self) {
        if self.overview.is_some() {
            return;
        }
        let Some((mut ui, previews)) = self.new_overview() else {
            return;
        };
        ui.set_interactive_progress(0.0);
        self.overview = Some(ui);
        tracing::info!(previews, "interactive overview opened");
        self.reconcile_space();
    }

    #[must_use]
    pub fn output_width_at_pointer(&self) -> f64 {
        let at = self.seat.get_pointer().map(|pointer| pointer.current_location().to_i32_round());
        at.and_then(|at| {
            self.space
                .outputs()
                .filter_map(|output| self.space.output_geometry(output))
                .find(|geometry| geometry.contains(at))
        })
        .map(|geometry| geometry.size.w)
        .or_else(|| self.widest_output())
        .map_or(1920.0, f64::from)
    }

    pub(crate) fn apply_swipe_offset(&mut self, active: usize, eff_x: f64, screen_width: f64) {
        let (offset, width) = (eff_x.round() as i32, screen_width.round() as i32);
        let place = |state: &mut Self, windows: &[glide_layout::WindowState], shift: i32| {
            for window_state in windows {
                if let Some(window) = state.window_map.get(&window_state.id).cloned() {
                    let content = window_state.content_geometry();
                    let location = Point::from((content.loc.x + shift, content.loc.y));
                    state.space.map_element(window, location, false);
                }
            }
        };
        let hide = |state: &mut Self, windows: &[glide_layout::WindowState]| {
            for window_state in windows {
                if let Some(window) = state.window_map.get(&window_state.id).cloned() {
                    state.space.unmap_elem(&window);
                }
            }
        };

        let current = self.layout.workspace_windows_at(active);
        let next = self.layout.workspace_windows_at(active + 1);
        let previous = active.checked_sub(1).map(|index| self.layout.workspace_windows_at(index)).unwrap_or_default();

        place(self, &current, offset);
        match offset.cmp(&0) {
            std::cmp::Ordering::Less => {
                hide(self, &previous);
                place(self, &next, offset + width);
            }
            std::cmp::Ordering::Greater => {
                hide(self, &next);
                place(self, &previous, offset - width);
            }
            std::cmp::Ordering::Equal => {
                hide(self, &next);
                hide(self, &previous);
            }
        }
    }

    pub fn finish_workspace_swipe(&mut self) {
        let Some(swipe) = self.workspace_swipe.take() else {
            return;
        };
        if let crate::input::WorkspaceSwipePhase::Settling { target_workspace: Some(target), .. } = swipe.phase {
            self.layout.switch_to_workspace(target);
        }
        self.reconcile_space();
        self.refocus_pointer();
    }

    pub fn tick_workspace_swipe(&mut self) -> bool {
        let Some(swipe) = self.workspace_swipe.as_mut() else {
            return false;
        };

        match swipe.phase {
            crate::input::WorkspaceSwipePhase::Tracking { effective_x, .. } => {
                let (active, width) = (swipe.active_workspace, swipe.screen_width);
                self.apply_swipe_offset(active, effective_x, width);
                true
            }
            crate::input::WorkspaceSwipePhase::Settling { target_workspace, .. } => {
                if swipe.is_settled() {
                    let target = target_workspace;
                    self.workspace_swipe = None;
                    if let Some(target) = target {
                        self.layout.switch_to_workspace(target);
                    }
                    self.reconcile_space();
                    self.refocus_pointer();
                    false
                } else {
                    self.place_settling_workspace_swipe();
                    true
                }
            }
        }
    }

    pub(crate) fn place_settling_workspace_swipe(&mut self) {
        let Some(swipe) = self
            .workspace_swipe
            .as_ref()
            .filter(|swipe| matches!(swipe.phase, crate::input::WorkspaceSwipePhase::Settling { .. }))
        else {
            return;
        };
        let (active, width, eff_x) = (swipe.active_workspace, swipe.screen_width, swipe.effective_x());
        self.apply_swipe_offset(active, eff_x, width);
    }

    pub fn sync_overview_handoff(&mut self) {
        let launcher = self.launcher.as_ref().filter(|launcher| launcher.takes_over_overview());
        let progress = launcher.map_or(0.0, crate::launcher::Launcher::openness);
        let settled = launcher.is_some_and(crate::launcher::Launcher::is_settled);
        let Some(ui) = self.overview.as_mut().filter(|ui| !ui.is_closing()) else {
            return;
        };
        ui.set_handoff(progress);
        if settled {
            self.close_overview();
            self.reconcile_space();
            tracing::debug!("the launcher took over from the overview");
        }
    }

    pub fn tick_overview(&mut self) -> bool {
        self.watch_overview_close();
        self.sync_overview_handoff();
        self.tick_overview_drag();
        let swipe_animating = self.tick_workspace_swipe();
        let Some(ui) = self.overview.as_mut() else {
            return swipe_animating;
        };

        match ui.tick() {
            crate::overview::Tick::Idle => swipe_animating,
            crate::overview::Tick::Running => true,
            crate::overview::Tick::Finished { select } => {
                self.close_overview();
                if let Some(id) = select {
                    self.focus_window(id);
                } else {
                    self.layout.commit_focus();
                    self.reconcile_space();
                }
                true
            }
        }
    }

    pub fn apply_output_configs(&mut self) {
        self.apply_arrangement();
        let mut outputs: Vec<Output> = self.space.outputs().cloned().collect();
        let names: Vec<String> = outputs.iter().map(Output::name).collect();
        let primary = crate::mirror::shell_first(&names, self.session.primary_output.as_deref());
        outputs.sort_by_key(|output| {
            (Some(output.name()) != primary, !crate::lid::is_internal(&output.name()), output.name())
        });
        if primary.is_some() && names.first() != primary.as_ref() {
            tracing::info!(?primary, "the chosen primary display takes the dock and the top bar");
            for output in &outputs {
                self.space.unmap_output(output);
            }
        }
        let mut next_x = 0;
        for output in outputs {
            let identity = crate::config::OutputIdentity::of(&output);
            let config = crate::config::output_config(&self.output_configs, &identity).cloned();
            let configured = config.as_ref().and_then(|config| config.scale).filter(|scale| *scale > 0.0);
            let transform = config.as_ref().map(crate::config::OutputConfig::transform).unwrap_or_default();
            output.change_current_state(None, Some(transform), None, None);
            self.load_output_wallpaper(&output);
            let scale = configured.or_else(|| {
                output.current_mode().map(|mode| {
                    let size = output.physical_properties().size;
                    auto_output_scale((size.w, size.h), (mode.size.w, mode.size.h))
                })
            });
            if let Some(scale) = scale {
                output.change_current_state(None, None, Some(smithay::output::Scale::Fractional(scale)), None);
            }
            let position: Point<i32, Logical> = config
                .as_ref()
                .and_then(|config| config.position)
                .map_or_else(|| Point::from((next_x, 0)), |p| Point::from((p[0], p[1])));
            output.change_current_state(None, None, None, Some(position));
            self.space.map_output(&output, position);

            let logical_width = output.current_mode().map_or(0, |mode| {
                let fractional = output.current_scale().fractional_scale();
                (f64::from(transform.transform_size(mode.size).w) / fractional).round() as i32
            });
            next_x = next_x.max(position.x + logical_width);
        }
        self.snapshots.clear();
        self.sync_layout_outputs();
        self.reconcile_space();
        self.queue_redraw();
    }

    fn is_surface_shown(&self, surface: &WlSurface) -> bool {
        smithay::utils::IsAlive::alive(surface)
            && self
                .toplevel_window_of(surface)
                .map_or_else(|| self.layer_for_surface(surface).is_some(), |id| self.layout.is_visible(id))
    }

    #[must_use]
    pub fn is_idle_inhibited(&self) -> bool {
        self.idle_inhibited_surfaces.iter().any(|surface| self.is_surface_shown(surface))
            || self.session.screensaver.as_ref().is_some_and(crate::screensaver::Handle::inhibited)
    }

    #[must_use]
    pub fn idle_inhibitor_apps(&self) -> Vec<String> {
        let mut apps: Vec<String> = self
            .idle_inhibited_surfaces
            .iter()
            .filter(|surface| self.is_surface_shown(surface))
            .filter_map(|surface| self.surface_app_id(surface))
            .collect();
        apps.extend(self.session.screensaver.as_ref().map(crate::screensaver::Handle::apps).unwrap_or_default());
        apps.sort();
        apps.dedup();
        apps
    }

    pub fn refresh_idle_inhibit(&mut self) {
        let inhibited = self.is_idle_inhibited();
        self.protocols.idle_notifier_state.set_is_inhibited(inhibited);
    }

    pub fn handle_screensaver_event(&mut self, event: crate::screensaver::Event) {
        use crate::screensaver::Event;
        match event {
            Event::Inhibited(_) => self.refresh_idle_inhibit(),
            Event::Lock => self.lock_screen(),
            Event::Activity if self.screen_locked() => {}
            Event::Activity => {
                self.idle.activity(std::time::Instant::now());
                if self.outputs_blanked {
                    self.set_outputs_blanked(false);
                }
            }
        }
    }

    #[must_use]
    pub fn active_layout(&mut self) -> Option<(usize, String)> {
        let keyboard = self.seat.get_keyboard()?;
        Some(keyboard.with_xkb_state(self, |context| {
            let xkb = context.xkb().lock().expect("single-threaded event loop, this lock is never poisoned");
            let layout = xkb.active_layout();
            (layout.0 as usize, xkb.layout_name(layout).to_string())
        }))
    }

    #[must_use]
    pub fn active_layout_index(&mut self) -> Option<usize> {
        let keyboard = self.seat.get_keyboard()?;
        Some(keyboard.with_xkb_state(self, |context| {
            let xkb = context.xkb().lock().expect("single-threaded event loop, this lock is never poisoned");
            xkb.active_layout().0 as usize
        }))
    }

    #[must_use]
    pub fn keyboard_layouts(&mut self) -> Option<(Vec<String>, usize)> {
        let keyboard = self.seat.get_keyboard()?;
        Some(keyboard.with_xkb_state(self, |context| {
            let xkb = context.xkb().lock().expect("single-threaded event loop, this lock is never poisoned");
            let names = xkb.layouts().map(|layout| crate::topbar::short_layout_name(xkb.layout_name(layout))).collect();
            (names, xkb.active_layout().0 as usize)
        }))
    }

    fn edit_layout(&mut self, mut edit: impl FnMut(&mut smithay::input::keyboard::XkbContext<'_>)) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        keyboard.with_xkb_state(self, |mut context| edit(&mut context));
        self.layout_switched();
    }

    pub fn layout_switched(&mut self) {
        self.broadcast_layout();
        self.sync_topbar_layout();
    }

    pub fn sync_topbar_layout(&mut self) {
        if let Some((names, active)) = self.keyboard_layouts()
            && self.topbar.set_layouts(names, active)
        {
            self.queue_redraw();
        }
    }

    pub fn cycle_keyboard_layout(&mut self) {
        let before = self.active_layout_index();
        #[allow(clippy::redundant_closure_for_method_calls)] // the method path is not late-bound
        self.edit_layout(|context| context.cycle_next_layout());
        self.announce_layout_switch(before);
    }

    pub fn announce_layout_switch(&mut self, before: Option<usize>) {
        if !self.input_config.layout_indicator {
            return;
        }
        let (Some(before), Some(keyboard)) = (before, self.seat.get_keyboard()) else {
            return;
        };
        let (layouts, active) = keyboard.with_xkb_state(self, |context| {
            let xkb = context.xkb().lock().expect("single-threaded event loop, this lock is never poisoned");
            let layouts = xkb
                .layouts()
                .map(|layout| {
                    let name = xkb.layout_name(layout);
                    crate::layout_osd::Layout { code: crate::topbar::short_layout_name(name), name: name.to_string() }
                })
                .collect();
            (layouts, xkb.active_layout().0 as usize)
        });
        if self.session.osd.show_layout(layouts, before, active, std::time::Instant::now()) {
            self.queue_redraw();
        }
    }

    pub fn set_keyboard_layout(&mut self, index: usize) {
        let Ok(index) = u32::try_from(index) else {
            return;
        };
        self.edit_layout(|context| context.set_layout(smithay::input::keyboard::Layout(index)));
    }

    fn layout_scope_key(&self) -> Option<crate::layout_scope::ScopeKey> {
        use crate::layout_scope::{LayoutScope, ScopeKey};
        let focused = self.keyboard_layer().is_none().then(|| self.layout.focused_window()).flatten();
        match self.layout_memory.scope() {
            LayoutScope::Global => None,
            LayoutScope::Desktop => Some(ScopeKey::Desktop(self.layout.active_workspace().as_u64())),
            LayoutScope::Window => focused.map(|id| ScopeKey::Window(id.as_u64())),
            LayoutScope::Application => {
                let id = focused?;
                let app_id = self.window_map.get(&id).and_then(|window| window.identity().0);
                Some(app_id.map_or(ScopeKey::Window(id.as_u64()), ScopeKey::App))
            }
        }
    }

    fn sync_layout_scope(&mut self) {
        let Some((active, _)) = self.active_layout() else {
            return;
        };
        let active = u32::try_from(active).unwrap_or(0);
        let key = self.layout_scope_key();
        if let Some(index) = self.layout_memory.enter(key, active) {
            self.set_keyboard_layout(index as usize);
        }
    }

    #[must_use]
    fn focused_app(&mut self) -> (String, String) {
        let Some(id) = self.layout.focused_window() else {
            return (String::new(), String::new());
        };
        let app_id = self.window_map.get(&id).and_then(|window| window.identity().0).unwrap_or_default();
        let cached = self.cached_app_name(&app_id);
        if !app_id.is_empty() && cached.is_none() && !self.switcher_names.contains_key(&app_id.to_lowercase()) {
            self.resolve_app_names(vec![app_id.clone()]);
        }
        let name = crate::topbar::application_name(&app_id, cached.as_deref());
        (app_id, name)
    }

    pub fn refresh_topbar(&mut self) -> bool {
        let now = crate::topbar::calendar::LocalNow::now();
        let (app_id, app_name) = self.focused_app();

        let mut dirty = now.is_some_and(|now| self.topbar.set_now(now));
        dirty |= self.topbar.tick_island(std::time::Instant::now());
        dirty |= self.topbar.tick_scan_age(glide_ui::clock::now());
        dirty |= self.sync_screen_capture();
        dirty |= self.topbar.set_app(app_id, app_name);
        dirty |= self.topbar.set_dnd(self.notifications.dnd());
        dirty |= self.topbar.set_unread(self.notifications.unread());
        if self.topbar.open_popup() == Some(crate::topbar::OpenPopup::NotificationCenter) {
            let hide = self.notifications.policy().system.private_while_sharing && self.topbar.sharing_screen();
            dirty |= self.topbar.set_nc_items(crate::notifications::redacted(self.notifications.nc_items(), hide));
        }
        dirty |= self.refresh_app_menu();
        dirty
    }

    pub fn sync_screen_capture(&mut self) -> bool {
        let mut recording = self.screencopy.recording_clients(std::time::Instant::now());
        if self.session.recording.is_some() {
            recording.push("Glide".to_string());
        }
        if let Some(display) = self.session.cast.label() {
            recording.push(crate::i18n::t(crate::i18n::Key::CastIndicator).replace("{name}", &display));
        }
        for stream in &self.session.screen_shares {
            recording.push(stream.options.app_id.as_deref().unwrap_or("Screen Share").to_string());
        }
        self.topbar.set_sharing(!self.session.screen_shares.is_empty() || self.session.cast.label().is_some());
        self.topbar.set_screen_capture(recording)
    }

    pub fn handle_system_status(&mut self, mut status: crate::system_info::SystemStatus) {
        status.night_light_on = self.topbar.system_status().night_light_on;
        self.topbar.keep_dragged_levels(&mut status);
        if let Some(handoff) = self.handoff.as_mut() {
            handoff.mark_status();
        }
        let discharging =
            status.battery.is_some_and(|battery| battery.state == crate::system_info::BatteryState::Discharging);
        let levels = crate::osd::Levels {
            volume: status.volume_available.then_some(status.volume_pct),
            muted: status.volume_muted,
            brightness: status.brightness_available.then_some(status.brightness_pct),
            keyboard: status.keyboard_brightness,
        };
        if self.session.osd.status(levels, std::time::Instant::now()) {
            self.queue_redraw();
        }
        let now = std::time::Instant::now();
        self.session.wifi_scan.set_link(crate::wifi_scan::Link::of(&status), now);
        self.session.wifi_scan.set_on_battery(discharging);
        let network =
            if status.wifi_ssid.is_empty() && status.ethernet_connected { "\u{1}wired" } else { &status.wifi_ssid };
        self.session.portal.note_network(network, now);
        if self.topbar.set_scan_on_battery(discharging) {
            self.queue_redraw();
        }
        let alert = self.session.battery_alert.update(status.battery_pct, discharging, self.topbar.battery_low_pct());
        if let Some(profile) = self.session.battery_saver.update(
            self.topbar.battery_saver(),
            status.battery_pct,
            discharging,
            self.topbar.battery_low_pct(),
            status.power_profile,
        ) {
            tracing::info!(?profile, "switching the power profile for the battery");
            crate::system_info::set_power_profile(profile);
        }
        let pct = status.battery_pct.unwrap_or_default();
        if self.topbar.set_system_status(status) {
            self.apply_motion_scale();
            self.queue_redraw();
        }
        if let Some(level) = alert {
            self.announce_battery(level, pct);
        }
    }

    fn announce_battery(&mut self, level: crate::battery_alert::Level, pct: u8) {
        use crate::{
            battery_alert::Level,
            i18n::{Key, t},
        };
        let critical = level == Level::Critical;
        tracing::warn!(pct, critical, "battery is running low");
        let notice = glide_notify::Notification {
            id: BATTERY_NOTICE_ID,
            app_name: "Glide".to_string(),
            app_icon: "battery-caution-symbolic".to_string(),
            summary: t(if critical { Key::BatteryCritical } else { Key::BatteryLow }).to_string(),
            body: format!("{pct}% · {}", t(Key::BatteryPlugIn)),
            urgency: if critical { glide_notify::Urgency::Critical } else { glide_notify::Urgency::Normal },
            transient: true,
            timeout: (!critical).then_some(BATTERY_NOTICE_TIMEOUT),
            ..glide_notify::Notification::default()
        };
        self.notifications.push(&mut self.dock.icons, notice, true);
        self.refresh_topbar();
        self.queue_redraw();
    }

    pub fn apply_motion_scale(&self) {
        let reduced = self.motion.respect_system && self.topbar.system_status().reduced_motion;
        let scale = if reduced { 0.0 } else { self.motion.configured_scale };
        glide_theme::motion::set_scale(scale);
    }

    pub fn toggle_dark_theme(&mut self) {
        let appearance = match self.shell_palette.0 {
            glide_theme::Appearance::Dark => glide_theme::Appearance::Light,
            glide_theme::Appearance::Light => glide_theme::Appearance::Dark,
        };
        let mut config = self.session.config.clone();
        config.topbar.appearance = appearance;
        config.topbar.appearance_schedule = false;
        config.apply_to_state(self);
        crate::config::persist_appearance(appearance);
    }

    pub fn tick_appearance_schedule(&mut self) -> bool {
        if !self.session.appearance_schedule {
            return false;
        }
        let Some(minute) = crate::topbar::local_minute_of_day() else {
            return false;
        };
        if crate::config::scheduled_appearance(minute) == self.shell_palette.0 {
            return false;
        }
        self.session.config.clone().apply_to_state(self);
        true
    }

    pub fn tick_icon_plates(&mut self) -> bool {
        if !glide_system::icon_plates::take_rebuilt() {
            return false;
        }
        self.applied_config.forget_icon_theme();
        self.session.config.clone().apply_to_state(self);
        true
    }

    pub fn tick_night_light(&mut self) -> bool {
        let Some(minute) = crate::topbar::local_minute_of_day() else {
            return false;
        };
        let sun = self.night_light.sunset.then(|| self.session.sun.night()).flatten();
        self.topbar.set_night_light_until(self.night_light.ends_at(sun));
        let wanted = self.night_light.wants_on(minute, sun);
        if wanted == self.night_light_scheduled {
            return false;
        }
        self.night_light_scheduled = wanted;
        let Some(on) = wanted else {
            return false;
        };
        if self.topbar.system_status().night_light_on == on {
            return false;
        }
        self.update_system_status(|status| status.night_light_on = on);
        self.apply_night_light(on);
        true
    }

    pub fn apply_device_configs(&mut self) {
        self.apply_input_config();
        self.apply_output_modes();
        self.apply_output_configs();
    }

    pub fn set_night_light_config(&mut self, config: crate::config::NightLightConfig) {
        let retint = self.night_light.temperature != config.temperature;
        self.night_light = config;
        if retint && self.topbar.system_status().night_light_on {
            self.apply_night_light(true);
        }
    }

    pub fn set_night_light(&mut self, on: bool) {
        self.update_system_status(|status| status.night_light_on = on);
        self.apply_night_light(on);
        self.queue_redraw();
    }

    pub fn apply_night_light(&mut self, on: bool) {
        let target = if on { 1.0 } else { 0.0 };
        let duration = night_light_fade_duration();
        if duration.is_zero() {
            self.night_light_fade.0.jump(target);
        } else {
            self.night_light_fade.0.retarget(target, duration, glide_theme::motion::ease_io);
            self.night_light_fade.1 = true;
        }
        self.paint_night_light();
        self.queue_animation_redraw();
    }

    pub fn start_clock(&mut self) -> anyhow::Result<()> {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        let token = self
            .loop_handle
            .insert_source(Timer::from_duration(clock_tick(self.outputs_blanked)), |_, (), state| {
                state.tick_clock();
                TimeoutAction::ToDuration(clock_tick(state.outputs_blanked))
            })
            .map_err(|err| anyhow::anyhow!("failed to start the topbar clock: {err}"))?;
        self.session.clock = Some(token);
        Ok(())
    }

    pub fn resume_clock(&mut self) {
        let Some(token) = self.session.clock.take() else {
            return;
        };
        self.loop_handle.remove(token);
        self.tick_clock();
        if let Err(err) = self.start_clock() {
            tracing::error!("{err}");
        }
    }

    fn tick_clock(&mut self) {
        crate::reap_child_processes();
        let clock = self.refresh_topbar();
        let expired = self.notifications.tick();
        self.tick_wallpaper();
        let night = self.tick_night_light();
        let appearance = self.tick_appearance_schedule();
        let plates = self.tick_icon_plates();
        let netbird = self.tick_netbird();
        let dock_icons = self.dock.icons.expire_missing();
        let shell_icons = self.launcher_icons.expire_missing();
        if shell_icons {
            self.forget_launcher_catalogue();
        }
        self.keep_launcher_catalogue();
        self.tick_keychain_idle(std::time::Instant::now());
        self.tick_network_scans();
        if clock || expired || night || appearance || plates || netbird || dock_icons || shell_icons {
            self.queue_redraw();
        }
    }

    pub fn sync_wake_timer(&mut self) {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        let now = glide_ui::clock::now();
        let cursor = self.next_cursor_frame().map(|left| now + left.max(std::time::Duration::from_millis(1)));
        let shot = self.session.shot.as_ref().and_then(|shot| shot.cache.next_wake());
        let preview = self.session.shot_preview.as_ref().and_then(|preview| preview.next_wake(now));
        let recording = self.session.recording.as_ref().and_then(crate::recording::Session::next_wake);
        let shares = self.session.screen_shares.iter().filter_map(crate::screen_share::Stream::next_wake);
        let osd = self.session.osd.wakes().into_iter().chain([self.session.find_cursor.next_wake()]);
        let single = [self.dock.next_wake(), shot, preview, recording, cursor].into_iter().chain(osd).flatten();
        let timer = &self.session.wake_timer;
        let rest = WakeTimer::earliest_after(timer.fired, self.topbar.wakes().chain(shares).chain(single));
        let bars = WakeTimer::earliest_after(timer.bars_fired, self.topbar.next_bars());
        let wanted = rest.into_iter().chain(bars).min();
        if self.session.wake_timer.waits_for(wanted) {
            return;
        }
        if let Some(token) = self.session.wake_timer.token.take() {
            self.loop_handle.remove(token);
        }
        self.session.wake_timer.deadline = None;
        let Some(at) = wanted else {
            return;
        };
        let bars_only = rest != Some(at);
        let armed = self.loop_handle.insert_source(Timer::from_deadline(at), move |_, (), state| {
            state.session.wake_timer.fire(bars_only);
            if bars_only {
                state.queue_bars_redraw();
            } else {
                state.queue_redraw();
            }
            TimeoutAction::Drop
        });
        match armed {
            Ok(token) => {
                self.session.wake_timer.deadline = Some(at);
                self.session.wake_timer.token = Some(token);
            }
            Err(err) => tracing::warn!(?err, "failed to arm the shell wake timer"),
        }
    }

    fn queue_bars_redraw(&mut self) {
        let outputs: Vec<Output> = self
            .space
            .outputs()
            .filter(|output| self.space.output_geometry(output).is_some_and(|area| self.topbar.bars_on(area)))
            .cloned()
            .collect();
        for output in outputs {
            self.queue_redraw_output(&output);
        }
    }

    pub fn tick_night_light_fade(&mut self) -> bool {
        if !self.night_light_fade.1 {
            return false;
        }
        let animating = self.night_light_fade.0.is_animating(night_light_fade_duration());
        let now = std::time::Instant::now();
        if gamma_due(self.night_light_fade.2, now, animating) {
            self.night_light_fade.2 = Some(now);
            self.paint_night_light();
        }
        self.night_light_fade.1 = animating;
        animating
    }

    pub(crate) fn paint_night_light(&mut self) {
        let mix = self.night_light_fade.0.value(night_light_fade_duration(), glide_theme::motion::ease_io);
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        let tint = crate::config::night_light_mix(crate::config::night_light_tint(self.night_light.temperature), mix);
        for output in outputs {
            if mix <= 0.0 {
                self.reset_gamma(&output);
                continue;
            }
            let Some(size) = self.gamma_size(&output).map(|s| s as usize) else {
                continue;
            };
            if size < 2 {
                continue;
            }
            let ramp = crate::config::night_light_ramp(size, tint);
            self.apply_gamma(&output, &ramp);
        }
    }

    pub fn handle_media_event(&mut self, event: glide_media::MediaEvent) {
        let dirty = match event {
            glide_media::MediaEvent::Gone => {
                self.media_art.clear();
                self.topbar.set_media(None)
            }
            glide_media::MediaEvent::Changed(track) => {
                let widget = self.media_art.show(&track, self.shell_palette);
                self.topbar.set_media(Some(widget))
            }
            glide_media::MediaEvent::Progress(progress) => {
                self.media_art.set_progress(progress);
                self.topbar.set_media_progress(progress)
            }
        };
        if dirty {
            self.queue_redraw();
        }
    }

    pub fn handle_media_art(&mut self, url: &str, art: crate::media_art::DecodedArt) {
        if let Some(widget) = self.media_art.accept(url, art)
            && self.topbar.set_media(Some(widget))
        {
            self.queue_redraw();
        }
    }

    pub fn run_media_command(&mut self, command: glide_media::Command) {
        if let Some(handle) = self.media.as_ref() {
            handle.send(command);
        }
    }

    pub fn run_media_key(&mut self, key: crate::input::MediaKey) {
        use crate::input::MediaKey;
        use glide_media::Command;
        const SEEK_STEP: std::time::Duration = std::time::Duration::from_secs(10);
        let Some(handle) = self.media.as_ref() else {
            tracing::debug!(?key, "no media player link; the media key does nothing");
            return;
        };
        match key {
            MediaKey::PlayPause => handle.send(Command::PlayPause),
            MediaKey::Play => handle.send(Command::Play),
            MediaKey::Pause => handle.send(Command::Pause),
            MediaKey::Stop => handle.send(Command::Stop),
            MediaKey::Next => handle.send(Command::Next),
            MediaKey::Previous => handle.send(Command::Previous),
            MediaKey::Forward => handle.seek_by(SEEK_STEP, true),
            MediaKey::Rewind => handle.seek_by(SEEK_STEP, false),
        }
    }

    pub fn handle_notify_event(&mut self, event: glide_notify::NotifyEvent) {
        let dirty = match event {
            glide_notify::NotifyEvent::Added(notification) => {
                self.remember_code(&notification);
                let sound = self.notifications.audible(&notification);
                let shown = self.notifications.push(&mut self.dock.icons, *notification, false);
                if let Some(sound) = sound.filter(|_| shown) {
                    crate::sound::play(sound);
                }
                shown
            }
            glide_notify::NotifyEvent::Replaced(notification) => {
                self.notifications.push(&mut self.dock.icons, *notification, true)
            }
            glide_notify::NotifyEvent::Closed(id, reason) => {
                if self.topbar.alert().is_some_and(|alert| alert.id == id) {
                    self.topbar.dismiss_alert();
                }
                self.notifications.withdraw(id, reason)
            }
            glide_notify::NotifyEvent::InhibitedChanged(on) => {
                self.notifications.set_inhibited(on);
                false
            }
        };
        self.show_glances();
        let topbar_dirty = self.refresh_topbar();
        if dirty || topbar_dirty {
            self.queue_redraw();
        }
    }

    pub fn handle_notification_icon(&mut self, id: u32, ticket: u64, icon: Option<Vec<u8>>) {
        let Some(icon) = self.notifications.icon_ready(id, ticket, icon) else {
            return;
        };
        if let Some(alert) = self.topbar.alert().filter(|alert| alert.id == id) {
            let alert = crate::topbar::IslandAlert { icon: Some(icon), ..alert.clone() };
            self.topbar.show_alert(alert, std::time::Instant::now());
        }
        self.sync_notice();
        self.refresh_topbar();
        self.queue_redraw();
    }

    pub fn sync_notice(&mut self) {
        let fullscreen = self.fullscreen_focused_on(self.topbar_home());
        let covered = self.topbar.set_fullscreen(fullscreen);
        let notice = self.topbar.set_notice(self.notifications.notice());
        if covered || notice {
            self.queue_redraw();
        }
    }

    pub fn show_glances(&mut self) {
        self.sync_notice();
        if self.screen_locked() {
            return;
        }
        let mut shown = false;
        for glance in self.notifications.take_glances() {
            let current = self.topbar.alert().is_some_and(|alert| alert.id == glance.item.id);
            if glance.replaces && !current {
                continue;
            }
            let alert = crate::topbar::IslandAlert::from_item(&glance.item);
            shown |= self.show_island_alert(alert);
        }
        if shown {
            self.queue_redraw();
        }
    }

    pub fn show_island_alert(&mut self, alert: crate::topbar::IslandAlert) -> bool {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        if !self.topbar.show_alert(alert, std::time::Instant::now()) {
            return false;
        }
        let timer = Timer::from_duration(crate::topbar::ALERT_HOLD);
        let inserted = self.loop_handle.insert_source(timer, |_, (), state| {
            if state.topbar.alert().is_none() {
                return TimeoutAction::Drop;
            }
            if state.topbar.tick_island(std::time::Instant::now()) {
                state.queue_redraw();
                return TimeoutAction::Drop;
            }
            TimeoutAction::ToDuration(ALERT_RECHECK)
        });
        if let Err(err) = inserted {
            tracing::warn!(?err, "failed to schedule the island alert expiry");
        }
        true
    }

    pub fn run_notification_action(&mut self, action: crate::notifications::NotificationAction) {
        use crate::notifications::NotificationAction;
        match action {
            NotificationAction::Activate(id) => {
                self.activate_notification(id);
            }
            NotificationAction::Dismiss(id) => {
                self.notifications.remove(id, glide_notify::CloseReason::Dismissed, true);
            }
            NotificationAction::Button(id, index) => {
                let token = self.mint_granted_token(None);
                self.notifications.press_button(id, index, Some(&token));
            }
            NotificationAction::OpenReply(id) => {
                self.notifications.open_reply(id);
            }
            NotificationAction::SendReply(_) => {
                self.notifications.send_reply();
            }
            NotificationAction::Configure(id) => {
                self.notifications.configure(id, None);
            }
        }
        self.refresh_topbar();
        self.queue_redraw();
    }

    pub(crate) fn update_system_status(&mut self, update: impl FnOnce(&mut crate::system_info::SystemStatus)) {
        let mut status = self.topbar.system_status().clone();
        update(&mut status);
        self.topbar.set_system_status(status);
    }

    pub(crate) fn handle_qs_action(&mut self, action: crate::topbar::TopbarAction) {
        use crate::topbar::TopbarAction;
        match action {
            TopbarAction::QsToggleWifi => {
                let was_on = self.topbar.system_status().wifi_enabled;
                crate::system_info::set_wifi(!was_on);
                self.update_system_status(|status| {
                    status.wifi_enabled = !was_on;
                    status.wifi_level = 0;
                    status.wifi_ssid.clear();
                });
                self.topbar.radio_switched(crate::topbar::Radio::Wifi, !was_on);
            }
            TopbarAction::QsToggleNetworking => self.toggle_networking(),
            TopbarAction::QsToggleBluetooth => {
                let was_on = self.topbar.system_status().bluetooth_on;
                crate::system_info::set_bluetooth(!was_on);
                self.update_system_status(|status| status.bluetooth_on = !was_on);
                self.topbar.radio_switched(crate::topbar::Radio::Bluetooth, !was_on);
            }
            TopbarAction::QsToggleVpn => self.toggle_vpn_tile(),
            TopbarAction::QsToggleNightLight => {
                let on = !self.topbar.system_status().night_light_on;
                self.update_system_status(|status| status.night_light_on = on);
                self.apply_night_light(on);
            }
            TopbarAction::QsToggleAirplane => {
                let on = !self.topbar.system_status().airplane;
                crate::system_info::set_airplane(on);
                self.update_system_status(|status| {
                    status.airplane = on;
                    if on {
                        status.wifi_enabled = false;
                        status.bluetooth_on = false;
                    }
                });
            }
            TopbarAction::QsSetPowerProfile(profile) => {
                if self.topbar.system_status().power_profile != Some(profile) {
                    crate::system_info::set_power_profile(profile);
                    self.update_system_status(|status| status.power_profile = Some(profile));
                }
            }
            TopbarAction::QsToggleDarkTheme => self.toggle_dark_theme(),
            TopbarAction::QsArmPower(power) => {
                let apps = self.open_app_names();
                self.topbar.arm_power(power, apps);
            }
            TopbarAction::QsDisarmPower => {
                self.topbar.disarm_power();
            }
            TopbarAction::QsVolumeMute => {
                self.session.headset.local_volume_edit(std::time::Instant::now());
                crate::system_info::toggle_volume_mute();
                self.update_system_status(|status| status.volume_muted = !status.volume_muted);
            }
            TopbarAction::QsVolumeAdjust(pct) => {
                self.session.headset.local_volume_edit(std::time::Instant::now());
                let pct = pct.min(self.max_volume_pct.max(self.topbar.system_status().volume_pct));
                crate::system_info::set_volume_pct(pct);
                self.update_system_status(|status| {
                    status.volume_pct = pct;
                    status.volume_muted = false;
                });
            }
            TopbarAction::QsMicMute => {
                crate::system_info::toggle_mic_mute();
                self.update_system_status(|status| status.mic_muted = !status.mic_muted);
            }
            TopbarAction::QsMicAdjust(pct) => {
                crate::system_info::set_mic_pct(pct);
                self.update_system_status(|status| {
                    status.mic_pct = pct;
                    status.mic_muted = pct == 0;
                });
            }
            TopbarAction::QsUseDevice(drawer, index) => {
                if let Some(device) = self.topbar.drawer_device(drawer, index).filter(|device| !device.active) {
                    self.topbar.begin_connect(&device.name);
                    crate::qs_net::request(crate::qs_net::use_device(drawer, device.name));
                }
            }
            TopbarAction::QsBrightnessAdjust(pct) => {
                crate::system_info::set_brightness_pct(pct);
                self.update_system_status(|status| status.brightness_pct = pct);
            }
            TopbarAction::QsScreenshot => {
                self.topbar.close_popup();
                self.open_shot_after_menus();
            }
            TopbarAction::QsOpenSettings => {
                self.topbar.close_popup();
                crate::system_info::open_settings();
            }
            TopbarAction::QsPower(power) => self.run_power_button(power),
            TopbarAction::QsPanel(panel) => self.run_qs_panel_action(panel),
            TopbarAction::Tray(click) => self.run_tray_click(click),
            _ => {}
        }
    }

    #[allow(clippy::too_many_lines)] // Dispatches all topbar actions
    pub fn run_topbar_action(&mut self, action: crate::topbar::TopbarAction) {
        use crate::topbar::{OpenPopup, TopbarAction};
        let opens_island = matches!(action, TopbarAction::ToggleNotificationCenter | TopbarAction::ToggleQuickSettings);
        if opens_island && (self.session.polkit.prompt.is_some() || self.session.keychain.prompt.is_some()) {
            if self.topbar.peek_notice() {
                self.queue_redraw();
            }
            return;
        }
        match action {
            TopbarAction::Polkit(control) => self.polkit_control(control),
            TopbarAction::Keychain(control) => self.keychain_control(control),
            TopbarAction::Clipboard(control) => self.run_clipboard_control(control),
            TopbarAction::MediaPlayPause => self.run_media_command(glide_media::Command::PlayPause),
            TopbarAction::MediaNext => self.run_media_command(glide_media::Command::Next),
            TopbarAction::MediaPrevious => self.run_media_command(glide_media::Command::Previous),
            TopbarAction::MediaSeek(pct) => {
                if let Some(handle) = self.media.as_ref() {
                    handle.seek(f32::from(pct) / 100.0);
                }
            }
            TopbarAction::ToggleMediaPlayer => {
                self.topbar.toggle_popup(OpenPopup::MediaPlayer);
            }
            TopbarAction::CycleLayout => {
                self.cycle_keyboard_layout();
                self.refresh_topbar();
            }
            TopbarAction::SelectLayout(index) => {
                let before = self.active_layout_index();
                self.set_keyboard_layout(index);
                self.announce_layout_switch(before);
                self.topbar.close_popup();
                self.refresh_topbar();
            }
            TopbarAction::ToggleCaffeine => {
                let on = !self.topbar.caffeinated();
                self.topbar.set_caffeinated(on);
                tracing::info!(caffeinated = on, "idle blanking toggled from the topbar");
                if on {
                    self.idle.activity(std::time::Instant::now());
                }
            }
            TopbarAction::ToggleDoNotDisturb => {
                let on = !self.topbar.dnd();
                self.notifications.set_dnd(on);
                self.topbar.set_dnd(on);
                tracing::info!(dnd = on, "do not disturb toggled from the topbar");
            }
            TopbarAction::ToggleNotificationCenter => {
                self.topbar.toggle_popup(OpenPopup::NotificationCenter);
                if self.topbar.open_popup() == Some(OpenPopup::NotificationCenter) {
                    self.notifications.mark_read();
                    self.refresh_topbar();
                }
            }
            TopbarAction::ToggleLanguageMenu => {
                self.topbar.toggle_popup(OpenPopup::LanguageMenu);
            }
            TopbarAction::ToggleQuickSettings => {
                self.topbar.toggle_popup(OpenPopup::QuickSettings);
                if self.topbar.open_popup() == Some(OpenPopup::QuickSettings) {
                    crate::qs_net::request(crate::qs_net::NetRequest::ScanOutputs);
                    crate::qs_net::request(crate::qs_net::NetRequest::ScanInputs);
                    Self::refresh_quick_settings_lists();
                }
            }
            TopbarAction::ClearAllNotifications
            | TopbarAction::ActivateNotification(_)
            | TopbarAction::DismissNotification(_)
            | TopbarAction::DismissIslandAlert
            | TopbarAction::Notification(_)
            | TopbarAction::PeekNotice => self.run_notification_topbar_action(action),
            TopbarAction::StopRecording => {
                self.stop_recording();
            }
            TopbarAction::StopSharing => {
                self.session.share_grants.clear();
                self.stop_all_screen_shares();
                if self.session.cast.label().is_some() {
                    self.toggle_screen_mirroring();
                }
            }
            TopbarAction::OpenInputSettings => {
                self.topbar.close_popup();
                let _ = crate::spawn_shell_command(
                    "glide-settings keyboard || gnome-control-center keyboard || kcmshell6 kcm_keyboard",
                );
            }
            TopbarAction::ClosePopup => {
                self.topbar.close_popup();
            }
            TopbarAction::OpenAppMenu(index) => self.open_app_menu(index),
            TopbarAction::AppMenuRow(path) => self.app_menu_row(path),
            TopbarAction::ToggleLauncher => {
                self.topbar.close_popup();
                self.toggle_launcher();
            }
            TopbarAction::TogglePrivacy => {
                self.topbar.toggle_popup(OpenPopup::Privacy);
            }
            action if action.for_headset() => self.run_headset_action(action),
            action if action.for_phone() => self.run_phone_action(action),
            action if action.for_passwords() => self.run_passwords_action(action),
            TopbarAction::CalendarShift(delta) => {
                self.topbar.shift_calendar(i32::from(delta));
            }
            TopbarAction::CalendarToday => {
                self.topbar.calendar_today();
            }
            other => self.handle_qs_action(other),
        }
        self.queue_redraw();
    }

    fn run_notification_topbar_action(&mut self, action: crate::topbar::TopbarAction) {
        use crate::topbar::TopbarAction;
        match action {
            TopbarAction::ClearAllNotifications => {
                self.notifications.clear_all();
                self.refresh_topbar();
            }
            TopbarAction::ActivateNotification(id) => {
                self.activate_notification(id);
                self.refresh_topbar();
            }
            TopbarAction::DismissNotification(id) => {
                self.notifications.dismiss(id);
                self.refresh_topbar();
            }
            TopbarAction::DismissIslandAlert => {
                self.topbar.dismiss_alert();
            }
            TopbarAction::Notification(action) => {
                self.run_notification_action(action);
                self.sync_notice();
            }
            TopbarAction::PeekNotice => {
                self.topbar.peek_notice();
            }
            _ => {}
        }
    }

    pub fn broadcast_layout(&mut self) {
        let Some((index, name)) = self.active_layout() else {
            return;
        };
        self.ipc_subscribers.broadcast(&glide_ipc::Event::LayoutChanged { index, name });
    }

    pub fn apply_input_config(&mut self) {
        self.layout_memory.set_policy(self.input_config.layout_scope, self.input_config.new_window_layout);
        let rebuild = self.applied_config.keymap_changed(&self.input_config);
        let numlock_changed = self.applied_config.numlock_changed(self.input_config.numlock);
        if let Some(keyboard) = self.seat.get_keyboard() {
            if rebuild && let Err(err) = keyboard.set_xkb_config(self, self.input_config.clone().xkb()) {
                tracing::error!(?err, "failed to apply the xkb config");
            }
            if rebuild {
                self.session.virtual_keymaps.seat_keymap_changed();
                self.sync_topbar_layout();
            }
            if rebuild || numlock_changed {
                let current = keyboard.modifier_state();
                let kept = if rebuild { locks_only(current) } else { current };
                let mods = smithay::input::keyboard::ModifiersState { num_lock: self.input_config.numlock, ..kept };
                replace_modifiers(&keyboard, self, mods, !rebuild);
            }
            keyboard.change_repeat_info(self.input_config.repeat_rate, self.input_config.repeat_delay);
        }
        let mut devices = std::mem::take(&mut self.input_devices);
        for device in &mut devices {
            self.configure_input_device(device);
        }
        self.input_devices = devices;
        self.sync_keyboard_leds();
    }

    pub fn sync_keyboard_leds(&mut self) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let leds = crate::input::libinput_leds(keyboard.led_state());
        for device in &mut self.input_devices {
            if device.has_capability(smithay::reexports::input::DeviceCapability::Keyboard) {
                device.led_update(leds);
            }
        }
    }

    pub fn release_held_keys(&mut self, reason: &'static str) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let Some((held, stuck)) = release_keyboard(&keyboard, self) else {
            return;
        };
        tracing::info!(held, stuck, reason, "released keys the keyboard still counted as pressed");
        self.suppressed_keys.clear();
        self.sync_greeter_layout();
        self.queue_redraw();
    }

    pub fn configure_input_device(&self, device: &mut smithay::reexports::input::Device) {
        use crate::config::{ClickMethodConfig, ScrollMethodConfig};
        use smithay::reexports::input::{AccelProfile, ClickMethod, ScrollMethod};

        let config = &self.input_config;
        let touchpad = crate::config::is_touchpad(device);
        let pointer = config.pointer_settings(touchpad);
        if device.config_tap_finger_count() > 0 {
            let _ = device.config_tap_set_enabled(config.tap_to_click);
            let _ = device.config_tap_set_drag_enabled(config.tap_and_drag);
        }
        if device.config_scroll_has_natural_scroll() {
            let _ = device.config_scroll_set_natural_scroll_enabled(pointer.natural_scroll);
        }
        if device.config_accel_is_available() {
            let profile = match pointer.accel_profile {
                crate::config::AccelProfileConfig::Adaptive => AccelProfile::Adaptive,
                crate::config::AccelProfileConfig::Flat => AccelProfile::Flat,
            };
            let _ = device.config_accel_set_profile(profile);
            let _ = device.config_accel_set_speed(pointer.accel_speed);
        }
        if device.config_left_handed_is_available() {
            let _ = device.config_left_handed_set(config.left_handed);
        }
        if device.config_middle_emulation_is_available() {
            let _ = device.config_middle_emulation_set_enabled(config.middle_emulation);
        }
        if device.config_dwt_is_available() {
            let _ = device.config_dwt_set_enabled(config.disable_while_typing);
        }
        if touchpad {
            let method = match config.scroll_method {
                ScrollMethodConfig::TwoFinger => ScrollMethod::TwoFinger,
                ScrollMethodConfig::Edge => ScrollMethod::Edge,
                ScrollMethodConfig::None => ScrollMethod::NoScroll,
            };
            if method == ScrollMethod::NoScroll || device.config_scroll_methods().contains(&method) {
                let _ = device.config_scroll_set_method(method);
            }
        }
        let click = match config.click_method {
            Some(ClickMethodConfig::Areas) => Some(ClickMethod::ButtonAreas),
            Some(ClickMethodConfig::Clickfinger) => Some(ClickMethod::Clickfinger),
            None => device.config_click_default_method(),
        };
        if let Some(click) = click
            && device.config_click_methods().contains(&click)
        {
            let _ = device.config_click_set_method(click);
        }
    }

    #[must_use]
    pub fn any_button_hover_animating(&self) -> bool {
        self.window_map.values().any(|window| {
            window.try_decoration_state().is_some_and(|state| {
                state.header.is_hover_animating()
                    || state.box_deco_fade.as_ref().is_some_and(|fade| fade.alpha().is_some())
            })
        })
    }

    pub(crate) fn capture_closing_window(&mut self, id: glide_layout::WindowId, window: &GlideWindow) {
        let overview_rect = self.overview.as_ref().and_then(|ui| ui.preview_rect(id));
        let on_screen = overview_rect.is_some() || self.layout.is_visible(id);
        let Some(target_frame) = overview_rect.or_else(|| self.frame_rect(id)).filter(|_| on_screen) else {
            return;
        };
        self.push_snapshot(|snapshots, renderer, scale, output_scale| {
            snapshots.push_close(renderer, window, target_frame, scale, output_scale)
        });
    }

    fn push_snapshot(
        &mut self,
        push: impl FnOnce(
            &mut crate::snapshot::Snapshots,
            &mut smithay::backend::renderer::gles::GlesRenderer,
            smithay::utils::Scale<f64>,
            i32,
        ) -> bool,
    ) {
        let Some((scale, output_scale)) = self.output_scales() else {
            return;
        };
        let Some(device) = self.backend_data.device.as_mut() else {
            return;
        };
        push(&mut self.snapshots, &mut device.gles_renderer, scale, output_scale);
    }

    pub fn restore_for_move(&mut self, window: &GlideWindow, pointer: Point<f64, Logical>) -> bool {
        if !self.is_size_locked(window) {
            return false;
        }
        let Some(id) = self.window_id(window) else {
            return false;
        };
        let Some(from) = self.frame_rect(id) else {
            return false;
        };

        self.layout.set_fullscreen(id, false);
        self.layout.set_maximized(id, false);

        let Some(restored) = self.layout.window_state(id).map(|state| {
            let mut frame = state.frame_geometry();
            if !state.is_placed {
                frame.size = glide_layout::Size::new(from.size.w * 2 / 3, from.size.h * 2 / 3);
            }
            frame
        }) else {
            return false;
        };

        let grip = if from.size.w > 0 { (pointer.x - f64::from(from.loc.x)) / f64::from(from.size.w) } else { 0.5 };
        let new_x = (pointer.x - grip * f64::from(restored.size.width)).round() as i32;
        let new_y = from.loc.y;

        self.layout.set_window_geometry(
            id,
            glide_layout::Rectangle::new(glide_layout::Point::new(new_x, new_y), restored.size),
        );
        self.reconcile_space();

        let to = self.frame_rect(id).unwrap_or(from);
        self.push_morph(window, from, to);

        true
    }

    pub fn begin_interactive_launcher(&mut self, progress: f64) {
        if self.launcher.is_none() {
            self.launcher = Some(self.fresh_launcher());
            self.spawn_launcher_loader();
            self.arm_launcher_caret();
        }
        let over_overview = self.overview.as_ref().is_some_and(|ui| !ui.is_closing());
        if let Some(launcher) = self.launcher.as_mut() {
            launcher.set_interactive_progress(progress);
            if over_overview {
                launcher.take_over_overview();
            }
        }
        self.queue_redraw();
    }

    pub fn toggle_launcher(&mut self) {
        let over_overview = self.overview.as_ref().is_some_and(|ui| !ui.is_closing());
        match self.launcher.as_mut() {
            Some(launcher) if !launcher.is_closing() => launcher.begin_close(),
            Some(launcher) => launcher.reopen(),
            None => {
                let mut launcher = self.fresh_launcher();
                if over_overview {
                    launcher.take_over_overview();
                }
                self.launcher = Some(launcher);
                self.spawn_launcher_loader();
            }
        }
        self.arm_launcher_caret();
        self.queue_redraw();
    }

    fn fresh_launcher(&mut self) -> crate::launcher::Launcher {
        let area = self.launcher_area();
        let mut launcher = crate::launcher::Launcher::new(Vec::new(), area)
            .with_scene(self.overview_theme.duration())
            .with_options(self.launcher_options.clone());
        launcher.set_windows(self.open_windows_for_search());
        launcher.set_providers(self.search_providers());
        if let Some(catalogue) = self.session.launcher_catalogue.as_deref() {
            launcher.set_catalogue(catalogue);
        }
        launcher
    }

    fn launcher_icon_scale(&self) -> Option<i32> {
        self.space.outputs().next().map(|output| output.current_scale().integer_scale().max(1))
    }

    pub fn forget_launcher_catalogue(&mut self) {
        self.session.launcher_epoch = self.session.launcher_epoch.wrapping_add(1);
        self.session.launcher_catalogue = None;
    }

    pub fn keep_launcher_catalogue(&mut self) {
        if self.session.launcher_loads > 0 {
            return;
        }
        let stale = match (self.session.launcher_catalogue.as_deref(), self.launcher_icon_scale()) {
            (None, _) => true,
            (Some(catalogue), Some(scale)) => catalogue.scale != scale,
            (Some(_), None) => false,
        };
        if stale {
            self.spawn_launcher_loader();
        }
    }

    pub fn note_launch_in_catalogue(&mut self, history: &crate::launcher::history::LaunchHistory) {
        if let Some(catalogue) = self.session.launcher_catalogue.as_mut() {
            std::sync::Arc::make_mut(catalogue).history = history.clone();
        }
    }

    fn spawn_launcher_loader(&mut self) {
        use smithay::reexports::calloop::channel::{Event, channel};

        let icon_theme = self.dock.icon_theme();
        let scale = self.launcher_icon_scale().unwrap_or(1);
        let epoch = self.session.launcher_epoch;
        let previous = self.session.launcher_catalogue.clone();

        let (sender, receiver) = channel();
        let registered = self.loop_handle.insert_source(receiver, |event, (), state| match event {
            Event::Msg((epoch, catalogue)) => state.launcher_catalogue_loaded(epoch, catalogue),
            Event::Closed => state.session.launcher_loads = state.session.launcher_loads.saturating_sub(1),
        });
        if let Err(err) = registered {
            tracing::error!(?err, "failed to register the launcher loader");
            return;
        }
        let spawned = std::thread::Builder::new().name("glide-launcher-apps".into()).spawn(move || {
            let catalogue = crate::launcher::catalogue::Catalogue::load(icon_theme, scale, previous.as_deref());
            let _ = sender.send((epoch, catalogue));
        });
        self.session.launcher_loads += 1;
        if let Err(err) = spawned {
            tracing::error!(?err, "failed to start the launcher loader");
        }
    }

    fn launcher_catalogue_loaded(&mut self, epoch: u64, catalogue: crate::launcher::catalogue::Catalogue) {
        if epoch != self.session.launcher_epoch {
            if self.launcher.is_some() {
                self.spawn_launcher_loader();
            }
            return;
        }
        tracing::info!(count = catalogue.apps.len(), recent = catalogue.recent.len(), "launcher apps loaded");
        self.app_directory.rebuild(catalogue.apps.clone());
        let shown =
            self.session.launcher_catalogue.as_deref().is_some_and(|shown| shown.shows_the_same_grid(&catalogue));
        if let Some(launcher) = self.launcher.as_mut() {
            if shown {
                launcher.set_recent(catalogue.recent.clone());
            } else {
                launcher.set_catalogue(&catalogue);
            }
            self.queue_redraw();
        }
        self.session.launcher_catalogue = Some(std::sync::Arc::new(catalogue));
    }

    pub fn tick_launcher(&mut self) -> bool {
        let Some(launcher) = self.launcher.as_mut() else {
            return false;
        };
        if !launcher.tick() {
            self.launcher = None;
            return true;
        }
        launcher.is_animating()
    }

    fn switcher_candidates(&self) -> Vec<crate::switcher::Candidate> {
        let mut order: Vec<glide_layout::WindowId> =
            self.layout.recent_windows().iter().copied().filter(|id| self.layout.is_mapped(*id)).collect();
        let active = self.layout.active_workspace();
        let mut rest: Vec<(bool, usize, glide_layout::WindowId)> = Vec::new();
        for (ws_index, workspace) in self.layout.workspaces().enumerate() {
            for id in workspace.windows.iter().rev() {
                if !order.contains(id) && self.layout.is_mapped(*id) {
                    rest.push((workspace.id != active, ws_index, *id));
                }
            }
        }
        rest.sort_by_key(|(other, ws_index, _)| (*other, *ws_index));
        order.extend(rest.into_iter().map(|(_, _, id)| id));

        order
            .into_iter()
            .filter_map(|id| {
                let window = self.window_map.get(&id)?;
                let (app_id, title) = window.identity();
                Some(crate::switcher::Candidate {
                    id,
                    app_id: app_id.unwrap_or_default(),
                    title: title.unwrap_or_default(),
                })
            })
            .collect()
    }

    fn cached_app_name(&self, app_id: &str) -> Option<String> {
        if let Some(Some(name)) = self.switcher_names.get(&app_id.to_lowercase()) {
            return Some(name.clone());
        }
        self.dock
            .pinned_items()
            .iter()
            .find(|item| item.app_id.eq_ignore_ascii_case(app_id))
            .map(|item| item.name.clone())
    }

    fn switcher_app_entries(&mut self, candidates: &[crate::switcher::Candidate]) -> Vec<crate::switcher::Entry> {
        let mut missing: Vec<String> = Vec::new();
        let entries = crate::switcher::app_entries(candidates, |app_id| {
            let name = self.cached_app_name(app_id);
            if name.is_none() && !self.switcher_names.contains_key(&app_id.to_lowercase()) {
                missing.push(app_id.to_string());
            }
            name
        });
        self.resolve_app_names(missing);
        entries
    }

    fn resolve_app_names(&mut self, missing: Vec<String>) {
        if missing.is_empty() {
            return;
        }
        for app_id in &missing {
            self.switcher_names.insert(app_id.to_lowercase(), None);
        }
        let (sender, receiver) = smithay::reexports::calloop::channel::channel();
        std::thread::spawn(move || {
            let names: Vec<(String, Option<String>)> = missing
                .into_iter()
                .map(|app_id| {
                    let name = crate::icon::find_application(&app_id).map(|app| app.name);
                    (app_id, name)
                })
                .collect();
            let _ = sender.send(names);
        });
        let result = self.loop_handle.insert_source(receiver, |event, (), state| {
            if let smithay::reexports::calloop::channel::Event::Msg(names) = event {
                let mut relabelled = false;
                for (app_id, name) in names {
                    relabelled |= name.is_some();
                    if let (Some(switcher), Some(name)) = (state.switcher.as_mut(), &name) {
                        relabelled |= switcher.relabel_app(&app_id, name);
                    }
                    state.switcher_names.insert(app_id.to_lowercase(), name);
                }
                if relabelled {
                    state.refresh_topbar();
                    state.queue_redraw();
                }
            }
        });
        if let Err(err) = result {
            tracing::error!(?err, "failed to register the app name resolver");
        }
    }

    pub fn open_switcher(&mut self, backward: bool, mode: crate::switcher::Mode, trigger: crate::switcher::Trigger) {
        if let Some(switcher) = self.switcher.as_mut()
            && !switcher.is_closing()
        {
            if switcher.step(if backward { -1 } else { 1 }) {
                self.queue_redraw();
            }
            return;
        }
        if self.screen_locked() || self.layout.overview_active() {
            return;
        }
        let candidates = self.switcher_candidates();
        let focused = self.layout.focused_window();
        let entries = match mode {
            crate::switcher::Mode::Apps => self.switcher_app_entries(&candidates),
            crate::switcher::Mode::Windows => {
                let Some(anchor) = focused.or_else(|| candidates.first().map(|c| c.id)) else {
                    return;
                };
                crate::switcher::sibling_entries(&candidates, anchor)
            }
        };
        if entries.is_empty() {
            return;
        }
        let focused_first =
            focused.is_some_and(|id| entries.first().is_some_and(|entry| entry.windows.first() == Some(&id)));
        let selected = match (backward, focused_first) {
            (true, _) => entries.len() - 1,
            (false, true) => 1,
            (false, false) => 0,
        };
        self.switcher = Some(crate::switcher::Switcher::new(entries, selected, mode, trigger));
        self.queue_redraw();
    }

    #[must_use]
    pub fn current_trigger(&self) -> crate::switcher::Trigger {
        self.seat
            .get_keyboard()
            .map(|keyboard| crate::input::held_trigger(&keyboard.modifier_state()))
            .unwrap_or_default()
    }

    pub fn switcher_show_app_windows(&mut self) {
        let Some(anchor) = self
            .switcher
            .as_ref()
            .filter(|switcher| !switcher.is_closing() && switcher.mode() == crate::switcher::Mode::Apps)
            .and_then(crate::switcher::Switcher::selected_id)
        else {
            return;
        };
        let candidates = self.switcher_candidates();
        let entries = crate::switcher::sibling_entries(&candidates, anchor);
        if entries.is_empty() {
            return;
        }
        let selected = usize::from(entries.len() > 1 && self.layout.focused_window() == Some(entries[0].id));
        if let Some(switcher) = self.switcher.as_mut() {
            switcher.replace(entries, selected, crate::switcher::Mode::Windows);
        }
        self.queue_redraw();
    }

    pub fn switcher_close_app(&mut self) {
        let Some(entry) = self
            .switcher
            .as_mut()
            .filter(|switcher| !switcher.is_closing())
            .and_then(crate::switcher::Switcher::remove_selected)
        else {
            return;
        };
        let windows = self.app_windows(&entry);
        for id in windows {
            self.send_close_to(id);
        }
        self.close_switcher_if_empty();
        self.queue_redraw();
    }

    pub fn switcher_close_window(&mut self) {
        let Some(id) = self
            .switcher
            .as_ref()
            .filter(|switcher| !switcher.is_closing())
            .and_then(crate::switcher::Switcher::selected_id)
        else {
            return;
        };
        if let Some(switcher) = self.switcher.as_mut() {
            switcher.remove(id);
        }
        self.send_close_to(id);
        self.close_switcher_if_empty();
        self.queue_redraw();
    }

    pub fn switcher_hide_app(&mut self) {
        let Some(entry) = self
            .switcher
            .as_ref()
            .filter(|switcher| !switcher.is_closing())
            .and_then(crate::switcher::Switcher::selected_entry)
            .cloned()
        else {
            return;
        };
        let windows = self.app_windows(&entry);
        for id in windows {
            if self.layout.window_state(id).is_some_and(|state| !state.minimized) {
                self.minimize_with_flight(id);
            }
        }
        self.queue_redraw();
    }

    fn app_windows(&self, entry: &crate::switcher::Entry) -> Vec<glide_layout::WindowId> {
        if entry.app_id.is_empty() {
            return entry.windows.clone();
        }
        self.focused_app_windows_of(&entry.app_id)
    }

    fn focused_app_windows_of(&self, app_id: &str) -> Vec<glide_layout::WindowId> {
        self.window_map
            .iter()
            .filter(|(_, window)| window.identity().0.as_deref() == Some(app_id))
            .map(|(id, _)| *id)
            .collect()
    }

    pub(crate) fn send_close_to(&self, id: glide_layout::WindowId) {
        if let Some(window) = self.window_map.get(&id)
            && let Some(toplevel) = window.toplevel()
        {
            toplevel.send_close();
        }
    }

    fn close_switcher_if_empty(&mut self) {
        if let Some(switcher) = self.switcher.as_mut()
            && switcher.entries().is_empty()
        {
            switcher.begin_close();
        }
    }

    pub fn close_focused_app(&mut self) {
        let Some(focused) = self.layout.focused_window() else {
            return;
        };
        let app_id =
            self.window_map.get(&focused).and_then(|window| window.identity().0).filter(|app_id| !app_id.is_empty());
        let windows = app_id.map_or_else(|| vec![focused], |app_id| self.focused_app_windows_of(&app_id));
        tracing::info!(count = windows.len(), "closing the focused app");
        for id in windows {
            self.send_close_to(id);
        }
    }

    #[must_use]
    pub fn switcher_open(&self) -> bool {
        self.switcher.as_ref().is_some_and(|switcher| !switcher.is_closing())
    }

    pub fn step_switcher(&mut self, delta: i32) {
        if let Some(switcher) = self.switcher.as_mut()
            && switcher.step(delta)
        {
            self.queue_redraw();
        }
    }

    pub fn cancel_switcher(&mut self) {
        if let Some(switcher) = self.switcher.as_mut() {
            switcher.begin_close();
            self.queue_redraw();
        }
    }

    pub fn commit_switcher(&mut self) {
        let Some(switcher) = self.switcher.as_mut().filter(|s| !s.is_closing()) else {
            return;
        };
        let windows = switcher.selected_entry().map(|entry| entry.windows.clone()).unwrap_or_default();
        switcher.begin_close();
        self.queue_redraw();
        let visible =
            windows.iter().copied().find(|id| self.layout.window_state(*id).is_some_and(|state| !state.minimized));
        let Some(id) = visible.or_else(|| windows.first().copied()) else {
            return;
        };
        self.activate_window_animated(id);
    }

    pub fn activate_window_animated(&mut self, id: glide_layout::WindowId) {
        self.focus_window(id);
    }

    pub fn switcher_motion(&mut self, pos: Point<f64, Logical>) -> bool {
        let area = self.launcher_area();
        let Some(switcher) = self.switcher.as_mut().filter(|s| !s.is_closing()) else {
            return false;
        };
        let geometry = switcher.geometry(area);
        if switcher.openness() > 0.0
            && let Some(index) = geometry.cell_at(switcher.entries().len(), pos)
            && switcher.select(index)
        {
            self.queue_redraw();
        }
        true
    }

    pub fn switcher_button(&mut self, pos: Point<f64, Logical>) -> bool {
        let area = self.launcher_area();
        let Some(switcher) = self.switcher.as_mut().filter(|s| !s.is_closing()) else {
            return false;
        };
        let geometry = switcher.geometry(area);
        match geometry.cell_at(switcher.entries().len(), pos) {
            Some(index) => {
                switcher.select(index);
                self.commit_switcher();
            }
            None => self.cancel_switcher(),
        }
        true
    }

    pub fn tick_switcher(&mut self) -> bool {
        let Some(switcher) = self.switcher.as_mut() else {
            return false;
        };
        if !switcher.tick() {
            self.switcher = None;
            return true;
        }
        switcher.is_animating()
    }

    fn launcher_app(&self, result: usize) -> Option<crate::icon::DesktopApp> {
        let launcher = self.launcher.as_ref()?;
        let index = launcher.app_index(result)?;
        launcher.apps().get(index).cloned()
    }

    #[must_use]
    pub fn launcher_app_is_pinned(&self, result: usize) -> bool {
        self.launcher_app(result).is_some_and(|app| self.dock.is_app_pinned(&app.id))
    }

    pub fn run_launcher_menu_item(&mut self, result: usize, item: crate::launcher::LauncherMenuItem) {
        match item {
            crate::launcher::LauncherMenuItem::Open => self.activate_launcher_app(result),
            crate::launcher::LauncherMenuItem::Pin | crate::launcher::LauncherMenuItem::Unpin => {
                let Some(app) = self.launcher_app(result) else {
                    return;
                };
                let changed = if matches!(item, crate::launcher::LauncherMenuItem::Pin) {
                    self.dock.pin_app(&app.id, &app.name, &app.command)
                } else {
                    self.dock.unpin_app(&app.id)
                };
                if changed {
                    crate::config::save_dock_pins(self.dock.saved_pins());
                    self.refresh_dock();
                }
                self.queue_redraw();
            }
        }
    }

    pub fn activate_launcher_app(&mut self, result: usize) {
        let index = self.launcher.as_ref().and_then(|launcher| launcher.app_index(result));
        if let Some(index) = index {
            self.activate_launcher_entry(crate::launcher::search::Entry::App(index));
        }
    }

    #[must_use]
    pub fn launcher_area(&self) -> Rectangle<i32, Logical> {
        self.dock_area()
    }

    #[must_use]
    pub fn output_rect(&self) -> Rectangle<i32, Logical> {
        logical_rect(self.layout.primary_output_geometry())
    }

    #[must_use]
    pub fn dock_area(&self) -> Rectangle<i32, Logical> {
        logical_rect(self.layout.primary_output_work_area())
    }

    fn output_geometries(&self) -> impl Iterator<Item = Rectangle<i32, Logical>> + '_ {
        self.space.outputs().filter_map(|output| self.space.output_geometry(output))
    }

    #[must_use]
    pub fn topbar_home(&self) -> Rectangle<i32, Logical> {
        self.topbar
            .home()
            .and_then(|home| self.output_geometries().find(|geometry| geometry.loc == home.loc))
            .or_else(|| self.output_geometries().next())
            .unwrap_or_else(|| self.output_rect())
    }

    pub fn sync_topbar_home(&mut self) {
        let home = self.topbar_home();
        self.topbar.reset_home(home);
    }

    #[must_use]
    pub fn topbar_output_at(&self, pos: Point<f64, Logical>) -> Rectangle<i32, Logical> {
        self.output_geometries().find(|geometry| geometry.to_f64().contains(pos)).unwrap_or_else(|| self.topbar_home())
    }

    #[must_use]
    pub fn focused_fullscreen_center(&self) -> Option<Point<i32, Logical>> {
        if self.layout.overview_active() {
            return None;
        }
        self.layout
            .focused_window()
            .and_then(|id| self.layout.window_state(id))
            .filter(|window| window.fullscreen && !window.minimized)
            .map(|window| {
                let frame = window.frame_geometry();
                Point::from((frame.loc.x + frame.size.width / 2, frame.loc.y + frame.size.height / 2))
            })
    }

    #[must_use]
    pub fn fullscreen_focused_on(&self, output: Rectangle<i32, Logical>) -> bool {
        self.focused_fullscreen_center().is_some_and(|center| output.contains(center))
    }

    #[must_use]
    pub fn topbar_suppressed_on(&self, output: Rectangle<i32, Logical>) -> bool {
        !(self.topbar.has_open_popup() && self.topbar.is_home(output)) && self.fullscreen_focused_on(output)
    }

    #[must_use]
    pub fn game_in_front(&self) -> bool {
        if self.layout.overview_active() {
            return false;
        }
        let output = self.output_rect();
        let covering = self
            .layout
            .focused_window()
            .and_then(|id| self.layout.window_state(id))
            .filter(|window| !window.minimized)
            .is_some_and(|window| covers_output(logical_rect(window.frame_geometry()), window.fullscreen, output));
        covering || self.pointer_constrained()
    }

    #[must_use]
    pub fn dock_suppressed(&self) -> bool {
        self.dock.menu_index().is_none() && !self.dock.is_dragging() && self.game_in_front()
    }

    #[must_use]
    pub fn dock_obstructed(&self) -> bool {
        let dock = self.dock.rect(self.dock_area());
        self.window_map
            .keys()
            .filter(|id| self.layout.is_visible(**id))
            .filter_map(|id| self.layout.window_state(*id))
            .any(|state| !state.minimized && logical_rect(state.frame_geometry()).overlaps(dock))
    }

    pub fn update_dock_autohide(&mut self) -> bool {
        if !self.dock.is_enabled() {
            return false;
        }
        let pointer = self.seat.get_pointer().map(|pointer| pointer.current_location());
        let area = self.dock_area();
        let in_zone = !self.screen_locked()
            && !self.layout.overview_active()
            && !self.dock_suppressed()
            && pointer.is_some_and(|pos| self.dock.in_reveal_zone(area, pos));
        let obstructed = self.dock_obstructed();
        self.dock.update_autohide(obstructed, in_zone)
    }

    pub fn toggle_dock_pin(&mut self, index: usize) {
        let app_id = self
            .dock
            .items()
            .get(index)
            .filter(|item| item.action == crate::dock::DockAction::Activate)
            .map(|item| item.app_id.clone());
        let Some(app_id) = app_id else {
            return;
        };

        let identity = self.pin_identity(&app_id);
        if !self.dock.toggle_pinned(index, identity) {
            return;
        }

        crate::config::save_dock_pins(self.dock.saved_pins());
        self.refresh_dock();
        self.queue_redraw();
    }

    pub fn drop_dock_tile(&mut self, index: usize, target: usize) {
        let (from, newly_pinned) = if self.dock.is_pinned(index) {
            (index, false)
        } else {
            let app_id = self.dock.items().get(index).map(|item| item.app_id.clone()).unwrap_or_default();
            let identity = self.pin_identity(&app_id);
            if !self.dock.toggle_pinned(index, identity) {
                self.queue_redraw();
                return;
            }
            (self.dock.pinned_items().len() - 1, true)
        };
        let moved = self.dock.move_pinned(from, target);
        if newly_pinned || moved {
            crate::config::save_dock_pins(self.dock.saved_pins());
        }
        self.refresh_dock();
        self.queue_redraw();
    }

    pub fn begin_window_open_animation(&mut self, id: glide_layout::WindowId, window: &GlideWindow) {
        if self.layout.window_state(id).is_some_and(|s| s.maximized || s.fullscreen) {
            return;
        }
        let Some(frame) = self.frame_rect(id) else {
            return;
        };
        let key = self.dock_key(id);
        let now = std::time::Instant::now();
        let launched = key.as_deref().and_then(|key| {
            let claimed = self.session.launch_origin.as_ref().is_some_and(|origin| origin.claims(key, now));
            claimed.then(|| self.session.launch_origin.take()).flatten().map(|origin| origin.rect)
        });
        let origin = launched.or_else(|| key.and_then(|key| self.dock.tile_rect_for_app(self.dock_area(), &key)));
        window.begin_open_animation(origin, frame);
    }

    fn frame_rect(&self, id: glide_layout::WindowId) -> Option<Rectangle<i32, Logical>> {
        Some(logical_rect(self.layout.window_state(id)?.frame_geometry()))
    }

    fn push_morph(&mut self, window: &GlideWindow, from: Rectangle<i32, Logical>, to: Rectangle<i32, Logical>) {
        window.begin_geometry_animation(from, to);
        self.push_snapshot(|snapshots, renderer, scale, output_scale| {
            snapshots.push_morph(renderer, window, from, to, scale, output_scale)
        });
    }

    pub fn morph_geometry<F>(&mut self, id: glide_layout::WindowId, mutate: F)
    where
        F: FnOnce(&mut Self),
    {
        let window = self.window_map.get(&id).cloned();
        let before = window.as_ref().and_then(GlideWindow::animated_frame).or_else(|| self.frame_rect(id));

        mutate(self);
        self.reconcile_space();

        let (Some(window), Some(from), Some(to)) = (window, before, self.frame_rect(id)) else {
            return;
        };
        if to != from {
            self.push_morph(&window, from, to);
        }
    }

    #[must_use]
    pub fn any_window_geometry_animating(&self) -> bool {
        self.window_map.values().any(crate::window::GlideWindow::is_geometry_animating)
    }

    pub fn move_window_with_view(
        &mut self, id: glide_layout::WindowId, target: glide_layout::WorkspaceTarget, follow: bool,
    ) {
        if !self.layout.move_window_to_workspace(id, target) {
            return;
        }
        if follow {
            self.follow_window(id);
        } else {
            self.reconcile_space();
        }
        self.sync_ext_workspaces();
    }

    fn follow_window(&mut self, id: glide_layout::WindowId) {
        let destination = self.layout.window_state(id).map(|state| state.workspace_id);
        match destination.filter(|workspace| *workspace != self.layout.active_workspace()) {
            Some(workspace) if self.layout.is_shown(workspace) => {
                self.layout.focus_window(id);
                self.reconcile_space();
            }
            Some(_) => {
                self.change_workspace_animated(|layout| {
                    layout.focus_window(id);
                });
                if let Some(window) = self.window_map.get(&id) {
                    window.cancel_geometry_animation();
                }
            }
            None => self.reconcile_space(),
        }
    }

    pub fn switch_workspace_animated(&mut self, target: glide_layout::WorkspaceTarget) {
        self.change_workspace_animated(|layout| {
            layout.switch_to_workspace(target);
        });
    }

    fn change_workspace_animated(&mut self, change: impl FnOnce(&mut glide_layout::Layout)) {
        self.finish_workspace_swipe();
        let before_index = self.active_workspace_index();
        let before_output = self.layout.current_output();
        let before: Vec<(glide_layout::WindowId, Rectangle<i32, Logical>)> =
            self.layout.active_windows().filter_map(|state| Some((state.id, self.frame_rect(state.id)?))).collect();
        let stage = self.current_output_rect();

        change(&mut self.layout);
        self.reconcile_space();

        let after_index = self.active_workspace_index();
        if after_index == before_index || self.layout.current_output() != before_output {
            return;
        }
        self.refocus_pointer();

        let Some(travel) = self.workspace_travel(before_index, after_index) else {
            return;
        };

        let after: Vec<(glide_layout::WindowId, Rectangle<i32, Logical>)> =
            self.layout.active_windows().filter_map(|state| Some((state.id, self.frame_rect(state.id)?))).collect();

        for (id, rect) in &after {
            let Some(window) = self.window_map.get(id).cloned() else {
                continue;
            };
            let mut from = *rect;
            from.loc.x -= travel;
            window.begin_geometry_animation_over(from, *rect, crate::snapshot::workspace_duration());
        }

        let arriving: HashSet<glide_layout::WindowId> = after.iter().map(|(id, _)| *id).collect();
        for (id, rect) in before {
            if arriving.contains(&id) {
                continue;
            }
            let Some(window) = self.window_map.get(&id).cloned() else {
                continue;
            };
            let mut to = rect;
            to.loc.x += travel;
            self.push_snapshot(|snapshots, renderer, scale, output_scale| {
                let pushed = snapshots.push_slide(renderer, &window, rect, to, scale, output_scale);
                if pushed {
                    snapshots.confine_last(stage);
                }
                pushed
            });
        }
    }

    #[must_use]
    pub fn active_workspace_index(&self) -> Option<usize> {
        self.layout.active_index()
    }

    pub(crate) fn follow_pointer_output(&mut self) {
        if self.workspace_swipe.is_some() || self.overview.is_some() {
            return;
        }
        let Some(at) = self.seat.get_pointer().map(|pointer| pointer.current_location().to_i32_floor::<i32>()) else {
            return;
        };
        if self.layout.enter_output_at(glide_layout::Point::new(at.x, at.y)) {
            self.refresh_dock();
            self.refresh_topbar();
            self.announce_workspace();
            self.sync_workspaces_if_changed();
            self.sync_cursor_scale();
            self.queue_redraw();
        }
    }

    fn current_output_rect(&self) -> Option<Rectangle<i32, Logical>> {
        let here = self.layout.current_output()?;
        self.layout.outputs().iter().find(|output| output.id == here).map(|output| logical_rect(output.geometry))
    }

    pub(crate) fn sliding_strangers(&self, output: &Output) -> Vec<GlideWindow> {
        let swiping = self.workspace_swipe.is_some();
        let here = self.output_ids.get(output).copied();
        self.space
            .elements()
            .filter(|window| swiping || window.geometry_animation().is_some())
            .filter(|window| {
                let workspace = self.window_to_id.get(*window).and_then(|id| self.layout.window_state(*id));
                workspace.is_some_and(|state| self.layout.workspace_output(state.workspace_id) != here)
            })
            .cloned()
            .collect()
    }

    fn workspace_travel(&self, before: Option<usize>, after: Option<usize>) -> Option<i32> {
        let (before, after) = (before?, after?);
        let width = self.widest_output()?;
        if width <= 0 {
            return None;
        }
        Some(if after > before { -width } else { width })
    }

    pub fn toggle_show_desktop(&mut self) {
        let hidden = std::mem::take(&mut self.gestures.shown_desktop);
        let active = self.layout.active_workspace();
        let restorable: Vec<_> = hidden
            .into_iter()
            .filter(|id| self.layout.window_state(*id).is_some_and(|s| s.minimized && s.workspace_id == active))
            .collect();
        if !restorable.is_empty() {
            let recent = self.layout.recent_windows().to_vec();
            let top = most_recent_of(&restorable, &recent);
            for &id in &restorable {
                self.restore_with_flight(id);
            }
            if let Some(top) = top {
                self.focus_window(top);
            }
            return;
        }
        let visible: Vec<_> = self
            .active_workspace_index()
            .map(|index| self.layout.workspace_windows_at(index))
            .unwrap_or_default()
            .into_iter()
            .filter(|state| !state.minimized)
            .map(|state| state.id)
            .collect();
        for &id in &visible {
            self.minimize_with_flight(id);
        }
        self.gestures.shown_desktop = visible;
    }

    pub fn minimize_with_flight(&mut self, id: glide_layout::WindowId) {
        let restoring = self.layout.window_state(id).is_some_and(|state| state.minimized);
        if restoring {
            self.focus_window(id);
            return;
        }

        if let (Some(from), Some(window), Some(to)) =
            (self.frame_rect(id), self.window_map.get(&id).cloned(), self.minimize_target(id))
        {
            self.push_snapshot(|snapshots, renderer, scale, output_scale| {
                snapshots.push_flight(renderer, &window, from, to, scale, output_scale)
            });
        }

        self.layout.toggle_minimize(id);
        self.reconcile_space();
    }

    fn restore_with_flight(&mut self, id: glide_layout::WindowId) {
        let origin = self.minimize_target(id);
        if !self.layout.set_minimized(id, false) {
            return;
        }
        self.reconcile_space();
        self.fly_back_from(id, origin);
    }

    fn fly_back_from(&self, id: glide_layout::WindowId, origin: Option<Rectangle<i32, Logical>>) {
        if let (Some(origin), Some(frame), Some(window)) = (origin, self.frame_rect(id), self.window_map.get(&id)) {
            window.begin_open_animation(Some(origin), frame);
        }
    }

    fn minimize_target(&self, id: glide_layout::WindowId) -> Option<Rectangle<i32, Logical>> {
        let area = self.dock_area();
        if !self.dock.is_enabled() {
            return None;
        }

        let tile = self.dock_key(id).and_then(|key| self.dock.tile_rect_for_app(area, &key));
        if tile.is_some() {
            return tile;
        }

        let dock = self.dock.rect(area);
        let side = dock.size.h.max(1);
        Some(Rectangle::new(
            Point::from((dock.loc.x + (dock.size.w - side) / 2, dock.loc.y)),
            smithay::utils::Size::from((side, side)),
        ))
    }

    pub(crate) fn output_scales(&self) -> Option<(smithay::utils::Scale<f64>, i32)> {
        let output = self.space.outputs().next()?;
        Some((
            smithay::utils::Scale::from(output.current_scale().fractional_scale()),
            output.current_scale().integer_scale(),
        ))
    }

    #[must_use]
    pub fn any_window_open_animating(&self) -> bool {
        self.window_map.values().any(crate::window::GlideWindow::is_open_animating)
    }

    pub fn refresh_painter_font(&self) {
        let font_px = (f64::from(self.decoration_theme.height).max(14.0) * 0.45) as f32;
        crate::paint::init_or_replace(font_px.clamp(10.0, 18.0), self.font_family.as_deref());
    }

    pub fn close_from_overview(&mut self, id: glide_layout::WindowId) {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        tracing::info!(window = ?id, "closing from the overview");
        self.send_close_to(id);
        let newest = self.window_map.keys().max().copied().unwrap_or(id);
        let Some(ui) = self.overview.as_mut() else {
            return;
        };
        ui.watch_close(id, newest);
        let timer = Timer::from_duration(crate::overview::close::GRACE);
        let inserted = self.loop_handle.insert_source(timer, |_, (), state| {
            state.watch_overview_close();
            TimeoutAction::Drop
        });
        if let Err(err) = inserted {
            tracing::warn!(?err, "failed to schedule the overview close check");
        }
    }

    fn watch_overview_close(&mut self) {
        if !self.overview.as_ref().is_some_and(crate::overview::OverviewUi::awaits_close) {
            return;
        }
        let live: Vec<crate::overview::close::Live> = self
            .window_map
            .iter()
            .map(|(id, window)| crate::overview::close::Live {
                id: *id,
                parent: window
                    .toplevel()
                    .and_then(smithay::wayland::shell::xdg::ToplevelSurface::parent)
                    .and_then(|parent| self.window_id_for_surface(&parent)),
                pid: self.window_pid(window),
            })
            .collect();
        let Some(id) = self.overview.as_mut().and_then(|ui| ui.refused_close(&live)) else {
            return;
        };
        tracing::info!(window = ?id, "a window closed from the overview is still open; focusing it");
        self.begin_close_overview(Some(id));
        self.queue_redraw();
    }

    #[must_use]
    pub fn overview_apps(&self) -> HashMap<glide_layout::WindowId, String> {
        let Some(ui) = self.overview.as_ref() else {
            return HashMap::new();
        };
        ui.windows()
            .filter_map(|id| Some((id, self.dock_key(id)?)))
            .filter(|(_, app)| crate::dock::is_pinnable(app))
            .collect()
    }

    pub fn refresh_overview(&mut self) {
        if self.overview.is_none() {
            return;
        }
        self.relayout_overview();
    }

    pub fn focus_window(&mut self, id: glide_layout::WindowId) {
        let Some(state) = self.layout.window_state(id).filter(|state| state.mapped) else {
            return;
        };
        let (workspace, minimized) = (state.workspace_id, state.minimized);
        let origin = minimized.then(|| self.minimize_target(id)).flatten();
        let closed = self.close_overview();
        let released = self.layer_focus.take().is_some();
        if self.layout.is_shown(workspace) {
            if self.layout.focus_window(id) || closed || released {
                self.reconcile_space();
            }
        } else {
            self.change_workspace_animated(|layout| {
                layout.focus_window(id);
            });
            self.sync_ext_workspaces();
        }
        if minimized {
            self.fly_back_from(id, origin);
        }
    }

    fn announce_workspace(&mut self) {
        let active = self.layout.active_workspace();
        if self.announced_workspace == Some(active) {
            return;
        }
        self.announced_workspace = Some(active);
        self.ipc_subscribers.broadcast(&glide_ipc::Event::WorkspaceChanged { id: active.as_u64() });
    }

    fn sync_workspaces_if_changed(&mut self) {
        let snapshot = (self.layout.workspace_ids(), self.layout.active_workspace());
        if self.synced_workspaces.as_ref() == Some(&snapshot) {
            return;
        }
        self.sync_ext_workspaces();
        let live: Vec<u64> = self.layout.workspaces().map(|desktop| desktop.id.as_u64()).collect();
        self.layout_memory.retain(|key| match key {
            crate::layout_scope::ScopeKey::Desktop(id) => live.contains(id),
            _ => true,
        });
        self.synced_workspaces = Some(snapshot);
    }

    pub(crate) fn sync_ext_workspaces(&mut self) {
        self.protocols.ext_workspace_state.sync_workspaces(&self.display_handle, &self.layout, &self.space);
    }

    pub fn sync_layout_outputs(&mut self) {
        self.ipc_subscribers.broadcast(&glide_ipc::Event::OutputChanged);
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();

        self.output_ids.retain(|output, _| outputs.contains(output));

        let infos: Vec<glide_layout::OutputInfo> = outputs
            .into_iter()
            .map(|output| {
                let geometry = self.space.output_geometry(&output).unwrap_or_default();

                let zone = layer_map_for_output(&output).non_exclusive_zone();

                let id = *self.output_ids.entry(output).or_insert_with(glide_layout::OutputId::next);

                let rect = glide_layout::Rectangle::from_loc_and_size(
                    geometry.loc.x,
                    geometry.loc.y,
                    geometry.size.w,
                    geometry.size.h,
                );
                let reserved = crate::topbar::HEIGHT;
                let work_area = glide_layout::Rectangle::from_loc_and_size(
                    geometry.loc.x + zone.loc.x,
                    geometry.loc.y + zone.loc.y + reserved,
                    zone.size.w,
                    (zone.size.h - reserved).max(1),
                );

                glide_layout::OutputInfo { id, geometry: rect, work_area }
            })
            .collect();

        tracing::info!(outputs = infos.len(), "layout outputs synchronized");
        self.layout.outputs_changed(&infos);
        let heads = self.output_heads();
        self.protocols.wlr_output_manager_state.sync_outputs(&self.display_handle, heads);
        self.sync_ext_workspaces();
    }

    pub fn set_window_decorated(&mut self, id: glide_layout::WindowId, decorated: bool) {
        let insets = if decorated {
            glide_layout::Insets {
                top: i32::try_from(self.decoration_theme.height).unwrap_or(i32::MAX),
                ..glide_layout::Insets::NONE
            }
        } else {
            glide_layout::Insets::NONE
        };

        if self.layout.set_window_insets(id, insets) {
            self.reconcile_space();
        }
    }

    pub fn update_snap_preview(&mut self, pointer: Point<f64, Logical>) {
        let on_grid = self.seat.get_keyboard().is_some_and(|keyboard| keyboard.modifier_state().shift);
        if !self.edge_snapping && !on_grid {
            if let Some(preview) = self.snap_preview.as_mut().filter(|p| p.is_armed()) {
                preview.dismiss();
                self.queue_redraw();
            }
            return;
        }
        let work_area = self.work_area_at(pointer);
        let at = pointer.to_i32_floor::<i32>();
        let output = logical_rect(self.layout.output_geometry_at(glide_layout::Point::new(at.x, at.y)));
        let outputs: Vec<Rectangle<i32, Logical>> =
            self.layout.outputs().iter().map(|o| logical_rect(o.geometry)).collect();
        let candidate = crate::snap::zone_at_on(pointer, work_area, output, &outputs);
        let zone = if on_grid {
            self.snap_dwell.reset();
            Some(crate::snap::grid_zone(pointer, work_area, self.session.snap_grid.0, self.session.snap_grid.1))
        } else {
            match self.snap_dwell.update(candidate, pointer, std::time::Instant::now()) {
                crate::snap::Dwell::Armed(zone) => Some(zone),
                crate::snap::Dwell::Started => {
                    self.schedule_snap_dwell_check();
                    None
                }
                crate::snap::Dwell::Pending | crate::snap::Dwell::Idle => None,
            }
        };
        let armed = self.snap_preview.as_ref().filter(|preview| preview.is_armed()).map(|preview| preview.zone);
        if zone == armed {
            return;
        }
        match (zone, self.snap_preview.as_mut()) {
            (None, Some(preview)) => preview.dismiss(),
            (None, None) => return,
            (Some(zone), Some(preview)) => {
                preview.retarget(zone, crate::snap::zone_rect(zone, work_area));
            }
            (Some(zone), None) => {
                self.snap_preview = Some(crate::snap::SnapPreview::new(zone, crate::snap::zone_rect(zone, work_area)));
            }
        }
        self.queue_redraw();
    }

    fn schedule_snap_dwell_check(&self) {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        let timer = Timer::from_duration(crate::snap::DWELL);
        let inserted = self.loop_handle.insert_source(timer, |_, (), state| {
            if let Some(pointer) = state.snap_dwell.pointer() {
                state.update_snap_preview(pointer);
            }
            TimeoutAction::Drop
        });
        if let Err(err) = inserted {
            tracing::warn!(?err, "failed to schedule the snap dwell check");
        }
    }

    pub fn settle_snap_preview(&mut self) -> bool {
        let Some(preview) = self.snap_preview.as_ref() else {
            return false;
        };
        if !preview.is_visible() {
            self.snap_preview = None;
            return false;
        }
        preview.is_animating()
    }

    pub fn settle_moved_window(&mut self, window: &GlideWindow, pointer: Point<f64, Logical>) {
        if self.layout.overview_active() {
            return;
        }
        let Some(id) = self.window_id(window) else {
            return;
        };
        let at = pointer.to_i32_floor::<i32>();
        let Some(settled) = self.layout.settled_after_move(id, glide_layout::Point::new(at.x, at.y)) else {
            return;
        };
        self.morph_geometry(id, |state| {
            state.layout.set_window_geometry(id, settled);
        });
    }

    pub fn apply_snap(&mut self, window: &GlideWindow) -> bool {
        let Some(preview) = self.snap_preview.as_mut() else {
            return false;
        };
        if !preview.is_armed() {
            return false;
        }
        preview.dismiss();
        let zone = preview.zone;
        let rect = preview.rect;
        self.queue_redraw();
        let Some(id) = self.window_id(window) else {
            return false;
        };
        let target = glide_layout::Rectangle::from_loc_and_size(rect.loc.x, rect.loc.y, rect.size.w, rect.size.h);
        self.morph_geometry(id, |state| {
            if zone == crate::snap::SnapZone::Maximize {
                state.layout.set_maximized(id, true);
            } else {
                state.layout.set_window_geometry(id, target);
            }
        });
        true
    }

    #[must_use]
    pub fn work_area_at(&self, pointer: Point<f64, Logical>) -> Rectangle<i32, Logical> {
        let at = pointer.to_i32_floor::<i32>();
        logical_rect(self.layout.work_area_at(glide_layout::Point::new(at.x, at.y)))
    }

    pub fn record_window_move(&mut self, window: &GlideWindow, content_location: Point<i32, Logical>) {
        if self.layout.overview_active() || self.workspace_swipe.is_some() {
            return;
        }
        let Some(id) = self.window_id(window) else {
            return;
        };
        let Some(state) = self.layout.window_state(id) else {
            return;
        };

        let insets = state.insets;
        let mut geometry = state.geometry;
        geometry.loc = glide_layout::Point::new(content_location.x - insets.left, content_location.y - insets.top);
        self.layout.set_window_geometry(id, geometry);
    }

    pub fn record_window_resize(&mut self, window: &GlideWindow, moved_to: Option<Point<i32, Logical>>) {
        if self.layout.overview_active() || self.workspace_swipe.is_some() {
            return;
        }
        let Some(id) = self.window_id(window) else {
            return;
        };
        let Some(state) = self.layout.window_state(id) else {
            return;
        };
        if state.maximized || state.fullscreen || !state.is_placed {
            return;
        }

        let insets = state.insets;
        let content_size = layout_size(window);
        let frame = match moved_to {
            Some(at) => glide_layout::Rectangle::from_loc_and_size(at.x, at.y, content_size.width, content_size.height)
                .outset(insets),
            None => glide_layout::Rectangle::new(state.geometry.loc, content_size.grow(insets)),
        };
        self.layout.set_window_geometry(id, frame);
    }

    pub fn clear_focus(&mut self) {
        self.layer_focus = None;
        self.layout.clear_focus();
        self.reconcile_space();
    }

    #[must_use]
    pub fn surface_under(
        &self, pos: Point<f64, Logical>,
    ) -> Option<(crate::focus::PointerFocusTarget, Point<f64, Logical>)> {
        let (output, output_loc) = self.space.outputs().find_map(|o| {
            let geometry = self.space.output_geometry(o)?;
            geometry.to_f64().contains(pos).then(|| (o.clone(), geometry.loc.to_f64()))
        })?;

        if let Some(lock) = self.session_lock.as_ref() {
            let surface = lock.surfaces.get(&output)?;
            return Some((crate::focus::PointerFocusTarget::from(surface.wl_surface().clone()), output_loc));
        }
        if self.greeter.is_some() {
            return None;
        }

        let upper = Self::layer_surface_under(&output, output_loc, pos, true);
        if upper.is_some() {
            return upper;
        }

        if let Some(hit) = self.window_target_under(pos) {
            return Some(hit);
        }

        Self::layer_surface_under(&output, output_loc, pos, false)
    }

    fn window_target_under(
        &self, pos: Point<f64, Logical>,
    ) -> Option<(crate::focus::PointerFocusTarget, Point<f64, Logical>)> {
        let (window, location) = self.space.element_under(pos)?;
        let content_origin = location.to_f64();

        let decoration_hit = {
            if let Some(deco) = window.try_decoration_state() {
                let header_height = f64::from(deco.header.height());
                let decoration_origin = content_origin - Point::from((0.0, header_height));
                deco.header.contains(pos - decoration_origin).then_some(decoration_origin)
            } else {
                None
            }
        };
        if let Some(decoration_origin) = decoration_hit {
            return Some((crate::focus::PointerFocusTarget::from(window.clone()), decoration_origin));
        }

        window
            .surface_under(pos - content_origin, WindowSurfaceType::ALL)
            .map(|(s, p)| (crate::focus::PointerFocusTarget::from(s), p.to_f64() + content_origin))
    }

    fn layer_surface_under(
        output: &Output, output_loc: Point<f64, Logical>, pos: Point<f64, Logical>, upper: bool,
    ) -> Option<(crate::focus::PointerFocusTarget, Point<f64, Logical>)> {
        let layers = layer_map_for_output(output);
        let local = pos - output_loc;

        let (first, second) =
            if upper { (WlrLayer::Overlay, WlrLayer::Top) } else { (WlrLayer::Bottom, WlrLayer::Background) };

        let layer = layers.layer_under(first, local).or_else(|| layers.layer_under(second, local))?;
        let layer_loc = layers.layer_geometry(layer)?.loc.to_f64();

        layer.surface_under(local - layer_loc, WindowSurfaceType::ALL).map(|(surface, loc)| {
            (crate::focus::PointerFocusTarget::from(surface), loc.to_f64() + layer_loc + output_loc)
        })
    }

    pub fn init_greeter(
        &mut self, event_loop: &mut smithay::reexports::calloop::EventLoop<'static, Self>,
    ) -> anyhow::Result<()> {
        use crate::greeter::{GreetdCommand, GreetdReply, GreeterStatus};
        use smithay::reexports::calloop::channel;

        let users = crate::greeter::list_users();
        let sessions = crate::greeter::list_sessions();
        let mut ui = crate::greeter::GreeterUi::new(users, sessions, self.shell_palette.1);
        ui.restore(&crate::greeter::LastLogin::load());

        let (sender, receiver) = channel::channel::<GreetdReply>();
        let handle = crate::greeter::ipc::start(move |reply| {
            let _ = sender.send(reply);
        });
        if let Some(ref h) = handle
            && let Some(user) = ui.active_user()
        {
            h.send(GreetdCommand::CreateSession(user.username.clone()));
        }

        self.greeter = Some(ui);
        self.greeter_handle = handle;
        self.show_login_wallpaper();
        self.sync_greeter_layout();

        let inserted = event_loop.handle().insert_source(receiver, |event, (), state| {
            if let channel::Event::Msg(reply) = event {
                state.handle_greetd_reply(reply);
            }
        });
        if let Err(err) = inserted {
            tracing::error!("failed to watch greetd channel: {err}");
        }

        let (status_tx, status_rx) = channel::channel::<GreeterStatus>();
        let spawned = std::thread::Builder::new().name("glide-greeter-status".into()).spawn(move || {
            while status_tx.send(crate::greeter::system::read_status()).is_ok() {
                std::thread::sleep(std::time::Duration::from_secs(10));
            }
        });
        if let Err(err) = spawned {
            tracing::warn!(?err, "failed to spawn the greeter status poller");
        }
        let inserted = event_loop.handle().insert_source(status_rx, |event, (), state| {
            if let channel::Event::Msg(status) = event
                && let Some(greeter) = state.greeter.as_mut()
            {
                greeter.set_status(status);
                state.queue_redraw();
            }
        });
        if let Err(err) = inserted {
            tracing::error!("failed to watch the greeter status channel: {err}");
        }

        Ok(())
    }

    fn show_login_wallpaper(&mut self) {
        let uid = self.greeter.as_ref().and_then(crate::greeter::GreeterUi::active_user).map(|user| user.uid);
        self.session.wallpapers.show_for_login(std::path::Path::new(crate::greeter::backdrop::DIR), uid);
    }

    pub fn sync_greeter_layout(&mut self) {
        let label = self
            .keyboard_layouts()
            .and_then(|(names, active)| (names.len() > 1).then(|| names.get(active).cloned().unwrap_or_default()));
        let caps_lock = self.seat.get_keyboard().is_some_and(|keyboard| keyboard.modifier_state().caps_lock);
        if let Some(greeter) = self.greeter.as_mut() {
            greeter.set_keyboard_layout(label.unwrap_or_default());
            greeter.set_caps_lock(caps_lock);
        }
    }

    fn send_greetd(&self, command: crate::greeter::GreetdCommand) {
        if let Some(handle) = self.greeter_handle.as_ref() {
            handle.send(command);
        }
    }

    pub fn handle_greetd_reply(&mut self, reply: crate::greeter::GreetdReply) {
        use crate::greeter::{AuthMessageType, GreetdCommand, GreetdReply};
        let Some(greeter) = self.greeter.as_mut() else {
            return;
        };
        match reply {
            GreetdReply::Connected => tracing::info!("connected to greetd socket"),
            GreetdReply::Prompt { message_type, message } => match message_type {
                AuthMessageType::Secret | AuthMessageType::Visible => {
                    let secret = message_type == AuthMessageType::Secret;
                    if let Some(answer) = greeter.on_question(secret, message) {
                        self.send_greetd(GreetdCommand::Respond(Some(answer)));
                    }
                }
                AuthMessageType::Info | AuthMessageType::Error => {
                    greeter.on_notice(message, message_type == AuthMessageType::Error);
                    self.send_greetd(GreetdCommand::Respond(None));
                }
            },
            GreetdReply::Authenticated => {
                tracing::info!("greetd authenticated successfully");
                greeter.set_auth_success();
                if let Some(session) = greeter.active_session() {
                    tracing::info!(session = ?session.name, cmd = ?session.exec, "starting session via greetd");
                    let command = GreetdCommand::StartSession { cmd: session.exec.clone(), env: session.env() };
                    self.send_greetd(command);
                }
            }
            GreetdReply::SessionStarted => {
                tracing::info!("session started; greeter fades out and exits");
                if let Some(last) = greeter.last_login() {
                    last.save();
                }
                greeter.leave();
                self.handoff = Some(crate::handoff::Handoff::arriving());
            }
            GreetdReply::Error { auth, message } => {
                tracing::warn!(auth, %message, "greetd error");
                if auth && !greeter.take_answered() {
                    greeter.refused_before_answer(message);
                } else if auth {
                    greeter.set_auth_denied(None, crate::i18n::t(crate::i18n::Key::GreeterWrongPassword));
                    let user = greeter.active_user().map(|u| u.username.clone());
                    if let Some(user) = user {
                        self.send_greetd(GreetdCommand::CreateSession(user));
                    }
                } else {
                    greeter.set_auth_error(message, true);
                }
            }
            GreetdReply::Disconnected => {
                tracing::warn!("disconnected from greetd socket");
                greeter.set_unavailable();
            }
        }
        self.queue_redraw();
    }

    fn lock_engaged(&self) -> bool {
        self.session_lock.is_some() || self.greeter.as_ref().is_some_and(|greeter| !greeter.unlocking())
    }

    pub fn lock_screen_gently(&mut self) {
        if self.lock_engaged() {
            return;
        }
        self.lock_screen();
        if let Some(greeter) = self.greeter.as_mut() {
            greeter.arrive();
        }
    }

    pub fn lock_screen(&mut self) {
        if self.lock_engaged() {
            return;
        }
        tracing::info!("locking the screen");
        if self.session.password_prefs.lock_with_screen {
            self.lock_keychain();
        }
        self.abort_keychain_unlock();
        self.cancel_all_polkit();
        let user = crate::greeter::current_user(&self.topbar.system_status().user_name);
        if self.lock_auth.is_none() {
            self.lock_auth = self.start_lock_auth(&user.username);
        }
        self.lock_password = None;
        if let Some(auth) = self.lock_auth.as_mut() {
            auth.begin();
        }

        if let Some(launcher) = self.launcher.as_mut() {
            launcher.begin_close();
        }
        self.begin_close_overview(None);
        self.cancel_power_dialog();
        self.power_dialog = None;
        self.cancel_share_picker();
        self.session.share_picker = None;
        self.switcher = None;
        self.topbar.close_popup();
        self.dock.close_menu();
        self.snapshots.clear();
        if self.session.recording.is_some() {
            self.stop_recording();
        }
        self.stop_all_screen_shares();
        if self.session.shot_preview.is_some() {
            self.session.shot_preview = None;
        }

        let face = self.session.face_unlock.config.lock_screen
            && glide_config::facekey::binary().is_some()
            && glide_config::facekey::enrolled(&user.username);
        self.session.face_unlock.begin_lock(std::time::Instant::now());
        if self.outputs_blanked {
            self.session.face_unlock.screen_off();
        }
        let mut ui = crate::greeter::GreeterUi::lock(user, self.shell_palette.1);
        ui.reserve_face(face);
        ui.set_status(self.lock_status());
        self.greeter = Some(ui);
        self.sync_face_timer();
        self.sync_greeter_layout();
        self.break_grabs_for_lock();
        self.apply_keyboard_focus();
        self.release_held_keys("screen locked");
        if let Some(pointer) = self.seat.get_pointer() {
            let location = pointer.current_location();
            pointer.motion(
                self,
                None,
                &smithay::input::pointer::MotionEvent {
                    location,
                    serial: smithay::utils::SERIAL_COUNTER.next_serial(),
                    time: smithay::backend::input::InputTime::now(),
                },
            );
            pointer.frame(self);
        }
        self.queue_redraw();
    }

    pub fn wake_face_unlock(&mut self, trigger: crate::face_unlock::Trigger) {
        let allowed = self.greeter.as_ref().is_some_and(crate::greeter::GreeterUi::face_allowed);
        if !allowed
            || self.outputs_blanked
            || !self.session.face_unlock.config.lock_screen
            || !self.session.face_unlock.wants_start(std::time::Instant::now(), trigger)
        {
            return;
        }
        let Some(binary) = glide_config::facekey::binary() else {
            return;
        };
        let Some(sender) = self.face_sender() else {
            return;
        };
        match self.session.face_unlock.start(&binary, move |message| {
            let _ = sender.send(message);
        }) {
            Ok(()) => tracing::info!(?trigger, "face unlock is looking"),
            Err(err) => tracing::warn!("face unlock could not start {}: {err}", binary.display()),
        }
        self.sync_face_timer();
    }

    fn sync_face_timer(&mut self) {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        if let Some(token) = self.session.face_unlock.timer.take() {
            self.loop_handle.remove(token);
        }
        let Some(at) = self.session.face_unlock.due() else {
            return;
        };
        let armed = self.loop_handle.insert_source(Timer::from_deadline(at), |_, (), state| {
            state.session.face_unlock.timer = None;
            state.wake_face_unlock(crate::face_unlock::Trigger::Auto);
            TimeoutAction::Drop
        });
        match armed {
            Ok(token) => self.session.face_unlock.timer = Some(token),
            Err(err) => tracing::error!("failed to arm the face unlock timer: {err}"),
        }
    }

    fn face_sender(&mut self) -> Option<smithay::reexports::calloop::channel::Sender<crate::face_unlock::Message>> {
        use smithay::reexports::calloop::channel;
        if self.session.face_unlock.sender.is_none() {
            let (sender, receiver) = channel::channel::<crate::face_unlock::Message>();
            let inserted = self.loop_handle.insert_source(receiver, |event, (), state| {
                if let channel::Event::Msg(message) = event {
                    state.handle_face_message(&message);
                }
            });
            if let Err(err) = inserted {
                tracing::error!("failed to watch face unlock: {err}");
                return None;
            }
            self.session.face_unlock.sender = Some(sender);
        }
        self.session.face_unlock.sender.clone()
    }

    fn handle_face_message(&mut self, message: &crate::face_unlock::Message) {
        use crate::face_unlock::Outcome;
        let outcome = self.session.face_unlock.receive(message);
        self.sync_face_timer();
        match outcome {
            Outcome::Nothing => return,
            Outcome::Show(face) => {
                if let Some(greeter) = self.greeter.as_mut().filter(|greeter| greeter.is_lock()) {
                    greeter.set_face(face);
                    if face.is_none() {
                        greeter.reserve_face(false);
                    }
                }
            }
            Outcome::Rest => {
                if let Some(greeter) =
                    self.greeter.as_mut().filter(|greeter| greeter.face() == Some(crate::greeter::FaceState::Looking))
                {
                    greeter.set_face(None);
                }
            }
            Outcome::Unlock => {
                let Some(greeter) = self.greeter.as_mut().filter(|greeter| greeter.is_lock() && greeter.face_allowed())
                else {
                    tracing::info!("a face pass arrived after the lock screen stopped accepting one");
                    return;
                };
                tracing::info!("screen unlocked by face");
                greeter.set_face(Some(crate::greeter::FaceState::Recognised));
                self.unlock_screen();
            }
        }
        self.queue_redraw();
    }

    pub fn stop_face_unlock(&mut self, screen_off: bool) {
        let was_running = self.session.face_unlock.running();
        if screen_off {
            self.session.face_unlock.screen_off();
        } else {
            self.session.face_unlock.hold();
        }
        self.sync_face_timer();
        if !screen_off && !was_running {
            return;
        }
        if let Some(greeter) =
            self.greeter.as_mut().filter(|greeter| greeter.face() != Some(crate::greeter::FaceState::Recognised))
        {
            greeter.set_face(None);
        }
    }

    pub fn unlock_screen(&mut self) {
        self.session.face_unlock.end_lock();
        self.sync_face_timer();
        if let Some(greeter) = self.greeter.as_mut().filter(|greeter| greeter.is_lock()) {
            greeter.set_auth_success();
            greeter.leave();
            self.lock_password = None;
            if let Some(auth) = self.lock_auth.as_ref() {
                auth.end();
            }
            self.queue_redraw();
        }
    }

    #[must_use]
    pub fn shell_snapshot(&self) -> crate::shell_bus::Snapshot {
        crate::shell_bus::Snapshot {
            appearance: self.shell_palette.0,
            accent: self.shell_palette.1,
            language: crate::i18n::language().key(),
            animation_scale: f64::from(glide_theme::motion::scale()),
            reduced_motion: self.motion.respect_system && self.topbar.system_status().reduced_motion,
            font_family: self.font_family.clone().unwrap_or_default(),
            icon_theme: self.dock.icon_theme().unwrap_or_default(),
            locked: self.screen_locked(),
            active_workspace: self.active_workspace_index().and_then(|index| u32::try_from(index).ok()).unwrap_or(0),
        }
    }

    pub fn sync_shell_bus(&mut self) {
        if self.session.shell_bus.is_none() {
            return;
        }
        let snapshot = self.shell_snapshot();
        if let Some(handle) = self.session.shell_bus.as_mut() {
            handle.publish(snapshot);
        }
    }

    pub fn handle_shell_bus_event(&mut self, event: crate::shell_bus::Event) {
        match event {
            crate::shell_bus::Event::Token { pid, reply } => reply.send(self.mint_activation_token_for(pid, None)),
            crate::shell_bus::Event::Frame { pid } => {
                if self.session.framed_pids.register(pid, crate::framed::process_alive) {
                    tracing::info!(pid, "windows of this client get the shell's frame");
                    self.reconcile_space();
                    self.queue_redraw();
                }
            }
            crate::shell_bus::Event::Lock => self.lock_screen(),
            crate::shell_bus::Event::CopySecret { pid, secret, clear_after, reply } => {
                let allowed = self.holds_focus(pid);
                if allowed {
                    let private = self.session.password_prefs.private_clipboard;
                    self.place_secret(&secret, private, clear_after);
                }
                reply.send(allowed);
            }
            crate::shell_bus::Event::Osd(reading) => {
                self.session.osd.show(reading, std::time::Instant::now());
                self.queue_redraw();
            }
            crate::shell_bus::Event::QuickSettings(detail) => {
                if self.screen_locked() {
                    return;
                }
                if self.topbar.open_popup() != Some(crate::topbar::OpenPopup::QuickSettings) {
                    self.run_topbar_action(crate::topbar::TopbarAction::ToggleQuickSettings);
                }
                if let Some(detail) = detail {
                    self.run_qs_panel_action(crate::topbar::PanelAction::Open(detail));
                }
                self.queue_redraw();
            }
            crate::shell_bus::Event::Traits { pid, change } => self.change_window_traits(pid, &change),
        }
    }

    fn windows_of_pid(&self, pid: i32) -> Vec<(glide_layout::WindowId, GlideWindow)> {
        self.window_map
            .iter()
            .filter(|(_, window)| self.window_pid(window) == Some(pid))
            .map(|(id, window)| (*id, window.clone()))
            .collect()
    }

    pub fn change_window_traits(&mut self, pid: i32, change: &crate::window_traits::Change) {
        use crate::window_traits::Change;
        let before = self.session.window_traits.of(pid).is_some_and(|traits| traits.pip);
        let traits = self.session.window_traits.change(pid, change).clone();
        for (id, window) in self.windows_of_pid(pid) {
            match change {
                Change::Aspect(aspect) => crate::grabs::resize_grab::set_aspect_hint(&window, *aspect),
                Change::KeepAbove(_) => {
                    self.layout.set_keep_above(id, traits.above());
                }
                Change::PictureInPicture(on) if *on != before => self.picture_in_picture(pid, id, *on),
                Change::Blur(regions) => crate::content_blur::set_regions(&window, regions),
                Change::PictureInPicture(_) => {}
            }
        }
        self.reconcile_space();
        self.queue_redraw();
    }

    fn picture_in_picture(&mut self, pid: i32, id: glide_layout::WindowId, on: bool) {
        let Some(state) = self.layout.window_state(id).cloned() else { return };
        if on {
            let saved = crate::window_traits::Saved { frame: state.geometry, maximized: state.maximized };
            if let Some(traits) = self.session.window_traits.of_mut(pid) {
                traits.saved.insert(id, saved);
            }
            let aspect = self.session.window_traits.of(pid).and_then(|traits| traits.aspect);
            let content = state.content_geometry();
            let own = f64::from(content.size.width.max(1)) / f64::from(content.size.height.max(1));
            let least = self.window_map.get(&id).map_or((0, 0), |window| {
                let min = smithay::wayland::compositor::with_states(window_surface(window), |states| {
                    states.cached_state.get::<smithay::wayland::shell::xdg::SurfaceCachedState>().current().min_size
                });
                let insets = state.insets;
                (min.w + insets.left + insets.right, min.h + insets.top + insets.bottom)
            });
            let frame = crate::window_traits::pip_frame(self.layout.work_area_for_window(id), aspect, own, least);
            self.morph_geometry(id, |shell| {
                shell.layout.set_fullscreen(id, false);
                shell.layout.set_maximized(id, false);
                shell.layout.set_window_geometry(id, frame);
                shell.layout.set_keep_above(id, true);
                shell.layout.set_sticky(id, true);
            });
        } else {
            let saved = self.session.window_traits.of_mut(pid).and_then(|traits| traits.saved.remove(&id));
            let keep = self.session.window_traits.of(pid).is_some_and(|traits| traits.keep_above);
            self.morph_geometry(id, |shell| {
                shell.layout.set_sticky(id, false);
                shell.layout.set_keep_above(id, keep);
                if let Some(saved) = saved {
                    shell.layout.set_window_geometry(id, saved.frame);
                    if saved.maximized {
                        shell.layout.set_maximized(id, true);
                    }
                }
            });
        }
    }

    pub fn apply_window_traits(&mut self, id: glide_layout::WindowId) {
        let Some(window) = self.window_map.get(&id).cloned() else { return };
        let Some(traits) = self.window_pid(&window).and_then(|pid| self.session.window_traits.of(pid)).cloned() else {
            return;
        };
        crate::grabs::resize_grab::set_aspect_hint(&window, traits.aspect);
        crate::content_blur::set_regions(&window, &traits.blur);
        self.layout.set_keep_above(id, traits.above());
    }

    pub fn sync_session_hints(&mut self) {
        let (locked, idle) = (self.screen_locked(), self.idle.is_idle());
        self.notifications.set_locked(locked);
        let sharing = self.topbar.sharing_screen();
        self.notifications.set_sharing_quiet(sharing && self.notifications.policy().system.quiet_while_sharing);
        if let Some(logind) = self.session.logind.as_mut() {
            logind.set_locked(locked);
            logind.set_idle(idle);
            logind.settle_sleep(locked);
        }
        let active = locked || self.outputs_blanked;
        if let Some(screensaver) = self.session.screensaver.as_mut() {
            screensaver.set_active(active);
        }
    }

    pub fn tick_idle(&mut self) {
        use crate::{idle::Step, system_info::BatteryState};
        let holds = crate::idle::Holds {
            inhibited: self.is_idle_inhibited() || self.topbar.caffeinated(),
            casting: self.session.cast.keeps_awake(),
        };
        let under_lock =
            self.session_lock.is_some() || self.greeter.as_ref().is_some_and(crate::greeter::GreeterUi::is_lock);
        let on_battery =
            self.topbar.system_status().battery.is_some_and(|battery| battery.state == BatteryState::Discharging);
        for step in self.idle.poll(std::time::Instant::now(), holds, under_lock, on_battery).into_iter().flatten() {
            match step {
                Step::Blank => {
                    tracing::info!("idle timeout reached; blanking outputs");
                    self.begin_blank_fade();
                }
                Step::Lock if crate::greeter::pam::available() => {
                    tracing::info!("idle lock delay reached");
                    self.lock_screen();
                }
                Step::Lock => {
                    tracing::warn!("not locking on idle: PAM is unavailable, so the screen could not be unlocked");
                }
                Step::Suspend => {
                    tracing::info!(on_battery, "idle suspend timeout reached");
                    crate::system_info::suspend();
                }
            }
        }
    }

    fn begin_blank_fade(&mut self) {
        if glide_theme::motion::t4().is_zero() || self.outputs_blanked {
            self.set_outputs_blanked(true);
            return;
        }
        self.session.blank_fade = Some(std::time::Instant::now());
        self.queue_redraw();
    }

    pub fn tick_blank_fade(&mut self) -> bool {
        let Some(since) = self.session.blank_fade else {
            return false;
        };
        if !self.idle.is_idle() {
            self.session.blank_fade = None;
            self.queue_redraw();
            return false;
        }
        if since.elapsed() >= glide_theme::motion::t4() {
            self.session.blank_fade = None;
            self.set_outputs_blanked(true);
            return false;
        }
        true
    }

    #[must_use]
    pub fn blank_fade_alpha(&self) -> Option<f32> {
        let since = self.session.blank_fade?;
        let span = glide_theme::motion::t4();
        let progress = (since.elapsed().as_secs_f64() / span.as_secs_f64()).clamp(0.0, 1.0);
        Some(glide_theme::motion::ease_io(progress) as f32)
    }

    pub fn locked_power_key(&mut self) {
        use crate::greeter::PowerAction;
        let Some(greeter) = self.greeter.as_mut() else {
            tracing::info!("power key under an external screen locker; suspending");
            crate::system_info::suspend();
            return;
        };
        if greeter.armed() == Some(PowerAction::ShutDown) {
            self.greeter_power(PowerAction::ShutDown);
            return;
        }
        greeter.arm_power(PowerAction::ShutDown);
        self.queue_redraw();
    }

    pub fn confirm_greeter_power(&mut self) -> bool {
        let Some(action) = self.greeter.as_ref().and_then(crate::greeter::GreeterUi::confirmable) else {
            return false;
        };
        self.greeter_power(action);
        true
    }

    fn start_lock_auth(&self, user: &str) -> Option<crate::greeter::pam::Authenticator> {
        use crate::greeter::pam::{Authenticator, Reply};
        use smithay::reexports::calloop::channel;

        let (sender, receiver) = channel::channel::<Reply>();
        let inserted = self.loop_handle.insert_source(receiver, |event, (), state| {
            if let channel::Event::Msg(reply) = event {
                state.handle_lock_verdict(reply);
            }
        });
        if let Err(err) = inserted {
            tracing::error!("failed to watch the lock screen authenticator: {err}");
            return None;
        }
        Authenticator::start(user, move |reply| {
            let _ = sender.send(reply);
        })
        .inspect_err(|err| tracing::error!(?err, "failed to start the lock screen authenticator"))
        .ok()
    }

    pub fn adopt_changed_login_password(&mut self, password: &glide_ipc::keychain::Hidden) {
        use crate::greeter::pam::{Authenticator, Verdict};
        use smithay::reexports::calloop::channel;

        if password.is_empty() {
            return;
        }
        let user = crate::greeter::current_user(&self.topbar.system_status().user_name);
        let (sender, receiver) = channel::channel::<Verdict>();
        let offered = password.clone();
        let token = std::rc::Rc::new(std::cell::Cell::new(None));
        let own = token.clone();
        let inserted = self.loop_handle.insert_source(receiver, move |event, (), state| {
            let channel::Event::Msg(verdict) = event else {
                if let Some(token) = own.take() {
                    state.loop_handle.remove(token);
                }
                return;
            };
            if verdict != Verdict::Granted {
                tracing::info!("a changed login password did not pass PAM; the app keys keep their wrap");
                return;
            }
            let password = offered.clone();
            state.keychain(glide_ipc::keychain::Request::LoginPassword { password }, |_, response| {
                tracing::info!(?response, "the changed login password was offered to the app keys");
            });
        });
        match inserted {
            Ok(registered) => token.set(Some(registered)),
            Err(err) => {
                tracing::error!("failed to watch the changed login password check: {err}");
                return;
            }
        }
        match Authenticator::start(&user.username, move |reply| {
            let _ = sender.send(reply.verdict);
        }) {
            Ok(mut authenticator) => {
                authenticator.begin();
                if !authenticator.check(password.expose().to_owned()) {
                    tracing::warn!("the PAM worker stopped before the changed login password reached it");
                }
            }
            Err(err) => tracing::error!(?err, "failed to check the changed login password"),
        }
    }

    fn handle_lock_verdict(&mut self, reply: crate::greeter::pam::Reply) {
        use crate::{
            greeter::pam::Verdict,
            i18n::{Key, t},
        };
        if !self.lock_auth.as_ref().is_some_and(|auth| auth.is_current(reply.generation)) {
            tracing::debug!(generation = reply.generation, "ignoring a PAM result that belongs to an earlier lock");
            return;
        }
        let verdict = reply.verdict;
        if let Verdict::Ask { secret, text } = verdict {
            let queued = self
                .greeter
                .as_mut()
                .filter(|greeter| greeter.is_lock())
                .and_then(|greeter| greeter.on_question(secret, text));
            if let Some(answer) = queued
                && !self.lock_auth.as_ref().is_some_and(|auth| auth.answer(answer))
            {
                tracing::warn!("the lock screen authenticator stopped while asking a second question");
            }
            self.queue_redraw();
            return;
        }
        let password = self.lock_password.take();
        let Some(greeter) = self.greeter.as_mut().filter(|greeter| greeter.is_lock()) else {
            return;
        };
        match verdict {
            Verdict::Granted => {
                tracing::info!("screen unlocked");
                greeter.set_auth_success();
                greeter.leave();
                self.session.face_unlock.end_lock();
                self.sync_face_timer();
                if let Some(password) = password {
                    let password = glide_ipc::keychain::Hidden::new(password.as_str().to_owned());
                    self.keychain(glide_ipc::keychain::Request::LoginPassword { password }, |_, response| {
                        tracing::info!(?response, "the login password was offered to the app keys");
                    });
                }
            }
            Verdict::Denied(message) => {
                tracing::info!("lock screen authentication failed");
                greeter.set_auth_denied(message, t(Key::GreeterWrongPassword));
            }
            Verdict::Unavailable => {
                tracing::error!("lock screen authentication is unavailable");
                greeter.set_auth_error(t(Key::LockUnavailable).to_string(), false);
            }
            Verdict::Ask { .. } => {}
        }
        self.queue_redraw();
    }

    fn submit_lock_password(&mut self) {
        use crate::i18n::{Key, t};
        let Some(greeter) = self.greeter.as_mut() else {
            return;
        };
        match greeter.submit() {
            crate::greeter::Submit::Nothing => return,
            crate::greeter::Submit::Send(answer) => {
                if !self.lock_auth.as_ref().is_some_and(|auth| auth.answer(answer)) {
                    greeter.set_auth_error(t(Key::LockUnavailable).to_string(), false);
                }
                self.queue_redraw();
                return;
            }
            _ => {}
        }
        let queued = greeter.take_queued();
        self.lock_password = queued.as_ref().map(|password| zeroize::Zeroizing::new(password.clone()));
        let sent = queued.is_some_and(|password| self.lock_auth.as_ref().is_some_and(|auth| auth.check(password)));
        if !sent {
            greeter.set_auth_error(t(Key::LockUnavailable).to_string(), false);
        }
        self.stop_face_unlock(false);
        self.queue_redraw();
    }

    fn lock_status(&self) -> crate::greeter::GreeterStatus {
        let status = self.topbar.system_status();
        crate::greeter::GreeterStatus {
            battery: status.battery_pct.map(|pct| (pct, status.battery_charging)),
            wifi: (status.wifi_enabled && !status.wifi_ssid.is_empty()).then_some(status.wifi_level),
        }
    }

    fn lock_media(&self) -> Option<crate::greeter::LockMedia> {
        let media = self.topbar.media()?;
        let subtitle = [media.artist.trim(), media.source.trim()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        Some(crate::greeter::LockMedia {
            title: media.title.clone(),
            subtitle,
            playing: media.playing,
            accent: media.accent,
        })
    }

    fn lock_notices(&self) -> Option<crate::greeter::LockNotices> {
        let count = self.notifications.unread();
        if count == 0 && self.greeter.as_ref().is_some_and(|greeter| greeter.notice_count() == 0) {
            return None;
        }
        let mut apps: Vec<String> = Vec::new();
        for item in self.notifications.nc_items() {
            let app = item.app_name.trim().to_string();
            if !app.is_empty() && !apps.contains(&app) {
                apps.push(app);
            }
            if apps.len() == 3 {
                break;
            }
        }
        Some(crate::greeter::LockNotices { count, apps })
    }

    fn finish_unlock(&mut self) {
        self.session.face_unlock.end_lock();
        self.sync_face_timer();
        self.greeter = None;
        self.apply_keyboard_focus();
        self.reconcile_space();
        self.queue_redraw();
    }

    pub fn submit_greeter_password(&mut self) {
        use crate::greeter::{GreetdCommand, Submit};
        if self.greeter.as_ref().is_some_and(crate::greeter::GreeterUi::is_lock) {
            self.submit_lock_password();
            return;
        }
        let standalone = self.greeter_handle.is_none();
        let Some(greeter) = self.greeter.as_mut() else {
            return;
        };
        if greeter.is_unavailable() {
            greeter.set_unavailable();
            self.queue_redraw();
            return;
        }
        match greeter.submit() {
            Submit::Nothing => return,
            _ if standalone => {
                tracing::warn!("standalone greeter mode: simulating authentication success");
                greeter.take_queued();
                greeter.set_auth_success();
                greeter.leave();
                self.handoff = Some(crate::handoff::Handoff::arriving());
            }
            Submit::Send(password) => self.send_greetd(GreetdCommand::Respond(Some(password))),
            Submit::CreateSession(user) => self.send_greetd(GreetdCommand::CreateSession(user)),
            Submit::Queued => {}
        }
        self.queue_redraw();
    }

    pub fn greeter_cycle_user(&mut self) {
        let user = self.greeter.as_mut().and_then(crate::greeter::GreeterUi::cycle_user);
        if let Some(user) = user {
            self.send_greetd(crate::greeter::GreetdCommand::CreateSession(user));
            self.show_login_wallpaper();
            self.queue_redraw();
        }
    }

    pub fn greeter_select_user(&mut self, index: usize) {
        let user = self.greeter.as_mut().and_then(|greeter| greeter.select_user(index));
        if let Some(user) = user {
            self.send_greetd(crate::greeter::GreetdCommand::CreateSession(user));
            self.show_login_wallpaper();
            self.queue_redraw();
        }
    }

    pub fn greeter_power(&mut self, action: crate::greeter::PowerAction) {
        use crate::greeter::PowerAction;
        if let Some(greeter) = self.greeter.as_mut() {
            greeter.close_menus();
            greeter.power_started(action);
        }
        match action {
            PowerAction::Sleep => crate::system_info::suspend(),
            PowerAction::Restart => self.request_session_end(crate::power::PowerAction::Restart),
            PowerAction::ShutDown => self.request_session_end(crate::power::PowerAction::ShutDown),
        }
        self.queue_redraw();
    }

    pub fn tick_greeter(&mut self) -> bool {
        let locked = self.greeter.as_ref().is_some_and(crate::greeter::GreeterUi::is_lock);
        let lock_status = locked.then(|| self.lock_status());
        let media = if locked { self.lock_media() } else { None };
        let notices = locked.then(|| self.lock_notices()).flatten();
        let Some(greeter) = self.greeter.as_mut() else {
            return false;
        };
        if let Some(status) = lock_status {
            greeter.set_status(status);
            greeter.set_media(media);
            if let Some(notices) = notices {
                greeter.set_notices(notices);
            }
            if self.session.end.is_pending() {
                greeter.keep_toast();
            }
            let animating = greeter.tick();
            if greeter.finished_leaving() {
                self.finish_unlock();
                return true;
            }
            return animating;
        }
        let animating = greeter.tick();
        let covered = self.handoff.as_ref().is_none_or(crate::handoff::Handoff::fully_covered);
        if greeter.finished_leaving() && covered {
            self.loop_signal.stop();
        }
        animating
    }

    pub fn tick_login(&mut self) -> bool {
        let greeter = self.tick_greeter();
        let handoff = self.tick_handoff();
        greeter || handoff
    }

    pub fn tick_handoff(&mut self) -> bool {
        let Some(handoff) = self.handoff.as_mut() else {
            return false;
        };
        if handoff.tick() {
            return true;
        }
        self.handoff = None;
        self.queue_redraw();
        false
    }

    #[must_use]
    pub fn handoff_blocks_input(&self) -> bool {
        self.greeter.is_none() && self.handoff.as_ref().is_some_and(crate::handoff::Handoff::blocks_input)
    }

    pub fn start_recording(&mut self, target: crate::recording::Target, options: crate::recording::Options) {
        if self.session.recording.is_some() {
            self.stop_recording();
        }
        let now = glide_ui::clock::now();
        let target_output = target.output().clone();
        let session = crate::recording::Session::new(target, options, now);
        let path = session.path.display().to_string();
        self.session.recording = Some(session);
        self.topbar.set_recording(Some(now));
        self.sync_screen_capture();
        self.ipc_subscribers.broadcast(&glide_ipc::Event::RecordingStateChanged { active: true, path: Some(path) });
        self.queue_redraw_output(&target_output);
        self.sync_wake_timer();
    }

    pub fn stop_recording(&mut self) -> Option<PathBuf> {
        let recording = self.session.recording.take()?;
        let now = glide_ui::clock::now();
        let target_output = recording.output().clone();
        let recorded = recording.sink.is_some();
        let saved = recording.finish(now);
        self.topbar.set_recording(None);
        self.sync_screen_capture();
        let path_str = saved.path.display().to_string();
        self.ipc_subscribers
            .broadcast(&glide_ipc::Event::RecordingStateChanged { active: false, path: Some(path_str) });
        let path = saved.path.clone();
        self.session.recordings_saving.push((target_output.clone(), saved));
        if !recorded {
            let result = Err("nothing was recorded".into());
            self.handle_recording(&crate::recording::Finished { path: path.clone(), result });
        }
        self.queue_redraw_output(&target_output);
        self.sync_wake_timer();
        Some(path)
    }

    pub fn handle_recording(&mut self, finished: &crate::recording::Finished) {
        if self.session.recording.as_ref().is_some_and(|recording| recording.path == finished.path) {
            self.stop_recording();
        }
        let saving = &mut self.session.recordings_saving;
        let Some(at) = saving.iter().position(|(_, saved)| saved.path == finished.path) else {
            return;
        };
        let (output, saved) = saving.remove(at);
        if let Err(reason) = &finished.result {
            tracing::error!(%reason, path = %saved.path.display(), "the screen recording failed");
            self.notice_recording(crate::i18n::Key::NoticeRecordingFailed, reason, Vec::new());
            return;
        }
        self.session.last_recording = Some(saved.path.clone());
        if let Some(preview) = saved.preview
            && !self.screen_locked()
        {
            self.show_shot_preview(
                &output,
                saved.path.clone(),
                glide_shot::preview::PreviewKind::Recording { duration: saved.duration },
                preview,
            );
        }
        self.notice_recording_saved(&saved.path);
    }

    pub fn show_shot_preview(
        &mut self, output: &Output, path: PathBuf, kind: glide_shot::preview::PreviewKind,
        image: Arc<glide_shell::image::Image>,
    ) {
        let model = match kind {
            glide_shot::preview::PreviewKind::Screenshot { edit_snapshot } => {
                glide_shot::preview::Preview::screenshot(image, path, edit_snapshot)
            }
            glide_shot::preview::PreviewKind::Recording { duration } => {
                glide_shot::preview::Preview::recording(image, path, duration)
            }
        };
        let preview = crate::shot::FloatingPreview::new(output.clone(), model);
        self.session.shot_preview = Some(preview);
        self.queue_redraw_output(output);
        self.sync_wake_timer();
    }

    fn notice_recording_saved(&mut self, path: &Path) {
        use crate::i18n::{Key, t};
        let actions = vec![
            glide_notify::Action { key: crate::screenshot_ui::OPEN.into(), label: t(Key::ShotOpen).into() },
            glide_notify::Action { key: crate::screenshot_ui::SHOW.into(), label: t(Key::ShotShowInFolder).into() },
        ];
        self.notice_recording(Key::NoticeRecordingSaved, &path.display().to_string(), actions);
    }

    fn notice_recording(&mut self, summary: crate::i18n::Key, body: &str, actions: Vec<glide_notify::Action>) {
        let notice = glide_notify::Notification {
            id: RECORDING_NOTICE_ID,
            app_name: "Glide".to_string(),
            app_icon: if actions.is_empty() { "dialog-error".into() } else { body.to_string() },
            summary: crate::i18n::t(summary).to_string(),
            body: body.to_string(),
            actions,
            transient: true,
            timeout: Some(std::time::Duration::from_secs(5)),
            ..glide_notify::Notification::default()
        };
        self.notifications.push(&mut self.dock.icons, notice, true);
        self.refresh_topbar();
        self.queue_redraw();
    }

    #[must_use]
    pub fn share_output_size(output: &smithay::output::Output) -> (u32, u32) {
        output.current_mode().map_or((1920, 1080), |m| {
            let s = crate::backend::screenshot::upright_size((m.size.w, m.size.h), output.current_transform());
            (u32::try_from(s.0).unwrap_or(0), u32::try_from(s.1).unwrap_or(0))
        })
    }

    pub fn start_screen_share(&mut self, target: crate::screen_share::ShareTarget, cursor: bool) {
        let stream_id = self.session.next_share_id.max(1);
        self.session.next_share_id = stream_id + 1;
        let app_id = self.session.share_waiters.first().and_then(|w| w.app_id.clone());
        let options = crate::screen_share::ShareOptions { app_id: app_id.clone(), cursor, framerate: 60 };
        let grant =
            crate::screen_share::Grant { id: stream_id, app_id: app_id.clone(), target: target.clone(), cursor };
        crate::screen_share::remember(&mut self.session.share_grants, grant);
        let now = glide_ui::clock::now();
        let target_output = target.output().clone();
        let mut stream = crate::screen_share::Stream::new(stream_id, 0, target, options, now);
        stream.waiters.0 = self.session.share_waiters.drain(..).map(|waiter| waiter.stream).collect();
        let source_kind = stream.source_kind();
        self.session.screen_shares.push(stream);
        self.sync_screen_capture();
        self.ipc_subscribers.broadcast(&glide_ipc::Event::ScreenShareStateChanged {
            stream_id,
            active: true,
            source_kind: Some(source_kind),
            app_id,
        });
        self.queue_redraw_output(&target_output);
        self.sync_wake_timer();
    }

    pub fn handle_screen_share(&mut self, update: crate::screen_share::Update) {
        let Some(stream) = self.session.screen_shares.iter_mut().find(|stream| stream.id == update.stream_id) else {
            return;
        };
        match update.event {
            glide_cast::share::Event::Ready(node_id) => {
                stream.node_id = node_id;
                let size = stream.last_frame.as_ref().map_or((0, 0), |frame| (frame.width, frame.height));
                let answer = glide_ipc::Response::ScreenShareStarted(stream.info(size));
                for waiter in stream.waiters.0.drain(..) {
                    crate::ipc::reply(&waiter, &answer);
                }
                stream.running = false;
            }
            glide_cast::share::Event::Rate(fps) => stream.options.framerate = fps,
            glide_cast::share::Event::Running(running) => {
                stream.running = running;
                stream.missed = false;
                let output = stream.output().clone();
                if running {
                    self.queue_redraw_output(&output);
                }
            }
            glide_cast::share::Event::Failed(reason) => {
                tracing::error!(%reason, "screen sharing failed");
                for waiter in stream.waiters.0.drain(..) {
                    crate::shot::refuse(&waiter, &reason);
                }
                self.stop_screen_share(Some(update.stream_id));
            }
        }
    }

    pub fn stop_screen_share(&mut self, stream_id: Option<u64>) {
        if stream_id.is_none() && !self.session.share_waiters.is_empty() {
            self.cancel_share_picker();
            return;
        }
        let starting =
            self.session.screen_shares.iter().find(|stream| !stream.waiters.0.is_empty()).map(|stream| stream.id);
        let stream_id = stream_id.or(starting);
        let mut stopped = Vec::new();
        self.session.screen_shares.retain_mut(|stream| {
            let matches = stream_id.is_none_or(|id| stream.id == id);
            if matches {
                stopped.push(stream.id);
                if let Some(sink) = stream.sink.take() {
                    sink.stop();
                }
                false
            } else {
                true
            }
        });
        for id in stopped {
            self.ipc_subscribers.broadcast(&glide_ipc::Event::ScreenShareStateChanged {
                stream_id: id,
                active: false,
                source_kind: None,
                app_id: None,
            });
        }
        self.sync_screen_capture();
        self.sync_wake_timer();
    }

    pub fn stop_screen_shares_for_output(&mut self, output: &Output) {
        let mut stopped = Vec::new();
        self.session.screen_shares.retain_mut(|stream| {
            if stream.output() == output {
                stopped.push(stream.id);
                if let Some(sink) = stream.sink.take() {
                    sink.stop();
                }
                false
            } else {
                true
            }
        });
        for stream_id in &stopped {
            self.ipc_subscribers.broadcast(&glide_ipc::Event::ScreenShareStateChanged {
                stream_id: *stream_id,
                active: false,
                source_kind: None,
                app_id: None,
            });
        }
        self.sync_screen_capture();
        self.sync_wake_timer();
    }

    pub fn stop_all_screen_shares(&mut self) {
        let shares = std::mem::take(&mut self.session.screen_shares);
        for mut stream in shares {
            if let Some(sink) = stream.sink.take() {
                sink.stop();
            }
            self.ipc_subscribers.broadcast(&glide_ipc::Event::ScreenShareStateChanged {
                stream_id: stream.id,
                active: false,
                source_kind: None,
                app_id: None,
            });
        }
        self.sync_screen_capture();
        self.sync_wake_timer();
    }

    pub fn prune_window_from_shares(&mut self, window: &GlideWindow) {
        self.session.share_grants.retain_mut(|grant| grant.target.on_window_closed(window));
        let mut stopped = Vec::new();
        self.session.screen_shares.retain_mut(|stream| {
            if stream.on_window_closed(window) {
                true
            } else {
                stopped.push(stream.id);
                if let Some(sink) = stream.sink.take() {
                    sink.stop();
                }
                false
            }
        });
        for stream_id in &stopped {
            self.ipc_subscribers.broadcast(&glide_ipc::Event::ScreenShareStateChanged {
                stream_id: *stream_id,
                active: false,
                source_kind: None,
                app_id: None,
            });
        }
        if !stopped.is_empty() {
            self.sync_screen_capture();
            self.sync_wake_timer();
        }
    }

    pub fn tick_shot_preview(&mut self) -> bool {
        let now = glide_ui::clock::now();
        let (closed, animating, output) = {
            let Some(preview) = self.session.shot_preview.as_mut() else {
                return false;
            };
            preview.check_timeout(now);
            (preview.is_closed(now), preview.is_animating(now), preview.output.clone())
        };
        if closed {
            self.session.shot_preview = None;
            self.queue_redraw_output(&output);
            self.sync_wake_timer();
            return false;
        }
        if animating {
            self.queue_redraw_output(&output);
        }
        animating
    }
}

const ALERT_RECHECK: std::time::Duration = std::time::Duration::from_millis(250);

#[must_use]
pub fn night_light_fade_duration() -> std::time::Duration {
    glide_theme::motion::scaled(std::time::Duration::from_millis(1500))
}

const GAMMA_PERIOD: std::time::Duration = std::time::Duration::from_millis(16);

fn gamma_due(last: Option<std::time::Instant>, now: std::time::Instant, animating: bool) -> bool {
    !animating || last.is_none_or(|at| now.saturating_duration_since(at) >= GAMMA_PERIOD)
}

fn most_recent_of(
    windows: &[glide_layout::WindowId], recent: &[glide_layout::WindowId],
) -> Option<glide_layout::WindowId> {
    recent.iter().copied().find(|id| windows.contains(id)).or_else(|| windows.last().copied())
}

fn covers_output(frame: Rectangle<i32, Logical>, fullscreen: bool, output: Rectangle<i32, Logical>) -> bool {
    let center = Point::from((frame.loc.x + frame.size.w / 2, frame.loc.y + frame.size.h / 2));
    (fullscreen && output.contains(center)) || frame.contains_rect(output)
}

#[must_use]
pub fn logical_rect(rect: glide_layout::Rectangle) -> Rectangle<i32, Logical> {
    Rectangle::new(
        Point::from((rect.loc.x, rect.loc.y)),
        smithay::utils::Size::from((rect.size.width, rect.size.height)),
    )
}

#[must_use]
pub fn content_bounds(
    work_area: glide_layout::Rectangle, insets: glide_layout::Insets,
) -> smithay::utils::Size<i32, Logical> {
    smithay::utils::Size::from((
        (work_area.size.width - insets.width()).max(1),
        (work_area.size.height - insets.height()).max(1),
    ))
}

#[must_use]
pub fn tiled_edges(frame: glide_layout::Rectangle, area: glide_layout::Rectangle) -> [bool; 4] {
    let left = frame.loc.x == area.loc.x;
    let right = frame.loc.x + frame.size.width == area.loc.x + area.size.width;
    let top = frame.loc.y == area.loc.y;
    let bottom = frame.loc.y + frame.size.height == area.loc.y + area.size.height;
    if top && bottom && left != right { [left, right, true, true] } else { [false; 4] }
}

#[must_use]
pub fn locks_only(mods: smithay::input::keyboard::ModifiersState) -> smithay::input::keyboard::ModifiersState {
    smithay::input::keyboard::ModifiersState {
        caps_lock: mods.caps_lock,
        num_lock: mods.num_lock,
        ..Default::default()
    }
}

#[must_use]
pub const fn holds_modifiers(mods: &smithay::input::keyboard::ModifiersState) -> bool {
    mods.ctrl || mods.alt || mods.shift || mods.logo || mods.iso_level3_shift || mods.iso_level5_shift
}

fn layout_of<D: smithay::input::SeatHandler + 'static>(
    keyboard: &smithay::input::keyboard::KeyboardHandle<D>, data: &mut D,
) -> u32 {
    keyboard.with_xkb_state(data, |context| {
        context.xkb().lock().expect("single-threaded event loop, this lock is never poisoned").active_layout().0
    })
}

pub fn replace_modifiers<D: smithay::input::SeatHandler + 'static>(
    keyboard: &smithay::input::keyboard::KeyboardHandle<D>, data: &mut D,
    mods: smithay::input::keyboard::ModifiersState, keep_layout: bool,
) {
    let layout = keep_layout.then(|| layout_of(keyboard, data));
    if keyboard.set_modifier_state(mods) != 0 {
        keyboard.advertise_modifier_state(data);
    }
    if let Some(layout) = layout
        && layout_of(keyboard, data) != layout
    {
        keyboard.with_xkb_state(data, |mut context| context.set_layout(smithay::input::keyboard::Layout(layout)));
    }
}

pub fn release_keyboard<D: smithay::input::SeatHandler + 'static>(
    keyboard: &smithay::input::keyboard::KeyboardHandle<D>, data: &mut D,
) -> Option<(usize, bool)> {
    let held = keyboard.pressed_keys().len();
    let stuck = holds_modifiers(&keyboard.modifier_state());
    if held == 0 && !stuck {
        return None;
    }
    keyboard.release_source(data, smithay::input::keyboard::KeyboardSource::MAIN);
    replace_modifiers(keyboard, data, locks_only(keyboard.modifier_state()), true);
    Some((held, stuck))
}

fn set_state_flag(pending: &mut ToplevelState, flag: XdgState, wanted: bool) -> bool {
    if wanted == pending.states.contains(flag) {
        return false;
    }

    if wanted {
        pending.states.set(flag);
    } else {
        pending.states.unset(flag);
    }
    true
}

pub(crate) fn layout_size(window: &GlideWindow) -> glide_layout::Size {
    let size = window.geometry().size;
    glide_layout::Size::new(size.w, size.h)
}

pub(crate) fn toplevel_title_and_app_id(surface: &WlSurface) -> (Option<String>, Option<String>) {
    with_states(surface, |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|data| data.lock().ok())
            .map(|guard| (guard.title.clone(), guard.app_id.clone()))
            .unwrap_or_default()
    })
}

pub(crate) fn window_surface(window: &GlideWindow) -> &WlSurface {
    window.toplevel().expect("only Window::new_wayland_window is used, so toplevel() is always Some").wl_surface()
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    pub security_context: Option<smithay::wayland::security_context::SecurityContext>,
    pub identity: crate::identity::Identity,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

pub fn client_is_unrestricted(client: &smithay::reexports::wayland_server::Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_none_or(|state| state.security_context.is_none() && state.identity.flatpak.is_none())
}

impl FractionalScaleHandler for GlideState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        self.sync_surface_scale(&surface);
    }
}

const fn clock_tick(blanked: bool) -> std::time::Duration {
    if blanked { std::time::Duration::from_secs(5) } else { crate::qs_net::PAGE_TICK }
}

fn prefer_scale_of(output: &Output, states: &smithay::wayland::compositor::SurfaceData) {
    let scale = output.current_scale().fractional_scale();
    with_fractional_scale(states, |fractional| fractional.set_preferred_scale(scale));
}

pub const BATTERY_NOTICE_ID: u32 = u32::MAX - 3;
pub const RECORDING_NOTICE_ID: u32 = u32::MAX - 13;
const BATTERY_NOTICE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const BOGUS_PHYSICAL_SIZES: [(i32, i32); 6] = [(1600, 900), (1600, 1000), (160, 90), (160, 100), (16, 9), (16, 10)];
const LAPTOP_DIAGONAL_INCHES: f64 = 20.0;
const LAPTOP_TARGET_DPI: f64 = 135.0;
const DESKTOP_TARGET_DPI: f64 = 110.0;
const MIN_LOGICAL_WIDTH: f64 = 1024.0;
const MIN_LOGICAL_HEIGHT: f64 = 600.0;

#[must_use]
pub fn auto_output_scale(physical_mm: (i32, i32), mode_px: (i32, i32)) -> f64 {
    let (mm_w, mm_h) = physical_mm;
    let (px_w, px_h) = mode_px;
    if mm_w <= 0 || mm_h <= 0 || px_w <= 0 || px_h <= 0 {
        return 1.0;
    }
    if BOGUS_PHYSICAL_SIZES.contains(&(mm_w, mm_h)) || BOGUS_PHYSICAL_SIZES.contains(&(mm_h, mm_w)) {
        return 1.0;
    }
    let diagonal_in = f64::from(mm_w).hypot(f64::from(mm_h)) / 25.4;
    let diagonal_px = f64::from(px_w).hypot(f64::from(px_h));
    let target = if diagonal_in < LAPTOP_DIAGONAL_INCHES { LAPTOP_TARGET_DPI } else { DESKTOP_TARGET_DPI };
    let ideal = diagonal_px / diagonal_in / target;
    let candidate = if ideal >= 2.75 {
        3.0
    } else if ideal >= 1.75 {
        2.0
    } else if ideal >= 1.35 {
        1.5
    } else {
        1.0
    };
    [3.0, 2.0, 1.5]
        .into_iter()
        .filter(|scale| *scale <= candidate)
        .find(|scale| f64::from(px_w) / scale >= MIN_LOGICAL_WIDTH && f64::from(px_h) / scale >= MIN_LOGICAL_HEIGHT)
        .unwrap_or(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wake_that_fired_does_not_hold_back_the_others() {
        let base = std::time::Instant::now();
        let at = |ms| base + std::time::Duration::from_millis(ms);
        let next = |fired, wakes: &[u64]| super::WakeTimer::earliest_after(fired, wakes.iter().map(|ms| at(*ms)));
        let mut timer = super::WakeTimer { deadline: next(None, &[5, 9]), ..Default::default() };
        assert_eq!(timer.deadline, Some(at(5)), "a deadline that already passed still fires");
        timer.fire(false);
        assert!(timer.waits_for(None));
        assert_eq!(next(timer.fired, &[5, 9]), Some(at(9)), "a source that kept its old deadline is ignored");
        assert_eq!(next(timer.bars_fired, &[5]), None);
        timer.deadline = Some(at(20));
        timer.fire(true);
        assert_eq!(next(timer.fired, &[9]), Some(at(9)), "a step of the bars does not use up another wake");
        assert_eq!(next(timer.bars_fired, &[20, 30]), Some(at(30)));
    }

    #[test]
    fn a_wake_deadline_that_fired_is_not_armed_again_while_nothing_redraws_its_owner() {
        let due = std::time::Instant::now();
        let mut timer = WakeTimer::default();
        assert!(timer.waits_for(None), "nothing to arm at rest");
        assert!(!timer.waits_for(Some(due)), "a new deadline is armed");
        timer.deadline = Some(due);
        assert!(!timer.waits_for(None), "a withdrawn one is forgotten");
        timer.fire(false);
        let next = |wakes: &[std::time::Instant]| WakeTimer::earliest_after(timer.fired, wakes.iter().copied());
        assert!(
            timer.waits_for(next(&[due])),
            "a bar that is not drawn keeps its old deadline and must not spin the loop"
        );
        let later = due + std::time::Duration::from_secs(1);
        assert!(!timer.waits_for(next(&[due, later])), "the next deadline is armed");
    }

    #[test]
    fn show_desktop_returns_focus_to_the_most_recent_of_the_hidden_windows() {
        let [a, b, c] = [(); 3].map(|()| glide_layout::WindowId::next());
        assert_eq!(most_recent_of(&[a, b, c], &[b, a, c]), Some(b), "not the bottom of the stack");
        assert_eq!(most_recent_of(&[a, b], &[]), Some(b), "the top of the stack when nothing was used");
        assert_eq!(most_recent_of(&[], &[a]), None);
    }

    #[test]
    fn a_game_covers_the_output_when_fullscreen_or_borderless_over_all_of_it() {
        let rect = |x, y, w, h| Rectangle::<i32, Logical>::new(Point::from((x, y)), (w, h).into());
        let output = rect(0, 0, 1920, 1080);
        assert!(covers_output(output, true, output));
        assert!(covers_output(rect(0, 0, 1920, 1080), false, output), "a borderless window over the whole output");
        assert!(covers_output(rect(-2, -30, 1924, 1112), false, output), "a frame larger than the output");
        assert!(!covers_output(rect(0, 32, 1920, 1048), false, output), "a maximized window leaves the top bar");
        assert!(!covers_output(rect(1920, 0, 1920, 1080), true, output), "fullscreen on another output");
    }

    #[test]
    fn gamma_is_written_at_most_once_per_refresh_period() {
        let start = std::time::Instant::now();
        assert!(gamma_due(None, start, true), "the first frame of a fade is painted");
        assert!(!gamma_due(Some(start), start + GAMMA_PERIOD / 2, true), "a second loop pass in the frame waits");
        assert!(gamma_due(Some(start), start + GAMMA_PERIOD, true));
        assert!(gamma_due(Some(start), start + GAMMA_PERIOD / 2, false), "the final value is always painted");
    }

    mod keyboard_state {
        use super::super::{layout_of, release_keyboard, replace_modifiers};
        use smithay::backend::input::{InputTime, KeyState};
        use smithay::input::keyboard::{
            FilterResult, KeyboardHandle, Keycode, Keysym, Layout, ModifiersState, XkbConfig,
        };
        use smithay::input::{Seat, SeatHandler, SeatState};
        use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

        const SHIFT: u32 = 50;
        const A: u32 = 38;

        struct Probe {
            seat_state: SeatState<Self>,
        }

        impl SeatHandler for Probe {
            type KeyboardFocus = WlSurface;
            type PointerFocus = WlSurface;
            type TouchFocus = WlSurface;

            fn seat_state(&mut self) -> &mut SeatState<Self> {
                &mut self.seat_state
            }
        }

        impl smithay::wayland::pointer_constraints::PointerConstraintsHandler for Probe {}

        impl smithay::wayland::compositor::CompositorHandler for Probe {
            fn compositor_state(&mut self) -> &mut smithay::wayland::compositor::CompositorState {
                unreachable!("keyboard probes have no surfaces")
            }

            fn client_compositor_state<'a>(
                &self, _client: &'a smithay::reexports::wayland_server::Client,
            ) -> &'a smithay::wayland::compositor::CompositorClientState {
                unreachable!("keyboard probes have no clients")
            }

            fn commit(&mut self, _surface: &WlSurface) {}
        }

        fn keyboard() -> (Probe, Seat<Probe>, KeyboardHandle<Probe>) {
            let mut probe = Probe { seat_state: SeatState::new() };
            let mut seat = probe.seat_state.new_seat("probe");
            let config = XkbConfig { layout: "us,ua", ..XkbConfig::default() };
            let keyboard = seat.add_keyboard(config, 200, 25).expect("the us,ua keymap compiles");
            (probe, seat, keyboard)
        }

        fn key(probe: &mut Probe, keyboard: &KeyboardHandle<Probe>, code: u32, state: KeyState) -> Option<Keysym> {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            keyboard.input(probe, Keycode::new(code), state, serial, InputTime::now(), |_, _, handle| {
                FilterResult::Intercept(handle.modified_sym())
            })
        }

        #[test]
        fn a_shift_whose_release_was_lost_shifts_every_key_until_the_keyboard_is_released() {
            let (mut probe, _seat, keyboard) = keyboard();
            key(&mut probe, &keyboard, SHIFT, KeyState::Pressed);
            assert_eq!(key(&mut probe, &keyboard, A, KeyState::Pressed), Some(Keysym::A));
            key(&mut probe, &keyboard, A, KeyState::Released);
            assert_eq!(release_keyboard(&keyboard, &mut probe), Some((1, true)));
            assert_eq!(key(&mut probe, &keyboard, A, KeyState::Pressed), Some(Keysym::a));
            key(&mut probe, &keyboard, A, KeyState::Released);
            assert_eq!(release_keyboard(&keyboard, &mut probe), None, "nothing is held any more");
        }

        #[test]
        fn a_key_whose_release_was_lost_swallows_its_next_press_until_the_keyboard_is_released() {
            let (mut probe, _seat, keyboard) = keyboard();
            key(&mut probe, &keyboard, A, KeyState::Pressed);
            assert_eq!(key(&mut probe, &keyboard, A, KeyState::Pressed), None, "smithay absorbs a press of a held key");
            assert_eq!(release_keyboard(&keyboard, &mut probe), Some((1, false)));
            assert_eq!(key(&mut probe, &keyboard, A, KeyState::Pressed), Some(Keysym::a));
        }

        #[test]
        fn replacing_modifiers_keeps_the_layout_that_smithay_resets() {
            let (mut probe, _seat, keyboard) = keyboard();
            keyboard.with_xkb_state(&mut probe, |mut context| context.set_layout(Layout(1)));
            let num_lock = ModifiersState { num_lock: true, ..keyboard.modifier_state() };
            replace_modifiers(&keyboard, &mut probe, num_lock, true);
            assert_eq!(layout_of(&keyboard, &mut probe), 1);
            assert!(keyboard.modifier_state().num_lock);
            let off = ModifiersState { num_lock: false, ..keyboard.modifier_state() };
            replace_modifiers(&keyboard, &mut probe, off, false);
            assert_eq!(layout_of(&keyboard, &mut probe), 0, "set_modifier_state drops the locked layout");
        }
    }

    #[test]
    fn a_half_of_the_work_area_is_tiled_on_its_outer_edges_only() {
        let rect = glide_layout::Rectangle::from_loc_and_size;
        let area = rect(0, 32, 1920, 1048);
        assert_eq!(tiled_edges(rect(0, 32, 960, 1048), area), [true, false, true, true]);
        assert_eq!(tiled_edges(rect(960, 32, 960, 1048), area), [false, true, true, true]);
        assert_eq!(tiled_edges(area, area), [false; 4], "the full area is maximized, not tiled");
        assert_eq!(tiled_edges(rect(0, 100, 960, 900), area), [false; 4], "a window that only touches an edge floats");
    }

    #[test]
    fn auto_scale_picks_hidpi_for_dense_laptop_panels() {
        assert!((auto_output_scale((286, 179), (2560, 1600)) - 1.5).abs() < f64::EPSILON);
        assert!((auto_output_scale((302, 189), (2880, 1800)) - 2.0).abs() < f64::EPSILON);
        assert!((auto_output_scale((344, 194), (3840, 2160)) - 2.0).abs() < f64::EPSILON);
    }

    #[test]
    fn auto_scale_keeps_ordinary_desktop_monitors_at_one() {
        assert!((auto_output_scale((531, 299), (1920, 1080)) - 1.0).abs() < f64::EPSILON);
        assert!((auto_output_scale((597, 336), (2560, 1440)) - 1.0).abs() < f64::EPSILON);
        assert!((auto_output_scale((294, 165), (1920, 1080)) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn auto_scale_uses_fractional_for_27_inch_4k() {
        assert!((auto_output_scale((597, 336), (3840, 2160)) - 1.5).abs() < f64::EPSILON);
    }

    #[test]
    fn auto_scale_ignores_unknown_and_bogus_physical_sizes() {
        assert!((auto_output_scale((0, 0), (3840, 2160)) - 1.0).abs() < f64::EPSILON);
        assert!((auto_output_scale((160, 90), (3840, 2160)) - 1.0).abs() < f64::EPSILON);
        assert!((auto_output_scale((16, 10), (2560, 1600)) - 1.0).abs() < f64::EPSILON);
        assert!((auto_output_scale((1600, 900), (1920, 1080)) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn auto_scale_never_shrinks_the_logical_width_below_1024() {
        assert!((auto_output_scale((120, 75), (1920, 1200)) - 1.5).abs() < f64::EPSILON);
        assert!((auto_output_scale((100, 60), (1280, 800)) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn configure_bounds_leave_room_for_the_titlebar() {
        let work_area = glide_layout::Rectangle::from_loc_and_size(0, 34, 1920, 1046);
        let insets = glide_layout::Insets { top: 48, ..glide_layout::Insets::NONE };
        let bounds = content_bounds(work_area, insets);
        assert_eq!((bounds.w, bounds.h), (1920, 998));
        assert_eq!(content_bounds(work_area, glide_layout::Insets::NONE).h, 1046);
    }
}
