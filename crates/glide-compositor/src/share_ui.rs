use std::collections::{HashMap, HashSet};
use std::os::unix::net::UnixStream;

use glide_layout::WindowId;
use glide_share::model::{App, Entry, Outcome, Picker, Request, Screen, Source};
use glide_share::render::Cache;
use smithay::input::keyboard::{Keysym, ModifiersState};
use smithay::output::Output;
use smithay::utils::{Logical, Point};

use crate::raster::Rect;
use crate::screen_share::{Grant, Hidden, ShareTarget, ShareWaiter};
use crate::shot::refuse;
use crate::state::GlideState;
use crate::window::GlideWindow;

pub struct SharePicker {
    pub output: Output,
    pub picker: Picker,
    pub cache: Cache,
    pub dock: Option<crate::dock::Dock>,
    pub glass: smithay::backend::renderer::element::solid::SolidColorBuffer,
    scroll: glide_shell::scroll::ScrollAccumulator,
}

pub struct Shown {
    pub windows: Vec<GlideWindow>,
    pub running: crate::dock::Running,
    pub names_app: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareKey {
    Cancel,
    Confirm,
    Activate,
    Step(i32),
}

#[must_use]
pub fn shortcut(modifiers: &ModifiersState, raw_syms: &[Keysym], modified_sym: Keysym) -> Option<ShareKey> {
    let matches = |want: Keysym| modified_sym == want || raw_syms.contains(&want);
    let plain = !modifiers.ctrl && !modifiers.alt && !modifiers.logo;
    if matches(Keysym::Escape) {
        return Some(ShareKey::Cancel);
    }
    if !plain {
        return None;
    }
    if matches(Keysym::Return) || matches(Keysym::KP_Enter) {
        return Some(ShareKey::Confirm);
    }
    if matches(Keysym::space) {
        return Some(ShareKey::Activate);
    }
    let back = matches(Keysym::ISO_Left_Tab) || (matches(Keysym::Tab) && modifiers.shift);
    if back || matches(Keysym::Up) || matches(Keysym::Left) {
        return Some(ShareKey::Step(-1));
    }
    let forward = matches(Keysym::Tab) || matches(Keysym::Down) || matches(Keysym::Right);
    forward.then_some(ShareKey::Step(1))
}

fn monitor_label(name: &str, model: &str) -> String {
    let built_in = ["eDP", "LVDS", "DSI"].iter().any(|kind| name.starts_with(kind));
    match model.trim() {
        _ if built_in => crate::i18n::t(crate::i18n::Key::ShareBuiltIn).to_string(),
        "" | "Unknown" => name.to_string(),
        model => model.to_string(),
    }
}

#[must_use]
pub fn with_dialogs(hidden: &HashSet<WindowId>, parents: &HashMap<WindowId, Option<WindowId>>) -> HashSet<WindowId> {
    parents
        .keys()
        .copied()
        .filter(|id| {
            let mut at = Some(*id);
            for _ in 0..=parents.len() {
                match at {
                    Some(id) if hidden.contains(&id) => return true,
                    Some(id) => at = parents.get(&id).copied().flatten(),
                    None => return false,
                }
            }
            false
        })
        .collect()
}

impl GlideState {
    #[must_use]
    pub fn share_picker_active(&self) -> bool {
        self.session.share_picker.as_ref().is_some_and(|open| !open.cache.is_closing())
    }

    fn live_share_picker(&mut self) -> Option<&mut SharePicker> {
        self.session.share_picker.as_mut().filter(|open| !open.cache.is_closing())
    }

    fn share_picker_area(&self) -> Option<Rect> {
        self.space.output_geometry(&self.session.share_picker.as_ref()?.output)
    }

    fn share_screens(&self) -> Vec<Screen> {
        self.space
            .outputs()
            .map(|output| {
                let owner = self.output_ids.get(output).copied();
                let desktops: Vec<_> = self.layout.workspaces().filter(|desktop| desktop.output == owner).collect();
                let area = self.space.output_geometry(output).unwrap_or_default();
                let entry = |id: &WindowId| {
                    let state = self.layout.window_state(*id).filter(|state| state.mapped)?;
                    let frame = crate::state::logical_rect(state.frame_geometry());
                    Some(Entry {
                        id: id.as_u64(),
                        title: self.window_map.get(id)?.display_name(),
                        app: self.dock_key(*id),
                        frame: Rect::new(frame.loc - area.loc, frame.size),
                        minimized: state.minimized,
                    })
                };
                Screen {
                    name: output.name(),
                    label: monitor_label(&output.name(), &output.physical_properties().model),
                    size: area.size,
                    scale: output.current_scale().fractional_scale(),
                    active: desktops.iter().position(|desktop| self.layout.is_shown(desktop.id)).unwrap_or(0),
                    desks: desktops.iter().map(|desktop| desktop.windows.iter().filter_map(entry).collect()).collect(),
                }
            })
            .collect()
    }

