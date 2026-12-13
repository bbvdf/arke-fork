//! The file list's folder contents menu: the Folder Hover Menu mod's menu. The file list's folder
//! row shows an expand button while the pointer is on it; pressing it opens a column of the
//! folder's items beside the row. In the columns a folder opens the next column once the pointer
//! rests on its row, as the mod's Windows menu does; a file closes the columns past its column
//! and shows what it is in a preview beside it; and pressing a row opens the folder.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, MouseDownEvent, Pixels, Point, SharedString, Window, div, img,
    prelude::*, svg,
};
use rust_i18n::t;

use super::menu::{folder_rows, menu_glyph, truncate_middle};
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

/// How long the pointer rests on a file row before its preview shows: the Folder Hover Menu
/// mod's `previewDelayMs`.
const PREVIEW_DELAY: std::time::Duration = std::time::Duration::from_millis(180);
/// The preview's box and furniture, in points at 96 DPI, as the mod has them
/// (`previewMaxWidth`, `previewMaxHeight`, `kPreviewPaddingDpi`, `kPreviewFooterHeightDpi`,
/// `kPreviewTextLineHeightDpi`).
const PREVIEW_MAX_W: f32 = 480.;
const PREVIEW_MAX_H: f32 = 360.;
const PREVIEW_PAD: f32 = 10.;
const PREVIEW_FOOTER_H: f32 = 20.;
const PREVIEW_TEXT_LINE_H: f32 = 15.;
const PREVIEW_TEXT_SIZE: f32 = 12.;
const PREVIEW_MAX_LINES: usize = 20;
/// The file types the preview reads as text: the mod's `previewTextExtensions`.
const PREVIEW_TEXT_TYPES: &[&str] = &[
    "txt", "md", "log", "ini", "cfg", "conf", "json", "xml", "yaml", "yml", "toml", "csv", "c",
    "h", "cpp", "hpp", "cs", "py", "js", "ts", "ps1", "bat", "cmd", "sh", "reg",
];
/// The picture types the preview decodes (the ones the build's `image` has).
const PREVIEW_IMAGE_TYPES: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp", "tiff", "ico"];

/// What a rest on a menu row does: a folder opens its column beside the row, a file shows its
/// preview and closes the columns past its own.
#[derive(Clone)]
enum RowHover {
    Folder(PathBuf),
    File(PathBuf),
}

