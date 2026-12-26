use std::{
    cell::Cell,
    collections::HashMap,
    io::{ErrorKind, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use glide_ipc::{Event, OutputInfo, Request, Response, WindowInfo, WorkspaceInfo};
use smithay::reexports::calloop::{
    EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
    generic::Generic,
    timer::{TimeoutAction, Timer},
};
use zeroize::Zeroizing;

use crate::GlideState;

const MAX_REQUEST_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub struct IpcServer {
    socket_path: PathBuf,
}

impl IpcServer {
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

#[derive(Debug, Default)]
pub struct IpcSubscribers {
    streams: Vec<UnixStream>,
}

impl IpcSubscribers {
    fn add(&mut self, stream: UnixStream) {
        self.streams.push(stream);
        tracing::info!(subscriber_count = self.streams.len(), "IPC event subscriber connected");
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.streams.is_empty()
    }

    pub fn prune_closed(&mut self) {
        self.streams.retain(|stream| {
            let mut probe = [0_u8; 64];
            let mut reader = stream;
            match reader.read(&mut probe) {
                Ok(0) => false,
                Ok(_) => true,
                Err(err) => matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
            }
        });
    }

    pub fn broadcast(&mut self, event: &Event) {
        if self.streams.is_empty() {
            return;
        }
        let Ok(mut json) = serde_json::to_string(event) else {
            tracing::error!(?event, "failed to serialize an IPC event");
            return;
        };
        json.push('\n');
        let bytes = json.as_bytes();

        self.streams.retain_mut(|stream| match stream.write(bytes) {
            Ok(n) if n == bytes.len() => true,
            Ok(_) | Err(_) => false,
        });
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_file(&self.socket_path)
            && err.kind() != ErrorKind::NotFound
        {
            tracing::warn!(
                path = %self.socket_path.display(),
                ?err,
                "failed to remove the IPC socket on shutdown"
            );
        }
    }
}

use glide_config::runtime_dir as socket_dir;

fn socket_file_name(socket_name: &std::ffi::OsStr) -> String {
    format!("glide-{}.sock", socket_name.to_string_lossy())
}

#[must_use]
pub fn socket_path_for(socket_name: &std::ffi::OsStr) -> Option<PathBuf> {
    Some(socket_dir()?.join(socket_file_name(socket_name)))
}

fn to_layout_target(target: glide_ipc::WorkspaceTarget) -> glide_layout::WorkspaceTarget {
    match target {
        glide_ipc::WorkspaceTarget::Index(idx) => glide_layout::WorkspaceTarget::Index(idx),
        glide_ipc::WorkspaceTarget::Next => glide_layout::WorkspaceTarget::Next,
        glide_ipc::WorkspaceTarget::Previous => glide_layout::WorkspaceTarget::Previous,
    }
}

pub fn init_ipc(
    event_loop: &mut EventLoop<'static, GlideState>, socket_name: &std::ffi::OsStr,
) -> anyhow::Result<Option<IpcServer>> {
    let Some(socket_path) = socket_path_for(socket_name) else {
        tracing::warn!("XDG_RUNTIME_DIR is unset; IPC socket disabled");
        return Ok(None);
    };

    match std::fs::remove_file(&socket_path) {
        Ok(()) => tracing::debug!(path = %socket_path.display(), "removed a stale IPC socket"),
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(anyhow::anyhow!(err))
                .map_err(|e: anyhow::Error| e.context("failed to clear the stale IPC socket"));
        }
    }

    let listener = UnixListener::bind(&socket_path)?;
    listener.set_nonblocking(true)?;

    if let Err(err) = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600)) {
        tracing::warn!(?err, "failed to restrict IPC socket permissions to 0600");
    }

    let server = IpcServer { socket_path: socket_path.clone() };

    let loop_handle = event_loop.handle();
    event_loop
        .handle()
        .insert_source(Generic::new(listener, Interest::READ, Mode::Level), move |_, listener, _state| {
            accept_pending(listener, &loop_handle);
            Ok(PostAction::Continue)
        })
        .map_err(|e| e.error)
        .map_err(|e| anyhow::anyhow!("failed to register the IPC listener: {e}"))?;

    tracing::info!(socket = %socket_path.display(), "IPC server started");
    Ok(Some(server))
}