    pub fn open_share_picker(&mut self) {
        if self.screen_locked()
            || self.greeter.is_some()
            || self.picker_active()
            || self.shot_active()
            || self.share_picker_active()
            || self.polkit_focused()
            || self.keychain_focused()
            || self.handoff_blocks_input()
        {
            self.refuse_share_waiters("the screen cannot be captured right now");
            return;
        }
        let Some((output, _)) = self.pointer_output() else {
            self.refuse_share_waiters("no output to capture");
            return;
        };
        self.cancel_power_dialog();
        if self.switcher_open() {
            self.cancel_switcher();
        }
        let screens = self.share_screens();
        let screen = screens.iter().position(|screen| screen.name == output.name()).unwrap_or(0);
        let waiter = self.session.share_waiters.first();
        let app_id = waiter.and_then(|waiter| waiter.app_id.clone()).filter(|id| !id.is_empty());
        let app = app_id.map(|id| {
            let known = self.app_directory.index().and_then(|index| index.get(&id));
            App { name: known.map_or_else(|| id.clone(), |app| app.name.clone()), id }
        });
        let cursor = waiter.and_then(|waiter| waiter.cursor).unwrap_or(true);
        self.session.share_picker = Some(SharePicker {
            output,
            picker: Picker::new(app, screens, screen, cursor),
            cache: Cache::default(),
            dock: None,
            glass: smithay::backend::renderer::element::solid::SolidColorBuffer::default(),
            scroll: glide_shell::scroll::ScrollAccumulator::default(),
        });
        self.queue_redraw();
    }

    pub fn request_screen_share(
        &mut self, waiter: UnixStream, app_id: Option<String>, cursor: Option<bool>, restore: Option<u64>,
    ) {
        if self.share_picker_active() {
            refuse(&waiter, "another application is already asking to share the screen");
            return;
        }
        let granted = restore.and_then(|id| self.share_grant(id, app_id.as_deref()));
        self.session.share_waiters.push(ShareWaiter { stream: waiter, app_id, cursor });
        match granted {
            Some(grant) => self.start_screen_share(grant.target, grant.cursor),
            None => self.open_share_picker(),
        }
    }

    fn share_grant(&self, id: u64, app_id: Option<&str>) -> Option<Grant> {
        let grant = self.session.share_grants.iter().find(|grant| grant.is_for(id, app_id))?;
        let on_screen = self.space.outputs().any(|output| output == grant.target.output());
        (on_screen && !self.screen_locked() && self.greeter.is_none()).then(|| grant.clone())
    }

    fn refuse_share_waiters(&mut self, reason: &str) {
        for waiter in self.session.share_waiters.drain(..) {
            refuse(&waiter.stream, reason);
        }
    }

    pub fn cancel_share_picker(&mut self) {
        self.refuse_share_waiters("cancelled");
        self.close_share_picker();
    }

    fn close_share_picker(&mut self) {
        if let Some(open) = self.live_share_picker() {
            open.cache.close();
            self.shell_cursor = None;
            self.queue_redraw();
        }
    }

    pub fn refresh_share_picker(&mut self) {
        if self.share_picker_active() {
            let screens = self.share_screens();
            let Some(area) = self.share_picker_area() else {
                return;
            };
            if let Some(open) = self.live_share_picker()
                && open.picker.screens() != screens
            {
                open.picker.set_screens(screens, area);
                self.queue_redraw();
            }
        }
    }

    pub fn tick_share_picker(&mut self) -> bool {
        if self.session.share_picker.is_none() {
            return false;
        }
        if self.share_picker_area().is_none() || self.screen_locked() {
            self.cancel_share_picker();
            self.session.share_picker = None;
            return true;
        }
        let Some(open) = self.session.share_picker.as_mut() else {
            return false;
        };
        if !open.cache.tick() {
            self.session.share_picker = None;
            return true;
        }
        open.cache.is_animating()
    }

