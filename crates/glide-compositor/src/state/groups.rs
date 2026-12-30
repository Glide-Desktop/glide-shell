use std::collections::{HashMap, HashSet};

use glide_layout::{GroupId, Layout, WindowId, WorkspaceId, WorkspaceTarget};
use smithay::utils::{Logical, Rectangle};

use super::GlideState;
use crate::{
    decoration::GroupMenu,
    dock::RunningGroup,
    overview::{Cluster, ClusterInfo, Entry},
    window::GlideWindow,
};
use glide_shell::i18n::{Key, t};

fn numbered(number: usize) -> String {
    t(Key::GroupNumbered).replace("{n}", &number.to_string())
}

fn shown_groups(
    layout: &Layout, left_out: &HashSet<WindowId>, apps: &HashMap<WindowId, (String, String)>,
) -> Vec<RunningGroup> {
    let front = layout.focused_window().filter(|id| !left_out.contains(id)).and_then(|id| layout.group_of(id));
    layout
        .groups()
        .filter_map(|group| {
            let mut windows = layout.group_windows(group.id);
            windows.retain(|id| !left_out.contains(id));
            let mut icons: Vec<(String, String)> = Vec::new();
            for app in windows.iter().filter_map(|id| apps.get(id)) {
                if icons.len() < 4 && !icons.iter().any(|(key, _)| key.eq_ignore_ascii_case(&app.0)) {
                    icons.push(app.clone());
                }
            }
            (!windows.is_empty()).then(|| RunningGroup {
                id: group.id.as_u64(),
                name: group.name.clone(),
                apps: icons,
                windows: windows.len(),
                focused: front == Some(group.id),
                hidden: windows.iter().all(|id| layout.window_state(*id).is_some_and(|state| state.minimized)),
            })
        })
        .collect()
}

fn group_menu(layout: &Layout, window: WindowId, unseen: &[HashSet<WindowId>]) -> Option<GroupMenu> {
    let output = layout.workspace_output(layout.window_state(window)?.workspace_id);
    let secret = |group: GroupId| {
        let windows = layout.group_windows(group);
        unseen.iter().any(|unseen| !unseen.contains(&window) && windows.iter().all(|id| unseen.contains(id)))
    };
    let shown = layout.groups_on(output).filter(|group| !secret(group.id));
    let groups = shown.map(|group| (group.id, group.name.clone())).collect();
    Some(GroupMenu { groups, current: layout.group_of(window) })
}

fn clusters(layout: &Layout, entries: &[Entry]) -> Vec<ClusterInfo> {
    let mut pages: Vec<WorkspaceId> = Vec::new();
    for entry in entries {
        if !pages.contains(&entry.workspace) {
            pages.push(entry.workspace);
        }
    }
    let mut infos = Vec::new();
    for workspace in pages {
        let info = |group: Option<GroupId>, name: &str| {
            let here = entries.iter().filter(|entry| entry.workspace == workspace && entry.group == group);
            let dialog = |id| layout.window_state(id).is_some_and(|state| state.parent.is_some());
            let (count, windows) =
                here.fold((0, 0), |(all, own), entry| (all + 1, own + usize::from(!dialog(entry.id))));
            let kind = group.map_or(Cluster::Loose, Cluster::Group);
            (count > 0).then(|| ClusterInfo { kind, workspace, name: name.to_string(), windows })
        };
        let groups = layout.groups_on(layout.workspace_output(workspace));
        let shown: Vec<ClusterInfo> = groups.filter_map(|group| info(Some(group.id), &group.name)).collect();
        if !shown.is_empty() {
            infos.extend(shown);
            infos.extend(info(None, t(Key::GroupNone)));
        }
    }
    infos
}

impl GlideState {
    pub fn running_groups(&mut self, left_out: &HashSet<WindowId>) -> Vec<RunningGroup> {
        let ids: Vec<WindowId> = self.layout.groups().flat_map(|group| self.layout.group_windows(group.id)).collect();
        let apps = ids
            .into_iter()
            .filter_map(|id| {
                let (key, name) = self.cached_dock_key(id)?;
                Some((id, (key.clone(), name.unwrap_or(key))))
            })
            .collect();
        shown_groups(&self.layout, left_out, &apps)
    }

    pub fn press_group(&mut self, id: GroupId) {
        if self.layout.active_group() == Some(id) {
            self.hide_group(id);
        } else {
            self.raise_group(id, None);
        }
    }

    pub fn hide_group(&mut self, id: GroupId) {
        let tile = self.group_tile(id);
        for window_id in self.layout.group_stack(id) {
            if !self.layout.is_visible(window_id) {
                continue;
            }
            if let (Some(from), Some(window), Some(to)) =
                (self.frame_rect(window_id), self.window_map.get(&window_id).cloned(), tile)
            {
                self.push_snapshot(|snapshots, renderer, scale, output_scale| {
                    snapshots.push_flight(renderer, &window, from, to, scale, output_scale)
                });
            }
        }
        if self.layout.hide_group(id) {
            tracing::info!(group = id.as_u64(), "window group hidden");
            self.reconcile_space();
        }
    }

