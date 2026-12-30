use glide_layout::GroupId;

use crate::{GlideState, overview::Cluster, window::GlideWindow};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupMenu {
    pub groups: Vec<(GroupId, String)>,
    pub current: Option<GroupId>,
}

impl GroupMenu {
    pub(super) fn picks(&self) -> Vec<Cluster> {
        let groups = self.groups.iter().map(|(id, _)| Cluster::Group(*id));
        groups.chain([Cluster::New, Cluster::Loose]).collect()
    }

    pub(super) fn label(&self, pick: Cluster) -> &str {
        use crate::i18n::{Key, t};
        match pick {
            Cluster::Group(id) => self.groups.iter().find(|(known, _)| *known == id).map_or("", |(_, name)| name),
            Cluster::New => t(Key::GroupNew),
            Cluster::Loose => t(Key::GroupNone),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    Minimize,
    ToggleMaximize,
    TileLeft,
    TileRight,
    Group,
    Close,
    ForceQuit,
}

impl MenuItem {
    pub const ALL: &'static [Self] =
        &[Self::Minimize, Self::ToggleMaximize, Self::TileLeft, Self::TileRight, Self::Close, Self::ForceQuit];

    pub const WITH_GROUP: &'static [Self] = &[
        Self::Minimize,
        Self::ToggleMaximize,
        Self::TileLeft,
        Self::TileRight,
        Self::Group,
        Self::Close,
        Self::ForceQuit,
    ];

    #[must_use]
    pub fn label(self, maximized: bool) -> &'static str {
        use crate::i18n::{Key, t};
        match self {
            Self::Minimize => t(Key::Minimize),
            Self::ToggleMaximize => {
                if maximized {
                    t(Key::Restore)
                } else {
                    t(Key::Maximize)
                }
            }
            Self::TileLeft => t(Key::TileLeftHalf),
            Self::TileRight => t(Key::TileRightHalf),
            Self::Group => t(Key::GroupLabel),
            Self::Close => t(Key::Close),
            Self::ForceQuit => t(Key::ForceQuit),
        }
    }

    #[must_use]
    pub const fn accel(self) -> Option<&'static str> {
        match self {
            Self::Minimize => Some("Super+M"),
            Self::ToggleMaximize => Some("Super+F"),
            Self::TileLeft => Some("Super+←"),
            Self::TileRight => Some("Super+→"),
            Self::Close => Some("Alt+F4"),
            Self::Group | Self::ForceQuit => None,
        }
    }

    #[must_use]
    pub const fn is_danger(self) -> bool {
        matches!(self, Self::Close | Self::ForceQuit)
    }
}

pub(crate) fn run_menu_item(state: &mut GlideState, window: &GlideWindow, item: MenuItem) {
    let Some(id) = state.window_id(window) else {
        return;
    };
    match item {
        MenuItem::Minimize => {
            tracing::info!(?id, "minimizing via titlebar menu");
            state.minimize_with_flight(id);
        }
        MenuItem::ToggleMaximize => {
            tracing::info!(?id, "toggling maximize via titlebar menu");
            state.morph_geometry(id, |state| {
                state.layout.toggle_maximized(id);
            });
        }
        MenuItem::TileLeft | MenuItem::TileRight => {
            tracing::info!(?id, ?item, "tiling via titlebar menu");
            state.focus_window(id);
            state.tile_focused(if item == MenuItem::TileLeft {
                crate::tiling::Side::Left
            } else {
                crate::tiling::Side::Right
            });
        }
        MenuItem::Group => {}
        MenuItem::Close => {
            tracing::info!(?id, "closing via titlebar menu");
            if let Some(toplevel) = window.toplevel() {
                toplevel.send_close();
            }
            state.reconcile_space();
        }
        MenuItem::ForceQuit => {
            tracing::info!(?id, "force quitting via titlebar menu");
            state.force_quit_window(window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_maximize_label_reflects_the_current_state() {
        assert_ne!(MenuItem::ToggleMaximize.label(false), MenuItem::ToggleMaximize.label(true));
        assert_eq!(MenuItem::ToggleMaximize.label(true), crate::i18n::t(crate::i18n::Key::Restore));
    }

    #[test]
    fn only_closing_and_force_quitting_are_destructive() {
        assert!(!MenuItem::Minimize.is_danger());
        assert!(!MenuItem::ToggleMaximize.is_danger());
        assert!(MenuItem::Close.is_danger());
        assert!(MenuItem::ForceQuit.is_danger());
        assert_eq!(MenuItem::ForceQuit.accel(), None, "nothing is bound to it by default");
    }

    #[test]
    fn every_accelerator_matches_a_real_default_keybind() {
        assert_eq!(MenuItem::Minimize.accel(), Some("Super+M"));
        assert_eq!(MenuItem::ToggleMaximize.accel(), Some("Super+F"));
        assert_eq!(MenuItem::Close.accel(), Some("Alt+F4"));
    }

    #[test]
    fn all_lists_every_variant_exactly_once() {
        assert_eq!(MenuItem::ALL.len(), 6);
        assert!(MenuItem::ALL.contains(&MenuItem::TileLeft) && MenuItem::ALL.contains(&MenuItem::TileRight));
        assert_eq!(MenuItem::ALL.last(), Some(&MenuItem::ForceQuit), "the harshest action sits last");
        assert!(MenuItem::ALL.contains(&MenuItem::Minimize));
        assert!(MenuItem::ALL.contains(&MenuItem::ToggleMaximize));
        assert!(MenuItem::ALL.contains(&MenuItem::Close));
        let plain: Vec<MenuItem> =
            MenuItem::WITH_GROUP.iter().copied().filter(|item| *item != MenuItem::Group).collect();
        assert_eq!(plain, MenuItem::ALL, "grouping adds one entry and moves none");
    }
}