    pub fn share_picker_motion(&mut self, pos: Point<f64, Logical>) -> bool {
        let Some(area) = self.share_picker_area() else {
            return false;
        };
        let Some(open) = self.live_share_picker() else {
            return false;
        };
        let changed = open.picker.hover(area, pos);
        self.shell_cursor = Some(smithay::input::pointer::CursorIcon::Default);
        if changed {
            self.queue_redraw();
        }
        true
    }

    pub fn share_picker_button(&mut self, pos: Point<f64, Logical>, button: u32) -> bool {
        let Some(area) = self.share_picker_area() else {
            return false;
        };
        let Some(open) = self.live_share_picker() else {
            return false;
        };
        if button == crate::shot::model::BTN_LEFT {
            let outcome = open.picker.press(area, pos);
            self.apply_share_outcome(outcome);
        }
        true
    }

    pub fn share_picker_scroll(&mut self, delta: glide_shell::scroll::ScrollDelta) {
        let Some(area) = self.share_picker_area() else {
            return;
        };
        if let Some(open) = self.live_share_picker() {
            let steps = open.scroll.feed(delta);
            if open.picker.scroll_by(area, steps) {
                self.queue_redraw();
            }
        }
    }

    pub fn share_picker_key(&mut self, key: ShareKey) {
        let Some(area) = self.share_picker_area() else {
            return;
        };
        let Some(open) = self.live_share_picker() else {
            return;
        };
        let outcome = match key {
            ShareKey::Cancel => Outcome::Cancel,
            ShareKey::Confirm => open.picker.confirm(),
            ShareKey::Activate => open.picker.activate_focused(),
            ShareKey::Step(delta) => open.picker.step(area, delta),
        };
        self.apply_share_outcome(outcome);
    }

    fn apply_share_outcome(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Nothing => {}
            Outcome::Redraw => self.queue_redraw(),
            Outcome::Cancel => self.cancel_share_picker(),
            Outcome::Start(request) => match self.share_target(&request) {
                Some(target) => {
                    self.start_screen_share(target, request.cursor);
                    self.close_share_picker();
                }
                None => self.cancel_share_picker(),
            },
        }
    }

    fn share_target(&mut self, request: &Request) -> Option<ShareTarget> {
        let output = self.space.outputs().find(|output| output.name() == request.screen)?.clone();
        let mut windows: Vec<GlideWindow> =
            request.windows.iter().filter_map(|id| self.window_map.get(&WindowId::from_u64(*id)).cloned()).collect();
        match request.source {
            Source::Screen => {
                let hidden = (!windows.is_empty()).then(|| self.hiding(windows, request));
                Some(ShareTarget::Screen { output, hidden })
            }
            Source::Window if windows.len() > 1 => Some(ShareTarget::MultiWindow { windows, output }),
            Source::Window => windows.pop().map(|window| ShareTarget::Window { window, output }),
        }
    }

    fn hiding(&mut self, windows: Vec<GlideWindow>, request: &Request) -> Hidden {
        let ids: Vec<WindowId> = windows.iter().filter_map(|window| self.window_to_id.get(window).copied()).collect();
        let screens = self.session.share_picker.as_ref().map_or(&[][..], |open| open.picker.screens());
        let seen = screens.iter().filter(|screen| screen.name == request.screen).flat_map(|screen| &screen.desks);
        let allowed = seen
            .flatten()
            .filter(|entry| !request.windows.contains(&entry.id))
            .map(|entry| WindowId::from_u64(entry.id))
            .collect();
        let apps = ids.iter().filter_map(|id| self.dock_key(*id)).collect();
        let pids = ids.iter().filter_map(|id| self.cached_pid(*id));
        let pids = pids.filter(|pid| !crate::force_quit::is_x11_bridge(*pid)).collect();
        Hidden { windows, apps, pids, allowed }
    }

    fn left_out(&mut self, hidden: &Hidden) -> HashSet<WindowId> {
        let chosen = hidden.windows.iter().filter_map(|window| self.window_to_id.get(window).copied());
        let mut left_out: HashSet<WindowId> = chosen.collect();
        let ids: Vec<WindowId> = self.window_map.keys().copied().collect();
        for id in ids {
            let pid = self.cached_pid(id);
            if hidden.takes(id, self.dock_key(id).as_deref(), pid) {
                left_out.insert(id);
            }
        }
        self.with_their_dialogs(&left_out)
    }