    pub fn raise_group(&mut self, id: GroupId, top: Option<WindowId>) {
        let Some(workspace) = self.layout.group(id).map(|group| group.workspace) else {
            return;
        };
        let hidden = |id: &WindowId| self.layout.window_state(*id).is_some_and(|state| state.minimized);
        let returning: Vec<WindowId> = self.layout.group_stack(id).into_iter().filter(hidden).collect();
        let tile = self.group_tile(id);
        self.close_overview();
        self.layer_focus = None;
        if self.layout.is_shown(workspace) {
            self.layout.raise_group(id, top);
            self.reconcile_space();
        } else {
            self.change_workspace_animated(|layout| {
                layout.raise_group(id, top);
            });
            self.sync_ext_workspaces();
        }
        tracing::info!(group = id.as_u64(), restored = returning.len(), "window group raised");
        for window in returning {
            self.fly_back_from(window, tile);
        }
    }

    pub fn close_group(&mut self, id: GroupId) {
        for window in self.layout.group_windows(id) {
            self.send_close_to(window);
        }
        self.reconcile_space();
    }

    pub fn rename_group(&mut self, id: GroupId, name: &str) {
        if self.layout.rename_group(id, name) {
            self.groups_changed();
        }
    }

    pub fn dissolve_group(&mut self, id: GroupId) {
        if self.layout.dissolve_group(id) {
            self.groups_changed();
        }
    }

    pub fn overview_clusters(&self, entries: &[Entry]) -> Option<Vec<ClusterInfo>> {
        self.layout.grouping().then(|| clusters(&self.layout, entries))
    }

    pub fn overview_regroup(&mut self, id: WindowId, to: Cluster) -> bool {
        self.finish_workspace_swipe();
        let here = self.layout.active_workspace();
        let elsewhere = self.layout.window_state(id).is_some_and(|state| state.workspace_id != here);
        let moved = elsewhere && self.layout.move_window_to_workspace(id, WorkspaceTarget::Id(here));
        let changed = self.regroup_window(id, to) || moved;
        if changed {
            self.relayout_overview();
            self.reconcile_space();
            self.sync_ext_workspaces();
        } else if let Some(ui) = self.overview.as_mut() {
            ui.abandon_move();
        }
        self.queue_redraw();
        changed
    }

    fn regroup_window(&mut self, window: WindowId, to: Cluster) -> bool {
        let changed = match to {
            Cluster::Group(id) => self.layout.join_group(window, id),
            Cluster::New => self.layout.create_group(window, numbered).is_some(),
            Cluster::Loose => self.layout.leave_group(window),
        };
        if changed {
            tracing::info!(window = window.as_u64(), ?to, "window regrouped");
        }
        changed
    }

    pub fn offer_groups(&mut self, window: &GlideWindow) {
        let id = self.window_id(window).filter(|_| self.layout.grouping());
        let menu = id.and_then(|id| {
            let unseen = self.unseen_by_viewers();
            group_menu(&self.layout, id, &unseen)
        });
        if let Some(mut deco) = window.try_decoration_state_mut().filter(|deco| !deco.header.is_menu_open()) {
            deco.header.menu_groups = menu;
        }
    }

    pub fn regroup_from_menu(&mut self, window: &GlideWindow, to: Cluster) {
        let Some(window) = self.window_id(window) else {
            return;
        };
        if self.regroup_window(window, to) {
            self.follow_window(window);
            self.sync_ext_workspaces();
            self.queue_redraw();
        }
    }

    fn groups_changed(&mut self) {
        self.reconcile_space();
        self.queue_redraw();
    }