fn accept_pending(listener: &UnixListener, loop_handle: &LoopHandle<'static, GlideState>) {
    loop {
        match listener.accept() {
            Ok((stream, _addr)) => {
                if let Err(err) = register_connection(stream, loop_handle) {
                    tracing::warn!(?err, "failed to register an IPC connection");
                }
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => return,
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => {
                tracing::warn!(?err, "failed to accept an IPC connection");
                return;
            }
        }
    }
}

const MAX_PENDING_CONNECTIONS: usize = 64;
const REQUEST_DEADLINE: Duration = Duration::from_secs(5);
const READ_CHUNK: usize = 4096;

static PENDING_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);

fn register_connection(stream: UnixStream, loop_handle: &LoopHandle<'static, GlideState>) -> anyhow::Result<()> {
    watch_connection(stream, loop_handle, &PENDING_CONNECTIONS, REQUEST_DEADLINE, read_request)
}

fn watch_connection<S: 'static>(
    stream: UnixStream, loop_handle: &LoopHandle<'static, S>, pending: &'static AtomicUsize, deadline: Duration,
    mut serve: impl FnMut(&UnixStream, &mut Vec<u8>, &mut S) -> PostAction + 'static,
) -> anyhow::Result<()> {
    if pending.load(Ordering::Relaxed) >= MAX_PENDING_CONNECTIONS {
        anyhow::bail!("too many IPC connections are waiting for a request");
    }
    stream.set_nonblocking(true)?;

    let timer: Rc<Cell<Option<RegistrationToken>>> = Rc::default();
    let own_timer = Rc::clone(&timer);
    let handle = loop_handle.clone();
    let mut buffer = Zeroizing::new(Vec::with_capacity(READ_CHUNK));
    let connection = loop_handle
        .insert_source(Generic::new(stream, Interest::READ, Mode::Level), move |_, stream, state| {
            let action = serve(stream, &mut buffer, state);
            if matches!(action, PostAction::Remove) {
                pending.fetch_sub(1, Ordering::Relaxed);
                if let Some(token) = own_timer.take() {
                    handle.remove(token);
                }
            }
            Ok(action)
        })
        .map_err(|e| e.error)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    pending.fetch_add(1, Ordering::Relaxed);

    let handle = loop_handle.clone();
    let expiry = loop_handle.insert_source(Timer::from_duration(deadline), move |_, (), _| {
        tracing::debug!("dropping an IPC connection that sent no complete request in time");
        handle.remove(connection);
        pending.fetch_sub(1, Ordering::Relaxed);
        TimeoutAction::Drop
    });
    match expiry {
        Ok(token) => timer.set(Some(token)),
        Err(err) => tracing::warn!("failed to arm the IPC request deadline: {err}"),
    }
    Ok(())
}

