//! The file list's folder contents menu: the Folder Hover Menu mod's menu. The file list's folder
//! row shows an expand button on it; pressing it opens the folder's items in a column beside the
//! row. Every column after it is a popup window of its own, opened beside the row that opened it,
//! as the mod's Windows menu opens its submenus: a folder opens the next column once the pointer
//! rests on its row, a file closes the columns past its own and shows what it is in a preview
//! beside it, the ancestors of the open column stay lit, and pressing a row opens the folder.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use gpui::{
    AnimationExt as _, AnyElement, App, Bounds, Context, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString, Window, div, img, prelude::*, svg,
};
use rust_i18n::t;

use super::menu::{
    FOLDER_ROWS_SECS, MAX_FOLDER_ROWS, folder_rows, menu_glyph, truncate_middle,
};
use super::{HistoryList, SidebarAction, SidebarRow, row};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{MenuConfirm, MenuDismiss, MenuDown, MenuLeft, MenuRight, MenuUp};
use crate::theme::{self, UiFont as _};
use crate::workspace::Workspace;

/// A column's narrowest and widest width: it takes the width of its longest row within these, as
/// a Windows submenu does; longer names are cut in the middle by the row.
const COLUMN_MIN_W: f32 = 190.;
const COLUMN_MAX_W: f32 = 460.;

/// How long the pointer rests on a file row before its preview reads and shows: the Folder Hover
/// Menu mod's `previewDelayMs`. Columns after a file row close then too.
const PREVIEW_DELAY: std::time::Duration = std::time::Duration::from_millis(180);
/// The preview's box and furniture, in points at 96 DPI, as the mod has them
/// (`previewMaxWidth`, `previewMaxHeight`, `kPreviewPaddingDpi`, `kPreviewFooterHeightDpi`,
/// `kPreviewTextLineHeightDpi`).
const PREVIEW_MAX_W: f32 = 480.;
const PREVIEW_MAX_H: f32 = 360.;
const PREVIEW_PAD: f32 = 10.;
/// The room the picture and the text get inside the box: the box's width counts both paddings,
/// as the mod's `previewMaxWidth` does.
const PREVIEW_INNER_W: f32 = PREVIEW_MAX_W - 2. * PREVIEW_PAD;
const PREVIEW_FOOTER_H: f32 = 20.;
const PREVIEW_TEXT_LINE_H: f32 = 15.;
const PREVIEW_TEXT_SIZE: f32 = 12.;
const PREVIEW_MAX_LINES: usize = 20;
/// The file types the preview reads as text: the mod's `previewTextExtensions`.
const PREVIEW_TEXT_TYPES: &[&str] = &[
    "txt", "md", "log", "ini", "cfg", "conf", "json", "xml", "yaml", "yml", "toml", "csv", "c",
    "h", "cpp", "hpp", "cs", "py", "js", "ts", "ps1", "bat", "cmd", "sh", "reg",
];
/// The picture types the preview decodes itself (the ones the build's `image` has); the others
/// (and a picture the decoder can't read) go to Windows' thumbnail provider.
const PREVIEW_IMAGE_TYPES: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp", "tiff", "ico"];

/// Numbers every menu, preview and column read: a read or a rest detached from a closed menu, or
/// from a branch since replaced, can't write into the next menu that numbers its state alike.
static NEXT_MENU: AtomicU64 = AtomicU64::new(1);
static NEXT_PREVIEW: AtomicU64 = AtomicU64::new(1);
static NEXT_READ: AtomicU64 = AtomicU64::new(1);

fn next_number(counter: &AtomicU64) -> u64 {
    counter.fetch_add(1, Ordering::Relaxed)
}

/// One folder listing asked of the read workers.
struct FolderRead {
    path: PathBuf,
    hidden: bool,
    limit: usize,
    timeout: u64,
    rows: flume::Sender<Vec<SidebarRow>>,
}

/// The folder menu's read workers: a few threads shared by every column, started with
/// [`crate::explorer::spawn_thread`]. Resting on folder after folder asks an existing worker
/// rather than making a thread of its own, and a slow share holds one worker, not a pile of
/// blocked threads; [`folder_rows`]'s time limit bounds the wait.
static READ_QUEUE: OnceLock<flume::Sender<FolderRead>> = OnceLock::new();

fn read_queue() -> &'static flume::Sender<FolderRead> {
    READ_QUEUE.get_or_init(|| {
        let (tx, rx) = flume::unbounded::<FolderRead>();
        let rx = Arc::new(rx);
        let workers = std::thread::available_parallelism()
            .map_or(2, |workers| workers.get())
            .clamp(2, 6);
        for _ in 0..workers {
            let rx = Arc::clone(&rx);
            crate::explorer::spawn_thread("folder-menu-read", move || loop {
                let Ok(job) = rx.recv() else { break };
                let rows = folder_rows(&job.path, job.hidden, job.limit, job.timeout);
                let _ = job.rows.send(rows);
            });
        }
        tx
    })
}

/// A column-and-row position still in the menu after the columns are cut to `keep`, with the row
/// still in its column: `None` once its column or row is gone.
fn kept_row(position: Option<(usize, usize)>, items: &[usize], keep: usize) -> Option<(usize, usize)> {
    position.filter(|(level, row)| {
        *level < keep && items.get(*level).is_some_and(|len| *row < *len)
    })
}

/// Where the highlight goes when the columns are cut to `keep`: the same row when it is still
/// there, else the row of the last kept column that opened it (its first row when none did).
fn highlight_after_cut(
    highlighted: Option<(usize, usize)>,
    items: &[usize],
    opened: &[Option<usize>],
    keep: usize,
) -> Option<(usize, usize)> {
    if let Some(position) = kept_row(highlighted, items, keep) {
        return Some(position);
    }
    let level = keep.saturating_sub(1);
    let row = if keep >= 2 {
        opened.get(keep - 2).copied().flatten().unwrap_or(0)
    } else {
        0
    };
    Some((level, row))
}

/// What a rest on a menu row does: a folder opens its column beside the row, a file closes the
/// columns past its own and shows its preview (when the settings allow it).
#[derive(Clone)]
enum RowHover {
    Folder(PathBuf),
    File(PathBuf),
}

/// Where a click on a folder row puts the folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabTarget {
    /// In the tab that is showing, as Windows' "open in the current tab".
    Current,
    /// In a new tab at the end of the strip.
    New,
    /// Nothing: the setting asks for no action.
    None,
}

/// `setting` (the mod's `folderMenuClick` / `folderMenuMiddle`) as a [`TabTarget`]: 0 the current
/// tab, 1 a new tab, 2 no action.
fn tab_target(setting: u8) -> TabTarget {
    match setting {
        0 => TabTarget::Current,
        1 => TabTarget::New,
        _ => TabTarget::None,
    }
}

/// Whether to list hidden items: `mode` 0 follows the file list's own setting, 1 hides them, 2
/// shows them (the mod's `folderMenuHidden`).
fn shows_hidden(mode: u8, main_list: bool) -> bool {
    match mode {
        0 => main_list,
        1 => false,
        _ => true,
    }
}