    fn group_tile(&self, id: GroupId) -> Option<Rectangle<i32, Logical>> {
        let window = self.layout.group_windows(id).first().copied();
        self.dock
            .group_tile_rect(self.dock_area(), id.as_u64())
            .filter(|_| self.dock.is_enabled())
            .or_else(|| window.and_then(|window| self.minimize_target(window)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glide_layout::{NewWindowPolicy, Size};

    fn grouped(count: usize) -> (Layout, Vec<WindowId>, HashMap<WindowId, (String, String)>) {
        let mut layout = Layout::new();
        layout.set_policy(NewWindowPolicy::ActiveWorkspace);
        let ids: Vec<WindowId> = (0..count).map(|_| WindowId::next()).collect();
        for &id in &ids {
            layout.add_window(id, Size::new(800, 600));
        }
        layout.set_grouping(true, true);
        let apps = ids.iter().enumerate().map(|(n, id)| (*id, (format!("app{n}"), format!("App {n}")))).collect();
        (layout, ids, apps)
    }

    #[test]
    fn a_group_shows_its_windows_and_its_first_four_apps_once_each() {
        let (mut layout, ids, mut apps) = grouped(6);
        let group = layout.create_group(ids[0], numbered).unwrap();
        for &id in &ids[1..] {
            layout.join_group(id, group);
        }
        apps.insert(ids[1], ("APP0".into(), "App 0".into()));
        let shown = shown_groups(&layout, &HashSet::new(), &apps);
        assert_eq!((shown.len(), shown[0].windows, shown[0].focused, shown[0].hidden), (1, 6, true, false));
        let keys: Vec<&str> = shown[0].apps.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(keys, ["app0", "app2", "app3", "app4"]);
        layout.hide_group(group);
        assert!(shown_groups(&layout, &HashSet::new(), &apps)[0].hidden);
    }

    #[test]
    fn the_one_dock_has_a_button_for_a_group_on_another_monitor() {
        let screen = |x: i32| {
            let area = glide_layout::Rectangle::from_loc_and_size(x, 0, 1920, 1080);
            glide_layout::OutputInfo { id: glide_layout::OutputId::next(), geometry: area, work_area: area }
        };
        let mut layout = Layout::new();
        layout.outputs_changed(&[screen(0), screen(1920)]);
        layout.set_grouping(true, true);
        layout.set_placement_anchor(glide_layout::Point::new(3000, 500));
        let window = WindowId::next();
        layout.add_window(window, Size::new(800, 600));
        let group = layout.create_group(window, numbered).unwrap();
        layout.hide_group(group);
        let shown = shown_groups(&layout, &HashSet::new(), &HashMap::new());
        assert_eq!((shown.len(), shown[0].hidden), (1, true));
        assert!(layout.raise_group(group, None));
        assert_eq!(layout.focused_window(), Some(window));
    }

    #[test]
    fn windows_hidden_from_viewers_leave_no_trace_in_the_groups_of_their_dock() {
        let (mut layout, ids, apps) = grouped(4);
        let work = layout.create_group(ids[0], numbered).unwrap();
        layout.join_group(ids[1], work);
        let secret = layout.create_group(ids[2], numbered).unwrap();
        layout.join_group(ids[3], secret);
        layout.focus_window(ids[1]);

        let left_out = HashSet::from([ids[1], ids[2], ids[3]]);
        let shown = shown_groups(&layout, &left_out, &apps);
        assert_eq!(shown.len(), 1, "a group with nothing left to show is absent");
        assert_eq!((shown[0].id, shown[0].windows), (work.as_u64(), 1));
        assert_eq!(shown[0].apps, [("app0".to_string(), "App 0".to_string())]);
        assert!(!shown[0].focused, "the focused window is the hidden one");

        layout.set_minimized(ids[0], true);
        assert!(shown_groups(&layout, &left_out, &apps)[0].hidden, "only what viewers see decides");
        assert!(!shown_groups(&layout, &HashSet::new(), &apps)[0].hidden);
        assert!(shown_groups(&layout, &ids.iter().copied().collect(), &apps).is_empty());
    }

    #[test]
    fn the_overview_gets_groups_in_order_then_the_loose_windows_and_counts_no_dialogs() {
        let (mut layout, ids, _) = grouped(5);
        let entry = |layout: &Layout, id: WindowId| Entry {
            id,
            frame: Rectangle::default(),
            workspace: layout.window_state(id).unwrap().workspace_id,
            group: layout.group_of(id),
        };
        let all = |layout: &Layout| ids.iter().map(|id| entry(layout, *id)).collect::<Vec<_>>();
        assert!(clusters(&layout, &all(&layout)).is_empty(), "no groups, no clusters");
        let work = layout.create_group(ids[3], numbered).unwrap();
        let home = layout.create_group(ids[0], numbered).unwrap();
        layout.join_group(ids[1], home);
        layout.set_parent(ids[4], Some(ids[3]));
        let shown: Vec<(Cluster, usize)> =
            clusters(&layout, &all(&layout)).iter().map(|info| (info.kind, info.windows)).collect();
        assert_eq!(shown, [(Cluster::Group(work), 1), (Cluster::Group(home), 2), (Cluster::Loose, 1)]);
    }

    #[test]
    fn the_title_menu_of_a_shared_window_names_no_group_viewers_cannot_see() {
        let (mut layout, ids, _) = grouped(3);
        let work = layout.create_group(ids[0], numbered).unwrap();
        let secret = layout.create_group(ids[1], numbered).unwrap();
        let listed = |window, unseen: &[HashSet<WindowId>]| {
            let menu = group_menu(&layout, window, unseen).unwrap();
            (menu.groups.iter().map(|(id, _)| *id).collect::<Vec<_>>(), menu.current)
        };
        assert_eq!(listed(ids[0], &[]), (vec![work, secret], Some(work)));
        assert_eq!(listed(ids[2], &[]), (vec![work, secret], None));
        let hiding = [HashSet::from([ids[1]])];
        assert_eq!(listed(ids[0], &hiding), (vec![work], Some(work)));
        assert_eq!(listed(ids[1], &hiding), (vec![work, secret], Some(secret)), "nobody sees this menu");
    }
}
