use std::collections::{HashMap, HashSet};

use smithay::{
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_server::Resource,
    },
    wayland::xdg_activation::XdgActivationTokenData,
};

use crate::{
    dock::{ATTENTION_REVEAL, DockAction, DockMenuItem, LAUNCH_TIMEOUT, MenuContext, MenuWindow},
    state::GlideState,
    window::GlideWindow,
};
use glide_layout::{GroupId, WindowId};

pub const GLIDE_TERMINAL_APP: &str = "glide-terminal";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockClick {
    Launch,
    Activate(WindowId),
}

#[must_use]
pub fn dock_click(candidates: &[(WindowId, bool)], focused: Option<WindowId>) -> DockClick {
    if let Some(focused) = focused.filter(|id| candidates.iter().any(|(candidate, _)| candidate == id)) {
        return DockClick::Activate(focused);
    }
    candidates
        .iter()
        .find(|(_, minimized)| !minimized)
        .or_else(|| candidates.first())
        .map_or(DockClick::Launch, |(id, _)| DockClick::Activate(*id))
}

#[must_use]
pub fn cycled(windows: &[WindowId], focused: Option<WindowId>, steps: i32) -> Option<WindowId> {
    let count = i64::try_from(windows.len()).ok().filter(|count| *count > 0)?;
    let current = focused.and_then(|id| windows.iter().position(|window| *window == id));
    let next = match current {
        Some(current) => (i64::try_from(current).ok()? + i64::from(steps)).rem_euclid(count),
        None if steps > 0 => 0,
        None => count - 1,
    };
    windows.get(usize::try_from(next).ok()?).copied()
}

#[must_use]
pub fn most_recent_first(windows: &[WindowId], history: &[WindowId]) -> Vec<WindowId> {
    let mut ordered: Vec<WindowId> = Vec::with_capacity(windows.len());
    for id in history {
        if windows.contains(id) && !ordered.contains(id) {
            ordered.push(*id);
        }
    }
    let mut rest: Vec<WindowId> = windows.iter().copied().filter(|id| !ordered.contains(id)).collect();
    rest.sort_by(|a, b| b.cmp(a));
    ordered.extend(rest);
    ordered
}