/// Whether a file row shows its preview: the master switch must be on, and
/// [`folder_menu_preview_shift`](crate::settings::Settings::folder_menu_preview_shift) says
/// whether Shift must be held. Off (the default), a rest shows the preview and Shift hides it;
/// on, Shift must be held. With the master switch off no file is ever read for a preview.
pub(in crate::workspace) fn previews_on(preview: bool, require_shift: bool, shift: bool) -> bool {
    preview && (require_shift == shift)
}

/// The first row after `from` (wrapping around) whose label starts with `typed`, as a Windows
/// menu's type-ahead finds it; `from` is the row the keys are on, so a second letter moves on.
fn next_by_letter(labels: &[SharedString], from: usize, typed: char) -> Option<usize> {
    let typed = typed.to_lowercase().next()?;
    let count = labels.len();
    if count == 0 {
        return None;
    }
    let start = if from < count { from } else { count - 1 };
    (1..=count)
        .map(|step| (start + step) % count)
        .find(|&ix| labels[ix].to_lowercase().starts_with(typed))
}

/// The folder menu's settings, as the menu reads them once a frame.
#[derive(Clone, Copy)]
struct MenuSettings {
    hover: bool,
    preview: bool,
    preview_shift: bool,
    preview_info: bool,
    click: u8,
    middle: u8,
    hidden: u8,
    limit: usize,
    timeout: u64,
}

impl Default for MenuSettings {
    fn default() -> Self {
        Self {
            hover: true,
            preview: true,
            preview_shift: false,
            preview_info: true,
            click: 0,
            middle: 1,
            hidden: 0,
            limit: MAX_FOLDER_ROWS,
            timeout: FOLDER_ROWS_SECS,
        }
    }
}

/// The folder menu's settings: whether a rest opens a folder's column or shows a file's preview,
/// whether Shift suppresses the preview, the preview's info footer, where clicks put a folder,
/// and what a folder's listing may show and how long it may take.
fn menu_settings(cx: &App) -> MenuSettings {
    crate::settings::SettingsStore::try_global(cx).map_or_else(MenuSettings::default, |store| {
        let settings = &store.read(cx).settings;
        MenuSettings {
            hover: settings.folder_menu_hover,
            preview: settings.folder_menu_preview,
            preview_shift: settings.folder_menu_preview_shift,
            preview_info: settings.folder_menu_preview_info,
            click: settings.folder_menu_click,
            middle: settings.folder_menu_middle,
            hidden: settings.folder_menu_hidden,
            limit: settings.folder_menu_limit,
            timeout: settings.folder_menu_timeout,
        }
    })
}

/// One folder's contents menu, as the file list opens it.
pub(in crate::workspace) struct FolderMenu {
    /// This menu's number: a read or a rest from another menu lands nowhere.
    id: u64,
    /// Grows whenever a column is opened or closed: a rest armed before the branch it was on was
    /// replaced does not close the branch that replaced it.
    generation: u64,
    /// Where its first column goes, in the window.
    position: Point<Pixels>,
    /// One column per folder opened: each is a popup window of its own. They share one [`Group`]
    /// so a column that moves (rows scroll, items land, a panel grows) redraws its subcolumns.
    levels: Vec<FolderLevel>,
    /// The popups of this menu: every column and the preview, refreshed together.
    group: crate::popup::Group,
    /// The keys while it is open: Esc closes it, the arrows move between the rows and columns.
    focus: gpui::FocusHandle,
    /// Whether it has taken the keyboard yet.
    has_keys: bool,
    /// Where the keyboard was when it took it, given back once it closes (#795).
    return_focus: Option<gpui::FocusHandle>,
    /// The row the arrow keys are on: which column, which row.
    highlighted: Option<(usize, usize)>,
    /// The row the pointer is resting on, waiting out the hover delay that opens its column (or
    /// closes the columns past it and reads its preview): which column and row, then the task.
    /// Dropped when the pointer leaves that same row, as the menu's own `hover_task` does in
    /// `explorer/menu/keys.rs`.
    hover_task: Option<((usize, usize), gpui::Task<()>)>,
    /// The row the pointer is on (column, row): Enter uses the highlight it moves, and a Shift
    /// change re-checks this row's preview.
    pointer: Option<(usize, usize)>,
    /// Whether Shift is held: a rest's preview follows the last mouse move or modifier change.
    shift_down: bool,
    /// What the file row under the pointer shows of its file, after the pointer rests on it.
    preview: Option<FolderPreview>,
}

