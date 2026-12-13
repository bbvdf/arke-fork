//! The sidebar's menus (a folder's, a favorite's, a tab's, the window's, the back and
//! forward history's): their rows, and the panel they are drawn in.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use arke_core::entry::Entry;
use arke_core::filetype::FileKind;
use gpui::{
    AnimationExt as _, AnyElement, App, ClickEvent, Context, KeyDownEvent, MouseDownEvent,
    MouseMoveEvent, Pixels, Point, SharedString, Window, div, img, prelude::*, px, svg,
};
use rust_i18n::t;

use super::tree::place_default_name;
use super::{HistoryList, SidebarAction, SidebarRow, row};
use crate::workspace::TooltipBelowExt as _;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{
    Cues, MenuConfirm, MenuDismiss, MenuDown, MenuEnd, MenuHome, MenuLeft, MenuRight, MenuUp,
    access_key_text, access_text, assign_access, kind_icon,
};
use crate::media::{MediaKey, MediaStore, MenuIcon};
use crate::settings::{FAVORITES_MAX, SettingsStore};
use crate::shell::{Access, PlaceKind};
use crate::theme::{self, UiFont as _};
use crate::workspace::{Tab, Workspace};

/// How many saved workspaces a tab's menu lists by name; the rest are in the Workspaces panel.
const MENU_WORKSPACES: usize = 8;

/// The types the history menu's files list keeps. The Shell "Recent" folder also records files
/// programs open on their own (project files such as .bbmodel), which nobody launched; the list
/// is the one the Explorer History Menu mod uses.
const HISTORY_FILE_TYPES: &[&str] = &[
    "exe", "txt", "md", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "png", "jpg", "jpeg",
    "gif", "bmp", "webp", "svg", "zip", "rar", "7z", "tar", "gz", "mp3", "wav", "flac", "mp4",
    "mkv", "avi", "mov", "json", "xml", "csv", "bat", "cmd", "ps1", "py", "js", "html", "css",
    "cpp", "h", "c", "java", "cs", "go", "rs", "ini", "toml", "yaml", "yml", "log",
];

/// Whether the history menu lists `path`: one of [`HISTORY_FILE_TYPES`].
fn history_file_type(path: &Path) -> bool {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .is_some_and(|e| HISTORY_FILE_TYPES.contains(&e.as_str()))
}

/// A shell namespace path (`::{CLSID}`, `shell:…`) names something Windows shows without a file
/// on disk: the history keeps it, though `Path::exists` would say no.
fn virtual_shell_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    text.starts_with("::") || text.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("shell:"))
}

/// The longest a history row's name gets; the middle is cut past it, as the Explorer History
/// Menu mod does (`kMenuItemTitleChars`).
const HISTORY_TITLE_CHARS: usize = 56;

/// The most files the history menu keeps after filtering: the setting's largest list is 100,
/// and the rest of the room is for the menu to pick from as the setting shrinks or grows.
const HISTORY_FILES_KEPT: usize = 200;

/// The most rows one folder's column lists, so a folder with tens of thousands stays quick.
/// The file list's contents menu passes it (and its own setting can change it).
pub(in crate::workspace) const MAX_FOLDER_ROWS: usize = 200;

/// How long one folder's listing may take before the column is drawn with what it has: a network
/// path can take seconds, and the menu must not wait on it.
pub(in crate::workspace) const FOLDER_ROWS_SECS: u64 = 5;

/// Numbers the history reads: an answer is put in only if no later read has started since
/// (`SidebarMenu.history_read`), so an old read can't fill a list the user has reopened.
static NEXT_HISTORY_READ: AtomicU64 = AtomicU64::new(1);

/// The rows of a folder opened in the file list's contents menu (`sidebar/folder_menu.rs`): its
/// folders first, then its files, each by name. Read on a thread of its own (a network path can
/// take its time). `show_hidden` keeps the items Windows hides (its Hidden attribute, not a
/// leading dot); `limit` caps the rows and `secs` the time spent reading. What the cap or the
/// time left out is said in a gray row at the end (`history.folder_truncated`), so a short list
/// doesn't pass for the whole folder.
pub(in crate::workspace) fn folder_rows(
    path: &Path,
    show_hidden: bool,
    limit: usize,
    secs: u64,
) -> Vec<SidebarRow> {
    let unnamed = |path: &Path| {
        truncate_middle(
            &path
                .file_name()
                .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned()),
            HISTORY_TITLE_CHARS,
        )
    };
    let Ok(read) = std::fs::read_dir(path) else {
        return vec![(
            t!("history.no_access").into_owned().into(),
            SidebarAction::HistoryEmpty(HistoryList::Files),
        )];
    };
    let started = Instant::now();
    let budget = Duration::from_secs(secs);
    // One past the cap tells that there are more; the extra row is not kept.
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();
    let mut truncated = false;
    for entry in read {
        if secs > 0 && started.elapsed() >= budget {
            truncated = true;
            break;
        }
        // The metadata a `DirEntry` carries (no extra syscall on Windows) tells the real
        // Hidden attribute; the dot-prefix rule applies only where the platform has it.
        let Ok(entry) = entry else { continue };
        let Some(hidden_rules) = Entry::from_dir_entry(&entry) else {
            continue;
        };
        if hidden_rules.concealed(show_hidden) {
            continue;
        }
        if dirs.len() + files.len() >= limit {
            truncated = true;
            break;
        }
        if hidden_rules.is_dir_like() {
            dirs.push(entry.path());
        } else {
            files.push(entry.path());
        }
    }
    // `natural_cmp` reads the names as written: fold them first, as the file list's own sort
    // keys are, or `IMG10` would sort before `img9` by its capital letters alone.
    let by_name = |a: &PathBuf, b: &PathBuf| {
        arke_core::sort::natural_cmp(
            &a.file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().to_lowercase()),
            &b.file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().to_lowercase()),
        )
    };
    dirs.sort_by(by_name);
    files.sort_by(by_name);
    let mut rows: Vec<SidebarRow> = dirs
        .into_iter()
        .take(limit)
        .map(|dir| (unnamed(&dir).into(), SidebarAction::FolderInMenu(dir)))
        .collect();
    let room = limit.saturating_sub(rows.len());
    rows.extend(
        files
            .into_iter()
            .take(room)
            .map(|file| (unnamed(&file).into(), SidebarAction::OpenFile(file))),
    );
    if truncated {
        rows.push((
            t!("history.folder_truncated").into_owned().into(),
            SidebarAction::HistoryEmpty(HistoryList::Files),
        ));
    }
    if rows.is_empty() {
        rows.push((
            t!("history.empty_folder").into_owned().into(),
            SidebarAction::HistoryEmpty(HistoryList::Files),
        ));
    }
    rows
}

/// `text` past `max` characters with its middle cut out, both ends kept: the end of a long name
/// tells more than its beginning.
pub(super) fn truncate_middle(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_owned();
    }
    let keep = max.saturating_sub(1);
    let head = keep / 2;
    let tail = keep - head;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// Where a folder's menu was opened, for [`Workspace::folder_menu`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum MenuFor {
    /// A row of the tree under This PC or Network, or a drive or network card on Home; `depth` 0
    /// is the place itself.
    Tree { depth: usize },
    /// A favorite in the sidebar: a tile, a row of a name too long for one, a pinned list row.
    Favorite,
    /// A favorite card on Home (Home shows the tiles only).
    HomeFavorite,
}

/// The icon on the left of a menu row, as the file list's menu has one on each of Arke's own
/// rows. `None`: the row keeps the icon's room empty.
pub(in crate::workspace) const fn menu_glyph(action: &SidebarAction) -> Option<Icon> {
    use SidebarAction as A;
    Some(match action {
        A::OpenInNewTab(_) | A::OpenRecycleInNewTab | A::SwitchToTab(_) => Icon::TabOpen,
        A::TogglePin(_) | A::SetRecyclePinned(_) | A::TogglePinTab(_) => Icon::Pin,
        A::MoveToList(_) => Icon::ViewList,
        A::MoveToTiles(_) => Icon::ViewGrid,
        A::RenamePlace(_) | A::RenameFavorite(_) | A::RenameTab(_) => Icon::Rename,
        A::OpenTerminal(_) => Icon::Terminal,
        A::OpenInExplorer(_) => Icon::Explorer,
        A::CopyPath(_) => Icon::CopyPath,
        A::Properties(..) => Icon::Info,
        A::OpenFile(_) => Icon::Open,
        A::RevealFile(_) | A::ShelfReveal(_) | A::HistoryJump { .. } | A::TimelineStep { .. } => {
            Icon::Folder
        }
        A::EjectDrive(_) => Icon::ArrowUp,
        A::FormatDrive(_) => Icon::Drive,
        A::DiskCleanup(_) | A::EmptyRecycleBin => Icon::Trash,
        A::DisconnectDrive(_) => Icon::Power,
        A::MapDrive => Icon::NetDrive,
        A::ToggleSearchNetwork(_) => Icon::Search,
        A::RequireSecure(_) => Icon::Globe,
        A::ForgetShare(_)
        | A::ForgetRemote(_)
        | A::RemoveRecent(_)
        | A::ShelfRemove(_)
        | A::ShelfClear
        | A::CloseTab(_)
        | A::CloseSide(_) => Icon::Close,
        A::DuplicateTab(_) => Icon::TabNew,
        A::NewTab => Icon::Plus,
        A::OpenWorkspaces | A::SaveWorkspace => Icon::Workspaces,
        A::OpenCommandPalette => Icon::Bolt,
        A::TabsToSide => Icon::TabsSide,
        A::ReopenClosedTab | A::RestoreAllRecycled => Icon::Restore,
        A::HistoryTab(_) => Icon::Folder,
        A::HistoryEmpty(_) => return None,
        A::FolderInMenu(_) => Icon::Folder,
        A::ClearTabHistory => Icon::Trash,
        A::ReopenClosedAt(_) | A::History(_) => Icon::History,
        A::Unsplit(_) => Icon::Split,
        A::ShelfToHere { is_move: false } => Icon::Copy,
        A::ShelfToHere { is_move: true } => Icon::Cut,
        A::WindowMinimize => Icon::WinMin,
        A::WindowMaximize => Icon::WinMax,
        A::WindowRestore => Icon::WinRestore,
        A::WindowClose => Icon::WinClose,
        A::OpenSettings => Icon::Settings,
        A::SetSidebarPeek(_) => Icon::Sidebar,
        A::ToggleFollow(true) => Icon::Check,
        A::Layout(action) => return action.glyph(),
        // The saved workspaces under "Save tabs as workspace…" are a list of names, set in under
        // its icon.
        A::ToggleFollow(false)
        | A::CloseOtherTabs(_)
        | A::CloseAllTabs
        | A::CloseTabsAfter(_)
        | A::CloseDuplicateTabs
        | A::OpenWorkspace { .. }
        | A::MoreWorkspaces => return None,
    })
}

