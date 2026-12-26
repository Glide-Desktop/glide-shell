#![allow(irrefutable_let_patterns)]

mod agent_prompt;
mod app_menu;
mod battery_alert;
mod bluetooth_agent;
mod dock_glue;
mod drag_assist;
mod face_unlock;
mod handlers;
mod launcher_entry;

mod autofill;
mod backend;
mod background_effect;
mod cast;
mod clip;
mod clipboard;
mod clipboard_history;
mod config;
mod content_blur;
mod cursor;
mod decoration;
mod disk_space;
mod dock_drop;
mod focus;
mod focus_policy;
mod focused_field;
mod force_quit;
mod framed;
mod gpu_log;
mod grabs;
mod hang;
mod headset;
mod identity;
mod idle;
mod input;
mod ipc;
mod keychain;
mod keychain_prompt;
mod launcher_glue;
mod layout_scope;
mod lid;
mod logging;
mod media_art;
mod mirror;
mod momentum;
mod netbird;
mod nm_agent;
mod ocr;
mod otp;
mod overview;
mod paint;
mod passwords_applet;
mod phone_applet;
mod polkit;
mod portal;
mod power;
mod privilege;
mod qr_scan;
mod qs_net;
mod recording;
mod removable;
mod screen_picker;
mod screen_share;
mod screencopy;
mod screenshot_ui;
mod session_end;
mod share_ui;
mod shell_bus;
mod shortcut_guard;
mod shot;
mod smooth_wheel;
mod snap;
mod snapshot;
mod sound;
pub mod spawn;
mod state;
mod sun;
mod super_keys;
mod surface_fade;
mod tiling;
mod tray;
mod wallpapers;
mod wifi_scan;
mod window;
mod window_traits;
mod xembed;
mod xwayland;

use smithay::{
    backend::session::libseat::LibSeatSession,
    reexports::{
        calloop::{EventLoop, LoopHandle, channel, ping},
        wayland_server::Display,
    },
};

use backend::tty::TtyData;
use glide_dock::{self as dock, preview as dock_preview};
use glide_greeter::{self as greeter, handoff};
use glide_launcher as launcher;
use glide_overlays::{find_cursor, layout_osd, osd, power_dialog, switcher};
#[cfg(test)]
use glide_services::test_bus;
use glide_services::{app_index, logind, oneshot, polkit_agent, polkit_helper, screensaver, x11_menus, xdg_autostart};
use glide_shell::{i18n, icon, raster};
pub use glide_system::{reap_child_processes, spawn_detached, spawn_shell_command, spawn_shell_command_with_env};
use glide_system::{status_hooks, system_info};
use glide_topbar::{self as topbar, global_menu, notifications};
pub use state::GlideState;

const USAGE: &str = "\
Usage: glide [OPTION]

The Glide Wayland compositor and desktop shell. Run it from a free virtual
terminal or through the `glide-session` wrapper of a display manager.

Options:
      --greeter   run as a greetd login screen instead of a desktop session
  -h, --help      show this help and exit
  -V, --version   show the version and exit

Settings come from the glide-configd service (org.glide.Config); `glidectl`
talks to a running session.";

#[derive(Debug, PartialEq, Eq)]
enum Cli {
    Run,
    Help,
    Version,
    Unknown(String),
}

fn cli(args: impl Iterator<Item = String>) -> Cli {
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Cli::Help,
            "-V" | "--version" => return Cli::Version,
            "--greeter" => {}
            _ => return Cli::Unknown(arg),
        }
    }
    Cli::Run
}