/// One column: a folder's items, directories first. It is one popup window: its own panel, so it
/// opens beside its parent column's actual window and flips left or moves up on its own at the
/// screen's edges.
pub(super) struct FolderLevel {
    /// The folder it lists (the columns' keys: a read's answer lands only if it is still here).
    path: PathBuf,
    items: Vec<SidebarRow>,
    popup: crate::popup::Single,
    /// The row in this column whose folder opened the column after it: it stays lit while that
    /// column is open, as a Windows menu leaves its ancestors lit.
    opened_row: Option<usize>,
    /// Each row's place in this popup's window as last drawn (logical pixels), for the column
    /// that hangs beside it and for the preview. Scrolling moves them; the popup follows them.
    rows: Rc<RefCell<Vec<Option<Bounds<Pixels>>>>>,
    /// Where this column's window was on the screen as last drawn (logical pixels): a row's
    /// Windows menu opens at the pointer, which this turns into the screen point the list's
    /// window takes.
    screen_origin: Rc<Cell<Option<Point<Pixels>>>>,
    /// Numbers this level's reads: an answer from one before the last is dropped.
    read: u64,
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
        if let Some(old) = self.folder_menu.take() {
            // Its columns are popups of their own: tell them their menu is gone.
            old.group.refresh(cx);
        }
        self.menu = None;
        self.folder_menu = Some(FolderMenu {
            id: next_number(&NEXT_MENU),
            generation: 0,
            position,
            levels: vec![loading_level(path.clone())],
            group: crate::popup::Group::default(),
            focus: cx.focus_handle(),
            has_keys: false,
            return_focus: None,
            highlighted: None,
            hover_task: None,
            pointer: None,
            shift_down: false,
            preview: None,
        });
        cx.stop_propagation();
        cx.notify();
        self.read_folder_level(0, path, cx);
    }

    /// Reads `path` for column `level` in the background and puts what it found in, if that
    /// column still lists that folder and no later read replaced this one. The listing's hidden
    /// items, limit and timeout are the settings'.
    fn read_folder_level(&mut self, level: usize, path: PathBuf, cx: &mut Context<Self>) {
        let Some(menu) = self.folder_menu.as_mut() else {
            return;
        };
        let menu_id = menu.id;
        let settings = menu_settings(cx);
        let main_hidden = crate::settings::SettingsStore::try_global(cx)
            .is_some_and(|store| store.read(cx).settings.show_hidden);
        let (hidden, limit, timeout) = (
            shows_hidden(settings.hidden, main_hidden),
            settings.limit,
            settings.timeout,
        );
        let Some(slot) = menu
            .levels
            .get_mut(level)
            .filter(|slot| slot.path == path)
        else {
            return;
        };
        let read_id = next_number(&NEXT_READ);
        slot.read = read_id;
        let (tx, rx) = flume::bounded::<Vec<SidebarRow>>(1);
        let read = path.clone();
        // One of the menu's read workers lists it: no thread per hover, and a slow share only
        // holds its worker until `folder_rows` gives up after the setting's seconds.
        let _ = read_queue().send(FolderRead {
            path: read,
            hidden,
            limit,
            timeout,
            rows: tx,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(rows) = rx.recv_async().await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(menu) = this.folder_menu.as_mut().filter(|menu| menu.id == menu_id)
                        && let Some(level) = menu.levels.get_mut(level)
                        && level.read == read_id
                        && level.path == path
                    {
                        level.rows.borrow_mut().clear();
                        level.rows.borrow_mut().resize(rows.len(), None);
                        level.items = rows;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Cuts the columns to `keep`, as every path that closes columns does: the columns past it
    /// and their popups go, a preview or rest that lost its column goes with them, and the
    /// highlight (the pointer's row included) is put back on a row that still exists. The
    /// columns that stay redraw, so a popup of a column that went closes at once.
    fn truncate_folder_levels(&mut self, keep: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.folder_menu.as_mut() else {
            return;
        };
        let old_len = menu.levels.len();
        let keep = keep.min(old_len);
        menu.generation = menu.generation.wrapping_add(1);
        menu.levels.truncate(keep);
        if old_len > keep
            && let Some(last) = menu.levels.last_mut()
        {
            // Its own column is gone, so it is nobody's ancestor now.
            last.opened_row = None;
        }
        // Nothing armed on a column that went can still answer.
        menu.hover_task = None;
        menu.preview = None;
        let items: Vec<usize> = menu.levels.iter().map(|level| level.items.len()).collect();
        let opened: Vec<Option<usize>> = menu.levels.iter().map(|level| level.opened_row).collect();
        menu.pointer = kept_row(menu.pointer, &items, keep);
        menu.highlighted = highlight_after_cut(menu.highlighted, &items, &opened, keep);
        menu.group.refresh(cx);
        cx.notify();
    }

    /// Opens `path` in a column after `level` (its row `row`'s button was pressed, or the keys
    /// asked for it): the columns past it go, and the folder is read in the background. The row it
    /// opened from stays lit while the new column is open. `select_child` puts the keys on the new
    /// column's first row (the Right key); a rest leaves them on the row the pointer is on.
    fn expand_folder_level(
        &mut self,
        level: usize,
        row: usize,
        path: PathBuf,
        select_child: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.folder_menu.as_ref() else {
            return;
        };
        if level >= menu.levels.len() {
            return;
        }
        let reuse = menu.levels.len() > level + 1 && menu.levels[level + 1].path == path;
        self.truncate_folder_levels(if reuse { level + 2 } else { level + 1 }, cx);
        let Some(menu) = self.folder_menu.as_mut() else {
            return;
        };
        let Some(level_slot) = menu.levels.get_mut(level) else {
            return;
        };
        level_slot.opened_row = Some(row);
        if reuse
            && let Some(child) = menu.levels.get_mut(level + 1)
        {
            // Whatever it had opened deeper is gone.
            child.opened_row = None;
        }
        let highlight = if select_child { (level + 1, 0) } else { (level, row) };
        menu.highlighted = Some(highlight);
        if !reuse {
            menu.levels.push(loading_level(path.clone()));
            menu.group.refresh(cx);
            cx.notify();
            self.read_folder_level(level + 1, path, cx);
        } else {
            menu.group.refresh(cx);
            cx.notify();
        }
    }

    /// Closes the columns after `level` (the row `row` was left for a file): the row stops being
    /// an ancestor, and the keys go to it. The columns and everything they held go through
    /// [`Self::truncate_folder_levels`], so no old rest or preview can outlive them.
    fn close_levels_after(&mut self, level: usize, row: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.folder_menu.as_ref() else {
            return;
        };
        if menu.levels.len() <= level + 1 {
            return;
        }
        self.truncate_folder_levels(level + 1, cx);
        if let Some(menu) = self.folder_menu.as_mut() {
            menu.highlighted = Some((level, row));
        }
        cx.notify();
    }

    /// The pointer rests on row `ix` of column `level`: a folder opens its column beside it after
    /// the system's hover delay, as the mod's Windows menu does; a file closes the columns past
    /// this one and reads its preview after [`PREVIEW_DELAY`]. A rest that asks for what is
    /// already there waits for nothing. A rest armed on a branch since replaced does nothing.
    fn folder_menu_hover(
        &mut self,
        level: usize,
        ix: usize,
        hover: RowHover,
        cx: &mut Context<Self>,
    ) {
        let settings = menu_settings(cx);
        let Some(menu) = self.folder_menu.as_mut() else {
            return;
        };
        // A preview belongs to the row under the pointer: another row, or a row that now holds
        // another file (a branch replaced under it), takes it away at once.
        let keep_preview = match &hover {
            RowHover::File(path) => menu.preview.as_ref().is_some_and(|preview| {
                preview.level == level && preview.row == ix && preview.path == *path
            }),
            RowHover::Folder(_) => false,
        };
        if menu.preview.is_some() && !keep_preview {
            menu.preview = None;
            menu.group.refresh(cx);
            cx.notify();
        }
        // Already waiting on this very row: let its delay run out rather than start it again.
        if menu
            .hover_task
            .as_ref()
            .is_some_and(|(row, _)| *row == (level, ix))
        {
            return;
        }
        menu.hover_task = None;
        let shift = menu.shift_down;
        let wanted = match &hover {
            RowHover::Folder(path) => {
                menu.levels.len() == level + 2
                    && menu.levels[level + 1].path == *path
                    && menu.levels[level].opened_row == Some(ix)
            }
            RowHover::File(path) => {
                let previewed = !previews_on(settings.preview, settings.preview_shift, shift)
                    || menu.preview.as_ref().is_some_and(|preview| {
                        preview.level == level && preview.row == ix && preview.path == *path
                    });
                menu.levels.len() <= level + 1 && previewed
            }
        };
        if wanted {
            return;
        }
        let wait = match hover {
            RowHover::Folder(_) => crate::platform::sys::mouse_hover_time(),
            RowHover::File(_) => PREVIEW_DELAY,
        };
        let menu_id = menu.id;
        let generation = menu.generation;
        menu.hover_task = Some((
            (level, ix),
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| {
                    // The menu closed, the branch this rest was armed on was replaced (a slower
                    // rest must not close the new branch's columns), or the pointer left.
                    let Some(menu) = this.folder_menu.as_ref() else {
                        return;
                    };
                    if menu.id != menu_id
                        || menu.generation != generation
                        || menu.pointer != Some((level, ix))
                    {
                        return;
                    }
                    match hover {
                        RowHover::Folder(path) => {
                            this.expand_folder_level(level, ix, path, false, cx)
                        }
                        RowHover::File(path) => {
                            this.close_levels_after(level, ix, cx);
                            // Shift may have changed while the pointer rested: the last
                            // modifier change is the one that decides.
                            let settings = menu_settings(cx);
                            let shift = this
                                .folder_menu
                                .as_ref()
                                .is_some_and(|menu| menu.shift_down);
                            if previews_on(settings.preview, settings.preview_shift, shift) {
                                this.show_folder_preview(level, ix, path, cx);
                            }
                        }
                    }
                });
            }),
        ));
    }

    /// Shows what `path` is while the pointer rests on row `row` of column `level`: the mod's
    /// preview, [`PREVIEW_DELAY`] after the pointer arrives (so only then is it read at all).
    fn show_folder_preview(
        &mut self,
        level: usize,
        row: usize,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.folder_menu.as_mut() else {
            return;
        };
        if menu.levels.get(level).is_none() {
            return;
        }
        if menu
            .preview
            .as_ref()
            .is_some_and(|preview| {
                preview.level == level && preview.row == row && preview.path == path
            })
        {
            return;
        }
        if menu.preview.take().is_some() {
            menu.group.refresh(cx);
        }
        let epoch = next_number(&NEXT_PREVIEW);
        menu.preview = Some(FolderPreview {
            level,
            row,
            path: path.clone(),
            popup: crate::popup::Single::new(),
            content: PreviewContent::Loading,
            epoch,
        });
        cx.notify();
        let read = path.clone();
        let (tx, rx) = flume::bounded::<PreviewRead>(1);
        crate::explorer::spawn_thread("folder-preview", move || {
            let _ = tx.send(read_preview(&read));
        });
        cx.spawn(async move |this, cx| {
            if let Ok(read) = rx.recv_async().await {
                let content = preview_content(read);
                let _ = this.update(cx, |this, cx| {
                    let Some(menu) = this.folder_menu.as_mut() else {
                        return;
                    };
                    // A later rest (in this menu or another) throws away this answer, even when
                    // the menu that asked is gone.
                    if menu.preview.as_ref().map(|preview| preview.epoch) != Some(epoch) {
                        return;
                    }
                    if let Some(mut preview) = menu.preview.take() {
                        preview.content = content;
                        menu.preview = Some(preview);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Takes the preview away: the pointer left its row.
    fn close_folder_preview(&mut self, level: usize, row: usize, cx: &mut Context<Self>) {
        if let Some(menu) = self.folder_menu.as_mut()
            && menu
                .preview
                .as_ref()
                .is_some_and(|preview| preview.level == level && preview.row == row)
        {
            menu.preview = None;
            menu.group.refresh(cx);
            cx.notify();
        }
    }

    /// The pointer left row `ix`: what that row was about to open or show waits for another rest,
    /// and what it showed goes at once. A row the pointer has already left does not cancel the row
    /// it went to.
    fn folder_menu_hover_cancel(&mut self, level: usize, ix: usize, cx: &mut Context<Self>) {
        self.close_folder_preview(level, ix, cx);
        if let Some(menu) = self.folder_menu.as_mut() {
            if menu.pointer == Some((level, ix)) {
                menu.pointer = None;
            }
            if menu
                .hover_task
                .as_ref()
                .is_some_and(|(row, _)| *row == (level, ix))
            {
                menu.hover_task = None;
            }
        }
    }

    /// A right press on a row is this row's: it is taken here, and what the row was about to
    /// open or show stops waiting, so no column or preview comes up under the menu.
    fn folder_menu_right_down(&mut self, level: usize, ix: usize, cx: &mut Context<Self>) {
        self.folder_menu_hover_cancel(level, ix, cx);
    }

    /// The right button came up on a row: the folder menu closes and the row's own Windows menu
    /// opens at the pointer for its path, in the window that shows the list.
    fn folder_menu_right_up(
        &mut self,
        path: PathBuf,
        is_dir: bool,
        screen: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The columns and the preview go first: the menu is the list's, and a column left over
        // the pointer would sit on the menu's rows.
        self.close_folder_menu(window, cx);
        let view = self.active_view().clone();
        view.update(cx, |explorer, cx| {
            explorer.open_shell_context_menu(path, is_dir, screen, window, cx);
        });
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
        // Every column and the preview close themselves: their content is gone with the menu.
        menu.group.refresh(cx);
        cx.notify();
    }

    /// [`crate::popup::Single::ensure_keyed`]'s way back to one column: `key` is its number.
    fn folder_level_slot(this: &mut Self, key: usize) -> Option<&mut crate::popup::Single> {
        this.folder_menu
            .as_mut()?
            .levels
            .get_mut(key)
            .map(|level| &mut level.popup)
    }

    /// [`crate::popup::Single::ensure`]'s way back to the preview.
    fn folder_preview_popup(this: &mut Self) -> Option<&mut crate::popup::Single> {
        this.folder_menu
            .as_mut()?
            .preview
            .as_mut()
            .map(|p| &mut p.popup)
    }

    /// The preview's panel: the picture, the first lines, or the path, with a footer saying the
    /// size (and the picture's dimensions or the text's encoding), as the mod draws it.
    fn folder_preview_panel(
        &mut self,
        _max_h: Pixels,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let info = menu_settings(cx).preview_info;
        let preview = self.folder_menu.as_ref()?.preview.as_ref()?;
        Some(preview_body(&preview.path, &preview.content, info))
    }

    /// The preview's window went away: forget it, and only it. The columns it hangs beside stay.
    fn close_folder_preview_popup(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.folder_menu.as_mut() {
            menu.preview = None;
        }
        cx.notify();
    }

    /// Opens the preview beside the row it names, once the pointer has rested on it: its own
    /// window, beside the row as last drawn in its column's window (not counted from the row's
    /// number, so scrolling and a column shifted up still line them up).
    fn ensure_folder_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let beside = self.folder_menu.as_ref().and_then(|menu| {
            let preview = menu.preview.as_ref()?;
            let parent = menu
                .levels
                .get(preview.level)?
                .popup
                .state()
                .map(Rc::downgrade)?;
            let rows = Rc::clone(&menu.levels.get(preview.level)?.rows);
            let row = preview.row;
            Some((parent, rows, row, menu.group.clone()))
        });
        let Some((parent, rows, row, group)) = beside else {
            return;
        };
        let Some(preview) = self
            .folder_menu
            .as_mut()
            .and_then(|menu| menu.preview.as_mut())
        else {
            return;
        };
        // Show once at its final size, without a loading popup that grows into the image.
        if matches!(&preview.content, PreviewContent::Loading) {
            return;
        }
        preview.popup.ensure_in(
            &group,
            || crate::popup::Anchor::Beside {
                parent,
                row: Rc::new(move || rows.borrow().get(row).copied().flatten()),
                pad: gpui::px(0.),
            },
            Self::folder_preview_popup,
            Self::folder_preview_panel,
            Self::close_folder_preview_popup,
            window,
            cx,
        );
    }

    /// The keys while the menu is open: Esc closes it; Up/Down walk the column the keys are on,
    /// Left goes back a column, Right opens the row's folder beside it, Enter opens it.
    pub(in crate::workspace) fn folder_menu_step(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.folder_menu.as_mut() else {
            return;
        };
        let Some((level, row)) = menu.highlighted else {
            menu.highlighted = Some((0, 0));
            cx.notify();
            return;
        };
        let level = level.min(menu.levels.len().saturating_sub(1));
        let Some(items) = menu.levels.get(level).map(|level| level.items.len()) else {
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
        let opened = self
            .folder_menu
            .as_ref()
            .and_then(|menu| menu.levels.get(level - 1))
            .and_then(|level| level.opened_row)
            .unwrap_or(0);
        self.truncate_folder_levels(level, cx);
        if let Some(menu) = self.folder_menu.as_mut() {
            menu.highlighted = Some((level - 1, opened));
        }
        cx.notify();
    }

    /// Esc: closes the deepest column and leaves those before it, as a Windows menu's Esc does;
    /// at the first column it closes the menu.
    pub(in crate::workspace) fn folder_menu_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(levels) = self.folder_menu.as_ref().map(|menu| menu.levels.len()) else {
            return;
        };
        if levels <= 1 {
            self.close_folder_menu(window, cx);
            return;
        }
        let level = levels - 1;
        let opened = self
            .folder_menu
            .as_ref()
            .and_then(|menu| menu.levels.get(level - 1))
            .and_then(|level| level.opened_row)
            .unwrap_or(0);
        self.truncate_folder_levels(level, cx);
        if let Some(menu) = self.folder_menu.as_mut() {
            menu.highlighted = Some((level - 1, opened));
        }
        cx.notify();
    }

    /// Right: the highlighted folder opens its column beside this one.
    pub(in crate::workspace) fn folder_menu_right(&mut self, cx: &mut Context<Self>) {
        let Some((level, row)) = self.folder_menu.as_ref().and_then(|menu| menu.highlighted) else {
            return;
        };
        let action = self
            .folder_menu
            .as_ref()
            .and_then(|menu| menu.levels.get(level))
            .and_then(|level| level.items.get(row))
            .map(|(_, action)| action.clone());
        if let Some(SidebarAction::FolderInMenu(path)) = action {
            self.expand_folder_level(level, row, path, true, cx);
        }
    }

    /// Enter: the highlighted folder opens where the click setting says; a file opens.
    pub(in crate::workspace) fn folder_menu_confirm(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((level, row)) = self.folder_menu.as_ref().and_then(|menu| menu.highlighted)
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
            SidebarAction::FolderInMenu(path) => {
                // Enter opens the folder here, as Windows does, whatever a left click is set to.
                self.close_folder_menu(window, cx);
                self.navigate_active(path, window, cx);
            }
            SidebarAction::OpenFile(path) => {
                self.close_folder_menu(window, cx);
                self.run_sidebar_action(SidebarAction::OpenFile(path), window, cx);
            }
            _ => {}
        }
    }

    /// A letter or digit: finds the next row in the keys' column whose name starts with it, as a
    /// Windows menu's type-ahead does. Any key shows the row that is on.
    fn folder_menu_letter(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || mods.function {
            return;
        }
        let mut chars = event.keystroke.key_char.as_deref().unwrap_or_default().chars();
        let (Some(typed), None) = (chars.next(), chars.next()) else {
            return;
        };
        if !typed.is_alphanumeric() {
            return;
        }
        cx.stop_propagation();
        let Some(menu) = self.folder_menu.as_mut() else {
            return;
        };
        let level = menu
            .highlighted
            .map_or(0, |(level, _)| level)
            .min(menu.levels.len().saturating_sub(1));
        let from = menu.highlighted.map_or(usize::MAX, |(_, row)| row);
        let labels: Vec<SharedString> = menu
            .levels
            .get(level)
            .map(|level| level.items.iter().map(|(label, _)| label.clone()).collect())
            .unwrap_or_default();
        if let Some(row) = next_by_letter(&labels, from, typed) {
            menu.highlighted = Some((level, row));
            cx.notify();
        }
    }

    /// Shift went down or up while the pointer rested: once the rest's delay has run out again,
    /// the file row under the pointer shows or hides its preview as the new state asks. A preview
    /// already read is kept; only showing or hiding waits.
    fn folder_menu_shift(&mut self, shift: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.folder_menu.as_mut() else {
            return;
        };
        if menu.shift_down == shift {
            return;
        }
        menu.shift_down = shift;
        let Some((level, ix)) = menu.pointer else {
            return;
        };
        if !matches!(
            menu.levels.get(level).and_then(|level| level.items.get(ix)),
            Some((_, SidebarAction::OpenFile(_)))
        ) {
            return;
        }
        menu.hover_task = None;
        let (menu_id, generation) = (menu.id, menu.generation);
        menu.hover_task = Some((
            (level, ix),
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(PREVIEW_DELAY).await;
                let _ = this.update(cx, |this, cx| {
                    let Some(menu) = this.folder_menu.as_ref() else {
                        return;
                    };
                    if menu.id != menu_id
                        || menu.generation != generation
                        || menu.pointer != Some((level, ix))
                    {
                        return;
                    }
                    let path = match menu
                        .levels
                        .get(level)
                        .and_then(|level| level.items.get(ix))
                    {
                        Some((_, SidebarAction::OpenFile(path))) => path.clone(),
                        _ => return,
                    };
                    let shift = menu.shift_down;
                    let settings = menu_settings(cx);
                    if previews_on(settings.preview, settings.preview_shift, shift) {
                        this.show_folder_preview(level, ix, path, cx);
                    } else {
                        this.close_folder_preview(level, ix, cx);
                    }
                });
            }),
        ));
    }

    /// Puts `path` where a folder click names: in the active tab, or a new one at the end.
    fn open_folder(
        &mut self,
        path: PathBuf,
        target: TabTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            TabTarget::Current => self.navigate_active(path, window, cx),
            TabTarget::New => {
                let at = self.tabs.len();
                self.open_folder_tab(path, at, true, window, cx);
            }
            TabTarget::None => {}
        }
    }

    /// The menu must be drawn from the owner's render, as every popup is. The first column is a
    /// popup at the click; each later one is a popup beside the row of the column before it, using
    /// that column's actual window and the row's actual place (after scrolling and any shift up).
    pub(in crate::workspace) fn render_folder_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (position, levels) = {
            let menu = self.folder_menu.as_ref()?;
            (menu.position, menu.levels.len())
        };
        let at = crate::popup::to_screen(window, position);
        {
            let menu = self.folder_menu.as_mut()?;
            let group = menu.group.clone();
            let level0 = menu.levels.get_mut(0)?;
            level0.popup.ensure_keyed_in(
                &group,
                0,
                || crate::popup::Anchor::At(at.0, at.1),
                Self::folder_level_slot,
                Self::folder_level_panel,
                Self::close_folder_menu,
                window,
                cx,
            );
        }
        for level in 1..levels {
            // Where the row that opened this column is in the column before's window. Before
            // that column is open there is nothing to hang beside: this waits for the next frame.
            // The parent is the column immediately before, never the one before that: once a
            // column flipped left, the next one is placed off *its* window.
            let beside = {
                let Some(menu) = self.folder_menu.as_ref() else {
                    break;
                };
                let Some(parent_level) = menu.levels.get(level - 1) else {
                    break;
                };
                (
                    parent_level.popup.state().map(Rc::downgrade),
                    Rc::clone(&parent_level.rows),
                    parent_level.opened_row,
                )
            };
            let (Some(parent), rows, Some(row)) = beside else {
                break;
            };
            let Some(menu) = self.folder_menu.as_mut() else {
                break;
            };
            let group = menu.group.clone();
            let Some(level_slot) = menu.levels.get_mut(level) else {
                break;
            };
            level_slot.popup.ensure_keyed_in(
                &group,
                level,
                || crate::popup::Anchor::Beside {
                    parent,
                    row: Rc::new(move || rows.borrow().get(row).copied().flatten()),
                    pad: theme::s_4(),
                },
                Self::folder_level_slot,
                Self::folder_level_panel,
                Self::close_folder_menu,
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
                .on_action(cx.listener(|this, _: &MenuRight, _, cx| {
                    this.folder_menu_right(cx);
                }))
                .on_action(cx.listener(|this, _: &MenuConfirm, window, cx| {
                    this.folder_menu_confirm(window, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuDismiss, window, cx| {
                    this.folder_menu_escape(window, cx);
                }))
                .on_key_down(cx.listener(Self::folder_menu_letter))
                .on_modifiers_changed(cx.listener(
                    |this, event: &gpui::ModifiersChangedEvent, _, cx| {
                        this.folder_menu_shift(event.modifiers.shift, cx);
                    },
                ))
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.close_folder_menu(window, cx);
                }))
                .into_any_element(),
        )
    }

    /// One column's panel: the folder's rows. A rest on a folder row opens the next column; a file
    /// row closes the columns past it and shows its preview; pressing a row opens the folder where
    /// the click settings say. The arrows are on every folder row, whether or not a rest opens
    /// the column, and the rows that opened the open columns stay lit.
    fn folder_level_panel(
        &mut self,
        level: usize,
        max_h: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let settings = menu_settings(cx);
        let menu = self.folder_menu.as_ref()?;
        let level_data = menu.levels.get(level)?;
        let owner = level_data.popup.owner();
        let highlighted = menu.highlighted;
        let opened_row = level_data.opened_row;
        let actions: Vec<SidebarAction> = level_data
            .items
            .iter()
            .map(|(_, action)| action.clone())
            .collect();
        let icons = self.history_row_icons(&actions, window, cx);
        let rows_cell = Rc::clone(&level_data.rows);
        let screen_cell = Rc::clone(&level_data.screen_origin);
        {
            let mut drawn = rows_cell.borrow_mut();
            if drawn.len() != level_data.items.len() {
                drawn.resize(level_data.items.len(), None);
            }
        }
        let mut rows: Vec<AnyElement> = Vec::with_capacity(level_data.items.len());
        for (ix, (label, action)) in level_data.items.iter().enumerate() {
            let action = action.clone();
            let enabled = self.menu_row_enabled(&action);
            let shell_icon = icons.get(ix).cloned().flatten();
            let row_path = match &action {
                SidebarAction::OpenFile(path) | SidebarAction::FolderInMenu(path) => {
                    Some(path.display().to_string())
                }
                _ => None,
            };
            let row_menu: Option<(PathBuf, bool)> = match &action {
                SidebarAction::FolderInMenu(path) => Some((path.clone(), true)),
                SidebarAction::OpenFile(path) => Some((path.clone(), false)),
                _ => None,
            };
            let hovers: Option<RowHover> = match &action {
                SidebarAction::FolderInMenu(path) if settings.hover => {
                    Some(RowHover::Folder(path.clone()))
                }
                SidebarAction::OpenFile(path) => Some(RowHover::File(path.clone())),
                _ => None,
            };
            let open_path = match &action {
                SidebarAction::FolderInMenu(path) => Some(path.clone()),
                _ => None,
            };
            let glyph = if shell_icon.is_some() {
                None
            } else {
                menu_glyph(&action)
            };
            let lit = highlighted == Some((level, ix)) || opened_row == Some(ix);
            let bounds_for_row = Rc::clone(&rows_cell);
            let screen_for_row = Rc::clone(&screen_cell);
            let row_element = div()
                .id(("folder-level-item", ix))
                .a11y_menu_item(
                    label.clone(),
                    enabled,
                    false,
                    highlighted == Some((level, ix)),
                )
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
                        .children(shell_icon.map(|icon| img(icon.shown()).size(theme::icon())))
                        .children(glyph.map(|glyph| {
                            svg()
                                .path(glyph.path())
                                .size(theme::icon())
                                .text_color(theme::text_muted())
                        })),
                )
                .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                .when_some(open_path, |d, path| {
                    // The arrow is there on every folder row: pressing it opens the folder's
                    // column even when a rest on the row does not.
                    d.child(
                        div()
                            .id(("folder-level-open", ix))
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
                                    this.expand_folder_level(level, ix, path.clone(), false, cx);
                                },
                            )),
                    )
                })
                .on_mouse_move(crate::popup::listener_in(owner, cx, {
                    let hover_for_move = hovers.clone();
                    move |this, event: &MouseMoveEvent, _, cx| {
                        let Some(menu) = this.folder_menu.as_mut() else {
                            return;
                        };
                        // The row under the pointer is the menu's current row: Enter opens it
                        // once the pointer has moved into the last column, and a Shift change
                        // re-checks this row.
                        menu.pointer = Some((level, ix));
                        menu.shift_down = event.modifiers.shift;
                        menu.highlighted = Some((level, ix));
                        cx.notify();
                        if let Some(hover) = &hover_for_move {
                            let hover = match hover {
                                RowHover::File(path) => RowHover::File(path.clone()),
                                other => other.clone(),
                            };
                            this.folder_menu_hover(level, ix, hover, cx);
                        }
                    }
                }))
                .when_some(hovers, |d, _hover| {
                    // A rest opens a folder's column or shows a file's preview after its delay;
                    // leaving the row cancels that rest and takes the preview away.
                    d.on_hover(crate::popup::listener_in(
                        owner,
                        cx,
                        move |this, hovered: &bool, _, cx| {
                            if !*hovered {
                                this.folder_menu_hover_cancel(level, ix, cx);
                            }
                        },
                    ))
                })
                .when(matches!(action, SidebarAction::FolderInMenu(_)), |d| {
                    let path = match &action {
                        SidebarAction::FolderInMenu(path) => path.clone(),
                        _ => return d,
                    };
                    d.on_mouse_down(
                        MouseButton::Middle,
                        crate::popup::listener_in(owner, cx, {
                            let path = path.clone();
                            move |this, _: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                let target = tab_target(menu_settings(cx).middle);
                                if target != TabTarget::None {
                                    this.close_folder_menu(window, cx);
                                    this.open_folder(path.clone(), target, window, cx);
                                }
                            }
                        }),
                    )
                    .on_click(crate::popup::listener_in(owner, cx, {
                        let path = path.clone();
                        move |this, _: &gpui::ClickEvent, window, cx| {
                            cx.stop_propagation();
                            if !enabled {
                                return;
                            }
                            let target = tab_target(menu_settings(cx).click);
                            if target != TabTarget::None {
                                this.close_folder_menu(window, cx);
                                this.open_folder(path.clone(), target, window, cx);
                            }
                        }
                    }))
                })
                .when(matches!(action, SidebarAction::OpenFile(_)), |d| {
                    let path = match &action {
                        SidebarAction::OpenFile(path) => path.clone(),
                        _ => return d,
                    };
                    d.on_click(crate::popup::listener_in(owner, cx, {
                        move |this, e: &gpui::ClickEvent, window, cx| {
                            if !enabled {
                                return;
                            }
                            this.close_folder_menu(window, cx);
                            if e.modifiers().shift {
                                this.run_sidebar_action(
                                    SidebarAction::RevealFile(path.clone()),
                                    window,
                                    cx,
                                );
                            } else {
                                this.run_sidebar_action(
                                    SidebarAction::OpenFile(path.clone()),
                                    window,
                                    cx,
                                );
                            }
                        }
                    }))
                })
                .when_some(row_menu, |d, (path, is_dir)| {
                    let row_screen = Rc::clone(&screen_cell);
                    // The row's own Windows menu: a right press is taken here (a rest on the
                    // row stops waiting), and the release opens the path's menu at the
                    // pointer. Neither reaches the column or the list behind it.
                    d.on_mouse_down(
                        MouseButton::Right,
                        crate::popup::listener_in(owner, cx, move |this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.folder_menu_right_down(level, ix, cx);
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Right,
                        crate::popup::listener_in(owner, cx, move |this, event: &MouseUpEvent, window, cx| {
                            cx.stop_propagation();
                            let Some(origin) = row_screen.get() else {
                                return;
                            };
                            // The pointer in the column's window, on the screen; the list's
                            // window then takes it in its own.
                            this.folder_menu_right_up(
                                path.clone(),
                                is_dir,
                                origin + event.position,
                                window,
                                cx,
                            );
                        }),
                    )
                })
                .when_some(row_path, |d, path| {
                    d.tooltip(crate::workspace::tooltip(path))
                })
                .into_any_element();
            rows.push(
                // The row's own place, for the column that hangs beside it: measured as it is
                // drawn (scrolling moves it), not counted from the row's number.
                div()
                    .flex()
                    .flex_col()
                    .on_children_prepainted(move |bounds, window, _| {
                        // Where this column is on the screen now: a row's menu opens at the
                        // pointer's place there, not counted from the list.
                        screen_for_row.set(Some(window.bounds().origin));
                        if let Some(bounds) = bounds.first() {
                            let mut drawn = bounds_for_row.borrow_mut();
                            if let Some(slot) = drawn.get_mut(ix) {
                                *slot = Some(*bounds);
                            }
                        }
                    })
                    .child(row_element)
                    .into_any_element(),
            );
        }
        let column = div()
            .id(("folder-level", level))
            .role(gpui::Role::Menu)
            .occlude()
            .flex()
            .flex_col()
            .min_w(crate::theme::scaled_px(COLUMN_MIN_W))
            .max_w(crate::theme::scaled_px(COLUMN_MAX_W))
            .max_h(max_h)
            .overflow_y_scroll()
            .py(theme::s_4())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_menu())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .children(rows)
            // A wheel over the column moves its rows: the column after it and the preview follow
            // the row they hang beside, not the place it had before the scroll.
            .on_scroll(cx.listener(|this, _: &gpui::ScrollEvent, _, cx| {
                if let Some(menu) = this.folder_menu.as_ref() {
                    menu.group.refresh(cx);
                }
            }))
            // Its own fade, as the sidebar's menu has one.
            .with_animation(
                gpui::ElementId::Name(format!("folder-level-{level}").into()),
                crate::motion::menu_enter(),
                crate::motion::fade_in,
            );
        Some(column.into_any_element())
    }
}