/// The `access.*` name of the letter that picks a row, the same as the file list's menu has for
/// the same command (#795). `None` for the rows that take none: a history folder, a section.
fn access_name(label: &str, action: &SidebarAction) -> Option<&'static str> {
    use SidebarAction as A;
    Some(match action {
        A::OpenInNewTab(_) | A::OpenRecycleInNewTab => "open_tab",
        // "Add" and "Remove" are one row with two texts, and each has its own letter.
        A::TogglePin(_) if label != t!("sidebar.remove_favorite") => "fav_add",
        A::TogglePin(_) | A::SetRecyclePinned(false) => "fav_remove",
        A::EmptyRecycleBin => "empty_bin",
        A::RestoreAllRecycled => "restore_all",
        A::MoveToList(_) => "move_list",
        A::MoveToTiles(_) => "move_tiles",
        A::RenamePlace(_) | A::RenameFavorite(_) => "rename",
        A::DisconnectDrive(_) => "disconnect",
        A::EjectDrive(_) => "eject",
        A::FormatDrive(_) => "format",
        A::DiskCleanup(_) => "cleanup",
        A::ToggleSearchNetwork(_) => "search_net",
        A::ForgetShare(_) | A::ForgetRemote(_) => "forget",
        A::RequireSecure(_) => "secure",
        A::OpenTerminal(_) => "terminal",
        A::OpenInExplorer(_) => "open_explorer",
        A::CopyPath(_) => "copy_path",
        A::Properties(..) => "props",
        A::OpenFile(_) => "open",
        A::RevealFile(_) => "file_location",
        A::TogglePinTab(_) => "pin_tab",
        A::DuplicateTab(_) => "dup_tab",
        A::CloseTab(_) => "close_tab",
        A::CloseOtherTabs(_) => "close_others",
        A::CloseAllTabs => "close_all",
        A::CloseTabsAfter(_) => "close_right",
        A::CloseDuplicateTabs => "close_dups",
        A::RenameTab(_) => "rename_tab",
        A::ReopenClosedTab => "reopen_tab",
        A::Unsplit(_) => "unsplit",
        A::CloseSide(_) => "close_side",
        A::SaveWorkspace => "save_ws",
        A::WindowMinimize => "win_min",
        A::WindowMaximize => "win_max",
        A::WindowRestore => "win_restore",
        A::WindowClose => "win_close",
        A::OpenSettings => "settings",
        A::MapDrive
        | A::RemoveRecent(_)
        | A::SetSidebarPeek(_)
        | A::ToggleFollow(_)
        | A::ShelfToHere { .. }
        | A::ShelfClear
        | A::ShelfRemove(_)
        | A::ShelfReveal(_)
        | A::HistoryJump { .. }
        | A::TimelineStep { .. }
        | A::SwitchToTab(_)
        | A::NewTab
        | A::OpenWorkspaces
        | A::OpenWorkspace { .. }
        | A::MoreWorkspaces
        | A::OpenCommandPalette
        | A::TabsToSide
        | A::Layout(_)
        | A::History(_)
        | A::HistoryTab(_)
        | A::HistoryEmpty(_)
        | A::FolderInMenu(_)
        | A::ClearTabHistory
        | A::ReopenClosedAt(_)
        | A::SetRecyclePinned(true) => return None,
    })
}