fn main() -> anyhow::Result<()> {
    match cli(std::env::args().skip(1)) {
        Cli::Run => {}
        Cli::Help => {
            println!("{USAGE}");
            return Ok(());
        }
        Cli::Version => {
            println!("glide {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Cli::Unknown(arg) => anyhow::bail!("unknown option `{arg}`\n\n{USAGE}"),
    }

    #[cfg(feature = "profile-with-tracy")]
    tracy_client::Client::start();
    profiling::register_thread!("Main");

    let _log_path = logging::init(logging::Mode::from_args(std::env::args().skip(1)));
    logging::install_panic_hook();

    if let Err(err) = run() {
        tracing::error!("fatal: {err:#}");
        return Err(err);
    }

    Ok(())
}

fn run() -> anyhow::Result<()> {
    let (session, notifier) = LibSeatSession::new()?;

    let mut event_loop = EventLoop::try_new()?;

    let display = Display::new()?;

    let mut state = GlideState::new(TtyData::new(session)?, event_loop.handle(), event_loop.get_signal(), display);

    state.handoff = handoff::Handoff::from_environment();

    let is_greeter = std::env::args().any(|arg| arg == "--greeter")
        || (std::env::var("GREETD_SOCK").is_ok() && std::env::var("GLIDE_SESSION").is_err());
    let config = if is_greeter { config::Config::with_defaults() } else { config::Config::load_or_default() };
    config.apply_to_state(&mut state);

    crate::backend::tty::init_tty(&mut event_loop, &mut state, notifier)?;

    state.device_added()?;

    crate::backend::tty::init_udev_monitor(&mut event_loop, &mut state)?;

    let ipc_server = ipc::init_ipc(&mut event_loop, &state.socket_name)?;

    warn_about_a_foreign_session();
    apply_session_environment(&state.socket_name);
    if let Some(server) = ipc_server.as_ref() {
        // SAFETY: as in `apply_session_environment`: main thread, before the event loop runs.
        unsafe { std::env::set_var("GLIDE_IPC_SOCK", server.socket_path()) };
    }

    let login_session = is_greeter || state.handoff.is_some();

    if is_greeter {
        tracing::info!("starting glide in greeter display manager mode");
        state.init_greeter(&mut event_loop)?;
        init_greeter_timer(&mut event_loop)?;
    } else {
        init_session_services(&mut event_loop, &mut state, &config)?;
    }

    let watchdog = MainLoopWatchdog::start(&event_loop.handle());
    let heartbeat = watchdog.as_ref().map(MainLoopWatchdog::heartbeat);

    event_loop.run(None, &mut state, move |state| {
        if let Some(heartbeat) = heartbeat.as_ref() {
            heartbeat.beat();
        }
        tick_event_loop(state);
    })?;

    tracing::info!("shutting down");
    drop(watchdog);
    if login_session {
        handoff::paint_console();
    }

    drop(ipc_server);

    Ok(())
}

fn tick_event_loop(state: &mut GlideState) {
    state.space.refresh();
    state.popups.cleanup();

    let login_animating = state.tick_login();
    let overview_animating = state.tick_overview();
    let hover_animating = state.any_button_hover_animating();
    let open_animating = state.any_window_open_animating();
    let fade_animating = state.any_surface_fading_in() || state.wallpaper_fading();
    let geometry_animating = state.any_window_geometry_animating();
    let snapshots_animating = state.snapshots.tick();
    let dock_autohide = state.update_dock_autohide();
    let dock_preview = state.sync_dock_preview();
    let dock_animating = dock_autohide || dock_preview || state.dock.is_animating();
    let launcher_animating = state.tick_launcher();
    let switcher_animating = state.tick_switcher();
    let power_dialog_animating = state.tick_power_dialog();
    let share_picker_animating = state.tick_share_picker();
    let toasts_animating = state.notifications.settle();
    let snap_animating = state.settle_snap_preview();
    let topbar_animating = state.topbar.is_animating();
    let flash_animating = state.screenshot_flash.tick(std::time::Instant::now());
    let osd_animating = state.session.osd.tick(std::time::Instant::now());
    let find_cursor_animating = state.session.find_cursor.tick(std::time::Instant::now());
    let wheel_animating = state.smooth_wheel_pending();
    let momentum_animating = state.momentum_pending();
    let shot_animating = state.tick_shot();
    let shot_preview_animating = state.tick_shot_preview();
    let polkit_animating = state.tick_polkit();
    let keychain_animating = state.tick_keychain_prompt();
    let night_light_animating = state.tick_night_light_fade();
    let blank_animating = state.tick_blank_fade();

    if toasts_animating
        || night_light_animating
        || blank_animating
        || polkit_animating
        || keychain_animating
        || shot_animating
        || shot_preview_animating
        || osd_animating
        || wheel_animating
        || momentum_animating
        || snap_animating
        || topbar_animating
        || overview_animating
        || hover_animating
        || open_animating
        || fade_animating
        || geometry_animating
        || snapshots_animating
        || dock_animating
        || launcher_animating
        || switcher_animating
        || power_dialog_animating
        || share_picker_animating
        || find_cursor_animating
        || flash_animating
        || login_animating
    {
        state.queue_animation_redraw();
    }
    state.sync_wake_timer();

    state.tick_idle();
    state.tick_session_end();
    state.tick_local_notifications();
    state.sync_session_hints();
    state.sync_shell_bus();
    let _ = state.display_handle.flush_clients();
}

const WATCHDOG_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
const WATCHDOG_PING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
const WATCHDOG_STALL_THRESHOLD: std::time::Duration = std::time::Duration::from_secs(5);
const WATCHDOG_REPEAT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Clone)]
struct MainLoopHeartbeat {
    epoch: std::time::Instant,
    last_beat_ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
    beats: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl MainLoopHeartbeat {
    fn new() -> Self {
        Self {
            epoch: std::time::Instant::now(),
            last_beat_ms: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            beats: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    fn beat(&self) {
        let elapsed = u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_beat_ms.store(elapsed, std::sync::atomic::Ordering::Release);
        self.beats.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn stalled_for(&self) -> std::time::Duration {
        let now_ms = u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX);
        let last_ms = self.last_beat_ms.load(std::sync::atomic::Ordering::Acquire);
        std::time::Duration::from_millis(now_ms.saturating_sub(last_ms))
    }

    fn count(&self) -> u64 {
        self.beats.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[derive(Clone, Copy)]
struct WatchdogConfig {
    check_interval: std::time::Duration,
    ping_interval: std::time::Duration,
    stall_threshold: std::time::Duration,
    repeat_interval: std::time::Duration,
}

struct MainLoopWatchdog {
    heartbeat: MainLoopHeartbeat,
    stop: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MainLoopWatchdog {
    fn start(loop_handle: &LoopHandle<'static, GlideState>) -> Option<Self> {
        let (ping_sender, ping_source) = match ping::make_ping() {
            Ok(pair) => pair,
            Err(err) => {
                tracing::warn!(target: "glide::watchdog", ?err, "failed to create main-loop watchdog ping");
                return None;
            }
        };
        let heartbeat = MainLoopHeartbeat::new();
        let beat_for_ping = heartbeat.clone();
        if let Err(err) = loop_handle.insert_source(ping_source, move |(), (), _state| {
            beat_for_ping.beat();
        }) {
            tracing::warn!(target: "glide::watchdog", ?err, "failed to register main-loop watchdog ping");
            return None;
        }

        let config = WatchdogConfig {
            check_interval: WATCHDOG_CHECK_INTERVAL,
            ping_interval: WATCHDOG_PING_INTERVAL,
            stall_threshold: WATCHDOG_STALL_THRESHOLD,
            repeat_interval: WATCHDOG_REPEAT_INTERVAL,
        };
        Self::spawn_with(
            heartbeat,
            config,
            move || ping_sender.ping(),
            |stalled, beats| {
                tracing::error!(
                    target: "glide::watchdog",
                    stalled_ms = u64::try_from(stalled.as_millis()).unwrap_or(u64::MAX),
                    beats,
                    "compositor main loop stalled"
                );
            },
            |stalled, beats| {
                tracing::warn!(
                    target: "glide::watchdog",
                    stalled_ms = u64::try_from(stalled.as_millis()).unwrap_or(u64::MAX),
                    beats,
                    "compositor main loop recovered from stall"
                );
            },
        )
    }

    fn spawn_with(
        heartbeat: MainLoopHeartbeat, config: WatchdogConfig, mut on_ping: impl FnMut() + Send + 'static,
        mut on_stall: impl FnMut(std::time::Duration, u64) + Send + 'static,
        mut on_recover: impl FnMut(std::time::Duration, u64) + Send + 'static,
    ) -> Option<Self> {
        let stop = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let thread_stop = std::sync::Arc::clone(&stop);
        let thread_heartbeat = heartbeat.clone();

        let thread = std::thread::Builder::new()
            .name("glide-watchdog".into())
            .spawn(move || {
                let (lock, cvar) = &*thread_stop;
                let mut stall_started: Option<std::time::Instant> = None;
                let mut last_report: Option<std::time::Instant> = None;

                let mut stopped = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                while !*stopped {
                    let (guard, _) = cvar
                        .wait_timeout(stopped, config.check_interval)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    stopped = guard;
                    if *stopped {
                        break;
                    }
                    drop(stopped);

                    let now = std::time::Instant::now();
                    let stalled = thread_heartbeat.stalled_for();
                    if stalled >= config.ping_interval {
                        on_ping();
                    }
                    if stalled > config.stall_threshold {
                        let _ = stall_started.get_or_insert_with(|| now.checked_sub(stalled).unwrap_or(now));
                        if last_report.is_none_or(|at| now.saturating_duration_since(at) >= config.repeat_interval) {
                            on_stall(stalled, thread_heartbeat.count());
                            last_report = Some(now);
                        }
                    } else if let Some(started) = stall_started.take() {
                        last_report = None;
                        on_recover(now.saturating_duration_since(started), thread_heartbeat.count());
                    }

                    stopped = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            })
            .map_err(|err| {
                tracing::warn!(target: "glide::watchdog", ?err, "failed to spawn main-loop watchdog thread");
            })
            .ok()?;

        Some(Self { heartbeat, stop, thread: Some(thread) })
    }

    fn heartbeat(&self) -> MainLoopHeartbeat {
        self.heartbeat.clone()
    }
}

impl Drop for MainLoopWatchdog {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.stop;
        *lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        cvar.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn init_session_services(
    event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState, config: &config::Config,
) -> anyhow::Result<()> {
    spawn_xwayland_satellite();
    update_session_managers_environment();
    if config.general.polkit_agent {
        init_polkit_agent(event_loop, state);
    }
    init_topbar_clock(event_loop, state)?;
    init_system_status(event_loop);
    init_quick_settings_network(event_loop);
    init_notifications(event_loop, state);
    init_media(event_loop, state);
    init_app_menu(event_loop, state);
    init_dock_services(event_loop, state);
    init_logind(event_loop, state);
    init_screensaver(event_loop, state);
    spawn_autostart(&config.general.autostart);
    if config.general.xdg_autostart {
        xdg_autostart::spawn_all(glide_config::autostart::Provided::detect(config.general.polkit_agent));
    }
    init_shell_bus(event_loop, state);
    init_settings(event_loop);
    init_bluetooth_agent(event_loop);
    init_network_agent(event_loop);
    init_disk_space(event_loop);
    init_removable(event_loop);
    init_netbird(event_loop, state);
    init_headset(event_loop);
    init_phone(event_loop);
    init_keychain(event_loop, state);
    init_clipboard_history(event_loop, state);
    init_cast(event_loop, state);
    init_screen_share(event_loop, state);
    if !greeter::pam::available() {
        tracing::warn!("PAM is unavailable: the screen will not lock on idle, and a manual lock cannot be undone");
    }
    Ok(())
}

fn init_settings(event_loop: &mut EventLoop<'static, GlideState>) {
    let (send, receiver) = sink::<glide_app::config::Values>("the settings");
    glide_app::config::watch_with(glide_ipc::config::SHELL, move |values| {
        send(values);
        true
    });
    watch(event_loop, receiver, "the settings channel", |state, values| match config::Config::from_values(&values) {
        Ok(config) if config != state.session.config => {
            config.apply_to_state(state);
            state.queue_redraw();
        }
        Ok(_) => {}
        Err(err) => tracing::warn!("the settings changed into something unreadable ({err}); keeping the running ones"),
    });
    follow_namespace(event_loop, glide_config::passwords::NAMESPACE, |state, values| {
        state.session.password_prefs = glide_config::passwords::Prefs::from_values(&values);
    });
    follow_namespace(event_loop, glide_config::pins::NAMESPACE, |state, values| {
        let Some(pins) = glide_config::pins::from_values(&values).map(config::dock_items) else { return };
        if state.session.pins.as_ref() != Some(&pins) {
            state.session.pins = Some(pins);
            state.session.config.clone().apply_to_state(state);
            state.queue_redraw();
        }
    });
    follow_namespace(event_loop, glide_config::permissions::NAMESPACE, |state, values| {
        state.session.gate.replace(glide_config::permissions::Permissions::from_values(&values));
    });
}

fn follow_namespace(
    event_loop: &mut EventLoop<'static, GlideState>, namespace: &'static str,
    apply: impl FnMut(&mut GlideState, glide_app::config::Values) + 'static,
) {
    let (send, receiver) = sink::<glide_app::config::Values>(namespace);
    glide_app::config::watch_with(namespace, move |values| {
        send(values);
        true
    });
    watch(event_loop, receiver, namespace, apply);
}

fn init_shell_bus(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    let (send, receiver) = sink::<shell_bus::Event>("a shell bus request");
    match shell_bus::start(state.shell_snapshot(), send) {
        Ok(handle) => state.session.shell_bus = Some(handle),
        Err(err) => {
            tracing::warn!("{} is unavailable ({err}); apps follow the settings service alone", glide_app::BUS_NAME);
            return;
        }
    }
    watch(event_loop, receiver, "the shell bus channel", GlideState::handle_shell_bus_event);
}

fn init_screensaver(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    let (send, receiver) = sink::<screensaver::Event>("a screen saver request");
    match screensaver::start(send) {
        Ok(handle) => state.session.screensaver = Some(handle),
        Err(err) => {
            tracing::warn!(
                "{} is unavailable ({err}); browsers and video players cannot keep the screen on",
                screensaver::BUS_NAME
            );
            return;
        }
    }
    watch(event_loop, receiver, "the screen saver channel", GlideState::handle_screensaver_event);
}

fn init_bluetooth_agent(event_loop: &mut EventLoop<'static, GlideState>) {
    let (send, receiver) = sink::<bluetooth_agent::Event>("a Bluetooth pairing request");
    if let Err(err) = bluetooth_agent::start(send) {
        tracing::warn!("the Bluetooth pairing agent is unavailable ({err}); devices that need a code cannot pair");
        return;
    }
    watch(event_loop, receiver, "the Bluetooth agent channel", GlideState::handle_bluetooth_agent);
}

fn init_removable(event_loop: &mut EventLoop<'static, GlideState>) {
    let (send, receiver) = sink::<removable::Event>("a removable drive event");
    if let Err(err) = removable::start(send) {
        tracing::info!("removable drives are not announced ({err}); is udisks2 installed?");
        return;
    }
    watch(event_loop, receiver, "the removable drive channel", GlideState::handle_removable);
}

fn init_netbird(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    if !glide_netbird::installed() {
        return;
    }
    let (send, receiver) = sink::<netbird::Event>("a NetBird update");
    if watch(event_loop, receiver, "the NetBird channel", GlideState::handle_netbird) {
        state.start_netbird(send);
    }
}

fn init_headset(event_loop: &mut EventLoop<'static, GlideState>) {
    let (send, receiver) = sink::<headset::Event>("a headset event");
    if watch(event_loop, receiver, "the headset channel", GlideState::handle_headset) {
        let send = std::sync::Arc::new(send);
        headset::start(move |event| send(event));
    }
}

fn init_phone(event_loop: &mut EventLoop<'static, GlideState>) {
    let (send, receiver) = sink::<Option<glide_topbar::phone::PhoneState>>("a phone state update");
    let (presenter, events) = sink::<phone_applet::PresenterEvent>("a presenter update");
    watch(event_loop, events, "the presenter channel", GlideState::handle_presenter);
    if watch(event_loop, receiver, "the phone channel", GlideState::handle_phone) {
        phone_applet::start(send, presenter);
    }
}

fn init_keychain(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    let (send, receiver) = sink::<glide_ipc::keychain::Envelope<glide_ipc::keychain::Response>>("a keychain reply");
    if !watch(event_loop, receiver, "the keychain channel", GlideState::handle_keychain) {
        return;
    }
    match keychain::Keychain::start(send) {
        Ok(keychain) => {
            state.session.keychain = keychain;
            state.sync_passwords_applet();
        }
        Err(err) => tracing::warn!(%err, "the keychain link is unavailable; saved passwords cannot be filled"),
    }
}

fn init_clipboard_history(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    let (send, receiver) = sink::<clipboard_history::Event>("a clipboard record");
    if watch(event_loop, receiver, "the clipboard history channel", GlideState::handle_clipboard_history) {
        clipboard_history::start(state, send);
    }
}

fn init_cast(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    let (send, receiver) = sink::<cast::Event>("a screen mirroring event");
    if watch(event_loop, receiver, "the screen mirroring channel", GlideState::handle_cast) {
        state.session.cast.attach(std::sync::Arc::new(send));
    }
}

fn init_screen_share(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    let (send, receiver) = sink::<screen_share::Update>("a screen sharing event");
    if watch(event_loop, receiver, "the screen sharing channel", GlideState::handle_screen_share) {
        state.session.share_report = Some(std::sync::Arc::new(send));
    }
    let (send, receiver) = sink::<recording::Finished>("a finished recording");
    if watch(event_loop, receiver, "the recording channel", |state, finished| state.handle_recording(&finished)) {
        state.session.recording_report = Some(std::sync::Arc::new(send));
    }
}

fn init_disk_space(event_loop: &mut EventLoop<'static, GlideState>) {
    let (send, receiver) = sink::<disk_space::Low>("a low disk space warning");
    disk_space::start(send);
    watch(event_loop, receiver, "the disk space channel", GlideState::handle_low_disk);
}

fn init_polkit_agent(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    let (reports, report_channel) = sink::<polkit::Attempt>("a polkit helper report");
    if !watch(event_loop, report_channel, "the polkit helper channel", GlideState::handle_polkit_report) {
        return;
    }
    state.session.polkit.attach(reports);
    let (send, receiver) = sink::<polkit_agent::Event>("a polkit authentication request");
    if let Err(err) = polkit_agent::start(send) {
        tracing::warn!("the polkit agent is unavailable ({err}); privileged actions cannot ask for a password");
        return;
    }
    watch(event_loop, receiver, "the polkit agent channel", GlideState::handle_polkit);
}

fn init_network_agent(event_loop: &mut EventLoop<'static, GlideState>) {
    let (send, receiver) = sink::<nm_agent::Event>("a network secret request");
    if let Err(err) = nm_agent::start(send) {
        tracing::warn!("the network secret agent is unavailable ({err}); saved networks cannot ask for a password");
        return;
    }
    watch(event_loop, receiver, "the network agent channel", GlideState::handle_network_agent);
}

fn init_logind(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    let (send, receiver) = sink::<logind::LoginEvent>("a logind lock request");
    let (handle, locked_at_start) = match logind::start(send) {
        Ok(started) => started,
        Err(err) => {
            tracing::warn!(?err, "failed to spawn the logind listener");
            return;
        }
    };
    state.session.logind = Some(handle);
    watch(event_loop, receiver, "the logind channel", |state, event| match event {
        logind::LoginEvent::Lock => state.lock_screen(),
        logind::LoginEvent::Sleep => {
            state.stop_face_unlock(true);
            state.lock_screen();
        }
        logind::LoginEvent::Unlock => state.unlock_screen(),
        logind::LoginEvent::Wake => {
            state.release_held_keys("woke from sleep");
            state.session.wifi_scan.wake(std::time::Instant::now());
        }
    });
    if locked_at_start.recv_timeout(logind::STARTUP_WAIT).unwrap_or(false) {
        state.lock_screen();
    }
}

fn init_topbar_clock(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) -> anyhow::Result<()> {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

    state.refresh_topbar();
    state.sync_topbar_layout();
    state.keep_launcher_catalogue();

    event_loop
        .handle()
        .insert_source(Timer::from_duration(std::time::Duration::from_secs(1)), |_, (), state| {
            reap_child_processes();
            let clock = state.refresh_topbar();
            let expired = state.notifications.tick();
            state.tick_wallpaper();
            let night = state.tick_night_light();
            let appearance = state.tick_appearance_schedule();
            let plates = state.tick_icon_plates();
            let netbird = state.tick_netbird();
            let dock_icons = state.dock.icons.expire_missing();
            let shell_icons = state.launcher_icons.expire_missing();
            if shell_icons {
                state.forget_launcher_catalogue();
            }
            state.keep_launcher_catalogue();
            state.tick_keychain_idle(std::time::Instant::now());
            if clock || expired || night || appearance || plates || netbird || dock_icons || shell_icons {
                state.queue_redraw();
            }
            TimeoutAction::ToDuration(std::time::Duration::from_secs(1))
        })
        .map_err(|err| anyhow::anyhow!("failed to start the topbar clock: {err}"))?;
    Ok(())
}

fn init_greeter_timer(event_loop: &mut EventLoop<'static, GlideState>) -> anyhow::Result<()> {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

    event_loop
        .handle()
        .insert_source(Timer::from_duration(std::time::Duration::from_secs(1)), |_, (), state| {
            reap_child_processes();
            if state.tick_greeter() {
                state.queue_redraw();
            }
            TimeoutAction::ToDuration(std::time::Duration::from_secs(1))
        })
        .map_err(|err| anyhow::anyhow!("failed to start greeter timer: {err}"))?;
    Ok(())
}

fn sink<T: Send + 'static>(what: &'static str) -> (impl Fn(T) + Send + Sync + 'static, channel::Channel<T>) {
    let (sender, receiver) = channel::channel::<T>();
    let sender = std::sync::Mutex::new(sender);
    let send = move |value: T| {
        let Ok(sender) = sender.lock() else {
            return;
        };
        if let Err(err) = sender.send(value) {
            tracing::debug!("dropping {what}, the compositor is gone: {err}");
        }
    };
    (send, receiver)
}

fn watch<T: 'static>(
    event_loop: &mut EventLoop<'static, GlideState>, receiver: channel::Channel<T>, what: &'static str,
    mut handle: impl FnMut(&mut GlideState, T) + 'static,
) -> bool {
    let inserted = event_loop.handle().insert_source(receiver, move |event, (), state| {
        if let channel::Event::Msg(value) = event {
            handle(state, value);
        }
    });
    match inserted {
        Ok(_) => true,
        Err(err) => {
            tracing::error!("failed to watch {what}: {err}");
            false
        }
    }
}

fn init_system_status(event_loop: &mut EventLoop<'static, GlideState>) {
    let (send, receiver) = sink::<system_info::SystemStatus>("a system status sample");
    system_info::start_poller(send);
    if watch(event_loop, receiver, "the system status channel", GlideState::handle_system_status) {
        status_hooks::start();
    }
}

fn init_quick_settings_network(event_loop: &mut EventLoop<'static, GlideState>) {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

    let (send, receiver) = sink::<qs_net::NetEvent>("a network panel update");
    qs_net::install(send);
    watch(event_loop, receiver, "the network panel channel", GlideState::handle_net_event);
    GlideState::refresh_quick_settings_lists();

    let rescan = event_loop.handle().insert_source(Timer::from_duration(qs_net::PAGE_TICK), |_, (), state| {
        state.tick_network_scans();
        TimeoutAction::ToDuration(qs_net::PAGE_TICK)
    });
    if let Err(err) = rescan {
        tracing::error!("failed to start the network panel rescan timer: {err}");
    }
}

fn init_notifications(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    state.notifications.load_senders(glide_config::senders::Senders::load());
    start_notification_icons(event_loop, state);
    let (send, receiver) = sink::<glide_notify::NotifyEvent>("a notification");
    if watch(event_loop, receiver, "the notification channel", GlideState::handle_notify_event) {
        start_notifications(&event_loop.handle(), state, std::sync::Arc::new(send), 0);
    }
}

fn notify_retry_delay(failures: u32) -> std::time::Duration {
    std::time::Duration::from_secs(2u64 << failures.min(5)).min(std::time::Duration::from_mins(1))
}

fn start_notifications(
    handle: &LoopHandle<'static, GlideState>, state: &mut GlideState, sink: glide_notify::Sink, failures: u32,
) {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

    let err = match glide_notify::start(sink.clone()) {
        Ok(notify) => {
            state.notifications.attach(notify);
            return;
        }
        Err(err) => err,
    };
    let failures = failures.saturating_add(1);
    let delay = notify_retry_delay(failures);
    if failures == 1 {
        tracing::warn!(
            "notifications are unavailable ({err}); another daemon may own {}, or there is no session bus. \
             Trying again every {delay:?} or so",
            glide_notify::BUS_NAME
        );
    } else {
        tracing::debug!("notifications are still unavailable ({err}); trying again in {delay:?}");
    }
    let again = handle.clone();
    let scheduled = handle.insert_source(Timer::from_duration(delay), move |_, (), state| {
        start_notifications(&again, state, sink.clone(), failures);
        TimeoutAction::Drop
    });
    if let Err(err) = scheduled {
        tracing::error!("failed to schedule another try at serving notifications: {err}");
    }
}

fn start_notification_icons(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    let (send, receiver) = sink::<(u32, u64, Option<Vec<u8>>)>("a notification icon");
    let watched = watch(event_loop, receiver, "the notification icon channel", |state, (id, ticket, icon)| {
        state.handle_notification_icon(id, ticket, icon);
    });
    if !watched {
        return;
    }
    let (jobs, queue) = std::sync::mpsc::channel::<crate::notifications::IconJob>();
    let spawned = std::thread::Builder::new().name("glide-notify-icons".into()).spawn(move || {
        for job in queue {
            send((job.id, job.ticket, job.render()));
        }
    });
    match spawned {
        Ok(_) => state.notifications.attach_icon_worker(jobs),
        Err(err) => tracing::warn!("notification images will load on the compositor thread: {err}"),
    }
}

const MEDIA_STABLE: std::time::Duration = std::time::Duration::from_mins(1);

fn media_retry_delay(failures: u32) -> std::time::Duration {
    std::time::Duration::from_secs(2u64 << failures.min(5)).min(MEDIA_STABLE)
}

fn start_media(handle: &LoopHandle<'static, GlideState>, state: &mut GlideState, failures: u32) {
    let (send, receiver) = sink::<glide_media::MediaEvent>("a media update");
    let media = match glide_media::start(std::sync::Arc::new(send)) {
        Ok(media) => media,
        Err(err) => {
            let failures = failures.saturating_add(1);
            tracing::warn!(
                "media players are unavailable ({err}); is there a session bus? Trying again in {:?}",
                media_retry_delay(failures)
            );
            retry_media(handle, failures);
            return;
        }
    };
    let started = std::time::Instant::now();
    let restart = handle.clone();
    let mut closed = false;
    let inserted = handle.insert_source(receiver, move |event, (), state| match event {
        channel::Event::Msg(event) => state.handle_media_event(event),
        channel::Event::Closed if !closed => {
            closed = true;
            state.media = None;
            state.handle_media_event(glide_media::MediaEvent::Gone);
            let failures = if started.elapsed() >= MEDIA_STABLE { 0 } else { failures.saturating_add(1) };
            tracing::warn!("the media player link stopped; starting it again in {:?}", media_retry_delay(failures));
            retry_media(&restart, failures);
        }
        channel::Event::Closed => {}
    });
    match inserted {
        Ok(_) => state.media = Some(media),
        Err(err) => tracing::error!("failed to watch the media channel: {err}"),
    }
}

fn retry_media(handle: &LoopHandle<'static, GlideState>, failures: u32) {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

    let again = handle.clone();
    let scheduled = handle.insert_source(Timer::from_duration(media_retry_delay(failures)), move |_, (), state| {
        start_media(&again, state, failures);
        TimeoutAction::Drop
    });
    if let Err(err) = scheduled {
        tracing::error!("failed to schedule a media restart: {err}");
    }
}

fn init_media(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    start_media(&event_loop.handle(), state, 0);

    let (send, receiver) = sink::<(String, media_art::DecodedArt)>("decoded cover art");
    let Some(worker) = media_art::start(move |url, art| send((url, art))) else {
        return;
    };
    if watch(event_loop, receiver, "the cover art channel", |state, (url, art)| state.handle_media_art(&url, art)) {
        state.media_art.attach(worker);
    }
}

fn init_dock_services(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    let (send, receiver) = sink::<app_index::Reply>("a desktop entry lookup");
    let worker = app_index::start(send);
    if watch(event_loop, receiver, "the desktop entry index", GlideState::handle_app_index)
        && let Some(worker) = worker
    {
        state.app_directory.attach(worker);
    }

    let (send, receiver) = sink::<(String, launcher_entry::EntryUpdate)>("a launcher entry update");
    if let Err(err) = launcher_entry::start(move |desktop_id, update| send((desktop_id, update))) {
        tracing::warn!("dock badges are unavailable ({err}); is there a session bus?");
        return;
    }
    watch(event_loop, receiver, "the launcher entry channel", |state, (desktop_id, update)| {
        state.handle_launcher_entry(&desktop_id, &update);
    });
}

fn init_app_menu(event_loop: &mut EventLoop<'static, GlideState>, state: &mut GlideState) {
    let (send, receiver) = sink::<glide_appmenu::AppMenuEvent>("an app menu update");
    match glide_appmenu::start(std::sync::Arc::new(send), state.app_menus.registrar) {
        Ok(handle) => state.app_menus.handle = Some(handle),
        Err(err) => {
            tracing::warn!("the global menu is unavailable ({err}); is there a session bus?");
            return;
        }
    }
    watch(event_loop, receiver, "the app menu channel", GlideState::handle_app_menu_event);
}

const STALE_SESSION_VARS: &[&str] = &["DISPLAY", "XAUTHORITY", "GNOME_SETUP_DISPLAY", "WAYLAND_SOCKET"];

fn session_environment(socket_name: &std::ffi::OsStr) -> Vec<(&'static str, std::ffi::OsString)> {
    let mut vars: Vec<(&'static str, std::ffi::OsString)> = vec![
        ("WAYLAND_DISPLAY", socket_name.to_os_string()),
        ("XDG_SESSION_TYPE", "wayland".into()),
        ("XDG_CURRENT_DESKTOP", "Glide".into()),
        ("XDG_SESSION_DESKTOP", "glide".into()),
    ];
    let inherited = (std::env::var_os("XCURSOR_THEME").is_some(), std::env::var_os("XCURSOR_SIZE").is_some());
    vars.extend(cursor_environment(cursor::configured_theme(), cursor::configured_size(), inherited));
    vars
}

fn cursor_environment(
    theme: Option<String>, size: Option<u32>, (theme_inherited, size_inherited): (bool, bool),
) -> Vec<(&'static str, std::ffi::OsString)> {
    let theme = theme.or_else(|| (!theme_inherited).then(|| "default".to_string()));
    let size = size.map(|size| size.to_string()).or_else(|| (!size_inherited).then(|| "24".to_string()));
    let mut vars = Vec::new();
    if let Some(theme) = theme {
        vars.push(("XCURSOR_THEME", theme.into()));
    }
    if let Some(size) = size {
        vars.push(("XCURSOR_SIZE", size.into()));
    }
    vars
}

fn apply_session_environment(socket_name: &std::ffi::OsStr) {
    // SAFETY: called once on the main thread before the event loop runs. The threads started by
    // then (the GSettings worker, the wallpaper loader, Mesa's) are assumed to read the
    // environment only through std::env, which takes the same lock, or only during their startup.
    unsafe {
        for (key, value) in session_environment(socket_name) {
            std::env::set_var(key, value);
        }
        for key in STALE_SESSION_VARS {
            std::env::remove_var(key);
        }
    }
}

fn warn_about_a_foreign_session() {
    let Ok(desktop) = std::env::var("XDG_CURRENT_DESKTOP") else {
        return;
    };
    if desktop.is_empty() || desktop.eq_ignore_ascii_case("glide") {
        return;
    }
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
        return;
    }
    tracing::warn!(
        foreign_desktop = %desktop,
        "sharing a D-Bus session bus with another desktop: single-instance apps \
         (kgx, nautilus, ...) already running there will open their windows there \
         instead of in Glide. Start Glide with `dbus-run-session -- glide` to \
         isolate it."
    );
}

const SESSION_ENV_VARS: &[&str] = &[
    "WAYLAND_DISPLAY",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_DESKTOP",
    "DISPLAY",
    "GLIDE_IPC_SOCK",
    "XCURSOR_THEME",
    "XCURSOR_SIZE",
];

fn update_session_managers_environment() {
    let vars: Vec<String> =
        SESSION_ENV_VARS.iter().filter(|name| std::env::var_os(name).is_some()).map(ToString::to_string).collect();

    let deadline = std::time::Instant::now() + SESSION_ENV_BUDGET;
    let mut dbus = std::process::Command::new("dbus-update-activation-environment");
    dbus.arg("--systemd").args(&vars);
    let mut systemd = std::process::Command::new("systemctl");
    systemd.args(["--user", "import-environment"]).args(&vars);
    for (name, mut command) in [("dbus-update-activation-environment", dbus), ("systemctl import-environment", systemd)]
    {
        match command.spawn() {
            Ok(child) => {
                if let Some(child) = wait_until(child, deadline) {
                    tracing::warn!("{name} is still running; the session starts without waiting for it");
                    glide_system::spawn::adopt(child);
                }
            }
            Err(err) => tracing::info!("{name} unavailable: {err}"),
        }
    }
}

const SESSION_ENV_BUDGET: std::time::Duration = std::time::Duration::from_millis(1500);

fn wait_until(mut child: std::process::Child, deadline: std::time::Instant) -> Option<std::process::Child> {
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(None) => return Some(child),
        }
    }
}

fn spawn_xwayland_satellite() {
    if let Some(x11) = xwayland::start() {
        // SAFETY: called on the main thread during startup; the only other thread
        // touching processes now is the satellite supervisor, already blocked in
        // `wait()` on its first child, and it never reads the environment there.
        unsafe { std::env::set_var("DISPLAY", &x11) };
        tracing::info!(x11, "X11 apps land on this display");
    }
}

fn spawn_autostart(commands: &[String]) {
    for command in commands {
        match spawn_shell_command(command) {
            Ok(pid) => tracing::info!(command, pid, "spawned autostart command"),
            Err(err) => tracing::error!(command, "failed to spawn autostart command: {err}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_knows_help_version_and_greeter_and_rejects_the_rest() {
        let parse = |args: &[&str]| cli(args.iter().map(ToString::to_string));
        assert_eq!(parse(&[]), Cli::Run);
        assert_eq!(parse(&["--greeter"]), Cli::Run);
        assert_eq!(parse(&["--help"]), Cli::Help);
        assert_eq!(parse(&["--greeter", "-h"]), Cli::Help);
        assert_eq!(parse(&["-V"]), Cli::Version);
        assert_eq!(parse(&["--versoin"]), Cli::Unknown("--versoin".into()));
        assert!(USAGE.contains("--greeter") && USAGE.contains("--version"));
    }

    #[test]
    fn a_failing_media_link_is_retried_ever_more_slowly_up_to_a_minute() {
        let delays: Vec<u64> = (0..9).map(|failures| media_retry_delay(failures).as_secs()).collect();
        assert_eq!(delays, [2, 4, 8, 16, 32, 60, 60, 60, 60]);
        assert_eq!(media_retry_delay(u32::MAX), MEDIA_STABLE);
    }

    #[test]
    fn a_hung_session_env_helper_is_handed_back_at_the_deadline() {
        let started = std::time::Instant::now();
        let child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let deadline = started + std::time::Duration::from_millis(100);
        let mut left = wait_until(child, deadline).expect("still running at the deadline");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        let _ = left.kill();
        let _ = left.wait();
    }

    #[test]
    fn a_finished_session_env_helper_is_not_kept() {
        let child = std::process::Command::new("true").spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        assert!(wait_until(child, deadline).is_none());
    }

    #[test]
    fn session_environment_points_clients_at_our_socket() {
        let vars = session_environment(std::ffi::OsStr::new("wayland-7"));
        let display = vars.iter().find(|(key, _)| *key == "WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY must be set");
        assert_eq!(display.1, std::ffi::OsString::from("wayland-7"));
    }

    #[test]
    fn session_environment_identifies_the_desktop_as_glide() {
        let vars = session_environment(std::ffi::OsStr::new("wayland-0"));
        for (key, want) in
            [("XDG_CURRENT_DESKTOP", "Glide"), ("XDG_SESSION_DESKTOP", "glide"), ("XDG_SESSION_TYPE", "wayland")]
        {
            let got = vars.iter().find(|(k, _)| *k == key).unwrap_or_else(|| panic!("{key} must be set"));
            assert_eq!(got.1, std::ffi::OsString::from(want));
        }
    }

    #[test]
    fn the_configured_cursor_wins_over_the_inherited_one_at_startup() {
        let pairs = |vars: Vec<(&'static str, std::ffi::OsString)>| {
            vars.into_iter().map(|(key, value)| (key, value.to_string_lossy().into_owned())).collect::<Vec<_>>()
        };
        let configured = cursor_environment(Some("Bibata".into()), Some(32), (true, true));
        assert_eq!(pairs(configured), [("XCURSOR_THEME", "Bibata".to_string()), ("XCURSOR_SIZE", "32".to_string())]);
        assert!(cursor_environment(None, None, (true, true)).is_empty(), "an inherited cursor is left alone");
        assert_eq!(
            pairs(cursor_environment(None, None, (false, false))),
            [("XCURSOR_THEME", "default".to_string()), ("XCURSOR_SIZE", "24".to_string())]
        );
    }

    #[test]
    fn stale_session_vars_drop_a_foreign_x_server() {
        assert!(STALE_SESSION_VARS.contains(&"DISPLAY"));
        assert!(STALE_SESSION_VARS.contains(&"XAUTHORITY"));
    }

    #[test]
    fn session_environment_never_clears_what_it_sets() {
        let vars = session_environment(std::ffi::OsStr::new("wayland-0"));
        for (key, _) in &vars {
            assert!(!STALE_SESSION_VARS.contains(key), "{key} is both set and cleared");
        }
    }

    static CHILD_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn spawn_autostart_does_not_panic_on_an_empty_list() {
        spawn_autostart(&[]);
    }

    #[test]
    fn spawn_autostart_runs_every_command_in_the_list() {
        let _guard = CHILD_TEST_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("glide-autostart-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let marker_a = dir.join("a");
        let marker_b = dir.join("b");

        spawn_autostart(&[format!("touch {}", marker_a.display()), format!("touch {}", marker_b.display())]);
        std::thread::sleep(std::time::Duration::from_millis(200));
        reap_child_processes();

        assert!(marker_a.exists(), "first autostart command did not run");
        assert!(marker_b.exists(), "second autostart command did not run");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watchdog_reports_a_stalled_loop_and_its_recovery() {
        let heartbeat = MainLoopHeartbeat::new();
        heartbeat.beat();
        let stalls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let recoveries = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let pings = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));

        let stalls_cb = std::sync::Arc::clone(&stalls);
        let recoveries_cb = std::sync::Arc::clone(&recoveries);
        let pings_cb = std::sync::Arc::clone(&pings);

        let watchdog = MainLoopWatchdog::spawn_with(
            heartbeat.clone(),
            WatchdogConfig {
                check_interval: std::time::Duration::from_millis(15),
                ping_interval: std::time::Duration::from_millis(20),
                stall_threshold: std::time::Duration::from_millis(45),
                repeat_interval: std::time::Duration::from_secs(5),
            },
            move || {
                pings_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            },
            move |_stalled, _beats| {
                stalls_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            },
            move |_stalled, _beats| {
                recoveries_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            },
        )
        .expect("watchdog thread spawns");

        std::thread::sleep(std::time::Duration::from_millis(120));
        assert!(pings.load(std::sync::atomic::Ordering::Relaxed) >= 1, "watchdog probes an idle/stalled loop");
        assert_eq!(stalls.load(std::sync::atomic::Ordering::Relaxed), 1, "stall is reported once within repeat window");
        assert_eq!(recoveries.load(std::sync::atomic::Ordering::Relaxed), 0);

        heartbeat.beat();
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!(recoveries.load(std::sync::atomic::Ordering::Relaxed), 1, "recovery is reported once beat resumes");

        drop(watchdog);
    }

    #[test]
    fn watchdog_stays_silent_while_pings_keep_beating() {
        let heartbeat = MainLoopHeartbeat::new();
        heartbeat.beat();
        let stalls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let stalls_cb = std::sync::Arc::clone(&stalls);
        let beat_on_ping = heartbeat.clone();

        let watchdog = MainLoopWatchdog::spawn_with(
            heartbeat,
            WatchdogConfig {
                check_interval: std::time::Duration::from_millis(10),
                ping_interval: std::time::Duration::from_millis(15),
                stall_threshold: std::time::Duration::from_millis(60),
                repeat_interval: std::time::Duration::from_secs(5),
            },
            move || beat_on_ping.beat(),
            move |_stalled, _beats| {
                stalls_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            },
            |_stalled, _beats| {},
        )
        .expect("watchdog thread spawns");

        std::thread::sleep(std::time::Duration::from_millis(120));
        assert_eq!(stalls.load(std::sync::atomic::Ordering::Relaxed), 0, "responsive loop never trips the watchdog");
        drop(watchdog);
    }
}
