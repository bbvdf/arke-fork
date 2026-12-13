//! The file list's folder contents menu: the Folder Hover Menu mod's menu. A folder row shows
//! an expand button while the pointer is on it; pressing it opens a column of the folder's
//! items beside the row. A folder in a column opens the next column the same way (its own
//! button), and pressing a row itself opens the folder, as the mod's rows do.

use std::path::PathBuf;

use gpui::{
    AnyElement, Context, MouseDownEvent, Pixels, Point, SharedString, Window, div, img, prelude::*,
    svg,
};
use rust_i18n::t;

use super::menu::{folder_rows, menu_glyph};
use super::{HistoryList, SidebarAction, SidebarRow, row};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{MenuConfirm, MenuDismiss, MenuDown, MenuLeft, MenuRight, MenuUp};
use crate::theme::{self, UiFont as _};
use crate::workspace::Workspace;

/// The most columns it opens: more would run past the screen.
pub(super) const MAX_LEVELS: usize = 4;

/// A column's width, as the history menu's columns.
const COLUMN_W: f32 = 220.;

/// One folder's contents menu, as the file list opens it.
pub(in crate::workspace) struct FolderMenu {
    /// Where its first column goes, in the window.
    position: Point<Pixels>,
    /// The window it is drawn in (`popup.rs`).
    popup: crate::popup::Single,
    /// One column per folder opened: the first is the folder whose button was pressed.
    levels: Vec<FolderLevel>,
    /// The keys while it is open: Esc closes it, the arrows move between the rows and columns.
    focus: gpui::FocusHandle,
    /// Whether it has taken the keyboard yet.
    has_keys: bool,
    /// Where the keyboard was when it took it, given back once it closes (#795).
    return_focus: Option<gpui::FocusHandle>,
    /// The row the arrow keys are on: which column, which row.
    highlighted: Option<(usize, usize)>,
}

/// One column: a folder's items, directories first.
pub(super) struct FolderLevel {
    /// The folder it lists (the columns' keys: a read's answer lands only if it is still here).
    path: PathBuf,
    items: Vec<SidebarRow>,
}

impl Workspace {
    /// Opens the contents menu for `path` at `position` (the window point where its button was
    /// pressed): one column, filled in when its folder has been read. The sidebar's menu closes.
    pub(in crate::workspace) fn open_folder_contents_menu(
        &mut self,
        path: PathBuf,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        self.folder_menu = Some(FolderMenu {
            position,
            popup: crate::popup::Single::new(),
            levels: vec![loading_level(path.clone())],
            focus: cx.focus_handle(),
            has_keys: false,
            return_focus: None,
            highlighted: None,
        });
        cx.stop_propagation();
        cx.notify();
        self.read_folder_level(0, path, cx);
    }