/// The folder menu's two settings: whether a folder's column opens while the pointer rests on its
/// row, and whether a file's preview shows then.
fn menu_settings(cx: &App) -> (bool, bool) {
    crate::settings::SettingsStore::try_global(cx).map_or((true, true), |store| {
        let settings = &store.read(cx).settings;
        (settings.folder_menu_hover, settings.folder_menu_preview)
    })
}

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
    /// The row the pointer is resting on, waiting out the hover delay that opens its column (or
    /// closes the columns past it): which column and row, then the task. Dropped when the pointer
    /// leaves that same row, as the menu's own `hover_task` does in `explorer/menu/keys.rs`.
    hover_task: Option<((usize, usize), gpui::Task<()>)>,
    /// What the file row under the pointer shows of its file, after the pointer rests on it.
    preview: Option<FolderPreview>,
    /// Numbers the previews: a later one throws away an earlier read's answer, even when the
    /// earlier preview is already gone.
    preview_epoch: u64,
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
            hover_task: None,
            preview: None,
            preview_epoch: 0,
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

    /// The pointer rests on row `ix` of column `level`: a folder opens its column beside it, a
    /// file shows its preview and closes the columns past this one, both once the system's hover
    /// delay has run out, as the mod's Windows menu opens and closes its submenus. A rest that
    /// asks for what is already there waits for nothing.
    fn folder_menu_hover(&mut self, level: usize, ix: usize, hover: RowHover, cx: &mut Context<Self>) {
        match &hover {
            RowHover::File(path) => self.preview_folder_row(level, ix, path.clone(), cx),
            // The column takes the room the preview had: only one of them shows at a time.
            RowHover::Folder(_) => self.close_folder_preview(level, ix, cx),
        }
        let Some(menu) = self.folder_menu.as_mut() else {
            return;
        };
        // Already waiting on this very row: let its delay run out rather than start it again.
        if menu
            .hover_task
            .as_ref()
            .is_some_and(|(row, _)| *row == (level, ix))
        {
            return;
        }
        menu.hover_task = None;
        let settled = match &hover {
            RowHover::Folder(path) => {
                menu.levels.len() == level + 2 && menu.levels[level + 1].path == *path
            }
            RowHover::File(_) => menu.levels.len() == level + 1,
        };
        if settled {
            return;
        }
        if matches!(hover, RowHover::Folder(_)) && level + 1 >= MAX_LEVELS {
            return;
        }
        let wait = crate::platform::sys::mouse_hover_time();
        menu.hover_task = Some((
            (level, ix),
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| match hover {
                    RowHover::Folder(path) => this.expand_folder_level(level, path, cx),
                    RowHover::File(_) => {
                        if let Some(menu) = this.folder_menu.as_mut()
                            && menu.levels.len() > level + 1
                        {
                            menu.levels.truncate(level + 1);
                            menu.highlighted = None;
                            cx.notify();
                        }
                    }
                });
            }),
        ));
    }

    /// Shows what `path` is while the pointer rests on row `row` of column `level`: the mod's
    /// preview, `previewDelayMs` after the pointer arrives.
    fn preview_folder_row(
        &mut self,
        level: usize,
        row: usize,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.folder_menu.as_mut() else {
            return;
        };
        if menu
            .preview
            .as_ref()
            .is_some_and(|preview| preview.level == level && preview.row == row)
        {
            return;
        }
        let epoch = menu.preview_epoch + 1;
        menu.preview_epoch = epoch;
        menu.preview = Some(FolderPreview {
            level,
            row,
            path: path.clone(),
            popup: crate::popup::Single::new(),
            content: PreviewContent::Loading,
            ready: false,
            epoch,
        });
        cx.notify();
        let read = path.clone();
        let (tx, rx) = flume::bounded::<PreviewRead>(1);
        crate::explorer::spawn_thread("folder-preview", move || {
            let _ = tx.send(read_preview(&read));
        });
        cx.spawn(async move |this, cx| {
            // The pointer resting this long is what shows it, as the mod's delay does.
            cx.background_executor().timer(PREVIEW_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(preview) = this.folder_menu.as_mut().and_then(|menu| menu.preview.as_mut())
                    && preview.epoch == epoch
                {
                    preview.ready = true;
                    cx.notify();
                }
            });
            if let Ok(read) = rx.recv_async().await {
                let content = preview_content(read);
                let _ = this.update(cx, |this, cx| {
                    if let Some(preview) =
                        this.folder_menu.as_mut().and_then(|menu| menu.preview.as_mut())
                        && preview.epoch == epoch
                    {
                        preview.content = content;
                        // Shown already: the rest fills in under it.
                        preview.ready = true;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Takes the preview away: the pointer left its row, or a folder row replaced it.
    fn close_folder_preview(&mut self, level: usize, row: usize, cx: &mut Context<Self>) {
        if let Some(menu) = self.folder_menu.as_mut()
            && menu
                .preview
                .as_ref()
                .is_some_and(|preview| preview.level == level && preview.row == row)
        {
            menu.preview = None;
            cx.notify();
        }
    }

    /// The pointer left row `ix`: what that row was about to open waits for another rest, and
    /// what it showed goes at once. A row the pointer has already left does not cancel the row it
    /// went to.
    fn folder_menu_hover_cancel(&mut self, level: usize, ix: usize, cx: &mut Context<Self>) {
        self.close_folder_preview(level, ix, cx);
        if let Some(menu) = self.folder_menu.as_mut()
            && menu
                .hover_task
                .as_ref()
                .is_some_and(|(row, _)| *row == (level, ix))
        {
            menu.hover_task = None;
        }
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

    /// [`crate::popup::Single::ensure`]'s way back to the preview.
    fn folder_preview_popup(this: &mut Self) -> Option<&mut crate::popup::Single> {
        this.folder_menu.as_mut()?.preview.as_mut().map(|p| &mut p.popup)
    }

    /// The preview's panel: the picture, the first lines, or the path, with a footer saying the
    /// size (and the picture's dimensions or the text's encoding), as the mod draws it.
    fn folder_preview_panel(
        &mut self,
        _max_h: Pixels,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let preview = self.folder_menu.as_ref()?.preview.as_ref()?;
        let pad = crate::theme::scaled_px(PREVIEW_PAD);
        let (body, footer): (AnyElement, String) = match &preview.content {
            PreviewContent::Loading => (
                div()
                    .p(pad)
                    .text_color(theme::text_muted())
                    .child(t!("history.loading").into_owned())
                    .into_any_element(),
                String::new(),
            ),
            PreviewContent::Image {
                image,
                size,
                bytes,
            } => {
                let bounds = image.size(0);
                let side = |value: gpui::DevicePixels| crate::theme::scaled_px(value.0 as f32);
                (
                    div()
                        .p(pad)
                        .child(img(image.clone()).w(side(bounds.width)).h(side(bounds.height)))
                        .into_any_element(),
                    format!("{} × {} · {}", size.0, size.1, human_size(*bytes)),
                )
            }
            PreviewContent::Text {
                lines,
                encoding,
                bytes,
            } => (
                div()
                    .p(pad)
                    .flex()
                    .flex_col()
                    .children(lines.iter().map(|line| {
                        div()
                            .h(crate::theme::scaled_px(PREVIEW_TEXT_LINE_H))
                            .text_size(crate::theme::scaled_px(PREVIEW_TEXT_SIZE))
                            .font_family("Consolas")
                            .truncate()
                            .child(line.clone())
                    }))
                    .into_any_element(),
                format!("{} · {}", human_size(*bytes), encoding),
            ),
            PreviewContent::Info { bytes } => (
                div()
                    .p(pad)
                    .child(preview.path.display().to_string())
                    .into_any_element(),
                human_size(*bytes),
            ),
        };
        Some(
            div()
                .id("folder-preview")
                .occlude()
                .flex()
                .flex_col()
                .max_w(crate::theme::scaled_px(PREVIEW_MAX_W))
                .rounded(crate::theme::scaled_px(8.))
                .bg(theme::overlay())
                .shadow(theme::elev_menu())
                .ui_font()
                .text_size(theme::fs_14())
                .child(body)
                .when(!footer.is_empty(), |d| {
                    d.child(
                        div()
                            .h(crate::theme::scaled_px(PREVIEW_FOOTER_H))
                            .px(pad)
                            .flex()
                            .items_center()
                            .text_size(crate::theme::scaled_px(PREVIEW_TEXT_SIZE))
                            .text_color(theme::text_muted())
                            .child(footer),
                    )
                })
                .into_any_element(),
        )
    }

    /// The preview's window went away: forget it.
    fn close_folder_preview_popup(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.folder_menu.as_mut() {
            menu.preview = None;
        }
        cx.notify();
    }

    /// Opens the preview beside the row it names, once the pointer has rested on it: its own
    /// window, to the right of the column the row is in.
    fn ensure_folder_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let beside = self.folder_menu.as_ref().and_then(|menu| {
            let preview = menu.preview.as_ref().filter(|preview| preview.ready)?;
            let parent = std::rc::Rc::downgrade(menu.popup.state()?);
            let row_h = theme::h_ctl_sm() + theme::s_4();
            let top = theme::s_4() + row_h * preview.row as f32;
            let left = crate::theme::scaled_px(COLUMN_W) * preview.level as f32;
            Some((parent, top, left, row_h))
        });
        let Some((parent, top, left, row_h)) = beside else {
            return;
        };
        let Some(preview) = self
            .folder_menu
            .as_mut()
            .and_then(|menu| menu.preview.as_mut())
        else {
            return;
        };
        preview.popup.ensure(
            || crate::popup::Anchor::Beside {
                parent,
                row: std::rc::Rc::new(move || {
                    Some(gpui::Bounds {
                        origin: gpui::point(left, gpui::px(f32::from(top))),
                        size: gpui::size(gpui::px(1.), gpui::px(f32::from(row_h))),
                    })
                }),
                pad: theme::s_4(),
            },
            Self::folder_preview_popup,
            Self::folder_preview_panel,
            Self::close_folder_preview_popup,
            window,
            cx,
        );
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
        // Its own window beside the row: drawn after the menu's, so it sits on top of it.
        self.ensure_folder_preview(window, cx);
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

    /// The menu's panel: one column a folder, side by side, as the mod's cascading menu. Resting
    /// on a folder row opens the next column; a file row closes the columns past it; pressing a
    /// row opens the folder.
    fn folder_menu_panel(
        &mut self,
        max_h: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.folder_menu.as_ref()?;
        let owner = menu.popup.owner();
        let highlighted = menu.highlighted;
        let (hover_opens, previews) = menu_settings(cx);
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
                // A folder row opens its column; a file row shows its preview and closes the
                // columns past it. A rest on either does that after its delay, when the settings
                // allow it; the loading row does neither.
                let opens = matches!(action, SidebarAction::FolderInMenu(_));
                let hovers: Option<RowHover> = match &action {
                    SidebarAction::FolderInMenu(path) if hover_opens => {
                        Some(RowHover::Folder(path.clone()))
                    }
                    SidebarAction::OpenFile(path) if previews => Some(RowHover::File(path.clone())),
                    _ => None,
                };
                // Hover off: the folder row's own button opens its column, as it did before.
                let open_path = match &action {
                    SidebarAction::FolderInMenu(path) if !hover_opens => Some(path.clone()),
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
                            // Hover off: the row's own button opens the folder's column beside
                            // this one, shown while the pointer is on the row.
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
                        .when_some(hovers, |d, hover| {
                            // The mod's Windows menu opens and closes its submenus once the
                            // pointer has moved onto a row and rested there; its preview shows
                            // there too. Moving, not resting, arms them: the menu opens under
                            // the pointer, on the row whose button was pressed, and that row
                            // must not open anything by itself.
                            d.on_mouse_move(crate::popup::listener_in(
                                owner,
                                cx,
                                move |this, _: &gpui::MouseMoveEvent, _, cx| {
                                    this.folder_menu_hover(level_ix, ix, hover.clone(), cx);
                                },
                            ))
                            .on_hover(crate::popup::listener_in(
                                owner,
                                cx,
                                move |this, hovered: &bool, _, cx| {
                                    if !*hovered {
                                        this.folder_menu_hover_cancel(level_ix, ix, cx);
                                    }
                                },
                            ))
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

/// What a preview's read found, handed back from its thread.
enum PreviewRead {
    Image {
        rgba: image::RgbaImage,
        size: (u32, u32),
        bytes: u64,
    },
    Text {
        lines: Vec<String>,
        encoding: &'static str,
        bytes: u64,
    },
    Info {
        bytes: u64,
    },
}

/// Reads what the preview shows of `path`: the picture brought into [`PREVIEW_MAX_W`] by
/// [`PREVIEW_MAX_H`], the first lines of a text, or nothing but the size. Background thread.
fn read_preview(path: &Path) -> PreviewRead {
    let bytes = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if PREVIEW_IMAGE_TYPES.contains(&ext.as_str())
        && let Ok(picture) = image::open(path)
    {
        let size = (picture.width(), picture.height());
        let shown = picture.thumbnail(PREVIEW_MAX_W as u32, PREVIEW_MAX_H as u32);
        return PreviewRead::Image {
            rgba: shown.to_rgba8(),
            size,
            bytes,
        };
    }
    if PREVIEW_TEXT_TYPES.contains(&ext.as_str()) {
        let mut head = Vec::new();
        if let Ok(file) = std::fs::File::open(path) {
            use std::io::Read as _;
            let _ = file.take(16 * 1024).read_to_end(&mut head);
        }
        let (text, encoding) = decode_head(&head);
        let lines: Vec<String> = text
            .lines()
            .take(PREVIEW_MAX_LINES)
            .map(|line| truncate_middle(line.trim_end(), 80))
            .collect();
        if !lines.is_empty() {
            return PreviewRead::Text {
                lines,
                encoding,
                bytes,
            };
        }
    }
    PreviewRead::Info { bytes }
}

/// The head of a file as text, and the encoding it was in: UTF-16 with its BOM, else UTF-8
/// (lossy where it isn't).
fn decode_head(bytes: &[u8]) -> (String, &'static str) {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return (String::from_utf16_lossy(&units), "UTF-16 LE");
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[1], pair[0]]))
            .collect();
        return (String::from_utf16_lossy(&units), "UTF-16 BE");
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    (String::from_utf8_lossy(bytes).into_owned(), "UTF-8")
}

/// `bytes` as a short size: `1.2 MB`, `512 B`.
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024. && unit + 1 < UNITS.len() {
        value /= 1024.;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The preview a file row shows while the pointer rests on it: the file's picture, its first
/// lines, or what it is. The sizes are the Folder Hover Menu mod's (`previewMaxWidth`,
/// `previewMaxHeight` at 96 DPI, its padding and footer).
struct FolderPreview {
    /// The column and row it hangs off: resting on another row takes it away.
    level: usize,
    row: usize,
    path: PathBuf,
    popup: crate::popup::Single,
    content: PreviewContent,
    /// The pointer has rested long enough (`PREVIEW_DELAY`): drawn from now on.
    ready: bool,
    /// Which hover this is: a later one throws away an earlier read's answer.
    epoch: u64,
}

/// What a row's preview shows.
enum PreviewContent {
    Loading,
    Image {
        image: Arc<gpui::RenderImage>,
        size: (u32, u32),
        bytes: u64,
    },
    Text {
        lines: Vec<String>,
        encoding: &'static str,
        bytes: u64,
    },
    /// Neither a picture nor text: the footer says what it is.
    Info {
        bytes: u64,
    },
}

/// What a preview's read found, as the panel draws it.
fn preview_content(read: PreviewRead) -> PreviewContent {
    match read {
        PreviewRead::Image { rgba, size, bytes } => PreviewContent::Image {
            image: Arc::new(gpui::RenderImage::new(vec![image::Frame::new(rgba)])),
            size,
            bytes,
        },
        PreviewRead::Text {
            lines,
            encoding,
            bytes,
        } => PreviewContent::Text {
            lines,
            encoding,
            bytes,
        },
        PreviewRead::Info { bytes } => PreviewContent::Info { bytes },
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