#[must_use]
pub fn fallback_key(id: WindowId) -> String {
    format!("{}{}", crate::dock::WINDOW_KEY_PREFIX, id.as_u64())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedKey {
    app_id: Option<String>,
    key: String,
    name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PidLookup {
    Unknown,
    Known(Option<i32>),
}

#[derive(Debug, Default)]
pub struct DockKeyCache {
    pids: HashMap<WindowId, Option<i32>>,
    keys: HashMap<WindowId, CachedKey>,
}

impl DockKeyCache {
    #[must_use]
    pub fn pid(&self, id: WindowId) -> PidLookup {
        match self.pids.get(&id) {
            None => PidLookup::Unknown,
            Some(pid) => PidLookup::Known(*pid),
        }
    }

    pub fn remember_pid(&mut self, id: WindowId, pid: Option<i32>) {
        self.pids.insert(id, pid);
    }

    #[must_use]
    pub fn key(&self, id: WindowId, app_id: Option<&str>) -> Option<(&str, Option<&str>)> {
        self.keys
            .get(&id)
            .filter(|cached| cached.app_id.as_deref() == app_id)
            .map(|cached| (cached.key.as_str(), cached.name.as_deref()))
    }

    pub fn remember_key(&mut self, id: WindowId, app_id: Option<&str>, key: String, name: Option<String>) {
        self.keys.insert(id, CachedKey { app_id: app_id.map(str::to_string), key, name });
    }

    pub fn retain_windows(&mut self, alive: impl Fn(WindowId) -> bool) {
        self.pids.retain(|id, _| alive(*id));
        self.keys.retain(|id, _| alive(*id));
    }

    pub fn forget_keys(&mut self) {
        self.keys.clear();
    }
}

fn own_app_id(window: &GlideWindow) -> Option<String> {
    window.identity().0.filter(|app_id| !app_id.trim().is_empty())
}

#[cfg(test)]
mod descent_tests {
    #[test]
    fn a_process_descends_from_its_parent_and_itself_but_not_a_stranger() {
        let me = i32::try_from(std::process::id()).expect("pid");
        let parent = i32::try_from(std::os::unix::process::parent_id()).expect("ppid");
        assert!(super::descends_from(me, me));
        assert!(super::descends_from(me, parent));
        assert!(!super::descends_from(parent, me));
        assert!(!super::descends_from(me, i32::MAX));
    }
}

fn parent_pid(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name.split_whitespace().nth(1)?.parse().ok()
}

#[must_use]
pub fn descends_from(pid: i32, ancestor: i32) -> bool {
    let mut current = pid;
    for _ in 0..32 {
        if current == ancestor {
            return true;
        }
        match parent_pid(current) {
            Some(parent) if parent > 1 && parent != current => current = parent,
            _ => return false,
        }
    }
    false
}

impl GlideState {
    pub(crate) fn window_pid(&self, window: &GlideWindow) -> Option<i32> {
        let toplevel = window.toplevel()?;
        let client = toplevel.wl_surface().client()?;
        client.get_credentials(&self.display_handle).ok().map(|credentials| credentials.pid)
    }

    pub(crate) fn cached_pid(&mut self, id: WindowId) -> Option<i32> {
        if let PidLookup::Known(pid) = self.dock_keys.pid(id) {
            return pid;
        }
        let pid = self.window_map.get(&id).and_then(|window| self.window_pid(window));
        self.dock_keys.remember_pid(id, pid);
        pid
    }

    fn resolve_dock_key(&self, id: WindowId, app_id: Option<&str>, pid: Option<i32>) -> String {
        if let Some(app_id) = app_id {
            return app_id.to_string();
        }
        pid.and_then(|pid| self.app_directory.process_app(pid)).map_or_else(|| fallback_key(id), str::to_string)
    }

    #[must_use]
    pub fn dock_key(&self, id: WindowId) -> Option<String> {
        let window = self.window_map.get(&id)?;
        let app_id = own_app_id(window);
        if let Some((key, _)) = self.dock_keys.key(id, app_id.as_deref()) {
            return Some(key.to_string());
        }
        let pid = match (&app_id, self.dock_keys.pid(id)) {
            (Some(_), _) => None,
            (None, PidLookup::Known(pid)) => pid,
            (None, PidLookup::Unknown) => self.window_pid(window),
        };
        Some(self.resolve_dock_key(id, app_id.as_deref(), pid))
    }

    pub(crate) fn cached_dock_key(&mut self, id: WindowId) -> Option<(String, Option<String>)> {
        let app_id = own_app_id(self.window_map.get(&id)?);
        if let Some((key, name)) = self.dock_keys.key(id, app_id.as_deref()) {
            return Some((key.to_string(), name.map(str::to_string)));
        }
        let pid = if app_id.is_some() { None } else { self.cached_pid(id) };
        let key = self.resolve_dock_key(id, app_id.as_deref(), pid);
        let name = self.app_directory.index().and_then(|index| index.name(&key)).map(str::to_string);
        self.dock_keys.remember_key(id, app_id.as_deref(), key.clone(), name.clone());
        Some((key, name))
    }

    fn resolve_anonymous_windows(&mut self) {
        let anonymous: Vec<WindowId> =
            self.window_map.iter().filter(|(_, window)| own_app_id(window).is_none()).map(|(id, _)| *id).collect();
        let pids: HashSet<i32> = anonymous.into_iter().filter_map(|id| self.cached_pid(id)).collect();
        for pid in &pids {
            self.app_directory.resolve(*pid);
        }
        self.app_directory.forget_processes_except(&pids);
    }

    pub fn refresh_dock(&mut self) -> bool {
        let window_map = &self.window_map;
        self.dock_keys.retain_windows(|id| window_map.contains_key(&id));
        self.resolve_anonymous_windows();
        let running = self.running(&HashSet::new());
        let regrouped = self.dock.set_groups(running.groups);
        self.dock.set_running(&running.apps) || regrouped
    }

    pub fn running(&mut self, left_out: &HashSet<WindowId>) -> crate::dock::Running {
        crate::dock::Running { apps: self.running_apps(left_out), groups: self.running_groups(left_out) }
    }

    fn running_apps(&mut self, left_out: &HashSet<WindowId>) -> Vec<crate::dock::RunningApp> {
        let focused = self.layout.focused_window();
        let mapped = |id: &WindowId| self.layout.is_mapped(*id) && !left_out.contains(id);
        let mut ids: Vec<WindowId> = self.window_map.keys().copied().filter(mapped).collect();
        ids.sort();

        let mut apps: Vec<crate::dock::RunningApp> = Vec::new();
        for id in ids {
            let Some((key, index_name)) = self.cached_dock_key(id) else {
                continue;
            };
            let is_focused = focused == Some(id);
            if let Some(existing) = apps.iter_mut().find(|app| app.app_id.eq_ignore_ascii_case(&key)) {
                existing.focused |= is_focused;
                existing.windows += 1;
                continue;
            }
            let title = self.window_title(id).filter(|title| !title.trim().is_empty());
            let name = index_name.or(title).unwrap_or_else(|| key.clone());
            let name: String = name.chars().take(128).collect();
            apps.push(crate::dock::RunningApp { name, app_id: key, focused: is_focused, windows: 1 });
        }

        apps.sort_by_key(|app| app.app_id.to_lowercase());
        apps
    }

    #[must_use]
    pub fn windows_for_app(&self, key: &str) -> Vec<WindowId> {
        let mut windows: Vec<WindowId> = self
            .window_map
            .keys()
            .copied()
            .filter(|id| self.layout.is_mapped(*id))
            .filter(|id| self.dock_key(*id).is_some_and(|candidate| candidate.eq_ignore_ascii_case(key)))
            .collect();
        windows.sort();
        windows
    }

    #[must_use]
    pub fn pin_identity(&self, app_id: &str) -> Option<(String, String)> {
        match self.app_directory.index() {
            Some(index) => index.get(app_id).map(|app| (app.name.clone(), app.command.clone())),
            None => crate::config::pin_identity_for_app_id(app_id),
        }
    }

    fn window_title(&self, id: WindowId) -> Option<String> {
        self.window_map.get(&id)?.identity().1
    }

    fn is_minimized(&self, id: WindowId) -> bool {
        self.layout.window_state(id).is_some_and(|state| state.minimized)
    }

    #[must_use]
    pub fn dock_menu_context(&self, index: usize) -> MenuContext {
        let Some(item) = self.dock.items().get(index).filter(|item| item.action != DockAction::OpenLauncher) else {
            return MenuContext::default();
        };
        let windows = match item.action {
            DockAction::Group(id) => self.layout.group_windows(GroupId::from_u64(id)),
            _ => self.windows_for_app(&item.app_id),
        };
        let windows = most_recent_first(&windows, self.layout.recent_windows())
            .into_iter()
            .map(|id| MenuWindow {
                id: id.as_u64(),
                title: self.window_title(id).unwrap_or_default(),
                minimized: self.is_minimized(id),
            })
            .collect();
        let actions = self
            .app_directory
            .index()
            .and_then(|index| index.get(&item.app_id))
            .map(|app| app.actions.iter().map(|action| action.name.clone()).collect())
            .unwrap_or_default();
        let quick = self
            .session
            .quicklists
            .get(&item.app_id)
            .map(|list| list.items.iter().map(|(_, label)| label.clone()).collect())
            .unwrap_or_default();
        MenuContext { windows, actions, quick }
    }

    pub(crate) fn run_shell_focus_action(&mut self, action: &crate::input::KeyAction) {
        use crate::input::KeyAction;
        let changed = match action {
            KeyAction::FocusDock => {
                !self.layout.overview_active() && !self.dock_suppressed() && self.dock.begin_keyboard()
            }
            KeyAction::FocusTopBar => self.focus_top_bar(),
            KeyAction::DockNav(delta) => self.dock.keyboard_step(*delta),
            KeyAction::DockLeave => self.dock.end_keyboard(),
            KeyAction::DockOpenMenu => {
                let Some(index) = self.dock.keyboard_index() else {
                    return;
                };
                let (area, context) = (self.dock_area(), self.dock_menu_context(index));
                self.dock.open_menu(index, area, &context) && self.dock.menu_step(1)
            }
            KeyAction::DockMenuNav(delta) => self.dock.menu_step(*delta),
            KeyAction::DockActivate => {
                let Some(index) = self.dock.keyboard_index() else {
                    return;
                };
                self.dock.end_keyboard();
                if self.dock.action(index) == Some(crate::dock::DockAction::OpenLauncher) {
                    self.toggle_launcher();
                } else {
                    self.activate_dock_item(index);
                }
                true
            }
            KeyAction::DockMenuActivate => {
                let Some((index, item)) = self.dock.menu_selected() else {
                    return;
                };
                self.dock.end_keyboard();
                self.run_dock_menu_item(index, item);
                true
            }
            _ => false,
        };
        if changed {
            self.queue_redraw();
        }
    }

    fn focus_top_bar(&mut self) -> bool {
        use crate::topbar::{OpenPopup, TopbarAction};
        if !self.topbar.app_menu().is_empty() && self.topbar.open_popup() != Some(OpenPopup::AppMenu) {
            self.open_app_menu(0);
            if self.topbar.open_popup() == Some(OpenPopup::AppMenu) {
                return true;
            }
        }
        if self.topbar.open_popup() != Some(OpenPopup::QuickSettings) {
            self.run_topbar_action(TopbarAction::ToggleQuickSettings);
        }
        self.topbar.focus_nav(1, 0)
    }

    pub fn activate_dock_item(&mut self, index: usize) {
        let Some(item) = self.dock.items().get(index).cloned() else {
            return;
        };
        if let DockAction::Group(id) = item.action {
            self.press_group(GroupId::from_u64(id));
            self.queue_redraw();
            return;
        }
        let ordered = most_recent_first(&self.windows_for_app(&item.app_id), self.layout.recent_windows());
        let candidates: Vec<(WindowId, bool)> = ordered.iter().map(|id| (*id, self.is_minimized(*id))).collect();
        match dock_click(&candidates, self.layout.focused_window()) {
            DockClick::Activate(id) => {
                self.activate_window_animated(id);
                self.refresh_dock();
                self.queue_redraw();
            }
            DockClick::Launch => self.launch_app(&item.app_id, &item.name, &item.command),
        }
    }

    fn preview_windows(&self, index: usize) -> Vec<crate::dock_preview::PreviewWindow> {
        self.dock_menu_context(index)
            .windows
            .into_iter()
            .filter_map(|window| {
                let frame = self.layout.window_state(WindowId::from_u64(window.id))?.frame_geometry();
                Some(crate::dock_preview::PreviewWindow {
                    id: window.id,
                    title: window.title,
                    minimized: window.minimized,
                    size: (frame.size.width, frame.size.height),
                })
            })
            .collect()
    }

    pub fn sync_dock_preview(&mut self) -> bool {
        let blocked = self.screen_locked()
            || !self.dock.is_enabled()
            || self.overview_covers_dock()
            || self.launcher.is_some()
            || self.dock_suppressed();
        if blocked {
            return self.dock.hide_preview();
        }
        let area = self.dock_area();
        let pos = self.seat.get_pointer().map(|pointer| pointer.current_location());
        let index = self.dock.preview_candidate().or_else(|| {
            let index = self.dock.preview_index()?;
            let pos = pos?;
            let over_tile = self.dock.item_at(area, pos) == Some(index);
            let keeps = self.dock.preview_layout(area).is_some_and(|layout| layout.keeps(pos));
            (over_tile || keeps).then_some(index)
        });
        let Some(index) = index else {
            return self.dock.hide_preview();
        };
        let windows = self.preview_windows(index);
        if windows.is_empty() {
            return self.dock.hide_preview();
        }
        self.dock.show_preview(index, windows)
    }

    pub fn cycle_app_windows(&mut self, index: usize, steps: i32) {
        let Some(item) = self.dock.items().get(index).filter(|item| item.action == DockAction::Activate) else {
            return;
        };
        let windows = self.windows_for_app(&item.app_id);
        let Some(next) = cycled(&windows, self.layout.focused_window(), steps) else {
            return;
        };
        self.activate_window_animated(next);
        self.refresh_dock();
        self.queue_redraw();
    }

    pub fn run_dock_menu_item(&mut self, index: usize, item: DockMenuItem) {
        let Some(tile) = self.dock.items().get(index).cloned() else {
            return;
        };
        if let DockAction::Group(id) = tile.action {
            self.run_group_menu_item(GroupId::from_u64(id), item);
            self.queue_redraw();
            return;
        }
        match item {
            DockMenuItem::Window(raw) => {
                let id = WindowId::from_u64(raw);
                if self.window_map.contains_key(&id) {
                    self.activate_window_animated(id);
                }
            }
            DockMenuItem::ShowAllWindows => self.open_overview(),
            DockMenuItem::Open | DockMenuItem::NewWindow => {
                self.launch_app(&tile.app_id, &tile.name, &tile.command);
            }
            DockMenuItem::Action(slot) => {
                let command = self
                    .app_directory
                    .index()
                    .and_then(|index| index.get(&tile.app_id))
                    .and_then(|app| app.actions.get(slot))
                    .map(|action| action.command.clone());
                if let Some(command) = command {
                    self.launch_app(&tile.app_id, &tile.name, &command);
                }
            }
            DockMenuItem::Quick(slot) => {
                if let Some(list) = self.session.quicklists.get(&tile.app_id)
                    && let Some((id, _)) = list.items.get(slot)
                {
                    crate::launcher_entry::click(list.bus.clone(), list.path.clone(), *id);
                }
            }
            DockMenuItem::Pin | DockMenuItem::Unpin => self.toggle_dock_pin(index),
            DockMenuItem::Hide => {
                for id in self.windows_for_app(&tile.app_id) {
                    if !self.is_minimized(id) {
                        self.minimize_with_flight(id);
                    }
                }
            }
            DockMenuItem::Quit => {
                for id in self.windows_for_app(&tile.app_id) {
                    if let Some(toplevel) = self.window_map.get(&id).and_then(|w| w.toplevel()) {
                        toplevel.send_close();
                    }
                }
                self.reconcile_space();
            }
            DockMenuItem::HideGroup
            | DockMenuItem::ShowGroup
            | DockMenuItem::RenameGroup
            | DockMenuItem::DissolveGroup
            | DockMenuItem::CloseGroup => {}
        }
        self.refresh_dock();
        self.queue_redraw();
    }

    fn run_group_menu_item(&mut self, id: GroupId, item: DockMenuItem) {
        match item {
            DockMenuItem::Window(window) => self.raise_group(id, Some(WindowId::from_u64(window))),
            DockMenuItem::HideGroup => self.hide_group(id),
            DockMenuItem::ShowGroup => self.raise_group(id, None),
            DockMenuItem::RenameGroup => {
                self.dock.begin_rename(id.as_u64(), self.dock_area());
            }
            DockMenuItem::DissolveGroup => self.dissolve_group(id),
            DockMenuItem::CloseGroup => self.close_group(id),
            _ => {}
        }
    }

    pub(crate) fn run_dock_rename(&mut self, key: crate::topbar::FieldKey) {
        match key {
            crate::topbar::FieldKey::Submit => {
                if let Some((id, name)) = self.dock.finish_rename() {
                    self.rename_group(GroupId::from_u64(id), &name);
                }
            }
            crate::topbar::FieldKey::Cancel => {
                self.dock.close_menu();
            }
            key => {
                self.dock.edit_name(|field| key.edit(field));
            }
        }
        self.queue_redraw();
    }

    pub fn mint_granted_token(&mut self, app_id: Option<String>) -> String {
        let max_age = crate::handlers::xdg_activation::MAX_TOKEN_AGE;
        let activation = &mut self.protocols.xdg_activation_state;
        activation.retain_tokens(|_, data| data.timestamp.elapsed() <= max_age);
        let data = XdgActivationTokenData {
            app_id: app_id.filter(|app_id| !app_id.trim().is_empty()),
            ..XdgActivationTokenData::default()
        };
        let app = data.app_id.clone();
        let (token, data) = activation.create_external_token(data);
        crate::handlers::xdg_activation::grant(data);
        self.session.launch_intent.record(app, std::time::Instant::now());
        token.as_str().to_string()
    }

    pub fn take_launch_intent(&mut self, id: WindowId) -> bool {
        let app = self.dock_key(id);
        let pid = self.window_map.get(&id).and_then(|window| self.window_pid(window));
        let bridged = pid.is_some_and(crate::force_quit::is_x11_bridge);
        self.session.launch_intent.take_for_activation(
            app.as_deref(),
            |spawned| {
                !bridged
                    && pid.zip(i32::try_from(spawned).ok()).is_some_and(|(pid, spawned)| descends_from(pid, spawned))
            },
            std::time::Instant::now(),
        )
    }

    pub fn activate_notification(&mut self, id: u32) {
        let token = self.mint_granted_token(None);
        if self.topbar.alert().is_some_and(|alert| alert.id == id) {
            self.topbar.dismiss_alert();
        }
        if let Some(app) = self.notifications.activate(id, Some(&token)) {
            self.raise_app(&app);
        }
    }

    fn raise_app(&mut self, app: &str) {
        let mut windows = self.windows_for_app(&self.dock_key_for_desktop_id(app));
        if windows.is_empty()
            && let Some(id) = self.app_directory.index().and_then(|index| index.get(app)).map(|entry| entry.id.clone())
        {
            windows = self.windows_for_app(&self.dock_key_for_desktop_id(&id));
        }
        let ordered = most_recent_first(&windows, self.layout.recent_windows());
        let candidates: Vec<(WindowId, bool)> = ordered.iter().map(|id| (*id, self.is_minimized(*id))).collect();
        if let DockClick::Activate(id) = dock_click(&candidates, self.layout.focused_window()) {
            self.activate_window_animated(id);
            self.refresh_dock();
            self.queue_redraw();
        }
    }

    pub fn open_terminal_tab(&mut self) {
        let terminal = crate::global_menu::terminal_command();
        if !glide_app::integration::is_glide_terminal(&terminal) {
            let _ = self.spawn_user_command(&terminal);
            return;
        }
        let token = self.mint_granted_token(Some(GLIDE_TERMINAL_APP.to_string()));
        let home = glide_config::home().unwrap_or_else(|| std::path::PathBuf::from("/"));
        let spawned = std::thread::Builder::new().name("glide-open-terminal".into()).spawn(move || {
            if glide_app::integration::open_terminal_tab(&home, &[], &token).is_ok() {
                return;
            }
            let env = [("XDG_ACTIVATION_TOKEN", token.as_str()), ("DESKTOP_STARTUP_ID", token.as_str())];
            if let Err(err) = crate::spawn_shell_command_with_env(&terminal, &env) {
                tracing::error!(terminal, ?err, "failed to open a terminal");
            }
        });
        if let Err(err) = spawned {
            tracing::warn!("cannot reach the terminal service: {err}");
        }
    }

    pub fn spawn_user_command(&mut self, command: &str) -> std::io::Result<u32> {
        let token = self.mint_granted_token(None);
        let env = [("XDG_ACTIVATION_TOKEN", token.as_str()), ("DESKTOP_STARTUP_ID", token.as_str())];
        let pid = crate::spawn_shell_command_with_env(command, &env)?;
        self.session.launch_intent.attach_pid(pid);
        Ok(pid)
    }

    pub fn spawn_user_process(&mut self, mut command: std::process::Command) -> std::io::Result<u32> {
        let token = self.mint_granted_token(None);
        command.env("XDG_ACTIVATION_TOKEN", &token).env("DESKTOP_STARTUP_ID", &token);
        let pid = crate::spawn_detached(command)?;
        self.session.launch_intent.attach_pid(pid);
        Ok(pid)
    }

    #[must_use]
    pub fn holds_focus(&self, pid: i32) -> bool {
        if self.screen_locked() {
            return false;
        }
        let Some(surface) = self.seat.get_keyboard().and_then(|keyboard| keyboard.current_focus()) else {
            return false;
        };
        let Some(client) = smithay::reexports::wayland_server::Resource::client(&surface) else {
            return false;
        };
        client.get_credentials(&self.display_handle).is_ok_and(|credentials| {
            let holds = descends_from(pid, credentials.pid);
            if !holds {
                tracing::info!(pid, focused = credentials.pid, "refused: the caller does not hold focus");
            }
            holds
        })
    }

    pub fn mint_activation_token_for(&mut self, pid: i32, app_id: Option<String>) -> Option<String> {
        self.holds_focus(pid).then(|| self.mint_granted_token(app_id))
    }

    pub fn launch_app(&mut self, app_id: &str, name: &str, command: &str) {
        if command.trim().is_empty() {
            tracing::debug!(%app_id, "nothing to launch: the entry has no command");
            return;
        }
        let token = self.mint_granted_token(Some(app_id.to_string()));
        let env = [("XDG_ACTIVATION_TOKEN", token.as_str()), ("DESKTOP_STARTUP_ID", token.as_str())];
        match crate::spawn_shell_command_with_env(command, &env) {
            Ok(pid) => self.session.launch_intent.attach_pid(pid),
            Err(err) => {
                tracing::error!(%command, ?err, "failed to launch an app");
                return;
            }
        }
        let running = !self.windows_for_app(app_id).is_empty();
        if !running && self.dock.begin_launch(app_id, name, command) {
            self.reveal_dock_for_attention();
            self.refresh_dock();
            self.arm_launch_timeout();
        }
        self.queue_redraw();
    }

    fn arm_launch_timeout(&self) {
        let timer = Timer::from_duration(LAUNCH_TIMEOUT + std::time::Duration::from_millis(50));
        let result = self.loop_handle.insert_source(timer, |_, (), state| {
            if state.refresh_dock() {
                state.queue_redraw();
            }
            TimeoutAction::Drop
        });
        if let Err(err) = result {
            tracing::warn!(?err, "failed to arm the launch feedback timeout");
        }
    }

    fn focused_dock_key(&self) -> Option<String> {
        self.layout.focused_window().and_then(|id| self.dock_key(id))
    }

    fn set_app_attention(&mut self, key: &str, urgent: bool) -> bool {
        if !urgent {
            return self.dock.set_urgent(key, false);
        }
        if self.focused_dock_key().is_some_and(|focused| focused.eq_ignore_ascii_case(key)) {
            return false;
        }
        if !self.dock.set_urgent(key, true) {
            return false;
        }
        self.reveal_dock_for_attention();
        true
    }

    fn reveal_dock_for_attention(&mut self) {
        if !self.dock_suppressed() {
            self.dock.reveal_for(ATTENTION_REVEAL);
        }
    }

    pub fn demand_attention(&mut self, id: WindowId) {
        let Some(key) = self.dock_key(id) else {
            return;
        };
        if self.set_app_attention(&key, true) {
            tracing::debug!(%key, "an app asked for attention");
            self.refresh_dock();
            self.queue_redraw();
        }
    }

    fn dock_key_for_desktop_id(&self, desktop_id: &str) -> String {
        let index = self.app_directory.index();
        self.dock
            .items()
            .iter()
            .filter(|item| item.action == DockAction::Activate)
            .find(|item| {
                item.app_id.eq_ignore_ascii_case(desktop_id)
                    || index
                        .and_then(|index| index.get(&item.app_id))
                        .is_some_and(|app| app.id.eq_ignore_ascii_case(desktop_id))
            })
            .map_or_else(|| desktop_id.to_string(), |item| item.app_id.clone())
    }

    pub fn handle_launcher_entry(&mut self, desktop_id: &str, update: &crate::launcher_entry::EntryUpdate) {
        let entry = self.launcher_entries.entry(desktop_id.to_lowercase()).or_default();
        entry.merge(update);
        let state = *entry;
        let key = self.dock_key_for_desktop_id(desktop_id);
        if let Some(quicklist) = update.quicklist.clone() {
            if quicklist.items.is_empty() {
                self.session.quicklists.retain(|name, list| *name != key || list.bus != quicklist.bus);
            } else {
                self.session.quicklists.insert(key.clone(), quicklist);
            }
        }
        let mut changed = self.dock.set_badge(&key, state.badge());
        if update.urgent.is_some() {
            changed |= self.set_app_attention(&key, state.urgent);
        }
        if changed {
            self.refresh_dock();
            self.queue_redraw();
        }
    }

    pub fn handle_app_index(&mut self, reply: crate::app_index::Reply) {
        if matches!(reply, crate::app_index::Reply::Index(_))
            && let Some(handoff) = self.handoff.as_mut()
        {
            handoff.mark_apps();
        }
        self.app_directory.apply(reply);
        self.dock_keys.forget_keys();
        if self.refresh_dock() {
            self.queue_redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u64) -> WindowId {
        WindowId::from_u64(n)
    }

    #[test]
    fn the_wheel_walks_an_apps_windows_in_a_stable_ring() {
        let windows = [id(3), id(5), id(9)];
        assert_eq!(cycled(&windows, Some(id(5)), 1), Some(id(9)));
        assert_eq!(cycled(&windows, Some(id(9)), 1), Some(id(3)), "it wraps");
        assert_eq!(cycled(&windows, Some(id(3)), -1), Some(id(9)));
        assert_eq!(cycled(&windows, Some(id(3)), 4), Some(id(5)));
        assert_eq!(cycled(&windows, None, 1), Some(id(3)), "from another app the first comes forward");
        assert_eq!(cycled(&windows, Some(id(42)), -1), Some(id(9)));
        assert_eq!(cycled(&[], Some(id(1)), 1), None);
    }

    #[test]
    fn an_app_with_no_windows_launches() {
        assert_eq!(dock_click(&[], None), DockClick::Launch);
        assert_eq!(dock_click(&[], Some(id(3))), DockClick::Launch);
    }

    #[test]
    fn clicking_the_focused_app_keeps_it_focused_and_never_minimizes() {
        let candidates = [(id(1), false)];
        assert_eq!(dock_click(&candidates, Some(id(1))), DockClick::Activate(id(1)));
        let several = [(id(2), false), (id(1), false)];
        assert_eq!(dock_click(&several, Some(id(1))), DockClick::Activate(id(1)), "no cycling to the next window");
    }

    #[test]
    fn clicking_another_app_raises_its_most_recent_visible_window() {
        let candidates = [(id(5), true), (id(3), false), (id(1), false)];
        assert_eq!(dock_click(&candidates, Some(id(9))), DockClick::Activate(id(3)));
    }

    #[test]
    fn when_every_window_is_minimized_the_most_recent_is_restored() {
        let candidates = [(id(4), true), (id(2), true)];
        assert_eq!(dock_click(&candidates, None), DockClick::Activate(id(4)));
    }

    #[test]
    fn recency_follows_focus_history_then_the_newest_untouched_window() {
        let windows = [id(1), id(2), id(3), id(4)];
        let history = [id(9), id(2), id(1), id(2)];
        assert_eq!(most_recent_first(&windows, &history), vec![id(2), id(1), id(4), id(3)]);
    }

    #[test]
    fn a_cached_key_is_reused_while_the_app_id_is_unchanged() {
        let mut cache = DockKeyCache::default();
        cache.remember_key(id(1), Some("firefox"), "firefox".into(), Some("Firefox".into()));
        assert_eq!(cache.key(id(1), Some("firefox")), Some(("firefox", Some("Firefox"))));
        assert_eq!(cache.key(id(2), Some("firefox")), None);
    }

    #[test]
    fn an_app_id_change_misses_the_cache() {
        let mut cache = DockKeyCache::default();
        cache.remember_key(id(1), None, fallback_key(id(1)), None);
        assert!(cache.key(id(1), None).is_some());
        assert_eq!(cache.key(id(1), Some("org.gnome.Nautilus")), None);
        cache.remember_key(id(3), Some("a"), "a".into(), None);
        assert_eq!(cache.key(id(3), Some("b")), None);
        assert_eq!(cache.key(id(3), None), None);
    }

    #[test]
    fn closing_a_window_drops_its_key_and_pid() {
        let mut cache = DockKeyCache::default();
        cache.remember_pid(id(1), Some(100));
        cache.remember_pid(id(2), None);
        cache.remember_key(id(1), None, "app".into(), None);
        cache.remember_key(id(2), Some("b"), "b".into(), None);
        cache.retain_windows(|window| window == id(2));
        assert_eq!(cache.pid(id(1)), PidLookup::Unknown);
        assert_eq!(cache.key(id(1), None), None);
        assert_eq!(cache.pid(id(2)), PidLookup::Known(None));
        assert!(cache.key(id(2), Some("b")).is_some());
    }

    #[test]
    fn an_index_reload_forgets_keys_but_keeps_pids() {
        let mut cache = DockKeyCache::default();
        cache.remember_pid(id(1), Some(42));
        cache.remember_key(id(1), None, fallback_key(id(1)), None);
        cache.forget_keys();
        assert_eq!(cache.key(id(1), None), None);
        assert_eq!(cache.pid(id(1)), PidLookup::Known(Some(42)));
    }

    #[test]
    fn anonymous_windows_get_a_stable_key_that_is_not_their_title() {
        assert_eq!(fallback_key(id(12)), "window-12");
        assert_eq!(fallback_key(id(12)), fallback_key(id(12)));
    }
}
