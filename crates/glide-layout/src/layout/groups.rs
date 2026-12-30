use super::{Assigned, Layout, MODAL_DEPTH, WindowState, WorkspaceTarget};
use crate::ids::{GroupId, OutputId, WindowId, WorkspaceId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: GroupId,
    pub name: String,
    pub workspace: WorkspaceId,
    windows: Vec<WindowId>,
}

impl Layout {
    pub fn set_grouping(&mut self, on: bool, new_windows_join: bool) -> bool {
        let changed = self.grouping != on;
        self.grouping = on;
        self.new_windows_join = new_windows_join;
        if !on {
            self.groups.clear();
        }
        changed
    }

    #[must_use]
    pub const fn grouping(&self) -> bool {
        self.grouping
    }

    #[must_use]
    pub fn group(&self, id: GroupId) -> Option<&Group> {
        self.groups.iter().find(|group| group.id == id)
    }

    pub fn groups(&self) -> impl Iterator<Item = &Group> {
        self.groups.iter().filter(|group| group.windows.iter().any(|&id| self.is_mapped(id)))
    }

    pub fn groups_on(&self, output: Option<OutputId>) -> impl Iterator<Item = &Group> {
        self.groups().filter(move |group| self.workspace_output(group.workspace) == output)
    }

    #[must_use]
    pub fn group_windows(&self, id: GroupId) -> Vec<WindowId> {
        let windows = self.group(id).map(|group| group.windows.as_slice()).unwrap_or_default();
        windows.iter().copied().filter(|&id| self.is_mapped(id)).collect()
    }

    #[must_use]
    pub fn group_of(&self, w: WindowId) -> Option<GroupId> {
        let (root, workspace) = (self.root_of(w), self.windows.get(&w)?.workspace_id);
        self.groups
            .iter()
            .find(|group| group.workspace == workspace && group.windows.contains(&root))
            .map(|group| group.id)
    }

    #[must_use]
    pub fn active_group(&self) -> Option<GroupId> {
        self.focused.and_then(|focused| self.group_of(focused))
    }

    #[must_use]
    pub fn group_stack(&self, id: GroupId) -> Vec<WindowId> {
        let Some(workspace) = self.group(id).and_then(|group| self.workspace(group.workspace)) else {
            return Vec::new();
        };
        workspace.windows.iter().copied().filter(|&w| self.is_mapped(w) && self.group_of(w) == Some(id)).collect()
    }

    #[must_use]
    pub fn group_hidden(&self, id: GroupId) -> bool {
        self.group_stack(id).iter().all(|w| self.windows.get(w).is_some_and(|state| state.minimized))
    }

    pub fn create_group(&mut self, w: WindowId, name: impl Fn(usize) -> String) -> Option<GroupId> {
        let root = self.root_of(w);
        let workspace = self.windows.get(&root).filter(|_| self.grouping)?.workspace_id;
        self.leave_group(root);
        let name = (1..=self.groups.len() + 1)
            .map(name)
            .find(|name| self.groups.iter().all(|group| group.name != *name))
            .unwrap_or_default();
        let id = GroupId::next();
        self.groups.push(Group { id, name, workspace, windows: vec![root] });
        Some(id)
    }

    pub fn join_group(&mut self, w: WindowId, id: GroupId) -> bool {
        let root = self.root_of(w);
        let Some(workspace) = self.group(id).map(|group| group.workspace) else {
            return false;
        };
        if self.group_of(root) == Some(id) || !self.windows.contains_key(&root) {
            return false;
        }
        let mut family: Vec<WindowId> = self.windows.keys().copied().filter(|&w| self.root_of(w) == root).collect();
        family.sort_unstable();
        for member in family {
            self.move_window_to_workspace(member, WorkspaceTarget::Id(workspace));
        }
        for group in &mut self.groups {
            group.windows.retain(|&known| known != root);
            if group.id == id {
                group.windows.push(root);
            }
        }
        self.prune_groups();
        true
    }

    pub fn leave_group(&mut self, w: WindowId) -> bool {
        let root = self.root_of(w);
        let grouped = self.group_of(root).is_some();
        for group in &mut self.groups {
            group.windows.retain(|&known| known != root);
        }
        self.prune_groups();
        grouped
    }

    pub fn rename_group(&mut self, id: GroupId, name: &str) -> bool {
        let Some(group) = self.groups.iter_mut().find(|group| group.id == id && group.name != name) else {
            return false;
        };
        name.clone_into(&mut group.name);
        true
    }

    pub fn dissolve_group(&mut self, id: GroupId) -> bool {
        let before = self.groups.len();
        self.groups.retain(|group| group.id != id);
        self.groups.len() != before
    }

    pub fn hide_group(&mut self, id: GroupId) -> bool {
        let stack = self.group_stack(id);
        let mut recent_first: Vec<WindowId> = self.mru.iter().copied().filter(|w| stack.contains(w)).collect();
        recent_first.extend(stack.iter().filter(|w| !self.mru.contains(w)));
        for &w in &recent_first {
            if let Some(state) = self.windows.get_mut(&w) {
                state.minimized = true;
            }
        }
        self.mru.retain(|w| !recent_first.contains(w));
        self.mru.extend(&recent_first);
        if self.focused.is_some_and(|focused| stack.contains(&focused)) {
            self.focused = self.fallback_focus(&super::Departing::default());
        }
        !stack.is_empty()
    }

    pub fn raise_group(&mut self, id: GroupId, top: Option<WindowId>) -> bool {
        let stack = self.group_stack(id);
        let recent = || self.mru.iter().copied().find(|w| stack.contains(w));
        let Some(focus) = top.filter(|w| stack.contains(w)).or_else(recent).or_else(|| stack.last().copied()) else {
            return false;
        };
        for w in &stack {
            if let Some(state) = self.windows.get_mut(w) {
                state.minimized = false;
            }
            self.raise_window(*w);
        }
        self.focus_window(focus)
    }

    pub(super) fn group_to_join(&self, state: &WindowState, assigned: Assigned) -> Option<&Group> {
        let wanted = self.new_windows_join && assigned == Assigned::ByPolicy && !state.sticky && state.parent.is_none();
        self.active_group().filter(|_| wanted).and_then(|id| self.group(id))
    }

    pub(super) fn add_to_group(&mut self, id: GroupId, w: WindowId) {
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == id) {
            group.windows.push(w);
        }
    }

    pub(super) fn prune_groups(&mut self) {
        let windows = &self.windows;
        for group in &mut self.groups {
            group.windows.retain(|w| {
                windows.get(w).is_some_and(|state| state.workspace_id == group.workspace && state.parent.is_none())
            });
        }
        self.groups.retain(|group| !group.windows.is_empty());
    }

    fn root_of(&self, w: WindowId) -> WindowId {
        let mut root = w;
        for _ in 0..MODAL_DEPTH {
            match self.windows.get(&root).and_then(|state| state.parent) {
                Some(parent) => root = parent,
                None => break,
            }
        }
        root
    }
}