pub(in crate::workspace) fn preview_body(path: &Path, content: &PreviewContent, info: bool) -> AnyElement {
    let pad = crate::theme::scaled_px(PREVIEW_PAD);
    let inner_w = crate::theme::scaled_px(PREVIEW_INNER_W);
    let (body, footer): (AnyElement, String) = match content {
        PreviewContent::Loading => (
            div()
                .py(pad)
                .max_w(inner_w)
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
                    .py(pad)
                    .max_w(inner_w)
                    .child(img(image.clone()).w(side(bounds.width)).h(side(bounds.height)))
                    .into_any_element(),
                info.then(|| format!("{} × {} · {}", size.0, size.1, human_size(*bytes)))
                    .unwrap_or_default(),
            )
        }
        PreviewContent::Text {
            lines,
            encoding,
            bytes,
        } => (
            div()
                .py(pad)
                .max_w(inner_w)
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
            info.then(|| format!("{} · {}", human_size(*bytes), encoding))
                .unwrap_or_default(),
        ),
        PreviewContent::Info { bytes } => (
            div()
                .py(pad)
                .max_w(inner_w)
                .child(path.display().to_string())
                .into_any_element(),
            info.then(|| human_size(*bytes)).unwrap_or_default(),
        ),
    };
    div()
        .id("folder-preview")
        .occlude()
        .flex()
        .flex_col()
        .max_w(crate::theme::scaled_px(PREVIEW_MAX_W))
        // The box's width counts both paddings, as the mod's `previewMaxWidth` does.
        .px(pad)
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
                    .flex()
                    .items_center()
                    .text_size(crate::theme::scaled_px(PREVIEW_TEXT_SIZE))
                    .text_color(theme::text_muted())
                    .child(footer),
            )
        })
        .into_any_element()
}

