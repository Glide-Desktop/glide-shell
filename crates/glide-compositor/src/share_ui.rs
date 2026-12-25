use std::collections::{HashMap, HashSet};
use std::os::unix::net::UnixStream;

use glide_layout::WindowId;
use glide_share::model::{Entry, Outcome, Picker, Request, Screen, Source};
use glide_share::render::Cache;
use smithay::input::keyboard::{Keysym, ModifiersState};
use smithay::output::Output;
use smithay::utils::{Logical, Point};

use crate::raster::Rect;
use crate::screen_share::{ShareTarget, ShareWaiter};
use crate::shot::refuse;
use crate::state::GlideState;
use crate::window::GlideWindow;

pub struct SharePicker {
    pub output: Output,
    pub picker: Picker,
    pub cache: Cache,
    scroll: glide_shell::scroll::ScrollAccumulator,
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
                let desktops = self.layout.workspaces().filter(|desktop| desktop.output == owner);
                let windows = desktops
                    .enumerate()
                    .flat_map(|(index, desktop)| {
                        let label =
                            crate::i18n::t(crate::i18n::Key::OverviewDesktop).replace("{}", &(index + 1).to_string());
                        desktop.windows.iter().map(move |id| (*id, label.clone()))
                    })
                    .filter(|(id, _)| self.layout.is_mapped(*id))
                    .filter_map(|(id, desktop)| {
                        let title = self.window_map.get(&id)?.display_name();
                        Some(Entry { id: id.as_u64(), title, app: self.dock_key(id), desktop })
                    })
                    .collect();
                Screen { name: output.name(), windows }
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
        let named = app_id.as_deref().and_then(|id| self.app_directory.index()?.get(id)).map(|app| app.name.clone());
        let cursor = waiter.and_then(|waiter| waiter.cursor).unwrap_or(true);
        self.session.share_picker = Some(SharePicker {
            output,
            picker: Picker::new(named.or(app_id), screens, screen, cursor),
            cache: Cache::default(),
            scroll: glide_shell::scroll::ScrollAccumulator::default(),
        });
        self.queue_redraw();
    }

    pub fn request_screen_share(&mut self, waiter: UnixStream, app_id: Option<String>, cursor: Option<bool>) {
        if self.share_picker_active() {
            refuse(&waiter, "another application is already asking to share the screen");
            return;
        }
        self.session.share_waiters.push(ShareWaiter { stream: waiter, app_id, cursor });
        self.open_share_picker();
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
            if let Some(open) = self.live_share_picker()
                && open.picker.screens() != screens
            {
                open.picker.set_screens(screens);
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

    fn share_target(&self, request: &Request) -> Option<ShareTarget> {
        let output = self.space.outputs().find(|output| output.name() == request.screen)?.clone();
        let mut windows: Vec<GlideWindow> =
            request.windows.iter().filter_map(|id| self.window_map.get(&WindowId::from_u64(*id)).cloned()).collect();
        match request.source {
            Source::Screen => Some(ShareTarget::Screen { output, hidden: (!windows.is_empty()).then_some(windows) }),
            Source::Window if windows.len() > 1 => Some(ShareTarget::MultiWindow { windows, output }),
            Source::Window => windows.pop().map(|window| ShareTarget::Window { window, output }),
        }
    }

    #[must_use]
    pub fn windows_shown_in_shares(&self, output: &Output) -> HashMap<u64, Vec<GlideWindow>> {
        let hiding = self.session.screen_shares.iter().filter(|stream| stream.output() == output);
        hiding
            .filter_map(|stream| {
                let ShareTarget::Screen { hidden: Some(hidden), .. } = &stream.target else {
                    return None;
                };
                let hidden = hidden.iter().filter_map(|window| self.window_to_id.get(window).copied()).collect();
                let parents = self
                    .window_map
                    .keys()
                    .map(|id| (*id, self.layout.window_state(*id).and_then(|state| state.parent)))
                    .collect();
                let left_out = with_dialogs(&hidden, &parents);
                let shown = self
                    .space
                    .elements()
                    .rev()
                    .filter(|window| self.window_to_id.get(*window).is_some_and(|id| !left_out.contains(id)));
                Some((stream.id, shown.cloned().collect()))
            })
            .collect()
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