    #[must_use]
    pub fn with_their_dialogs(&self, hidden: &HashSet<WindowId>) -> HashSet<WindowId> {
        let parent = |id: &WindowId| self.layout.window_state(*id).and_then(|state| state.parent);
        with_dialogs(hidden, &self.window_map.keys().map(|id| (*id, parent(id))).collect())
    }

    pub fn unseen_by_viewers(&mut self) -> Vec<HashSet<WindowId>> {
        let targets: Vec<ShareTarget> = self.session.screen_shares.iter().map(|stream| stream.target.clone()).collect();
        let all_but = |state: &Self, shared: &[GlideWindow]| {
            state.window_map.iter().filter(|(_, window)| !shared.contains(window)).map(|(id, _)| *id).collect()
        };
        targets
            .iter()
            .filter_map(|target| match target {
                ShareTarget::Screen { hidden, .. } => hidden.as_ref().map(|hidden| self.left_out(hidden)),
                ShareTarget::Window { window, .. } => Some(all_but(self, std::slice::from_ref(window))),
                ShareTarget::MultiWindow { windows, .. } => Some(all_but(self, windows)),
            })
            .collect()
    }

    pub fn stage_cast(&mut self, output: &Output) -> Option<(HashSet<WindowId>, crate::dock::Running, bool)> {
        let open = self.session.share_picker.as_ref().filter(|open| open.output == *output)?;
        let hidden = open.picker.hidden().iter().map(|id| WindowId::from_u64(*id)).collect();
        let start = open.picker.start();
        let left_out = self.with_their_dialogs(&hidden);
        let target = if let Outcome::Start(request) = start { self.share_target(&request) } else { None };
        let unseen = match target {
            Some(ShareTarget::Screen { hidden: Some(hidden), .. }) => self.left_out(&hidden),
            _ => HashSet::new(),
        };
        let names_app = self.layout.focused_window().is_none_or(|id| !unseen.contains(&id));
        let running = self.running(&unseen);
        Some((left_out, running, names_app))
    }

    pub fn shown_in_shares(&mut self, output: &Output) -> HashMap<u64, Shown> {
        let hiding: Vec<(u64, Hidden)> = self
            .session
            .screen_shares
            .iter()
            .filter(|stream| stream.output() == output)
            .filter_map(|stream| {
                let ShareTarget::Screen { hidden: Some(hidden), .. } = &stream.target else {
                    return None;
                };
                Some((stream.id, hidden.clone()))
            })
            .collect();
        let mut shown = HashMap::new();
        for (stream, hidden) in hiding {
            let left_out = self.left_out(&hidden);
            let kept = |window: &&GlideWindow| self.window_to_id.get(*window).is_some_and(|id| !left_out.contains(id));
            let windows = self.space.elements().rev().filter(kept).cloned().collect();
            let names_app = self.layout.focused_window().is_none_or(|id| !left_out.contains(&id));
            shown.insert(stream, Shown { windows, running: self.running(&left_out), names_app });
        }
        shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialogs_of_a_hidden_window_are_hidden_with_it() {
        let id = WindowId::from_u64;
        let parents = HashMap::from([
            (id(1), None),
            (id(2), Some(id(1))),
            (id(3), Some(id(2))),
            (id(4), None),
            (id(5), Some(id(6))),
            (id(6), Some(id(5))),
        ]);
        let left_out = with_dialogs(&HashSet::from([id(1)]), &parents);
        assert_eq!(left_out, HashSet::from([id(1), id(2), id(3)]));
        assert!(with_dialogs(&HashSet::new(), &parents).is_empty());
    }

    #[test]
    fn the_picker_takes_its_own_keys_and_leaves_the_rest() {
        let plain = ModifiersState::default();
        let key = |modifiers: &ModifiersState, sym| shortcut(modifiers, &[sym], sym);
        assert_eq!(key(&plain, Keysym::Escape), Some(ShareKey::Cancel));
        assert_eq!(key(&plain, Keysym::Return), Some(ShareKey::Confirm));
        assert_eq!(key(&plain, Keysym::space), Some(ShareKey::Activate));
        assert_eq!(key(&plain, Keysym::Down), Some(ShareKey::Step(1)));
        assert_eq!(key(&plain, Keysym::a), None);
        let shift = ModifiersState { shift: true, ..plain };
        assert_eq!(key(&shift, Keysym::Tab), Some(ShareKey::Step(-1)));
        let logo = ModifiersState { logo: true, ..plain };
        assert_eq!(key(&logo, Keysym::Return), None, "a chord never starts a share");
    }
}