/// What a preview's read found, handed back from its thread.
pub(in crate::workspace) enum PreviewRead {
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
/// [`PREVIEW_MAX_H`] (Windows' thumbnail when the decoder can't read it), the first lines of a
/// text, or nothing but the size. Background thread.
pub(in crate::workspace) fn read_preview(path: &Path) -> PreviewRead {
    let bytes = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let ext = extension(path);
    if PREVIEW_IMAGE_TYPES.contains(&ext.as_str()) {
        if let Ok(picture) = image::open(path) {
            let size = (picture.width(), picture.height());
            let shown = picture.thumbnail(PREVIEW_INNER_W as u32, PREVIEW_MAX_H as u32);
            return PreviewRead::Image {
                rgba: shown.to_rgba8(),
                size,
                bytes,
            };
        }
        // A picture the build's decoder doesn't know (heic, avif...): Windows may have one.
        if let Some((rgba, width, height)) = shell_thumbnail(path)
            && let Some(rgba) = image::RgbaImage::from_raw(width, height, rgba)
        {
            return PreviewRead::Image {
                rgba,
                size: (width, height),
                bytes,
            };
        }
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
    // Anything else Windows draws a thumbnail of (a video's frame, a PDF's first page, a font):
    // the mod falls back to the shell's thumbnail where it has no picture of its own.
    if let Some((rgba, width, height)) = shell_thumbnail(path)
        && let Some(rgba) = image::RgbaImage::from_raw(width, height, rgba)
    {
        return PreviewRead::Image {
            rgba,
            size: (width, height),
            bytes,
        };
    }
    PreviewRead::Info { bytes }
}

/// `path`'s extension, lowercased.
fn extension(path: &Path) -> String {
    path.extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Windows' thumbnail of `path`, fitted within [`PREVIEW_INNER_W`], as straight RGBA with its
/// size. Made in the thumbnail host, as every shell thumbnail is (`thumb_host.rs`). No Windows,
/// no thumbnail: the other platforms' previews read their files themselves.
#[cfg(windows)]
fn shell_thumbnail(path: &Path) -> Option<(Vec<u8>, u32, u32)> {
    let max_side = PREVIEW_INNER_W as u32;
    let thumbnail = if extension(path) == "pdf" {
        crate::thumb_host::pdf_thumbnail(path, max_side)
    } else {
        crate::thumb_host::video_thumbnail(path, max_side)
    };
    thumbnail
        .ok()
        .flatten()
        .map(|thumb| (thumb.rgba, thumb.width, thumb.height))
}

#[cfg(not(windows))]
fn shell_thumbnail(_path: &Path) -> Option<(Vec<u8>, u32, u32)> {
    None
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
    /// Which hover this is: a later one throws away an earlier read's answer, even one from a
    /// menu before this (the numbers come from one counter for every menu).
    epoch: u64,
}

/// What a row's preview shows.
pub(in crate::workspace) enum PreviewContent {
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
pub(in crate::workspace) fn preview_content(read: PreviewRead) -> PreviewContent {
    match read {
        PreviewRead::Image { rgba, size, bytes } => PreviewContent::Image {
            image: crate::media::to_render_image(arke_core::thumbs::Thumbnail {
                width: rgba.width(),
                height: rgba.height(),
                rgba: rgba.into_raw(),
            }).expect("an RGBA image has a complete pixel buffer"),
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

#[test]
fn preview_pixels_use_bgra_and_keep_alpha() {
    let rgba = image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 7, 240, 128]).unwrap();
    let PreviewContent::Image { image, size, .. } = preview_content(PreviewRead::Image {
        rgba,
        size: (800, 400),
        bytes: 42,
    }) else { panic!("missing image") };
    assert_eq!(size, (800, 400));
    assert_eq!(image.as_bytes(0).unwrap(), &[0, 0, 255, 255, 240, 7, 0, 128]);
}

/// A column that is still being read: one gray row that says so, replaced when the read lands.
fn loading_level(path: PathBuf) -> FolderLevel {
    FolderLevel {
        path,
        items: vec![row(
            t!("history.loading").into_owned().into(),
            SidebarAction::HistoryEmpty(HistoryList::Files),
        )],
        popup: crate::popup::Single::new(),
        opened_row: None,
        rows: Rc::new(RefCell::new(vec![None])),
        screen_origin: Rc::new(Cell::new(None)),
        read: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_mode_follows_the_file_list_or_forces_it() {
        assert!(shows_hidden(0, true));
        assert!(!shows_hidden(0, false));
        assert!(!shows_hidden(1, true));
        assert!(shows_hidden(2, false));
    }

    #[test]
    fn clicks_open_where_the_settings_say() {
        assert_eq!(tab_target(0), TabTarget::Current);
        assert_eq!(tab_target(1), TabTarget::New);
        assert_eq!(tab_target(2), TabTarget::None);
        assert_eq!(tab_target(9), TabTarget::None);
    }

    #[test]
    fn preview_needs_the_master_switch_and_shift_as_the_setting_says() {
        // The master switch off: never, whatever Shift says.
        assert!(!previews_on(false, false, false));
        assert!(!previews_on(false, false, true));
        assert!(!previews_on(false, true, false));
        assert!(!previews_on(false, true, true));
        // Default: a rest shows it; Shift hides it.
        assert!(previews_on(true, false, false));
        assert!(!previews_on(true, false, true));
        // "Hold Shift": only while Shift is down.
        assert!(!previews_on(true, true, false));
        assert!(previews_on(true, true, true));
    }

    #[test]
    fn a_cut_keeps_only_rows_that_still_exist() {
        let items = [5, 3, 2];
        assert_eq!(kept_row(Some((0, 4)), &items, 2), Some((0, 4)));
        assert_eq!(kept_row(Some((0, 5)), &items, 2), None, "row gone");
        assert_eq!(kept_row(Some((2, 0)), &items, 2), None, "column gone");
        assert_eq!(kept_row(Some((1, 2)), &items, 1), None, "cut below it");
        assert_eq!(kept_row(None, &items, 2), None);
    }

    #[test]
    fn the_highlight_falls_back_to_the_row_that_opened_the_last_column() {
        let items = [5, 3, 2];
        let opened = [Some(4), Some(1), Some(0)];
        // Still there: untouched.
        assert_eq!(
            highlight_after_cut(Some((0, 2)), &items, &opened, 2),
            Some((0, 2))
        );
        // Cut with it: the row of the column before that opened the last kept one.
        assert_eq!(
            highlight_after_cut(Some((2, 1)), &items, &opened, 2),
            Some((1, 4))
        );
        // A row that went with a reload: same fallback.
        assert_eq!(
            highlight_after_cut(Some((0, 9)), &items, &opened, 2),
            Some((1, 4))
        );
        // Down to the first column: its first row.
        assert_eq!(
            highlight_after_cut(Some((2, 1)), &items, &opened, 1),
            Some((0, 0))
        );
    }

    #[test]
    fn type_ahead_finds_the_next_row_and_wraps() {
        let labels: [SharedString; 4] =
            ["Alpha".into(), "beta".into(), "Gamma".into(), "apple".into()];
        assert_eq!(next_by_letter(&labels, 0, 'a'), Some(3));
        assert_eq!(next_by_letter(&labels, 3, 'a'), Some(0));
        assert_eq!(next_by_letter(&labels, usize::MAX, 'a'), Some(0));
        assert_eq!(next_by_letter(&labels, 0, 'b'), Some(1));
        assert_eq!(next_by_letter(&labels, 0, 'z'), None);
        assert_eq!(next_by_letter(&[], 0, 'a'), None);
    }

    #[test]
    fn menu_and_preview_numbers_do_not_repeat() {
        let a = next_number(&NEXT_MENU);
        let b = next_number(&NEXT_MENU);
        let p = next_number(&NEXT_PREVIEW);
        let q = next_number(&NEXT_PREVIEW);
        assert_ne!(a, b);
        assert_ne!(p, q);
    }
}