fn read_request(stream: &UnixStream, buffer: &mut Vec<u8>, state: &mut GlideState) -> PostAction {
    let mut chunk = Zeroizing::new([0_u8; READ_CHUNK]);
    let mut stream = stream;

    loop {
        match stream.read(&mut chunk[..]) {
            Ok(0) => return PostAction::Remove,
            Ok(n) => {
                buffer.extend_from_slice(&chunk[..n]);

                if let Some(newline) = buffer.iter().position(|&b| b == b'\n') {
                    respond(stream, state, &buffer[..newline]);
                    return PostAction::Remove;
                }

                if buffer.len() > MAX_REQUEST_BYTES {
                    tracing::warn!(
                        bytes = buffer.len(),
                        "IPC request exceeded the size limit; dropping the connection"
                    );
                    return PostAction::Remove;
                }
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => return PostAction::Continue,
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => {
                tracing::warn!(?err, "failed to read from an IPC connection");
                return PostAction::Remove;
            }
        }
    }
}

pub fn reply(stream: &UnixStream, response: &Response) {
    let Ok(json) = serde_json::to_string(response) else {
        return;
    };
    let mut json = Zeroizing::new(json);
    json.push('\n');
    if let Err(err) = write_all_nonblocking(stream, json.as_bytes()) {
        tracing::debug!(?err, "failed to deliver a deferred IPC response");
    }
}

fn write_all_nonblocking(mut stream: &UnixStream, mut data: &[u8]) -> std::io::Result<()> {
    while !data.is_empty() {
        match stream.write(data) {
            Ok(0) => {
                return Err(std::io::Error::new(ErrorKind::WriteZero, "failed to write response: zero bytes written"));
            }
            Ok(n) => {
                data = &data[n..];
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                return Err(err);
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

use crate::identity::peer_pid;

fn may_capture_silently(stream: &UnixStream, state: &GlideState) -> bool {
    let attested = crate::identity::Identity::of_stream(stream).attested();
    state.session.gate.decide_and_ask(glide_config::permissions::Access::Screen, attested.as_ref())
}

fn captures_silently(request: &Request) -> bool {
    use crate::input::KeyAction;
    match request {
        Request::Screenshot | Request::ScanQr => true,
        Request::Action { name } => {
            matches!(crate::config::named_action(name), Some(KeyAction::ScreenshotScreen | KeyAction::ScreenshotWindow))
        }
        _ => false,
    }
}

fn respond(stream: &UnixStream, state: &mut GlideState, line: &[u8]) {
    let request = match std::str::from_utf8(line) {
        Ok(text) => {
            serde_json::from_str::<Request>(text.trim()).map_err(|err| format!("invalid IPC request JSON: {err}"))
        }
        Err(err) => Err(format!("IPC request was not valid UTF-8: {err}")),
    };

    if request.as_ref().is_ok_and(captures_silently) && !may_capture_silently(stream, state) {
        reply(stream, &Response::Error { message: "this program may not take screenshots; Glide asked you".into() });
        return;
    }
    if let Ok(request @ (Request::Screenshot | Request::ScreenshotArea | Request::PickColor | Request::ScanQr)) =
        &request
    {
        match stream.try_clone() {
            Ok(waiter) => match request {
                Request::ScreenshotArea => state.open_shot_waiter(Some(waiter)),
                Request::PickColor => state.start_picker(waiter),
                Request::ScanQr => state.start_qr_scan(waiter),
                _ => state.request_screenshot_for(waiter),
            },
            Err(err) => reply(stream, &Response::Error { message: err.to_string() }),
        }
        return;
    }
    if let Ok(Request::ScreenShareStart { app_id, cursor, restore, .. }) = &request {
        let restore = restore.filter(|_| may_capture_silently(stream, state));
        match stream.try_clone() {
            Ok(waiter) => state.request_screen_share(waiter, app_id.clone(), *cursor, restore),
            Err(err) => reply(stream, &Response::Error { message: err.to_string() }),
        }
        return;
    }
    let subscribing = matches!(request, Ok(Request::Subscribe));
    let practising = matches!(request, Ok(Request::PracticeGestures));
    let response = match request {
        Ok(Request::ActivationToken { app_id }) => {
            match peer_pid(stream).and_then(|pid| state.mint_activation_token_for(pid, app_id)) {
                Some(token) => Response::ActivationToken { token },
                None => Response::Error { message: "only the focused client may request an activation token".into() },
            }
        }
        Ok(request) => dispatch_request(state, request),
        Err(message) => Response::Error { message },
    };

    let Ok(json) = serde_json::to_string(&response) else {
        tracing::error!("failed to serialize an IPC response");
        return;
    };
    let mut json = Zeroizing::new(json);
    json.push('\n');

    if let Err(err) = write_all_nonblocking(stream, json.as_bytes()) {
        tracing::debug!(?err, "failed to write an IPC response; client likely hung up or buffer full");
        return;
    }

    if subscribing || practising {
        match stream.try_clone() {
            Ok(clone) if practising => {
                state.cancel_touchpad_gesture();
                state.gestures.clients.add(clone);
            }
            Ok(clone) => state.ipc_subscribers.add(clone),
            Err(err) => tracing::warn!(?err, "failed to register an IPC event subscriber"),
        }
    }
}

#[must_use]
#[allow(clippy::too_many_lines)] // Dispatches all IPC requests
pub fn dispatch_request(state: &mut GlideState, request: Request) -> Response {
    match request {
        Request::Ping => Response::Pong,
        Request::Quit => {
            state.loop_signal.stop();
            Response::Ok
        }
        Request::ListWorkspaces => list_workspaces(state),
        Request::ListWindows => list_windows(state),
        Request::SwitchWorkspace { target } => {
            state.switch_workspace_animated(to_layout_target(target));
            state.sync_ext_workspaces();
            Response::Ok
        }
        Request::MoveWindow { window, target } => match resolve_window(state, window) {
            Some(w_id) => {
                state.move_window_with_view(w_id, to_layout_target(target), false);
                Response::Ok
            }
            None => window_not_found(),
        },
        Request::FocusWindow { selector } => match resolve_window(state, selector) {
            Some(w_id) => {
                state.activate_window_animated(w_id);
                Response::Ok
            }
            None => window_not_found(),
        },
        Request::Reload => {
            state.session.gate.forget_session_answers();
            state.session.config.clone().apply_to_state(state);
            state.queue_redraw();
            Response::Ok
        }
        Request::Exec { command } => spawn_command(&command),
        Request::Subscribe | Request::PracticeGestures => Response::Subscribed,
        Request::SetDpms { on } => {
            state.set_outputs_blanked(!on);
            Response::Ok
        }
        Request::CycleLayout => {
            state.cycle_keyboard_layout();
            match state.active_layout() {
                Some((index, name)) => Response::Layout { index, name },
                None => Response::Ok,
            }
        }
        Request::GetLayout => match state.active_layout() {
            Some((index, name)) => Response::Layout { index, name },
            None => Response::Error { message: "no keyboard".to_string() },
        },
        Request::ListOutputs => list_outputs(state),
        Request::NightLight { on } => {
            if let Some(on) = on {
                state.set_night_light(on);
            }
            Response::NightLight { on: state.topbar.system_status().night_light_on }
        }
        Request::Lock => {
            state.lock_screen();
            Response::Ok
        }
        Request::Action { name } => match crate::config::named_action(&name) {
            Some(action) => {
                state.run_key_action(action);
                Response::Ok
            }
            None => Response::Error { message: format!("no action named {name}") },
        },
        Request::IdleInhibitors => {
            Response::IdleInhibitors { apps: state.idle_inhibitor_apps(), caffeine: state.topbar.caffeinated() }
        }
        Request::LoginPasswordChanged { password } => {
            state.adopt_changed_login_password(&password);
            Response::Ok
        }
        Request::ScreenRecord => {
            if state.session.recording.is_none() {
                state.open_shot_with_kind(None, Some(glide_shot::model::CaptureKind::Record));
            }
            if let Some(recording) = state.session.recording.as_ref() {
                let now = glide_ui::clock::now();
                Response::Recording {
                    active: true,
                    elapsed_secs: Some(recording.elapsed(now).as_secs()),
                    path: Some(recording.path.display().to_string()),
                }
            } else {
                Response::Recording { active: false, elapsed_secs: None, path: None }
            }
        }
        Request::StopRecording => {
            let stopped = state.stop_recording();
            Response::Recording {
                active: false,
                elapsed_secs: None,
                path: stopped
                    .map(|p| p.display().to_string())
                    .or_else(|| state.session.last_recording.as_ref().map(|p| p.display().to_string())),
            }
        }
        Request::RecordingStatus => {
            if let Some(recording) = state.session.recording.as_ref() {
                let now = glide_ui::clock::now();
                Response::Recording {
                    active: true,
                    elapsed_secs: Some(recording.elapsed(now).as_secs()),
                    path: Some(recording.path.display().to_string()),
                }
            } else {
                Response::Recording {
                    active: false,
                    elapsed_secs: None,
                    path: state.session.last_recording.as_ref().map(|p| p.display().to_string()),
                }
            }
        }
        Request::ScreenShareStop { stream_id } => {
            state.stop_screen_share(stream_id);
            Response::Ok
        }
        Request::ScreenShareStatus => {
            let streams = state
                .session
                .screen_shares
                .iter()
                .map(|stream| stream.info(GlideState::share_output_size(stream.output())))
                .collect();
            Response::ScreenShareStatus { streams }
        }
        Request::ScreenShareUpdateWindows { .. } => {
            Response::Error { message: "the shared windows are chosen on screen only".into() }
        }
        Request::ActivationToken { .. }
        | Request::Screenshot
        | Request::ScreenshotArea
        | Request::PickColor
        | Request::ScanQr
        | Request::ScreenShareStart { .. } => {
            Response::Error { message: "this request needs a client connection".into() }
        }
    }
}

fn list_outputs(state: &GlideState) -> Response {
    let list = state
        .space
        .outputs()
        .chain(&state.session.mirrors)
        .map(|output| {
            let physical = output.physical_properties();
            let (width, height, refresh_mhz) =
                output.current_mode().map_or((0, 0, 0), |mode| (mode.size.w, mode.size.h, mode.refresh));
            let mirrored = state.session.mirrors.contains(output);
            let location = state
                .space
                .outputs()
                .next()
                .filter(|_| mirrored)
                .and_then(|primary| state.space.output_geometry(primary))
                .map_or_else(|| output.current_location(), |primary| primary.loc);
            let preferred = output.preferred_mode();
            let modes = output
                .modes()
                .into_iter()
                .map(|mode| glide_ipc::ModeInfo {
                    width: mode.size.w,
                    height: mode.size.h,
                    refresh_mhz: mode.refresh,
                    preferred: preferred == Some(mode),
                })
                .collect();
            OutputInfo {
                name: output.name(),
                make: physical.make,
                model: physical.model,
                width,
                height,
                refresh_mhz,
                scale: output.current_scale().fractional_scale(),
                x: location.x,
                y: location.y,
                modes,
                physical_mm: (physical.size.w, physical.size.h),
            }
        })
        .collect();
    Response::Outputs { list }
}

fn window_not_found() -> Response {
    Response::Error { message: "window not found".to_string() }
}

fn resolve_window(state: &GlideState, selector: glide_ipc::WindowSelector) -> Option<glide_layout::WindowId> {
    match selector {
        glide_ipc::WindowSelector::Focused => state.layout.focused_window(),
        glide_ipc::WindowSelector::Id(raw) => {
            let id = glide_layout::WindowId::from_u64(raw);
            state.window_map.contains_key(&id).then_some(id)
        }
    }
}

fn list_workspaces(state: &GlideState) -> Response {
    let active_id = state.layout.active_workspace();
    let list = state
        .layout
        .stack()
        .enumerate()
        .map(|(index, ws)| WorkspaceInfo {
            id: ws.id.as_u64(),
            index,
            active: ws.id == active_id,
            window_count: ws.windows.len(),
        })
        .collect();
    Response::Workspaces { list }
}

fn list_windows(state: &GlideState) -> Response {
    let focused = state.layout.focused_window();
    let mut stacked = HashMap::new();
    let workspace_index: HashMap<_, _> = state
        .layout
        .workspaces()
        .map(|ws| {
            let next = stacked.entry(ws.output).or_insert(0);
            *next += 1;
            (ws.id, *next - 1)
        })
        .collect();

    let list = state
        .window_map
        .iter()
        .filter_map(|(&id, window)| {
            let layout_state = state.layout.window_state(id)?;
            let (app_id, title) = window.identity();

            Some(WindowInfo {
                id: id.as_u64(),
                app_id,
                title,
                workspace_index: *workspace_index.get(&layout_state.workspace_id)?,
                focused: focused == Some(id),
                minimized: layout_state.minimized,
            })
        })
        .collect();
    Response::Windows { list }
}

fn spawn_command(command: &str) -> Response {
    match crate::spawn_shell_command(command) {
        Ok(pid) => {
            tracing::info!(command, pid, "ipc spawned process");
            Response::Ok
        }
        Err(err) => Response::Error { message: format!("failed to spawn process: {err}") },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_file_name_is_derived_from_the_wayland_socket() {
        assert_eq!(socket_file_name(std::ffi::OsStr::new("wayland-1")), "glide-wayland-1.sock");
    }

    #[test]
    fn an_action_that_captures_at_once_needs_the_same_permission_as_a_screenshot() {
        let action = |name: &str| Request::Action { name: name.into() };
        assert!(captures_silently(&Request::Screenshot) && captures_silently(&Request::ScanQr));
        assert!(captures_silently(&action("screenshot-screen")) && captures_silently(&action("Screenshot-Window")));
        assert!(!captures_silently(&action("screenshot")), "the user picks the area");
        assert!(!captures_silently(&action("maximize")) && !captures_silently(&Request::ScreenshotArea));
    }

    #[test]
    fn workspace_targets_map_onto_the_layout_engine() {
        assert_eq!(to_layout_target(glide_ipc::WorkspaceTarget::Index(3)), glide_layout::WorkspaceTarget::Index(3));
        assert_eq!(to_layout_target(glide_ipc::WorkspaceTarget::Next), glide_layout::WorkspaceTarget::Next);
        assert_eq!(to_layout_target(glide_ipc::WorkspaceTarget::Previous), glide_layout::WorkspaceTarget::Previous);
    }

    fn dispatch_until(event_loop: &mut EventLoop<'static, ()>, done: impl Fn() -> bool, limit: Duration) {
        let start = std::time::Instant::now();
        while !done() && start.elapsed() < limit {
            event_loop.dispatch(Some(Duration::from_millis(5)), &mut ()).unwrap();
        }
    }

    #[test]
    fn a_connection_that_sends_no_request_loses_its_slot_at_the_deadline() {
        static PENDING: AtomicUsize = AtomicUsize::new(0);
        let mut event_loop = EventLoop::<'static, ()>::try_new().unwrap();
        let (server, client) = UnixStream::pair().unwrap();
        watch_connection(server, &event_loop.handle(), &PENDING, Duration::from_millis(30), |_, _, ()| {
            PostAction::Continue
        })
        .unwrap();
        assert_eq!(PENDING.load(Ordering::Relaxed), 1);

        dispatch_until(&mut event_loop, || PENDING.load(Ordering::Relaxed) == 0, Duration::from_secs(2));
        assert_eq!(PENDING.load(Ordering::Relaxed), 0);
        client.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        assert_eq!((&client).read(&mut [0_u8; 1]).unwrap(), 0, "the idle connection is closed");
    }

    #[test]
    fn a_stream_that_sent_its_request_outlives_the_deadline() {
        static PENDING: AtomicUsize = AtomicUsize::new(0);
        let mut event_loop = EventLoop::<'static, ()>::try_new().unwrap();
        let (server, mut client) = UnixStream::pair().unwrap();
        let kept: Rc<std::cell::RefCell<Option<UnixStream>>> = Rc::default();
        let keeper = Rc::clone(&kept);
        watch_connection(server, &event_loop.handle(), &PENDING, Duration::from_millis(30), move |stream, _, ()| {
            *keeper.borrow_mut() = stream.try_clone().ok();
            PostAction::Remove
        })
        .unwrap();
        client.write_all(b"{\"type\":\"subscribe\"}\n").unwrap();

        dispatch_until(&mut event_loop, || kept.borrow().is_some(), Duration::from_secs(2));
        dispatch_until(&mut event_loop, || false, Duration::from_millis(80));
        assert_eq!(PENDING.load(Ordering::Relaxed), 0, "the slot is released exactly once");

        let stream = kept.borrow_mut().take().unwrap();
        (&stream).write_all(b"event\n").unwrap();
        let mut buf = [0_u8; 6];
        client.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"event\n");
    }

    #[test]
    fn write_all_nonblocking_handles_partial_writes() {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        server_stream.set_nonblocking(true).unwrap();

        let payload = vec![0xAB_u8; 64 * 1024];
        let payload_clone = payload.clone();

        let handle = std::thread::spawn(move || {
            let mut received = Vec::new();
            let mut buf = [0_u8; 1024];
            while received.len() < payload_clone.len() {
                match (&client_stream).read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        received.extend_from_slice(&buf[..n]);
                        std::thread::sleep(std::time::Duration::from_micros(50));
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_micros(50));
                    }
                    Err(e) => panic!("unexpected read error: {e:?}"),
                }
            }
            received
        });

        let write_res = write_all_nonblocking(&server_stream, &payload);
        assert!(write_res.is_ok(), "write_all_nonblocking failed: {write_res:?}");

        let received = handle.join().unwrap();
        assert_eq!(received, payload);
    }

    #[test]
    fn write_all_nonblocking_times_out_on_full_buffer() {
        let (server_stream, _client_stream) = UnixStream::pair().unwrap();
        server_stream.set_nonblocking(true).unwrap();

        let dummy = [0x55_u8; 4096];
        #[allow(clippy::unused_io_amount)]
        while (&server_stream).write(&dummy).is_ok_and(|n| n > 0) {}

        let res = write_all_nonblocking(&server_stream, b"test response");
        assert!(res.is_err());
        assert_eq!(res.unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn write_all_nonblocking_handles_closed_socket() {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        server_stream.set_nonblocking(true).unwrap();
        drop(client_stream);

        let res = write_all_nonblocking(&server_stream, b"hello client");
        assert!(res.is_err());
    }

    #[test]
    fn broadcast_with_no_subscribers_is_a_no_op() {
        let mut subscribers = IpcSubscribers::default();
        subscribers.broadcast(&Event::OutputChanged);
    }

    #[test]
    fn broadcast_delivers_the_event_as_a_newline_terminated_json_line() {
        let (server_stream, mut client_stream) = UnixStream::pair().unwrap();
        server_stream.set_nonblocking(true).unwrap();

        let mut subscribers = IpcSubscribers::default();
        subscribers.add(server_stream);
        subscribers.broadcast(&Event::WindowOpened { id: 42 });

        let mut buf = [0_u8; 256];
        let n = client_stream.read(&mut buf).unwrap();
        let line = std::str::from_utf8(&buf[..n]).unwrap();

        assert!(line.ends_with('\n'), "{line:?}");
        let parsed: Event = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(parsed, Event::WindowOpened { id: 42 });
    }

    #[test]
    fn broadcast_never_blocks_on_a_subscriber_whose_buffer_is_full() {
        let (server_stream, _client_stream) = UnixStream::pair().unwrap();
        server_stream.set_nonblocking(true).unwrap();

        let dummy = [0x55_u8; 4096];
        #[allow(clippy::unused_io_amount)]
        while (&server_stream).write(&dummy).is_ok_and(|n| n > 0) {}

        let mut subscribers = IpcSubscribers::default();
        subscribers.add(server_stream);

        let start = std::time::Instant::now();
        subscribers.broadcast(&Event::OutputChanged);
        let elapsed = start.elapsed();

        assert!(
            elapsed < std::time::Duration::from_millis(50),
            "broadcast must never block on a full subscriber buffer, took {elapsed:?}"
        );
        assert!(
            subscribers.streams.is_empty(),
            "a subscriber whose buffer is full must be dropped, not retried indefinitely"
        );
    }

    #[test]
    fn a_stalled_subscriber_does_not_stop_the_broadcast_reaching_others() {
        let (stalled, _stalled_client) = UnixStream::pair().unwrap();
        stalled.set_nonblocking(true).unwrap();
        let dummy = [0x55_u8; 4096];
        #[allow(clippy::unused_io_amount)]
        while (&stalled).write(&dummy).is_ok_and(|n| n > 0) {}

        let (reading, mut reading_client) = UnixStream::pair().unwrap();
        reading.set_nonblocking(true).unwrap();

        let mut subscribers = IpcSubscribers::default();
        subscribers.add(stalled);
        subscribers.add(reading);
        subscribers.broadcast(&Event::OutputChanged);

        assert_eq!(subscribers.streams.len(), 1, "exactly the stalled subscriber must have been dropped");

        let mut buf = [0_u8; 256];
        let n = reading_client.read(&mut buf).unwrap();
        let parsed: Event = serde_json::from_str(std::str::from_utf8(&buf[..n]).unwrap().trim()).unwrap();
        assert_eq!(parsed, Event::OutputChanged);
    }

    #[test]
    fn broadcast_drops_a_subscriber_whose_client_hung_up() {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        server_stream.set_nonblocking(true).unwrap();
        drop(client_stream);

        let mut subscribers = IpcSubscribers::default();
        subscribers.add(server_stream);
        subscribers.broadcast(&Event::OutputChanged);

        assert!(subscribers.streams.is_empty());
    }

    #[test]
    fn gesture_practice_ends_when_the_settings_app_hangs_up() {
        let (alive, _alive_client) = UnixStream::pair().unwrap();
        let (gone, gone_client) = UnixStream::pair().unwrap();
        alive.set_nonblocking(true).unwrap();
        gone.set_nonblocking(true).unwrap();
        drop(gone_client);

        let mut practice = IpcSubscribers::default();
        practice.add(alive);
        practice.add(gone);
        practice.prune_closed();
        assert_eq!(practice.streams.len(), 1, "an idle open client stays");
        assert!(!practice.is_empty());
    }
}