/// The access keys of a menu's rows, one key to one row (`assign_access`).
pub(in crate::workspace) fn menu_access(items: &[SidebarRow]) -> Vec<Option<Access>> {
    let rows: Vec<(Option<&'static str>, &str)> = items
        .iter()
        .map(|(label, action)| (access_name(label, action), &**label))
        .collect();
    assign_access(&rows)
}

/// A line goes above row `ix`: it starts another group than the row above.
fn line_before(items: &[SidebarRow], ix: usize) -> bool {
    ix.checked_sub(1)
        .and_then(|above| items.get(above))
        .zip(items.get(ix))
        .is_some_and(|((_, a), (_, b))| menu_group(a) != menu_group(b))
}

/// Rows of one group stay together and a line parts the groups, as in the file list's menu: a
/// menu is built in this order, so the lines fall where the kind of action changes.
const fn menu_group(action: &SidebarAction) -> u8 {
    use SidebarAction as A;
    match action {
        A::OpenInNewTab(_)
        | A::OpenRecycleInNewTab
        | A::OpenFile(_)
        | A::RevealFile(_)
        | A::ShelfReveal(_) => 0,
        A::TogglePin(_)
        | A::SetRecyclePinned(_)
        | A::MoveToList(_)
        | A::MoveToTiles(_)
        | A::RenamePlace(_)
        | A::RenameFavorite(_) => 1,
        // The Recycle Bin row's own commands, a group of their own between opening and the
        // favorites' rows; a recent file's own row, after its properties (in another menu).
        A::EmptyRecycleBin | A::RestoreAllRecycled | A::RemoveRecent(_) => 13,
        A::DisconnectDrive(_)
        | A::EjectDrive(_)
        | A::FormatDrive(_)
        | A::DiskCleanup(_)
        | A::ToggleSearchNetwork(_)
        | A::ForgetShare(_)
        | A::ForgetRemote(_)
        | A::RequireSecure(_)
        | A::MapDrive => 2,
        A::OpenTerminal(_) | A::OpenInExplorer(_) | A::CopyPath(_) | A::Properties(..) => 3,
        A::TogglePinTab(_) | A::RenameTab(_) | A::DuplicateTab(_) => 4,
        A::CloseTab(_)
        | A::CloseOtherTabs(_)
        | A::CloseTabsAfter(_)
        | A::CloseDuplicateTabs
        | A::CloseAllTabs
        | A::ReopenClosedTab
        | A::ReopenClosedAt(_)
        | A::HistoryTab(_)
        | A::HistoryEmpty(_)
        | A::FolderInMenu(_) => 5,
        A::Unsplit(_) | A::CloseSide(_) => 6,
        A::WindowMinimize | A::WindowMaximize | A::WindowRestore | A::WindowClose => 7,
        A::OpenSettings => 8,
        A::ShelfToHere { .. } => 9,
        A::ShelfClear | A::ShelfRemove(_) => 10,
        A::HistoryJump { .. } | A::TimelineStep { .. } => 11,
        A::SetSidebarPeek(_) => 12,
        A::ToggleFollow(_) => 14,
        // The "All tabs" list: the tabs, then what the title row had no room for.
        A::SwitchToTab(_) => 16,
        A::NewTab | A::OpenWorkspaces => 17,
        // A tab's menu with the tabs in the title bar: what the strip's own row has buttons for.
        A::OpenCommandPalette | A::TabsToSide => 18,
        // Saving the tabs as a workspace, and the saved ones to open.
        A::SaveWorkspace | A::OpenWorkspace { .. } | A::MoreWorkspaces => 19,
        A::Layout(action) => 20 + action.group(),
        // The history button's menu: the two lists it offers.
        A::History(_) => 21,
        A::ClearTabHistory => 22,
    }
}

/// Whether `path` is the drive Windows runs from (`%SystemDrive%`).
fn is_system_drive(path: &Path) -> bool {
    std::env::var("SystemDrive").is_ok_and(|d| {
        path.to_string_lossy()
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(d.trim_end_matches('\\'))
    })
}

/// The menu of a recent file on Home. "Open file location" goes to it in Arke, as the same row
/// does for a shortcut in the file list (File Explorer's rows say "Windows File Explorer").
pub(in crate::workspace) fn file_menu(path: &Path) -> Vec<SidebarRow> {
    let path = path.to_path_buf();
    vec![
        row(t!("menu.open"), SidebarAction::OpenFile(path.clone())),
        row(
            t!("menu.open_file_location"),
            SidebarAction::RevealFile(path.clone()),
        ),
        row(t!("menu.copy_path"), SidebarAction::CopyPath(path.clone())),
        row(
            t!("menu.properties"),
            SidebarAction::Properties(path.clone(), false),
        ),
        row(t!("menu.remove_recent"), SidebarAction::RemoveRecent(path)),
    ]
}

pub(in crate::workspace) struct SidebarMenu {
    position: Point<Pixels>,
    pub(super) items: Vec<(SharedString, SidebarAction)>,
    /// The tabs when it opened: rows name tabs by index, so a tab opened or closed meanwhile
    /// would make them act on the wrong one; the menu closes instead.
    tabs: Vec<u64>,
    /// The window it is drawn in (`popup.rs`).
    popup: crate::popup::Single,
    group: crate::popup::Group,
    /// The keys while it is open: its element in the window takes the keyboard when it is first
    /// drawn, so the arrow keys, Enter and Esc work and a screen reader is in the menu (#795).
    focus: gpui::FocusHandle,
    /// Whether it has taken the keyboard yet.
    has_keys: bool,
    /// The row the arrow keys are on.
    highlighted: Option<usize>,
    /// While a list opened from a row ("Show hidden items ›") is shown in its place: the rows it
    /// came from and that row, which Left and its first row go back to.
    parent: Option<(Vec<SidebarRow>, usize)>,
    /// The letter that picks each row (#795), and whether the underlines are drawn.
    access: Vec<Option<Access>>,
    cues: Cues,
    /// The history list a row opened beside the menu, as a Windows submenu (the History button's):
    /// its own window, the menu's rows stay, and the row it hangs off stays highlighted.
    submenu: Option<HistorySubmenu>,
    /// Each row's place in the menu's own window as last drawn (logical pixels), for the list
    /// that hangs beside it. Measured as the row is painted, not counted from its number: the
    /// menu's padding and the shadow around its window put a counted row a few pixels off.
    row_bounds: Rc<RefCell<Vec<Option<gpui::Bounds<Pixels>>>>>,
    /// The number of the history read in flight (`refresh_history_files`): an older read's
    /// answer is dropped when it lands, so it can't fill a list a newer round has reopened.
    history_read: u64,
}

/// The history list a row of the History button's menu opened: one window beside that row, as
/// `MF_POPUP` does. The history is two levels — the button's menu and the list — and its rows
/// are leaves: a tab's folder opens, it doesn't browse further from the menu.
pub(in crate::workspace) struct HistorySubmenu {
    /// The row it hangs off. A cell, not a copy: pointing at the other list moves this window
    /// to that row (`Anchor::Beside` reads it afresh on each draw) instead of closing it.
    row: Rc<Cell<usize>>,
    /// Which list it shows (the two rows of the menu above it).
    list: HistoryList,
    items: Vec<SidebarRow>,
    access: Vec<Option<Access>>,
    /// The window it is drawn in (`popup.rs`). Its own window stays while the menu does.
    popup: crate::popup::Single,
    /// The row the arrow keys are on. `None` until a key is used.
    highlighted: Option<usize>,
    /// Numbers the tabs list's own read (its folders checked on a thread): an answer from a
    /// list that has been closed, reopened or switched away from is dropped.
    tabs_read: u64,
}

impl HistorySubmenu {
    /// Whether the tabs answer numbered `read` belongs to this list as it stands now.
    fn answers_tabs_read(&self, read: u64) -> bool {
        self.list == HistoryList::Tabs && self.tabs_read == read
    }
}

/// The tab folders that are still there: a real folder, or a shell place (`::{CLSID}`,
/// `shell:…`) which has no directory on disk. `max` applies last, so a gone entry doesn't use
/// up a place a later one would fill.
fn kept_tab_paths(candidates: impl IntoIterator<Item = PathBuf>, max: usize) -> Vec<PathBuf> {
    candidates
        .into_iter()
        .filter(|path| {
            virtual_shell_path(path)
                || std::fs::metadata(path).is_ok_and(|meta| meta.is_dir())
        })
        .take(max)
        .collect()
}

/// The letter that looks a row up by its label: the first letter no row before it took, as a
/// Windows menu gives its items. A history list is files, so every row's own name is its key;
/// a name with no ASCII letter in it takes none.
fn history_list_access(items: &[SidebarRow]) -> Vec<Option<Access>> {
    let mut taken: Vec<char> = Vec::new();
    items
        .iter()
        .map(|(label, _)| {
            for (at, c) in label.char_indices() {
                if !c.is_ascii_alphanumeric() {
                    continue;
                }
                let key = c.to_ascii_uppercase();
                if taken.contains(&key) {
                    continue;
                }
                taken.push(key);
                return Some(Access {
                    key: c,
                    at: Some(at),
                });
            }
            None
        })
        .collect()
}


/// The second, dimmer text of a menu row: the folder a history entry is in.
fn menu_detail(action: &SidebarAction) -> Option<SharedString> {
    match action {
        SidebarAction::HistoryJump { loc, .. } | SidebarAction::TimelineStep { loc, .. } => loc
            .as_folder()
            .and_then(arke_core::path::parent)
            .map(|p| p.display().to_string().into()),
        // How many tabs a saved workspace opens, as its row in the Workspaces panel says.
        SidebarAction::OpenWorkspace { tabs, .. } => {
            Some(tn!("workspaces.tabs", *tabs).into_owned().into())
        }
        _ => None,
    }
}

impl Workspace {
    /// The menu of a favorite in the sidebar, on a tile or in the list.
    pub(super) fn favorite_menu(&self, path: &Path, cx: &mut Context<Self>) -> Vec<SidebarRow> {
        self.folder_menu(path, MenuFor::Favorite, cx)
    }

    /// The menu of a folder, wherever it is: the tree, a favorite (tile, list row or card on
    /// Home), a drive or network card on Home. One builder, so the same folder has the same rows
    /// in the same order everywhere, and drives only add their own:
    /// open in a new tab | favorites (add or remove, move, rename) | drive or network place
    /// (disconnect, eject, format, cleanup, search, forget) | Terminal, File Explorer, copy path,
    /// properties.
    /// Built when the menu opens, not each time the row is drawn.
    #[expect(clippy::too_many_lines, reason = "the groups of rows, top to bottom")]
    pub(in crate::workspace) fn folder_menu(
        &self,
        path: &Path,
        at: MenuFor,
        cx: &mut Context<Self>,
    ) -> Vec<SidebarRow> {
        let place = path.to_path_buf();
        let store = SettingsStore::global(cx);
        let view = self.active_view().read(cx);
        let places = &view.places;
        let settings = &store.read(cx).settings;
        let favorite = matches!(at, MenuFor::Favorite | MenuFor::HomeFavorite);
        // The place itself (a drive, a network place, a favorite), not a folder in its tree.
        let top = !matches!(at, MenuFor::Tree { depth } if depth > 0);
        let mut items = vec![row(
            t!("sidebar.open_in_new_tab"),
            SidebarAction::OpenInNewTab(place.clone()),
        )];

        // Favorites. "Add" and "Remove" take the same row, so it stays put either way.
        items.push(row(
            if settings.is_pinned(path, places) {
                t!("sidebar.remove_favorite")
            } else {
                t!("sidebar.add_favorite")
            },
            SidebarAction::TogglePin(place.clone()),
        ));
        let on_tiles = settings.tiles(places).iter().any(|p| p == path);
        let in_list = settings.pinned.iter().any(|p| p == path);
        if on_tiles && favorite {
            items.push(row(
                // Home shows the tiles only: there is no list below them there.
                if at == MenuFor::HomeFavorite {
                    t!("home.move_to_sidebar_list")
                } else {
                    t!("sidebar.move_to_list")
                },
                SidebarAction::MoveToList(place.clone()),
            ));
        } else if in_list && top && settings.tiles(places).len() < FAVORITES_MAX {
            items.push(row(
                t!("sidebar.move_to_tiles"),
                SidebarAction::MoveToTiles(place.clone()),
            ));
        }
        if favorite {
            // The name the favorite shows (#259), not the place's.
            items.push(row(
                t!("menu.rename"),
                SidebarAction::RenameFavorite(place.clone()),
            ));
        } else if top && place_default_name(settings, places, path).is_some() {
            items.push(row(
                t!("menu.rename"),
                SidebarAction::RenamePlace(place.clone()),
            ));
        }

        // A drive's or network place's own rows.
        if top {
            let kind = places.iter().find(|p| p.path == path).map(|p| p.kind);
            let mapped = matches!(kind, Some(PlaceKind::Drive { remote: true, .. }));
            let drive = matches!(kind, Some(PlaceKind::Drive { remote: false, .. }));
            let net_place = settings.net_places.iter().any(|p| p == path);
            if mapped {
                items.push(row(
                    t!("sidebar.disconnect_drive"),
                    SidebarAction::DisconnectDrive(place.clone()),
                ));
            }
            if drive && view.services.shell.is_ejectable(path) {
                items.push(row(
                    t!("sidebar.eject"),
                    SidebarAction::EjectDrive(place.clone()),
                ));
            }
            // A disc can't be formatted or cleaned up here: File Explorer doesn't offer either.
            if drive && !view.services.shell.is_optical(path) {
                if !is_system_drive(path) {
                    items.push(row(
                        t!("menu.format_drive"),
                        SidebarAction::FormatDrive(place.clone()),
                    ));
                }
                items.push(row(
                    t!("menu.disk_cleanup"),
                    SidebarAction::DiskCleanup(place.clone()),
                ));
            }
            if mapped || net_place {
                items.push(row(
                    if crate::global_search::is_searched(settings, path) {
                        t!("sidebar.unsearch_network")
                    } else {
                        t!("sidebar.search_network")
                    },
                    SidebarAction::ToggleSearchNetwork(place.clone()),
                ));
            }
            if net_place {
                items.push(row(
                    t!("sidebar.forget_share"),
                    SidebarAction::ForgetShare(place.clone()),
                ));
            }
            if settings.remote_places.iter().any(|p| p.url == path) {
                // Only offered once plain http was allowed for it, so the choice stays visible
                // and can be taken back (#252).
                if crate::remote_shell::insecure_http_allowed(&self.services.remotes, path) {
                    items.push(row(
                        t!("sidebar.require_secure"),
                        SidebarAction::RequireSecure(place.clone()),
                    ));
                }
                items.push(row(
                    t!("sidebar.forget_share"),
                    SidebarAction::ForgetRemote(place.clone()),
                ));
            }
        }

        // What the file list's menu has for a folder. An SFTP or WebDAV location is no folder
        // Windows can open; a bare `\\server` only lists its shares (no Terminal or Properties).
        let remote = arke_core::remote::is_remote(path);
        let server = arke_core::net::bare_server(path).is_some();
        if !remote && !server {
            items.push(row(
                t!("menu.open_terminal"),
                SidebarAction::OpenTerminal(place.clone()),
            ));
        }
        if !remote {
            items.push(row(
                crate::explorer::open_in_file_manager_label(),
                SidebarAction::OpenInExplorer(place.clone()),
            ));
        }
        items.push(row(
            t!("menu.copy_path"),
            SidebarAction::CopyPath(place.clone()),
        ));
        if !remote && !server {
            items.push(row(
                t!("menu.properties"),
                SidebarAction::Properties(place, true),
            ));
        }
        items
    }

    /// The menu of a place's row in the tree (`depth` 0) or of a folder in its tree, and of a
    /// drive or network card on Home.
    pub(in crate::workspace) fn tree_menu(
        &self,
        path: &Path,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> Vec<SidebarRow> {
        self.folder_menu(path, MenuFor::Tree { depth }, cx)
    }

    // --- Context menu ---

    /// Row `ix` of the open menu, held to be chosen later (`run_menu_row_for_test`): a click
    /// that arrives after the menu closed under it, which a test can't time through the window.
    #[cfg(test)]
    pub(crate) fn menu_row_for_test(&self, ix: usize) -> Option<crate::workspace::nav::MenuRow> {
        let tabs = self.tab_ids();
        self.menu
            .as_ref()
            .filter(|m| m.tabs == tabs)?
            .items
            .get(ix)
            .map(|(_, a)| crate::workspace::nav::MenuRow(a.clone()))
    }

    pub(in crate::workspace) fn open_sidebar_menu(
        &mut self,
        position: Point<Pixels>,
        items: Vec<(SharedString, SidebarAction)>,
        cx: &mut Context<Self>,
    ) {
        // One menu at a time.
        self.folder_menu = None;
        let tabs = self.tab_ids();
        // As a Windows menu: the underlines come with the first key, unless it is set to show
        // them always or the menu was opened from the keyboard (`show_menu_cues`).
        let mut cues = Cues::default();
        if crate::platform::sys::keyboard_cues_always() {
            cues.pressed();
        }
        self.menu = Some(SidebarMenu {
            position,
            access: menu_access(&items),
            cues,
            row_bounds: Rc::new(RefCell::new(vec![None; items.len()])),
            history_read: 0,
            group: crate::popup::Group::default(),
            items,
            tabs,
            popup: crate::popup::Single::new(),
            focus: cx.focus_handle(),
            has_keys: false,
            highlighted: None,
            parent: None,
            submenu: None,
        });
        cx.stop_propagation();
        cx.notify();
    }

    /// "Show hidden items ›" (`action`): the open menu lists the area's hidden items in its place,
    /// under a first row that goes back; that row (or Left) brings the menu it came from back, on
    /// the row that opened the list. The keyboard stays in the menu, on the first item when it
    /// was used to get here.
    pub(in crate::workspace) fn open_menu_level(
        &mut self,
        action: &super::super::arrange::LayoutAction,
        cx: &mut Context<Self>,
    ) {
        use super::super::arrange::LayoutAction;
        let hidden = match action {
            LayoutAction::Hidden(area) => SettingsStore::try_global(cx)
                .map_or_else(Vec::new, |s| {
                    crate::layout::hidden_items(*area, &s.read(cx).settings)
                }),
            _ => Vec::new(),
        };
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let keyed = menu.highlighted.is_some();
        match action {
            LayoutAction::Hidden(_) => {
                let from = menu.highlighted.or_else(|| {
                    menu.items
                        .iter()
                        .position(|(_, a)| matches!(a, SidebarAction::Layout(l) if l.opens_list()))
                });
                let mut rows: Vec<SidebarRow> = vec![row(
                    t!("layout.show_hidden"),
                    SidebarAction::Layout(LayoutAction::Back),
                )];
                rows.extend(
                    hidden.into_iter().map(|item| {
                        row(item.name(), SidebarAction::Layout(LayoutAction::Show(item)))
                    }),
                );
                let parent = std::mem::replace(&mut menu.items, rows);
                menu.parent = Some((parent, from.unwrap_or(0)));
                // On the first item, or on the way back when nothing is hidden any more.
                let first = usize::from(menu.items.len() > 1);
                menu.highlighted = keyed.then_some(first);
            }
            LayoutAction::Back => {
                let Some((items, at)) = menu.parent.take() else {
                    return;
                };
                menu.items = items;
                menu.highlighted = keyed.then_some(at);
            }
            _ => return,
        }
        menu.access = menu_access(&menu.items);
        cx.notify();
    }

    /// The shell icon each history row shows, in order, as the file list draws its own: a
    /// history tab's folder, a recent file's. `None` for a row whose icon isn't loaded yet (it
    /// keeps its svg glyph) and for the rows that name no path. Asking for them marks the menu
    /// as drawing in `window` and queues the reads.
    pub(in crate::workspace) fn history_row_icons(
        &self,
        actions: &[SidebarAction],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<Option<MenuIcon>> {
        let Some(store) = MediaStore::existing(cx) else {
            return vec![None; actions.len()];
        };
        let px = crate::media::icon_source_px(f32::from(theme::icon()), window.scale_factor());
        let keys: Vec<Option<MediaKey>> = actions
            .iter()
            .map(|action| match action {
                // A Windows folder (Desktop, Downloads...) draws Arke's own icon, not the
                // shell's.
                SidebarAction::HistoryTab(path) | SidebarAction::FolderInMenu(path)
                    if store.read(cx).known_folder(path).is_none() =>
                {
                    Some(MediaKey::favorite_icon(path.clone(), px))
                }
                SidebarAction::OpenFile(path) => Some(MediaKey::history_icon(path.clone(), px)),
                _ => None,
            })
            .collect();
        let (window_id, view) = (window.window_handle().window_id(), cx.entity_id());
        let wanted: Vec<MediaKey> = keys.iter().flatten().cloned().collect();
        store.update(cx, |store, cx| {
            store.drawing(window_id, view, cx);
            store.want_side(view, wanted, cx);
        });
        let store = store.read(cx);
        keys.iter()
            .map(|key| {
                key.as_ref()
                    .and_then(|key| store.get(key))
                    .map(MenuIcon::new)
            })
            .collect()
    }

    /// Reads the Windows recent list in the background: the history menu's files, kept to the
    /// types a person opens ([`HISTORY_FILE_TYPES`]). The menu shows what the last read found.
    fn refresh_history_files(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        // This read's number: the menu keeps it, and an answer that lands after a newer read
        // started, or after the menu was reopened, is dropped instead of filling the list.
        let read = NEXT_HISTORY_READ.fetch_add(1, Ordering::Relaxed);
        menu.history_read = read;
        let shell = Arc::clone(&self.services.shell);
        // Taken before the read starts, on the caller's thread: the scan behind it is a snapshot
        // of now, and the background thread must not ask for another.
        let program_candidates = self.program_history_candidates();
        let (tx, rx) = flume::bounded::<Vec<PathBuf>>(1);
        crate::explorer::spawn_thread("history-recent", move || {
            // The Shell "Recent" folder is read whether or not File Explorer shows recent
            // files in Quick access (`ShowRecent`): the Explorer History Menu mod reads it too,
            // and the folder is kept up to date either way. The programs Explorer launched
            // (its UserAssist counters, RunMRU, and the platform's own scan) are merged in with
            // their real times as the mod merges them, and only then is the list kept to the
            // types a person opens: cutting to 60 first threw away most of what this machine
            // records.
            let mut candidates: Vec<(PathBuf, std::time::SystemTime)> = shell
                .recent_files(usize::MAX)
                .into_iter()
                .map(|recent| (recent.path, recent.used))
                .collect();
            candidates.extend(
                shell
                    .launched_files()
                    .into_iter()
                    .map(|recent| (recent.path, recent.used)),
            );
            // The programs the shell's history misses (started without Explorer), with the
            // times the platform read for them; the source that scans them once held "now"
            // for all of them, which put them above everything older.
            candidates.extend(program_candidates);
            candidates.sort_by_key(|(_, used)| std::cmp::Reverse(*used));
            let mut files: Vec<PathBuf> = Vec::with_capacity(HISTORY_FILES_KEPT);
            // The same file can be in the recent folder and in the counters; Windows spells
            // paths regardless of case, so the names compare folded.
            let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
            for (path, _) in candidates {
                // A shell's own place (`::{CLSID}`, `shell:…`) is kept as it is: it has no file
                // on disk and is no one of the types below. Anything else must still be a file
                // — a folder the history recorded is no row for this list. The checks stop once
                // the sorted list is full, so a history of thousands isn't stat-ed whole.
                let virtual_place = virtual_shell_path(&path);
                if !virtual_place && !history_file_type(&path) {
                    continue;
                }
                if !virtual_place && !std::fs::metadata(&path).is_ok_and(|meta| meta.is_file()) {
                    continue;
                }
                if !seen.insert(path.to_string_lossy().to_ascii_lowercase()) {
                    continue;
                }
                files.push(path);
                if files.len() >= HISTORY_FILES_KEPT {
                    break;
                }
            }
            let _ = tx.send(files);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(files) = rx.recv_async().await {
                let _ = this.update(cx, |this, cx| {
                    // A later read (or a reopened menu) has the floor: this one's answer would
                    // fill a list the user asked for again, or one they have already left.
                    if !this
                        .menu
                        .as_ref()
                        .is_some_and(|menu| menu.history_read == read)
                    {
                        return;
                    }
                    this.history_files = Some(files);
                    // A files list open beside the menu shows what was just read; the tabs
                    // list is its own, and is left as it is.
                    if this.menu.as_ref().is_some_and(|menu| {
                        menu.submenu
                            .as_ref()
                            .is_some_and(|sub| sub.list == HistoryList::Files)
                    }) {
                        let rows = this.history_rows(HistoryList::Files, cx);
                        let access = history_list_access(&rows);
                        if let Some(sub) = this.menu.as_mut().and_then(|m| m.submenu.as_mut()) {
                            sub.items = rows;
                            sub.access = access;
                            sub.highlighted = None;
                        }
                        this.refresh_history_submenu(cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The history button's menu (`title_bar.rs`): the closed tabs and the files opened most
    /// recently, each beside it in a window of its own as a Windows submenu, as `MF_POPUP` does.
    pub(in crate::workspace) fn open_recent_menu(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        // The rows' shell icons arrive from the media store: redraw the menu when they do.
        if self.menu_icon_watch.is_none()
            && let Some(store) = MediaStore::existing(cx)
        {
            // The icons land one by one: the menu's window and the list's own window draw
            // again as they come in.
            self.menu_icon_watch = Some(cx.observe(&store, |this, _, cx| {
                this.refresh_history_submenu(cx);
                cx.notify();
            }));
        }
        let items = vec![
            row(t!("history.tabs"), SidebarAction::History(HistoryList::Tabs)),
            row(t!("history.files"), SidebarAction::History(HistoryList::Files)),
            row(t!("history.clear_tabs"), SidebarAction::ClearTabHistory),
        ];
        self.open_sidebar_menu(position, items, cx);
        // The menu is open, with its number for this read: what lands later fills its files
        // list, and only while that menu is still the one open.
        self.refresh_history_files(cx);
    }

    /// The list row `ix` opens beside the menu, in a window of its own at the row's height, as a
    /// Windows submenu (`MF_POPUP`) does: the menu stays as it is, on that row, and moving the
    /// pointer into the submenu doesn't take either away. Another row replaces it or takes it
    /// away; Left and Esc go back.
    pub(in crate::workspace) fn open_history_submenu(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(list) = self
            .menu
            .as_ref()
            .and_then(|m| m.items.get(ix))
            .and_then(|(_, a)| match a {
                SidebarAction::History(HistoryList::Tabs) => Some(HistoryList::Tabs),
                SidebarAction::History(HistoryList::Files) => Some(HistoryList::Files),
                _ => None,
            })
        else {
            return;
        };
        let rows = self.history_rows(list, cx);
        let access = history_list_access(&rows);
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        // Already open on this row: what it lists stays (the pointer jittering on a row must not
        // rebuild it).
        if menu
            .submenu
            .as_ref()
            .is_some_and(|sub| sub.row.get() == ix)
        {
            return;
        }
        // One window moves from row to row: the list is drawn again in place, and its anchor
        // reads the new row's measured bounds and moves it, instead of a second window opening
        // over the first.
        if menu.submenu.is_some() {
            let sub = menu.submenu.as_mut().expect("just checked");
            sub.row.set(ix);
            sub.list = list;
            sub.items = rows;
            sub.access = access;
            sub.highlighted = None;
            sub.tabs_read = 0;
        } else {
            menu.submenu = Some(HistorySubmenu {
                row: Rc::new(Cell::new(ix)),
                list,
                items: rows,
                access,
                popup: crate::popup::Single::new(),
                highlighted: None,
                tabs_read: 0,
            });
        }
        // The row it hangs off stays lit while the list is open, as Windows holds it.
        menu.highlighted = Some(ix);
        // The tabs list shows the merged folders at once; the check that they are still there
        // runs beside it, so a slow Recent read or a hanging path doesn't hold the list up.
        if list == HistoryList::Tabs {
            let candidates = self.history_tab_paths(cx);
            self.refresh_history_tabs(candidates, cx);
        }
        self.refresh_history_submenu(cx);
        cx.notify();
    }

    /// Draws the history list's window again: its items changed, or the row it hangs off did
    /// (the anchor is read afresh and the window moved there on that draw).
    fn refresh_history_submenu(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self
            .menu
            .as_ref()
            .and_then(|menu| menu.submenu.as_ref())
            .and_then(|sub| sub.popup.window())
        else {
            return;
        };
        if window.update(cx, |_, window, _| window.refresh()).is_err() {
            // Its window went away by itself: a fresh slot opens one at the next draw.
            if let Some(sub) = self.menu.as_mut().and_then(|menu| menu.submenu.as_mut()) {
                sub.popup = crate::popup::Single::new();
            }
            cx.notify();
        }
    }

    /// Opens the submenu a row naming `list` hangs off (a click or key on it, which names the
    /// list rather than the row's place in the menu).
    pub(in crate::workspace) fn open_history_submenu_for(
        &mut self,
        list: HistoryList,
        cx: &mut Context<Self>,
    ) {
        let ix = self.menu.as_ref().and_then(|m| {
            m.items
                .iter()
                .position(|(_, a)| matches!(a, SidebarAction::History(l) if *l == list))
        });
        if let Some(ix) = ix {
            self.open_history_submenu(ix, cx);
        }
    }

    /// Takes the submenu away, as pressing Esc in it or moving onto a row that opens nothing
    /// does; the menu it hung off stays open, on its row.
    pub(in crate::workspace) fn close_history_submenu_level(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.as_mut()
            && menu.submenu.take().is_some()
        {
            menu.group.refresh(cx);
            cx.notify();
        }
    }

    /// [`crate::popup::Single::ensure`]'s way back to the submenu.
    fn submenu_popup(this: &mut Self) -> Option<&mut crate::popup::Single> {
        this.menu.as_mut()?.submenu.as_mut().map(|s| &mut s.popup)
    }

    /// The submenu's own window close hook. It doesn't clear the submenu: a window closing
    /// because the list moved to the other row must not take the list that replaced it down.
    /// A real dismissal is the menu's own — Esc, a press beside the list (handed to the window
    /// below, which closes the menu), or the owner window going away.
    fn close_history_submenu(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
    }

    /// The submenu's panel: the history list itself, drawn as the menu's rows are (an icon, the
    /// full path under the pointer) without group lines. The list is leaves: a tab's row opens
    /// its folder, it doesn't open another list.
    fn history_submenu_panel(
        &mut self,
        max_h: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let sub = menu.submenu.as_ref()?;
        let owner = sub.popup.owner();
        let actions: Vec<SidebarAction> = sub
            .items
            .iter()
            .map(|(_, action)| action.clone())
            .collect();
        let icons = self.history_row_icons(&actions, window, cx);
        let mut rows: Vec<AnyElement> = Vec::with_capacity(sub.items.len());
        for (ix, (label, action)) in sub.items.iter().enumerate() {
            let action = action.clone();
            let enabled = self.menu_row_enabled(&action);
            // The file's or folder's own icon, as the file list has one on each row.
            let shell_icon = icons.get(ix).cloned().flatten();
            // The full path under the pointer, as the mod's tooltip has it.
            let row_path = match &action {
                SidebarAction::HistoryTab(path) | SidebarAction::OpenFile(path) => {
                    Some(path.display().to_string())
                }
                _ => None,
            };
            let glyph = if shell_icon.is_some() {
                None
            } else {
                menu_glyph(&action)
            };
            let access = sub.access.get(ix).copied().flatten();
            let highlighted = sub.highlighted == Some(ix);
            rows.push(
                div()
                    .id(("history-submenu-item", ix))
                    .a11y_menu_item(label.clone(), enabled, false, highlighted)
                    .when_some(access, |d, access| {
                        gpui::StatefulInteractiveElement::aria_access_key(
                            d,
                            access_key_text(access),
                        )
                    })
                    .h(theme::h_ctl_sm() + theme::s_4())
                    .mx(theme::s_4())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .when(enabled, |d| {
                        d.cursor_pointer().hover(|s| s.bg(theme::wash()))
                    })
                    // The row the arrow keys are on, as the menu's own rows show it.
                    .when(highlighted, |d| d.bg(theme::wash()))
                    .when_some(row_path, |d, path| {
                        d.tooltip(crate::workspace::tooltip(path))
                    })
                    .when(!enabled, |d| d.text_color(theme::text_disabled()))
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
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(access_text(label.clone(), access, menu.cues)),
                    )
                    .on_click(crate::popup::listener_in(
                        owner,
                        cx,
                        move |this, e: &ClickEvent, window, cx| {
                            this.drop_stale_menu();
                            if this.menu.is_some() && enabled {
                                match &action {
                                    // Shift shows the file in its folder, as the mod's rows do.
                                    SidebarAction::OpenFile(path) if e.modifiers().shift => {
                                        this.run_sidebar_action(
                                            SidebarAction::RevealFile(path.clone()),
                                            window,
                                            cx,
                                        )
                                    }
                                    _ => this.run_sidebar_action(action.clone(), window, cx),
                                }
                            }
                            cx.notify();
                        },
                    ))
                    .into_any_element(),
            );
        }
        Some(
            div()
                .id("history-submenu")
                .role(gpui::Role::Menu)
                .occlude()
                .w(crate::theme::scaled_px(220.))
                .max_h(max_h)
                .overflow_y_scroll()
                .py(theme::s_4())
                .rounded(theme::r_12())
                .bg(theme::overlay())
                .shadow(theme::elev_menu())
                .ui_font()
                .text_size(theme::fs_14())
                .children(rows)
                .into_any_element(),
        )
    }

    /// The folders the tabs list shows: the tabs opened, newest first, and the tabs still open,
    /// the same folder once. Memory only — a folder recorded here may be gone, and checking is
    /// the background read's job (`refresh_history_tabs`), so a slow disk or a slow Recent read
    /// never holds the list up.
    fn history_tab_paths(&self, cx: &App) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut push = |path: PathBuf| {
            if !paths.iter().any(|seen| crate::explorer::same_folder(seen, &path)) {
                paths.push(path);
            }
        };
        for path in &self.recent_tabs {
            push(path.clone());
        }
        for tab in &self.tabs {
            if let Some(path) = tab.view().read(cx).display_path() {
                push(path.to_path_buf());
            }
        }
        paths
    }

    /// The rows of `paths`, at most `max` of them: the folder's name, cut in the middle.
    fn tab_rows(paths: &[PathBuf], max: usize) -> Vec<SidebarRow> {
        paths
            .iter()
            .take(max)
            .map(|path| {
                let label = truncate_middle(
                    &path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string()),
                    HISTORY_TITLE_CHARS,
                );
                row(label.into(), SidebarAction::HistoryTab(path.clone()))
            })
            .collect()
    }

    /// Checks the tabs list's folders on a thread — a real folder is kept, a shell place
    /// (`::{CLSID}`, `shell:…`) too, a folder gone since it was recorded is dropped — and puts
    /// what is left in, limited last, if the list is still the one that asked. A closed,
    /// reopened or switched list never shows an older answer.
    fn refresh_history_tabs(&mut self, candidates: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let Some(sub) = menu.submenu.as_mut() else {
            return;
        };
        if sub.list != HistoryList::Tabs {
            return;
        }
        let read = NEXT_HISTORY_READ.fetch_add(1, Ordering::Relaxed);
        sub.tabs_read = read;
        let (tx, rx) = flume::bounded::<Vec<PathBuf>>(1);
        crate::explorer::spawn_thread("history-tabs", move || {
            let _ = tx.send(kept_tab_paths(candidates, usize::MAX));
        });
        cx.spawn(async move |this, cx| {
            if let Ok(paths) = rx.recv_async().await {
                let _ = this.update(cx, |this, cx| {
                    if !this
                        .menu
                        .as_ref()
                        .and_then(|menu| menu.submenu.as_ref())
                        .is_some_and(|sub| sub.answers_tabs_read(read))
                    {
                        return;
                    }
                    let tabs_max = SettingsStore::try_global(cx)
                        .map_or(20, |store| store.read(cx).settings.history_tabs_max);
                    let mut rows = Self::tab_rows(&paths, tabs_max);
                    if rows.is_empty() {
                        rows.push(row(
                            t!("history.empty_tabs"),
                            SidebarAction::HistoryEmpty(HistoryList::Tabs),
                        ));
                    }
                    let access = history_list_access(&rows);
                    if let Some(sub) = this.menu.as_mut().and_then(|menu| menu.submenu.as_mut()) {
                        sub.items = rows;
                        sub.access = access;
                        sub.highlighted = None;
                    }
                    this.refresh_history_submenu(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The rows of a history list: the closed tabs or the recent files, newest first.
    fn history_rows(&self, list: HistoryList, cx: &mut Context<Self>) -> Vec<SidebarRow> {
        let (tabs_max, files_max) = {
            let store = SettingsStore::global(cx);
            let s = &store.read(cx).settings;
            (s.history_tabs_max, s.history_files_max)
        };
        // No row back: the history menu is used like the Explorer History Menu mod's, whose
        // lists have no "back" either; closing and reopening the button gets the other list.
        let mut rows: Vec<SidebarRow> = Vec::new();
        match list {
            // The tabs opened most recently, those still open too (the Explorer History Menu
            // mod records them the same way): the tads still open come after, so the list is
            // never empty on a fresh start.
            HistoryList::Tabs => {
                // Merged and deduped first: an entry that is gone must not use up a place a
                // later one would fill (the background check below keeps the same rule).
                let paths = self.history_tab_paths(cx);
                rows.extend(Self::tab_rows(&paths, tabs_max));
            }
            HistoryList::Files => {
                let recent = self.history_files.clone().unwrap_or_default();
                rows.extend(recent.into_iter().take(files_max).map(|path| {
                    let label = truncate_middle(
                        &path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string()),
                        HISTORY_TITLE_CHARS,
                    );
                    row(label.into(), SidebarAction::OpenFile(path))
                }));
            }
        }
        // Nothing to list: one gray row that says so, as the mod's menus have.
        if rows.is_empty() {
            let key = match list {
                HistoryList::Files => "history.empty_files",
                _ => "history.empty_tabs",
            };
            rows.push(row(
                t!(key).into_owned().into(),
                SidebarAction::HistoryEmpty(list),
            ));
        }
        rows
    }

    /// The title row's history button: it opens the menu under the pointer.
    pub(in crate::workspace) fn history_button(
        ws: gpui::WeakEntity<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        crate::components::IconButton::new(
            "open-history",
            Icon::History,
            t!("history.title").into_owned(),
        )
        .size(crate::components::IconButtonSize::Compact)
        .icon_color(theme::text_subtle())
        .into_div()
        .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let at = window.mouse_position();
            let _ = ws.update(cx, |this, cx| this.open_recent_menu(at, cx));
        })
        .tooltip_below(t!("history.title").into_owned())
    }

    /// The open menu was opened from the keyboard: its access keys are underlined from the start.
    pub(in crate::workspace) fn show_menu_cues(&mut self) {
        if let Some(menu) = self.menu.as_mut() {
            menu.cues.pressed();
        }
    }

    /// The open menu is a back or forward menu with `pane`'s folders.
    pub(in crate::workspace) fn menu_lists_history_of(&self, pane: gpui::EntityId) -> bool {
        self.menu.as_ref().is_some_and(|m| {
            m.items
                .iter()
                .any(|(_, a)| matches!(a, SidebarAction::HistoryJump { pane: p, .. } if *p == pane))
        })
    }

    /// The labels of the open menu (a tab's, a place's, the back or forward history).
    #[cfg(test)]
    pub(crate) fn menu_labels(&self) -> Option<Vec<String>> {
        let menu = self.menu.as_ref()?;
        Some(menu.items.iter().map(|(l, _)| l.to_string()).collect())
    }

    /// The second line of each row of the open menu ("" for none).
    #[cfg(test)]
    pub(crate) fn menu_details(&self) -> Option<Vec<String>> {
        let menu = self.menu.as_ref()?;
        Some(
            menu.items
                .iter()
                .map(|(_, a)| menu_detail(a).map_or_default(|d| d.to_string()))
                .collect(),
        )
    }

    /// Which rows of the open menu have a check.
    #[cfg(test)]
    pub(crate) fn menu_checks(&self) -> Option<Vec<bool>> {
        let menu = self.menu.as_ref()?;
        Some(
            menu.items
                .iter()
                .map(|(_, a)| matches!(a, SidebarAction::ToggleFollow(true)))
                .collect(),
        )
    }

    /// The window the open menu is drawn in.
    #[cfg(test)]
    pub(crate) fn menu_window(&self) -> Option<gpui::AnyWindowHandle> {
        self.menu.as_ref()?.popup.window()
    }

    fn tab_ids(&self) -> Vec<u64> {
        self.tabs.iter().map(|t| t.id).collect()
    }

    /// Closes the open menu if tabs were opened or closed since it opened (before paint, and
    /// before running a row).
    pub(in crate::workspace) fn drop_stale_menu(&mut self) {
        // Once a frame: the tabs are only listed while a menu is open.
        if self.menu.is_some() {
            let tabs = self.tab_ids();
            if self.menu.as_ref().is_some_and(|m| m.tabs != tabs) {
                self.menu = None;
            }
        }
    }

    /// The row of the open menu the arrow keys are on.
    #[cfg(test)]
    pub(crate) fn menu_highlighted(&self) -> Option<usize> {
        self.menu.as_ref()?.highlighted
    }

    /// The open menu takes the keyboard the first time it is drawn, wherever it was opened from
    /// (a click, Shift+F10 on Home), and gives it back once it closes: to where it was, unless
    /// what the menu ran put it somewhere else (#795). The window's popups never take the focus,
    /// so the keys and what a screen reader reads stay in this window (`popup.rs`).
    fn sync_menu_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.menu.as_mut() {
            Some(menu) if !menu.has_keys => {
                menu.has_keys = true;
                let mine = menu.focus.clone();
                match (self.menu_return.as_mut(), window.focused(cx)) {
                    // From another menu: still back to where the keyboard was before that one.
                    (Some((_, was)), now) if now.as_ref().is_none_or(|now| now == was) => {
                        *was = mine;
                    }
                    (_, Some(now)) => self.menu_return = Some((now, mine)),
                    (_, None) => {}
                }
                window.focus(&menu.focus, cx);
            }
            Some(_) => {}
            None => {
                if let Some((back, menu)) = self.menu_return.take()
                    && window.focused(cx).is_none_or(|now| now == menu)
                {
                    window.focus(&back, cx);
                }
            }
        }
    }

    /// Whether the open menu has the keyboard.
    pub(in crate::workspace) fn menu_has_keys(&self, window: &Window) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|m| m.has_keys && m.focus.is_focused(window))
    }

    /// Up and Down: the row before or after, round the ends, as in a Windows menu. With the
    /// history list open the keys are in it.
    fn sidebar_menu_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        if let Some(sub) = menu.submenu.as_mut() {
            let count = sub.items.len();
            if count == 0 {
                return;
            }
            sub.highlighted = Some(match (sub.highlighted, forward) {
                (None, true) => 0,
                (None, false) => count - 1,
                (Some(ix), true) => (ix + 1) % count,
                (Some(ix), false) => (ix + count - 1) % count,
            });
            cx.notify();
            return;
        }
        let count = menu.items.len();
        if count == 0 {
            return;
        }
        menu.highlighted = Some(match (menu.highlighted, forward) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(ix), true) => (ix + 1) % count,
            (Some(ix), false) => (ix + count - 1) % count,
        });
        cx.notify();
    }

    /// Home and End: the first or the last row, of the history list when it is open.
    fn sidebar_menu_edge(&mut self, last: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        if let Some(sub) = menu.submenu.as_mut() {
            let Some(end) = sub.items.len().checked_sub(1) else {
                return;
            };
            sub.highlighted = Some(if last { end } else { 0 });
            cx.notify();
            return;
        }
        let Some(end) = menu.items.len().checked_sub(1) else {
            return;
        };
        menu.highlighted = Some(if last { end } else { 0 });
        cx.notify();
    }

    /// Enter: runs the highlighted row, as its click does (nothing when it can't run now). The
    /// history list's rows are leaves: a tab's folder or a file opens, it doesn't browse deeper.
    fn sidebar_menu_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_stale_menu();
        let sub_hit = self.menu.as_ref().and_then(|menu| {
            let sub = menu.submenu.as_ref()?;
            let (_, action) = sub.items.get(sub.highlighted?)?;
            Some(action.clone())
        });
        if let Some(action) = sub_hit {
            if self.menu_row_enabled(&action) {
                self.run_sidebar_action(action, window, cx);
            }
            cx.notify();
            return;
        }
        let Some((_, action)) = self
            .menu
            .as_ref()
            .and_then(|m| m.highlighted.and_then(|ix| m.items.get(ix)))
        else {
            return;
        };
        let action = action.clone();
        if self.menu_row_enabled(&action) {
            self.run_sidebar_action(action, window, cx);
        }
        cx.notify();
    }

    /// A letter or digit: runs the row with that access key (#795), as Windows does. Any key
    /// shows the underlines. Ctrl and Alt make it a shortcut of something else.
    fn sidebar_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || mods.function {
            return;
        }
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        menu.cues.pressed();
        cx.notify();
        let mut chars = event
            .keystroke
            .key_char
            .as_deref()
            .unwrap_or_default()
            .chars();
        let (Some(typed), None) = (chars.next(), chars.next()) else {
            return;
        };
        if !typed.is_alphanumeric() {
            return;
        }
        cx.stop_propagation();
        // In the submenu a letter puts the arrow keys on the row with it: the files are a list
        // of names, so the first letter of each is its key. Enter (or a click) runs the row.
        let sub_hit = self.menu.as_ref().and_then(|menu| {
            let sub = menu.submenu.as_ref()?;
            sub.access.iter().enumerate().find_map(|(ix, access)| {
                let (_, action) = sub.items.get(ix)?;
                (access.is_some_and(|a| a.matches(typed)) && self.menu_row_enabled(action))
                    .then_some(ix)
            })
        });
        if let Some(row) = sub_hit {
            if let Some(sub) = self.menu.as_mut().and_then(|m| m.submenu.as_mut()) {
                sub.highlighted = Some(row);
            }
            cx.notify();
            return;
        }
        // A miss in the list must never run a command in its parent (e.g. Clear).
        if self.menu.as_ref().is_some_and(|menu| menu.submenu.is_some()) {
            return;
        }
        // One row has a key (`assign_access`); a row that can't run now doesn't answer to it.
        let hit = self.menu.as_ref().and_then(|menu| {
            menu.access.iter().enumerate().find_map(|(ix, access)| {
                let (_, action) = menu.items.get(ix)?;
                (access.is_some_and(|a| a.matches(typed)) && self.menu_row_enabled(action))
                    .then_some(ix)
            })
        });
        if let Some(ix) = hit {
            if let Some(menu) = self.menu.as_mut() {
                menu.highlighted = Some(ix);
            }
            self.sidebar_menu_confirm(window, cx);
        }
    }

    /// The open menu's rows as a screen reader is told them, under the element that has the keys,
    /// the highlighted one read as focused: a screen reader follows the active window only, and
    /// the menu's own window never is (#322, #795). Only while one is attached.
    fn told_menu_rows(&self, cx: &App) -> Vec<AnyElement> {
        let Some(menu) = self.menu.as_ref().filter(|_| crate::a11y::active()) else {
            return Vec::new();
        };
        let (items, access, highlighted) = match &menu.submenu {
            Some(sub) => (&sub.items, &sub.access, sub.highlighted),
            None => (&menu.items, &menu.access, menu.highlighted),
        };
        items
            .iter()
            .enumerate()
            .map(|(ix, (label, action))| {
                let checked = matches!(action, SidebarAction::ToggleFollow(true));
                div()
                    .id(("sidebar-menu-a11y", ix))
                    .a11y_menu_item(
                        label.clone(),
                        self.menu_row_enabled(action),
                        checked,
                        highlighted == Some(ix),
                    )
                    .when_some(
                        self.menu_shortcut(action, cx),
                        gpui::StatefulInteractiveElement::aria_keyshortcuts,
                    )
                    .when_some(access.get(ix).copied().flatten(), |d, access| {
                        gpui::StatefulInteractiveElement::aria_access_key(
                            d,
                            access_key_text(access),
                        )
                    })
                    .into_any_element()
            })
            .collect()
    }

    /// While the tab, sidebar or history menu is open, what stays in the window: its keys, the
    /// rows as a screen reader is told them, and closing it on a press anywhere in the window. The
    /// menu is drawn in a window of its own (`popup.rs`).
    pub(in crate::workspace) fn render_sidebar_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.sync_menu_keys(window, cx);
        let told = self.told_menu_rows(cx);
        {
            let menu = self.menu.as_mut()?;
            let at = crate::popup::to_screen(window, menu.position);
            menu.popup.ensure_in(
                &menu.group,
                || crate::popup::Anchor::At(at.0, at.1),
                |this: &mut Self| this.menu.as_mut().map(|m| &mut m.popup),
                Self::sidebar_menu_panel,
                |this, _, cx| {
                    this.menu = None;
                    cx.notify();
                },
                window,
                cx,
            );
        }
        // The history list a row opened hangs beside that row, at the place it was really drawn
        // (the menu's shadow and padding are part of it): its own window stays while the menu
        // stays, as a Windows submenu does, and moves to the other row when the list switches.
        let beside = self.menu.as_ref().and_then(|menu| {
            let sub = menu.submenu.as_ref()?;
            let parent = Rc::downgrade(menu.popup.state()?);
            Some((parent, Rc::clone(&menu.row_bounds), Rc::clone(&sub.row)))
        });
        if let Some((parent, row_bounds, row)) = beside
            && let Some(menu) = self.menu.as_mut()
            && let Some(sub) = menu.submenu.as_mut()
        {
            sub.popup.ensure_in(
                &menu.group,
                || crate::popup::Anchor::Beside {
                    parent,
                    row: Rc::new(move || row_bounds.borrow().get(row.get()).copied().flatten()),
                    pad: theme::s_4(),
                },
                Self::submenu_popup,
                Self::history_submenu_panel,
                Self::close_history_submenu,
                window,
                cx,
            );
        }
        let menu = self.menu.as_mut()?;
        let focus = menu.focus.clone();
        Some(
            div()
                .id("sidebar-menu-keys")
                .role(gpui::Role::Menu)
                .when(crate::a11y::active(), |d| {
                    d.aria_label(t!("a11y.context_menu").into_owned())
                })
                .children(told)
                .absolute()
                .size_0()
                // The same keys as the file list's menu (`explorer/menu.rs`).
                .key_context("ContextMenu")
                .track_focus(&focus)
                .on_action(cx.listener(|this, _: &MenuUp, _, cx| {
                    this.sidebar_menu_step(false, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuDown, _, cx| {
                    this.sidebar_menu_step(true, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuHome, _, cx| {
                    this.sidebar_menu_edge(false, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuEnd, _, cx| {
                    this.sidebar_menu_edge(true, cx);
                }))
                // Right opens the list a row opens (a history list beside it, "Show hidden
                // items ›" in place); Left goes back from either; otherwise they do nothing
                // (and don't reach what is behind). The history list's rows are leaves: Right
                // in it does nothing.
                .on_action(cx.listener(|this, _: &MenuLeft, _, cx| {
                    if this.menu.as_ref().is_some_and(|m| m.submenu.is_some()) {
                        this.close_history_submenu_level(cx);
                    } else if this.menu.as_ref().is_some_and(|m| m.parent.is_some()) {
                        this.open_menu_level(&super::super::arrange::LayoutAction::Back, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &MenuRight, _, cx| {
                    // A history row opens its list beside the menu.
                    let list = this.menu.as_ref().and_then(|m| {
                        let ix = m.highlighted?;
                        match &m.items.get(ix)?.1 {
                            SidebarAction::History(HistoryList::Tabs) => Some(HistoryList::Tabs),
                            SidebarAction::History(HistoryList::Files) => Some(HistoryList::Files),
                            _ => None,
                        }
                    });
                    if let Some(list) = list {
                        this.open_history_submenu_for(list, cx);
                        return;
                    }
                    let opens = this.menu.as_ref().and_then(|m| {
                        let (_, action) = m.items.get(m.highlighted?)?;
                        match action {
                            SidebarAction::Layout(layout) if layout.opens_list() => {
                                Some(layout.clone())
                            }
                            _ => None,
                        }
                    });
                    if let Some(layout) = opens {
                        this.open_menu_level(&layout, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &MenuConfirm, window, cx| {
                    this.sidebar_menu_confirm(window, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuDismiss, _, cx| {
                    // Esc closes the submenu first, then the menu, as in a Windows menu.
                    if this.menu.as_ref().is_some_and(|m| m.submenu.is_some()) {
                        this.close_history_submenu_level(cx);
                    } else {
                        this.menu = None;
                        cx.notify();
                    }
                }))
                .on_key_down(cx.listener(Self::sidebar_menu_key))
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.menu = None;
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// The key or click shown on the right of a menu row, as the file list's menu shows its
    /// keys: Ctrl+click for "Open in new tab" (nothing else tells it), and the tab and window
    /// keys as they are set in Settings.
    fn menu_shortcut(&self, action: &SidebarAction, cx: &App) -> Option<SharedString> {
        use SidebarAction as A;
        let store = SettingsStore::try_global(cx);
        let key = |id: &str| {
            let overrides = store
                .as_ref()
                .map_or_else(Default::default, |s| s.read(cx).settings.shortcuts.clone());
            crate::commands::find(id)
                .and_then(|c| crate::commands::shown_key(c, &overrides, cx))
                .map(SharedString::from)
        };
        match action {
            A::OpenInNewTab(_) | A::OpenRecycleInNewTab => {
                Some(t!("menu.ctrl_click").into_owned().into())
            }
            // The key works on the active tab: the whole tab unless it is split, else its active
            // side.
            A::CloseTab(ix)
                if *ix == self.active && !self.tabs.get(*ix).is_some_and(Tab::is_split) =>
            {
                key("close_tab")
            }
            A::CloseSide(ix) if *ix == self.active => key("close_tab"),
            A::ReopenClosedTab => key("reopen_closed_tab"),
            A::OpenSettings => key("open_settings"),
            A::OpenCommandPalette => key("command_palette"),
            A::NewTab => key("go_to_folder"),
            A::WindowClose => Some("Alt+F4".into()),
            A::Layout(action) => action.shortcut(),
            _ => None,
        }
    }

    /// Whether a menu row can run now; one that can't is shown gray (Reopen closed tab with none
    /// closed).
    pub(in crate::workspace) fn menu_row_enabled(&self, action: &SidebarAction) -> bool {
        match action {
            SidebarAction::HistoryEmpty(_) => false,
            SidebarAction::ReopenClosedTab => !self.closed.is_empty(),
            _ => true,
        }
    }

    /// The tab, sidebar or history menu's panel, drawn in its own window. It looks like the file
    /// list's menu: an icon on each row, the key on the right, lines between groups of rows.
    #[expect(
        clippy::too_many_lines,
        reason = "one row builder, shared by every sidebar menu"
    )]
    fn sidebar_menu_panel(
        &mut self,
        max_h: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let owner = menu.popup.owner();
        let actions: Vec<SidebarAction> = menu
            .items
            .iter()
            .map(|(_, action)| action.clone())
            .collect();
        let icons = self.history_row_icons(&actions, window, cx);
        let mut rows: Vec<AnyElement> = Vec::with_capacity(menu.items.len() * 2);
        for (ix, (label, action)) in menu.items.iter().enumerate() {
            if line_before(&menu.items, ix) {
                rows.push(
                    div()
                        // A screen reader tells the groups apart by the line, as the eye does.
                        .id(("sidebar-menu-line", ix))
                        .role(gpui::Role::Splitter)
                        .h(px(1.))
                        .my(theme::s_4())
                        .mx(theme::s_8())
                        .bg(theme::line())
                        .into_any_element(),
                );
            }
            let action = action.clone();
            let hover_action = action.clone();
            let folder = matches!(
                action,
                SidebarAction::HistoryJump { .. } | SidebarAction::TimelineStep { .. }
            );
            // A history row opens its list beside the menu, as "Show hidden items ›" opens its
            // list in place. Both use a trailing chevron.
            let opens_list = matches!(
                action,
                SidebarAction::History(HistoryList::Tabs | HistoryList::Files)
            ) || matches!(&action, SidebarAction::Layout(layout) if layout.opens_list());
            // Where a history folder is, so two folders of the same name tell apart.
            let detail = menu_detail(&action);
            // The full path under the pointer, as the Explorer History Menu mod's tooltip has it.
            let row_path = match &action {
                SidebarAction::HistoryTab(path) | SidebarAction::OpenFile(path) => {
                    Some(path.display().to_string())
                }
                _ => None,
            };
            let shortcut = self.menu_shortcut(&action, cx);
            let enabled = self.menu_row_enabled(&action);
            // "Expand to open folder" in the menu of the sidebar's empty space has its check.
            let checked = matches!(action, SidebarAction::ToggleFollow(true));
            // A history row shows the file's or folder's own icon, as the file list does.
            let shell_icon = icons.get(ix).cloned().flatten();
            // A history folder is drawn as a folder; the other rows get their command's icon.
            let glyph = if folder || shell_icon.is_some() {
                None
            } else {
                menu_glyph(&action)
            };
            let mark = div()
                .size(theme::icon())
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .children(shell_icon.map(|icon| img(icon.shown()).size(theme::icon())))
                .when(folder, |d| {
                    d.child(kind_icon(FileKind::Folder, theme::icon()))
                })
                .children(glyph.map(|glyph| {
                    svg()
                        .path(glyph.path())
                        .size(theme::icon())
                        .text_color(if enabled {
                            theme::text_muted()
                        } else {
                            theme::text_disabled()
                        })
                }));
            let highlighted = menu.highlighted == Some(ix);
            // The row the submenu hangs off stays lit while it is open, even with the pointer
            // in the submenu's own window.
            let hung = menu
                .submenu
                .as_ref()
                .is_some_and(|sub| sub.row.get() == ix);
            let access = menu.access.get(ix).copied().flatten();
            rows.push(
                // The row's own place, for the history list beside it: measured as it is drawn
                // (the menu's shadow and padding included), not counted from its number.
                div()
                    .flex()
                    .flex_col()
                    .on_children_prepainted({
                        let bounds = Rc::clone(&menu.row_bounds);
                        move |painted, _, _| {
                            if let Some(place) = painted.first() {
                                let mut all = bounds.borrow_mut();
                                if all.len() <= ix {
                                    all.resize(ix + 1, None);
                                }
                                all[ix] = Some(*place);
                            }
                        }
                    })
                    .child(
                        div()
                            .id(("sidebar-menu-item", ix))
                    .a11y_menu_item(label.clone(), enabled, checked, highlighted)
                    .when_some(
                        shortcut.clone(),
                        gpui::StatefulInteractiveElement::aria_keyshortcuts,
                    )
                    .when_some(access, |d, access| {
                        gpui::StatefulInteractiveElement::aria_access_key(
                            d,
                            access_key_text(access),
                        )
                    })
                    .h(theme::h_ctl_sm() + theme::s_4())
                    .mx(theme::s_4())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .when(enabled, |d| {
                        d.cursor_pointer().hover(|s| s.bg(theme::wash()))
                    })
                    // The row the arrow keys are on, as the file list's menu shows it; the row a
                    // submenu hangs off stays lit while it is open.
                    .when(highlighted || hung, |d| d.bg(theme::wash()))
                    .when_some(row_path, |d, path| {
                        d.tooltip(crate::workspace::tooltip(path))
                    })
                    .when(!enabled, |d| d.text_color(theme::text_disabled()))
                    .child(mark)
                    .child(
                        div()
                            .when(folder, gpui::Styled::flex_none)
                            .when(!folder, |d| d.flex_1().min_w_0().truncate())
                            .child(access_text(label.clone(), access, menu.cues)),
                    )
                    .when_some(detail, |d, detail| {
                        d.child(
                            div()
                                .min_w_0()
                                .max_w(crate::theme::scaled_px(320.))
                                .truncate()
                                .text_size(theme::fs_12())
                                .text_color(theme::text_muted())
                                .child(detail),
                        )
                    })
                    .when_some(shortcut, |d, s| {
                        d.child(
                            div()
                                .flex_none()
                                .pl(theme::s_16())
                                .text_size(theme::fs_12())
                                .text_color(theme::text_subtle())
                                .child(s),
                        )
                    })
                    // "Show hidden items ›" and a history list: the row opens one.
                    .when(opens_list, |d| {
                        d.child(
                            svg()
                                .path(Icon::ChevronRight.path())
                                .flex_none()
                                .size(theme::icon_sm())
                                .text_color(theme::text_subtle()),
                        )
                    })
                    // A history row opens its list once the pointer is on it, as a Windows
                    // submenu; another row takes that one away. Leaving a row (into the list
                    // beside it, or back here) does nothing, so neither window flashes.
                    .on_mouse_move(crate::popup::listener_in(
                        owner,
                        cx,
                        move |this, _: &MouseMoveEvent, _, cx| {
                            match &hover_action {
                                SidebarAction::History(
                                    HistoryList::Tabs | HistoryList::Files,
                                ) => this.open_history_submenu(ix, cx),
                                _ => {
                                    if this
                                        .menu
                                        .as_ref()
                                        .is_some_and(|m| m.submenu.is_some())
                                    {
                                        this.close_history_submenu_level(cx);
                                    }
                                }
                            }
                        },
                    ))
                    .on_click(crate::popup::listener_in(
                        owner,
                        cx,
                        move |this, _: &ClickEvent, window, cx| {
                            this.drop_stale_menu();
                            if this.menu.is_some() && enabled {
                                this.run_sidebar_action(action.clone(), window, cx);
                            }
                            cx.notify();
                        },
                    ))
                            .into_any_element(),
                    )
                    .into_any_element(),
            );
        }
        Some(
            div()
                .id("sidebar-menu")
                .role(gpui::Role::Menu)
                .occlude()
                // As wide as the file list's menu at least.
                .min_w(crate::theme::scaled_px(240.))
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
                .on_scroll(cx.listener(|this, _: &gpui::ScrollEvent, _, cx| {
                    if let Some(menu) = &this.menu && menu.submenu.is_some() {
                        menu.group.refresh(cx);
                    }
                }))
                // Like the list's context menu: fades in, again for each new menu.
                .with_animation(
                    gpui::ElementId::Name(format!("sidebar-menu-{:?}", menu.position).into()),
                    crate::motion::menu_enter(),
                    crate::motion::fade_in,
                )
                .into_any_element(),
        )
    }

    /// Right click on the draggable title bar area: Arke's window menu instead of the Windows system menu.
    pub(crate) fn open_window_menu(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let items = Self::window_menu_rows(window);
        self.open_sidebar_menu(position, items, cx);
    }

    /// Right click on the tab strip's own row after its tabs: the window menu, then "Edit
    /// layout…", which can't be hidden away from here.
    pub(crate) fn open_strip_menu(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let mut items = Self::window_menu_rows(window);
        items.push(super::super::arrange::edit_row());
        self.open_sidebar_menu(position, items, cx);
    }

    /// The rows of the window menu.
    fn window_menu_rows(window: &Window) -> Vec<(SharedString, SidebarAction)> {
        let size = if window.is_maximized() {
            (t!("window.restore"), SidebarAction::WindowRestore)
        } else {
            (t!("window.maximize"), SidebarAction::WindowMaximize)
        };
        vec![
            // As in a browser's menu on the tab bar's empty space (#668).
            (
                t!("sidebar.reopen_closed_tab").to_string().into(),
                SidebarAction::ReopenClosedTab,
            ),
            (
                t!("window.minimize").to_string().into(),
                SidebarAction::WindowMinimize,
            ),
            (size.0.to_string().into(), size.1),
            (
                t!("window.close").to_string().into(),
                SidebarAction::WindowClose,
            ),
            (
                t!("settings.menu").to_string().into(),
                SidebarAction::OpenSettings,
            ),
        ]
    }

    // --- Tabs ---

    /// The Tabs heading's menu in the sidebar: saving the tabs as a workspace and the saved ones
    /// to open, then where the heading goes and the sidebar's own rows.
    pub(super) fn tabs_heading_menu(cx: &App) -> Vec<SidebarRow> {
        let mut items = Self::workspace_menu_rows(cx);
        items.extend(super::sections::item_menu(crate::layout::Item::Tabs, cx));
        items
    }

    /// "Save tabs as workspace…", then the saved workspaces by name, each opened with one click
    /// (#829): the first [`MENU_WORKSPACES`] of them, and "More workspaces…" for the rest.
    fn workspace_menu_rows(cx: &App) -> Vec<SidebarRow> {
        let mut items = vec![row(
            t!("workspaces.save_tabs"),
            SidebarAction::SaveWorkspace,
        )];
        let Some(store) = crate::saved_workspaces::WorkspaceStore::try_global(cx) else {
            return items;
        };
        let list = store.read(cx).workspaces().list();
        items.extend(list.iter().take(MENU_WORKSPACES).map(|saved| {
            (
                SharedString::from(saved.name.clone()),
                SidebarAction::OpenWorkspace {
                    name: saved.name.clone(),
                    tabs: saved.tabs.len(),
                },
            )
        }));
        if list.len() > MENU_WORKSPACES {
            items.push(row(t!("workspaces.more"), SidebarAction::MoreWorkspaces));
        }
        items
    }

    #[expect(
        clippy::too_many_lines,
        reason = "a tab's menu rows in order, each with when it shows"
    )]
    pub(super) fn tab_menu(&self, ix: usize, cx: &App) -> Vec<(SharedString, SidebarAction)> {
        let pinned = self.tabs.get(ix).is_some_and(|t| t.pinned);
        let split = self.tabs.get(ix).is_some_and(Tab::is_split);
        // The tab's folder can go in the sidebar's favorites (the same as a folder's own menu:
        // the tiles, then the list below once they are full).
        let folder = self
            .tabs
            .get(ix)
            .map(Tab::view)
            .filter(|view| self.page_title(view.entity_id()).is_none())
            .and_then(|view| view.read(cx).display_path().map(Path::to_path_buf))
            .map(|path| {
                let places = &self.active_view().read(cx).places;
                let favorite = SettingsStore::try_global(cx)
                    .is_some_and(|s| s.read(cx).settings.is_pinned(&path, places));
                (
                    if favorite {
                        t!("sidebar.remove_favorite")
                    } else {
                        t!("sidebar.add_favorite")
                    }
                    .to_string()
                    .into(),
                    SidebarAction::TogglePin(path),
                )
            });
        let mut items = vec![(
            if pinned {
                t!("sidebar.unpin_tab")
            } else {
                t!("sidebar.pin_tab")
            }
            .to_string()
            .into(),
            SidebarAction::TogglePinTab(ix),
        )];
        // Only a pinned tab with one folder can be named; the name goes with the pin.
        let nameable = pinned
            && !split
            && self
                .tabs
                .get(ix)
                .is_some_and(|t| self.page_title(t.view().entity_id()).is_none());
        if nameable {
            items.push(row(t!("menu.rename"), SidebarAction::RenameTab(ix)));
        }
        items.push((
            t!("sidebar.duplicate_tab").to_string().into(),
            SidebarAction::DuplicateTab(ix),
        ));
        items.extend(folder);
        // Its key (Ctrl+W) is on the right of the row (`menu_shortcut`).
        items.push(row(t!("sidebar.close_tab"), SidebarAction::CloseTab(ix)));
        // Pinned tabs are spared by both, so offer them only when they would close something.
        let others = self
            .tabs
            .iter()
            .enumerate()
            .any(|(i, t)| i != ix && !t.pinned);
        if others {
            items.push((
                t!("sidebar.close_other_tabs").to_string().into(),
                SidebarAction::CloseOtherTabs(ix),
            ));
        }
        if self.tabs.iter().skip(ix + 1).any(|t| !t.pinned) {
            // The vertical list has them below the tab, the strip to its right.
            let label = if Self::horizontal_tabs(cx) {
                t!("sidebar.close_tabs_right")
            } else {
                t!("sidebar.close_tabs_below")
            };
            items.push((label.to_string().into(), SidebarAction::CloseTabsAfter(ix)));
        }
        if !self.duplicate_tabs(cx).is_empty() {
            items.push((
                t!("sidebar.close_duplicate_tabs").to_string().into(),
                SidebarAction::CloseDuplicateTabs,
            ));
        }
        if self.tabs.iter().any(|t| !t.pinned) && self.tabs.len() > 1 {
            items.push((
                t!("sidebar.close_all_tabs").to_string().into(),
                SidebarAction::CloseAllTabs,
            ));
        }
        // Always there, gray with nothing to reopen, so the command is found before it is needed
        // (#668).
        items.push((
            t!("sidebar.reopen_closed_tab").to_string().into(),
            SidebarAction::ReopenClosedTab,
        ));
        if split {
            items.push((
                t!("sidebar.unsplit").to_string().into(),
                SidebarAction::Unsplit(ix),
            ));
            items.push((
                t!("sidebar.close_side").to_string().into(),
                SidebarAction::CloseSide(ix),
            ));
        }
        // Saving the tabs as a workspace, then the saved ones, each opened in one step.
        items.extend(Self::workspace_menu_rows(cx));
        // Tabs in the title bar: what the strip's own row has buttons for (U-2-2).
        if crate::explorer::tabs_in_title_bar(cx) {
            items.push((
                t!("cmd.command_palette").to_string().into(),
                SidebarAction::OpenCommandPalette,
            ));
            items.push((
                t!("sidebar.tabs_to_side").to_string().into(),
                SidebarAction::TabsToSide,
            ));
        }
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder's own order: the names are folded before `natural_cmp`, so `img9` comes before
    /// `IMG10` by the number, not by the capital letters.
    #[test]
    fn folder_rows_sort_naturally_after_folding_the_names() {
        let dir = temp_dir("natural");
        for name in ["IMG10.txt", "img9.txt", "img1.txt"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let rows = folder_rows(&dir, false, 10, 5);
        let names: Vec<String> = rows.iter().map(|(label, _)| label.to_string()).collect();
        assert_eq!(names, vec!["img1.txt", "img9.txt", "IMG10.txt"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Exactly `limit` rows fit without a cut-short line; one more item and the line is there.
    #[test]
    fn folder_rows_says_when_it_cuts_the_list_short() {
        let dir = temp_dir("limit");
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let exact = folder_rows(&dir, false, 4, 5);
        assert_eq!(exact.len(), 4);
        assert!(!exact
            .iter()
            .any(|(_, action)| matches!(action, SidebarAction::HistoryEmpty(_))));
        let cut = folder_rows(&dir, false, 3, 5);
        assert_eq!(cut.len(), 4);
        assert!(matches!(
            &cut.last().unwrap().1,
            SidebarAction::HistoryEmpty(_)
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The letters a history list answers to: one row each, taken from its name, and none for a
    /// name with no ASCII letter in it.
    #[test]
    fn history_rows_take_a_letter_each_from_their_names() {
        let rows: Vec<SidebarRow> = ["apple.txt", "avocado.txt", "图片"]
            .into_iter()
            .map(|name| {
                (
                    SharedString::from(name),
                    SidebarAction::OpenFile(PathBuf::from(name)),
                )
            })
            .collect();
        let access = history_list_access(&rows);
        assert!(access[0].is_some_and(|access| access.matches('a')));
        assert!(access[1].is_some_and(|access| access.matches('v')));
        assert_eq!(access[2], None);
    }

    /// Shell places are kept although no file is there; a real path is not one.
    #[test]
    fn shell_places_are_not_dropped_for_a_missing_file() {
        assert!(virtual_shell_path(Path::new(
            "::{26EE0668-A00A-44D7-9371-BEB064C98683}"
        )));
        assert!(virtual_shell_path(Path::new("shell:RecycleBinFolder")));
        assert!(!virtual_shell_path(Path::new(r"C:\Windows\notepad.exe")));
    }

    /// A tab folder that is gone doesn't use up the limit: the next one that is there shows.
    #[test]
    fn tab_history_drops_a_missing_folder_and_keeps_the_next_one() {
        let dir = temp_dir("tabs");
        let gone = dir.join("gone");
        let kept = kept_tab_paths(vec![gone, dir.clone()], 1);
        assert_eq!(kept, vec![dir.clone()]);
        assert!(kept_tab_paths(vec![dir.clone()], 10).contains(&dir));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A shell place has no folder on disk and is still kept in the tabs list.
    #[test]
    fn tab_history_keeps_a_shell_place() {
        let kept = kept_tab_paths(
            vec![PathBuf::from("::{26EE0668-A00A-44D7-9371-BEB064C98683}")],
            10,
        );
        assert_eq!(kept.len(), 1);
    }

    /// An answer belongs to the list that asked for it: not another list, and not a list
    /// reopened after it was cleared.
    #[test]
    fn a_tabs_answer_is_taken_only_by_the_list_that_asked() {
        let tabs = HistorySubmenu {
            row: Rc::new(Cell::new(0)),
            list: HistoryList::Tabs,
            items: Vec::new(),
            access: Vec::new(),
            popup: crate::popup::Single::new(),
            highlighted: None,
            tabs_read: 7,
        };
        assert!(tabs.answers_tabs_read(7));
        assert!(!tabs.answers_tabs_read(6), "an earlier list's answer");
        let files = HistorySubmenu {
            row: Rc::new(Cell::new(1)),
            list: HistoryList::Files,
            items: Vec::new(),
            access: Vec::new(),
            popup: crate::popup::Single::new(),
            highlighted: None,
            tabs_read: 7,
        };
        assert!(!files.answers_tabs_read(7), "the other list's answer");
        let reopened = HistorySubmenu {
            row: Rc::new(Cell::new(0)),
            list: HistoryList::Tabs,
            items: Vec::new(),
            access: Vec::new(),
            popup: crate::popup::Single::new(),
            highlighted: None,
            tabs_read: 8,
        };
        assert!(!reopened.answers_tabs_read(7), "a reopened list's answer");
    }

    fn temp_dir(what: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let at = std::env::temp_dir().join(format!("arke-menu-{what}-{unique}"));
        std::fs::create_dir_all(&at).unwrap();
        at
    }
}