    /// Reads `path` for column `level` in the background and puts what it found in, if that
    /// column still lists that folder.
    fn read_folder_level(&mut self, level: usize, path: PathBuf, cx: &mut Context<Self>) {
        let (tx, rx) = flume::bounded::<Vec<SidebarRow>>(1);
        let read = path.clone();
        crate::explorer::spawn_thread("folder-menu", move || {
            let _ = tx.send(folder_rows(&read));
        });
        cx.spawn(async move |this, cx| {
            if let Ok(rows) = rx.recv_async().await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(level) = this
                        .folder_menu
                        .as_mut()
                        .and_then(|menu| menu.levels.get_mut(level))
                        && level.path == path
                    {
                        level.items = rows;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Opens `path` in a column after `level` (its row's button was pressed): the columns past
    /// it go, and the folder is read in the background.
    fn expand_folder_level(&mut self, level: usize, path: PathBuf, cx: &mut Context<Self>) {
        let Some(menu) = self.folder_menu.as_mut() else {
            return;
        };
        if menu.levels.len() > level + 1 && menu.levels[level + 1].path == path {
            // Already open, with whatever follows it: keep it, drop the rest.
            let keep = level + 2;
            menu.levels.truncate(keep);
            cx.notify();
            return;
        }
        if level + 1 >= MAX_LEVELS {
            return;
        }
        menu.levels.truncate(level + 1);
        menu.levels.push(loading_level(path.clone()));
        menu.highlighted = None;
        cx.notify();
        self.read_folder_level(level + 1, path, cx);
    }

    /// The menu's rows run in it: closes it (a press beside it, Esc, the window going away), and
    /// gives the keyboard back to where it was.
    fn close_folder_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.folder_menu.take() else {
            return;
        };
        if let Some(back) = menu.return_focus
            && window.focused(cx).is_none_or(|now| now == menu.focus)
        {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    /// [`crate::popup::Single::ensure`]'s way back to the menu.
    fn folder_menu_popup(this: &mut Self) -> Option<&mut crate::popup::Single> {
        this.folder_menu.as_mut().map(|menu| &mut menu.popup)
    }

    /// The keys while the menu is open: Esc closes it; Up/Down walk the column the pointer last
    /// showed, Left goes back a column, Right opens the row's folder beside it, Enter opens it.
    pub(in crate::workspace) fn folder_menu_step(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.folder_menu.as_mut() else {
            return;
        };
        let Some((level, row)) = menu.highlighted else {
            menu.highlighted = Some((0, 0));
            cx.notify();
            return;
        };
        let Some(items) = menu.levels.get(level).map(|l| l.items.len()) else {
            return;
        };
        let next = if down {
            (row + 1).min(items.saturating_sub(1))
        } else {
            row.saturating_sub(1)
        };
        menu.highlighted = Some((level, next));
        cx.notify();
    }

    /// Left: back to the column before, on the row that opened this one.
    pub(in crate::workspace) fn folder_menu_back(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((level, _)) = self.folder_menu.as_ref().and_then(|menu| menu.highlighted)
        else {
            return;
        };
        if level == 0 {
            self.close_folder_menu(window, cx);
            return;
        }
        if let Some(menu) = self.folder_menu.as_mut() {
            menu.levels.truncate(level);
            menu.highlighted = Some((level - 1, 0));
        }
        cx.notify();
    }

    /// Right or Enter: the highlighted folder opens its column beside this one; a file opens (or,
    /// with Shift held, shows in its folder).
    pub(in crate::workspace) fn folder_menu_confirm(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((level, row)) = self
            .folder_menu
            .as_ref()
            .and_then(|menu| menu.highlighted)
        else {
            return;
        };
        let Some(action) = self
            .folder_menu
            .as_ref()
            .and_then(|menu| menu.levels.get(level))
            .and_then(|level| level.items.get(row))
            .map(|(_, action)| action.clone())
        else {
            return;
        };
        match action {
            SidebarAction::FolderInMenu(path) => self.expand_folder_level(level, path, cx),
            SidebarAction::OpenFile(path) => {
                self.close_folder_menu(window, cx);
                self.run_sidebar_action(SidebarAction::OpenFile(path), window, cx);
            }
            _ => {}
        }
    }

    /// The menu must be drawn from the owner's render, as every popup is.
    pub(in crate::workspace) fn render_folder_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        {
            let menu = self.folder_menu.as_mut()?;
            let at = crate::popup::to_screen(window, menu.position);
            menu.popup.ensure(
                || crate::popup::Anchor::At(at.0, at.1),
                Self::folder_menu_popup,
                Self::folder_menu_panel,
                |this, window, cx| this.close_folder_menu(window, cx),
                window,
                cx,
            );
        }
        let menu = self.folder_menu.as_mut()?;
        if !menu.has_keys {
            menu.has_keys = true;
            menu.return_focus = window.focused(cx);
            let mine = menu.focus.clone();
            window.focus(&mine, cx);
        }
        let focus = menu.focus.clone();
        Some(
            div()
                .id("folder-menu-keys")
                .role(gpui::Role::Menu)
                .absolute()
                .size_0()
                // The same keys as the sidebar's menu (`sidebar/menu.rs`).
                .key_context("ContextMenu")
                .track_focus(&focus)
                .on_action(cx.listener(|this, _: &MenuUp, _, cx| {
                    this.folder_menu_step(false, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuDown, _, cx| {
                    this.folder_menu_step(true, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuLeft, window, cx| {
                    this.folder_menu_back(window, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuRight, window, cx| {
                    this.folder_menu_confirm(window, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuConfirm, window, cx| {
                    this.folder_menu_confirm(window, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuDismiss, window, cx| {
                    this.close_folder_menu(window, cx);
                }))
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.close_folder_menu(window, cx);
                }))
                .into_any_element(),
        )
    }

    /// The menu's panel: one column a folder, side by side, as the mod's cascading menu. A
    /// folder row carries the button that opens the next column; the row itself opens the
    /// folder.
    fn folder_menu_panel(
        &mut self,
        max_h: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.folder_menu.as_ref()?;
        let owner = menu.popup.owner();
        let highlighted = menu.highlighted;
        let mut columns: Vec<AnyElement> = Vec::with_capacity(menu.levels.len());
        for (level_ix, level) in menu.levels.iter().enumerate() {
            let actions: Vec<SidebarAction> = level
                .items
                .iter()
                .map(|(_, action)| action.clone())
                .collect();
            let icons = self.history_row_icons(&actions, window, cx);
            let mut rows: Vec<AnyElement> = Vec::with_capacity(level.items.len());
            for (ix, (label, action)) in level.items.iter().enumerate() {
                let action = action.clone();
                let enabled = self.menu_row_enabled(&action);
                let shell_icon = icons.get(ix).cloned().flatten();
                let row_path = match &action {
                    SidebarAction::OpenFile(path) | SidebarAction::FolderInMenu(path) => {
                        Some(path.display().to_string())
                    }
                    _ => None,
                };
                // A folder row has the button that opens its column; the button is drawn on
                // the row and takes its own press.
                let opens = matches!(action, SidebarAction::FolderInMenu(_));
                let open_path = match &action {
                    SidebarAction::FolderInMenu(path) => Some(path.clone()),
                    _ => None,
                };
                let glyph = if shell_icon.is_some() {
                    None
                } else {
                    menu_glyph(&action)
                };
                let lit = highlighted == Some((level_ix, ix));
                let group: SharedString = format!("folder-menu-row-{level_ix}-{ix}").into();
                rows.push(
                    div()
                        .id(("folder-menu-item", level_ix * 1000 + ix))
                        .group(group.clone())
                        .a11y_menu_item(label.clone(), enabled, false, opens)
                        .relative()
                        .h(theme::h_ctl_sm() + theme::s_4())
                        .mx(theme::s_4())
                        .px(theme::s_8())
                        .flex()
                        .items_center()
                        .gap(theme::s_8())
                        .rounded(theme::r_8())
                        .when(lit, |d| d.bg(theme::wash()))
                        .when(!enabled, |d| d.text_color(theme::text_disabled()))
                        .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(theme::wash())))
                        .child(
                            div()
                                .size(theme::icon())
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .children(
                                    shell_icon.map(|icon| img(icon.shown()).size(theme::icon())),
                                )
                                .children(glyph.map(|glyph| {
                                    svg()
                                        .path(glyph.path())
                                        .size(theme::icon())
                                        .text_color(theme::text_muted())
                                })),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                        .when_some(open_path, |d, path| {
                            // The mod's expand button: a rounded chip at the row's right end,
                            // shown while the pointer is on the row; pressing it opens the
                            // folder's column beside this one.
                            d.child(
                                div()
                                    .id(("folder-menu-open", level_ix * 1000 + ix))
                                    .invisible()
                                    .group_hover(group, gpui::Styled::visible)
                                    .size(theme::icon())
                                    .flex_none()
                                    .rounded(theme::r_4())
                                    .border_1()
                                    .border_color(theme::line())
                                    .bg(theme::overlay())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme::wash_strong()))
                                    .child(
                                        svg()
                                            .path(Icon::ChevronRight.path())
                                            .size(theme::icon_sm())
                                            .text_color(theme::text()),
                                    )
                                    .on_click(crate::popup::listener_in(
                                        owner,
                                        cx,
                                        move |this, _: &gpui::ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.expand_folder_level(level_ix, path.clone(), cx);
                                        },
                                    )),
                            )
                        })
                        .when_some(row_path, |d, path| {
                            d.tooltip(crate::workspace::tooltip(path))
                        })
                        .on_click(crate::popup::listener_in(
                            owner,
                            cx,
                            move |this, e: &gpui::ClickEvent, window, cx| {
                                if !enabled {
                                    return;
                                }
                                this.close_folder_menu(window, cx);
                                match &action {
                                    SidebarAction::FolderInMenu(path) => {
                                        let at = this.tabs.len();
                                        this.open_folder_tab(path.clone(), at, true, window, cx);
                                    }
                                    SidebarAction::OpenFile(path) if e.modifiers().shift => {
                                        this.run_sidebar_action(
                                            SidebarAction::RevealFile(path.clone()),
                                            window,
                                            cx,
                                        );
                                    }
                                    _ => this.run_sidebar_action(action.clone(), window, cx),
                                }
                            },
                        ))
                        .into_any_element(),
                );
            }
            columns.push(
                div()
                    .id(("folder-menu-column", level_ix))
                    .w(crate::theme::scaled_px(COLUMN_W))
                    .flex_none()
                    .max_h(max_h)
                    .overflow_y_scroll()
                    .py(theme::s_4())
                    .children(rows)
                    .into_any_element(),
            );
        }
        Some(
            div()
                .id("folder-contents-menu")
                .role(gpui::Role::Menu)
                .occlude()
                .flex()
                .flex_row()
                .max_h(max_h)
                .rounded(theme::r_12())
                .bg(theme::overlay())
                .shadow(theme::elev_menu())
                .ui_font()
                .text_size(theme::fs_14())
                .children(columns)
                .into_any_element(),
        )
    }
}

/// A column that is still being read: one gray row that says so, replaced when the read lands.
fn loading_level(path: PathBuf) -> FolderLevel {
    FolderLevel {
        path,
        items: vec![row(
            t!("history.loading").into_owned().into(),
            SidebarAction::HistoryEmpty(HistoryList::Files),
        )],
    }
}
