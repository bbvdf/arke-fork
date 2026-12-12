//! The sidebar's menus (a folder's, a favorite's, a tab's, the window's, the back and
//! forward history's): their rows, and the panel they are drawn in.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::filetype::FileKind;
use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, KeyDownEvent, MouseDownEvent, Pixels,
    Point, SharedString, Window, div, img, prelude::*, px, svg,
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

/// The longest a history row's name gets; the middle is cut past it, as the Explorer History
/// Menu mod does (`kMenuItemTitleChars`).
const HISTORY_TITLE_CHARS: usize = 56;

/// The most columns the history submenu opens: more would run past the screen.
const MAX_MENU_LEVELS: usize = 4;

/// The most rows one folder's column lists, so a folder with tens of thousands stays quick.
const MAX_FOLDER_ROWS: usize = 200;

/// How long the pointer rests on a row before its preview shows: the Folder Hover Menu mod's
/// `previewDelayMs`.
const HISTORY_PREVIEW_DELAY: std::time::Duration = std::time::Duration::from_millis(180);
/// The preview's box and furniture, in points at 96 DPI, as the mod has them (`previewMaxWidth`,
/// `previewMaxHeight`, `kPreviewPaddingDpi`, `kPreviewFooterHeightDpi`, `kPreviewTextLineHeightDpi`).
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

/// The rows of a folder opened in the history menu's columns: its folders first, then its files,
/// each by name. Read on a thread of its own (a network path can take its time).
fn folder_rows(path: &Path) -> Vec<SidebarRow> {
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
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in read.filter_map(Result::ok) {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            dirs.push(entry.path());
        } else {
            files.push(entry.path());
        }
    }
    let by_name = |a: &PathBuf, b: &PathBuf| {
        a.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .cmp(&b.file_name().map(|n| n.to_string_lossy().to_lowercase()))
    };
    dirs.sort_by(by_name);
    files.sort_by(by_name);
    let mut rows: Vec<SidebarRow> = dirs
        .into_iter()
        .take(MAX_FOLDER_ROWS)
        .map(|dir| (unnamed(&dir).into(), SidebarAction::FolderInMenu(dir)))
        .collect();
    let room = MAX_FOLDER_ROWS.saturating_sub(rows.len());
    rows.extend(
        files
            .into_iter()
            .take(room)
            .map(|file| (unnamed(&file).into(), SidebarAction::OpenFile(file))),
    );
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
fn truncate_middle(text: &str, max: usize) -> String {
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
const fn menu_glyph(action: &SidebarAction) -> Option<Icon> {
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
fn menu_access(items: &[SidebarRow]) -> Vec<Option<Access>> {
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
    /// The keys while it is open: its element in the window takes the keyboard when it is first
    /// drawn, so the arrow keys, Enter and Esc work and a screen reader is in the menu (#795).
    focus: gpui::FocusHandle,
    /// Whether it has taken the keyboard yet.
    has_keys: bool,
    /// The row the arrow keys are on.
    highlighted: Option<usize>,
    /// Which list of the history menu is shown (`None`: its first level, or a menu that isn't
    /// one): the files list fills in when the background read lands, and only if it is shown.
    level: Option<HistoryList>,
    /// While a list opened from a row ("Show hidden items ›") is shown in its place: the rows it
    /// came from and that row, which Left and its first row go back to.
    parent: Option<(Vec<SidebarRow>, usize)>,
    /// The letter that picks each row (#795), and whether the underlines are drawn.
    access: Vec<Option<Access>>,
    cues: Cues,
    /// The list a row opens beside the menu (the History button's), as a Windows submenu: its
    /// panel sits to the right while the rows stay.
    submenu: Option<HistorySubmenu>,
    /// What the row under the pointer shows of its file, after the pointer rests on it.
    preview: Option<HistoryPreview>,
}

/// A submenu of [`SidebarMenu`]: its own panel, beside the row it hangs off.
pub(in crate::workspace) struct HistorySubmenu {
    /// The row it hangs off: hovering another row closes or replaces it.
    row: usize,
    /// One window holds every column (a level and the folders opened from it), side by side:
    /// the history list first, then each folder a row of the column before opens.
    popup: crate::popup::Single,
    levels: Vec<MenuLevel>,
}

/// One column of [`HistorySubmenu`]: the history list, or a folder's contents.
struct MenuLevel {
    kind: LevelKind,
    items: Vec<SidebarRow>,
    access: Vec<Option<Access>>,
    /// Its folder is still being read (a network path can take a moment): a gray row says so.
    loading: bool,
}

/// What a column lists.
enum LevelKind {
    History(HistoryList),
    /// A folder opened from a row of the column before it.
    Folder(PathBuf),
}

/// The preview a history row shows while the pointer rests on it: the file's picture, its first
/// lines, or what it is. The sizes are the Folder Hover Menu mod's (`previewMaxWidth`,
/// `previewMaxHeight` at 96 DPI, its padding and footer).
struct HistoryPreview {
    /// The column and row it hangs off: hovering another row takes it away.
    level: usize,
    row: usize,
    path: PathBuf,
    popup: crate::popup::Single,
    content: PreviewContent,
    /// The pointer has rested long enough (`HISTORY_PREVIEW_DELAY`): drawn from now on.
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
        // The lists the history button opens in place of its menu.
        SidebarAction::History(HistoryList::Tabs | HistoryList::Files) => Some("›".into()),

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
            items,
            tabs,
            popup: crate::popup::Single::new(),
            focus: cx.focus_handle(),
            has_keys: false,
            highlighted: None,
            level: None,
            parent: None,
            submenu: None,
            preview: None,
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
    fn history_row_icons(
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
        let shell = Arc::clone(&self.services.shell);
        let (tx, rx) = flume::bounded::<Vec<PathBuf>>(1);
        crate::explorer::spawn_thread("history-recent", move || {
            // The Shell "Recent" folder is read whether or not File Explorer shows recent
            // files in Quick access (`ShowRecent`): the Explorer History Menu mod reads it too,
            // and the folder is kept up to date either way. The programs Explorer launched
            // (its UserAssist counters) and what was typed into Win+R (RunMRU) are merged in as
            // the mod merges them, then the list is kept to the types a person opens.
            let mut candidates: Vec<(PathBuf, std::time::SystemTime)> = shell
                .recent_files(60)
                .into_iter()
                .map(|recent| (recent.path, recent.used))
                .collect();
            candidates.extend(
                shell
                    .launched_files()
                    .into_iter()
                    .map(|recent| (recent.path, recent.used)),
            );
            // The programs running with a window right now: the shell's history misses those
            // started without it (a launcher, a command line), as the mod's process scan notes.
            let now = std::time::SystemTime::now();
            candidates.extend(
                arke_platform::windows::visible_processes()
                    .into_iter()
                    .map(|path| (path, now)),
            );
            candidates.sort_by_key(|(_, used)| std::cmp::Reverse(*used));
            let mut files: Vec<PathBuf> = Vec::with_capacity(candidates.len());
            for (path, _) in candidates {
                if !history_file_type(&path) {
                    continue;
                }
                // The same file can be in the recent folder and in the counters.
                if files.iter().any(|seen| {
                    seen.to_string_lossy()
                        .eq_ignore_ascii_case(&path.to_string_lossy())
                }) {
                    continue;
                }
                files.push(path);
            }
            let _ = tx.send(files);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(files) = rx.recv_async().await {
                let _ = this.update(cx, |this, cx| {
                    this.history_files = Some(files);
                    // The list is open already (the read starts when the menu opens): put what
                    // was just read in it, keeping the menu and its way back as they are.
                    let rows = this.history_rows(HistoryList::Files, cx);
                    if let Some(menu) = this.menu.as_mut()
                        && let Some(sub) = menu.submenu.as_mut()
                        && let Some(level) = sub.levels.first_mut()
                        && matches!(level.kind, LevelKind::History(HistoryList::Files))
                    {
                        level.items = rows;
                        level.access = menu_access(&level.items);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The history button's menu (`title_bar.rs`): the closed tabs and the files opened most
    /// recently, each one level down in place of this menu, as "Show hidden items ›" is.
    pub(in crate::workspace) fn open_recent_menu(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        // The rows' shell icons arrive from the media store: redraw the menu when they do.
        if self.menu_icon_watch.is_none()
            && let Some(store) = MediaStore::existing(cx)
        {
            self.menu_icon_watch = Some(cx.observe(&store, |_, _, cx| cx.notify()));
        }
        self.refresh_history_files(cx);
        let items = vec![
            row(t!("history.tabs"), SidebarAction::History(HistoryList::Tabs)),
            row(t!("history.files"), SidebarAction::History(HistoryList::Files)),
            row(t!("history.clear_tabs"), SidebarAction::ClearTabHistory),
        ];
        self.open_sidebar_menu(position, items, cx);
    }

    /// A history list, in place of the menu it was picked from: a row back on top, then what the
    /// list holds, newest first. `Back` brings the menu it came from back, on its row.
    pub(in crate::workspace) fn open_history_level(
        &mut self,
        list: HistoryList,
        cx: &mut Context<Self>,
    ) {
        let rows = self.history_rows(list, cx);
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let keyed = menu.highlighted.is_some();
        match list {
            HistoryList::Back => {
                let Some((items, at)) = menu.parent.take() else {
                    return;
                };
                menu.items = items;
                menu.level = None;
                menu.highlighted = keyed.then_some(at);
            }
            HistoryList::Tabs | HistoryList::Files => {
                let from = menu.highlighted.or_else(|| {
                    menu.items
                        .iter()
                        .position(|(_, a)| matches!(a, SidebarAction::History(l) if *l == list))
                });
                let parent = std::mem::replace(&mut menu.items, rows);
                menu.parent = Some((parent, from.unwrap_or(0)));
                menu.level = Some(list);
                let first = usize::from(menu.items.len() > 1);
                menu.highlighted = keyed.then_some(first);
            }
        }
        menu.access = menu_access(&menu.items);
        cx.notify();
    }

    /// A row of the history menu: its list opens beside it, as a Windows submenu does. Another
    /// row closes it, as in a Windows menu.
    pub(in crate::workspace) fn open_history_submenu(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = self
            .menu
            .as_ref()
            .and_then(|m| m.items.get(ix))
            .and_then(|(_, a)| match a {
                SidebarAction::History(HistoryList::Tabs) => Some(HistoryList::Tabs),
                SidebarAction::History(HistoryList::Files) => Some(HistoryList::Files),
                _ => None,
            });
        let Some(list) = list else {
            if let Some(menu) = self.menu.as_mut()
                && menu.submenu.take().is_some()
            {
                cx.notify();
            }
            return;
        };
        if self
            .menu
            .as_ref()
            .and_then(|m| m.submenu.as_ref())
            .is_some_and(|s| s.row == ix && s.levels.len() == 1)
        {
            return;
        }
        let rows = self.history_rows(list, cx);
        let access = menu_access(&rows);
        if let Some(menu) = self.menu.as_mut() {
            menu.submenu = Some(HistorySubmenu {
                row: ix,
                popup: crate::popup::Single::new(),
                levels: vec![MenuLevel {
                    kind: LevelKind::History(list),
                    items: rows,
                    access,
                    loading: false,
                }],
            });
        }
        cx.notify();
    }

    /// Opens `path` in a column after `level`, as hovering its row does: the columns past it go,
    /// and the folder is read in the background (a gray row says so meanwhile).
    pub(in crate::workspace) fn expand_menu_folder(
        &mut self,
        level: usize,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        // A preview belongs to the row it was asked for: opening or closing columns takes it away.
        menu.preview = None;
        let Some(sub) = menu.submenu.as_mut() else {
            return;
        };
        if sub.levels.len() > level + 1
            && matches!(&sub.levels[level + 1].kind, LevelKind::Folder(open) if open == &path)
        {
            // Already open, with whatever follows it.
            sub.levels.truncate(level + 2);
            cx.notify();
            return;
        }
        // At most four columns: more would run past the screen.
        if level + 1 >= MAX_MENU_LEVELS {
            return;
        }
        sub.levels.truncate(level + 1);
        sub.levels.push(MenuLevel {
            kind: LevelKind::Folder(path.clone()),
            items: vec![row(t!("history.loading").into_owned().into(), SidebarAction::HistoryEmpty(HistoryList::Files))],
            access: vec![None],
            loading: true,
        });
        cx.notify();
        let (tx, rx) = flume::bounded::<Vec<SidebarRow>>(1);
        let read = path.clone();
        crate::explorer::spawn_thread("history-folder", move || {
            let _ = tx.send(folder_rows(&read));
        });
        cx.spawn(async move |this, cx| {
            if let Ok(rows) = rx.recv_async().await {
                let _ = this.update(cx, |this, cx| {
                    let access = menu_access(&rows);
                    if let Some(level) = this
                        .menu
                        .as_mut()
                        .and_then(|m| m.submenu.as_mut())
                        .and_then(|s| s.levels.get_mut(level + 1))
                        && matches!(&level.kind, LevelKind::Folder(open) if open == &path)
                    {
                        level.items = rows;
                        level.access = access;
                        level.loading = false;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Drops the columns past `len` (pointing at a row that opens nothing closes what is beside
    /// it), keeping the one it is in.
    pub(in crate::workspace) fn trim_menu_levels(&mut self, len: usize, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.as_mut() {
            menu.preview = None;
            if let Some(sub) = menu.submenu.as_mut()
                && sub.levels.len() > len
            {
                sub.levels.truncate(len);
            }
            cx.notify();
        }
    }

    /// Shows what `path` is while the pointer rests on row `row` of column `level`.
    fn preview_history_row(
        &mut self,
        level: usize,
        row: usize,
        path: &Path,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        if menu
            .preview
            .as_ref()
            .is_some_and(|preview| preview.level == level && preview.row == row)
        {
            return;
        }
        let epoch = menu.preview.as_ref().map_or(1, |preview| preview.epoch + 1);
        menu.preview = Some(HistoryPreview {
            level,
            row,
            path: path.to_path_buf(),
            popup: crate::popup::Single::new(),
            content: PreviewContent::Loading,
            ready: false,
            epoch,
        });
        cx.notify();
        let path = path.to_path_buf();
        let (tx, rx) = flume::bounded::<PreviewRead>(1);
        crate::explorer::spawn_thread("history-preview", move || {
            let _ = tx.send(read_preview(&path));
        });
        cx.spawn(async move |this, cx| {
            // The pointer resting this long is what shows it, as the mod's delay does.
            cx.background_executor()
                .timer(HISTORY_PREVIEW_DELAY)
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(preview) = this.menu.as_mut().and_then(|menu| menu.preview.as_mut())
                    && preview.epoch == epoch
                {
                    preview.ready = true;
                    cx.notify();
                }
            });
            if let Ok(read) = rx.recv_async().await {
                let content = preview_content(read);
                let _ = this.update(cx, |this, cx| {
                    if let Some(preview) = this.menu.as_mut().and_then(|menu| menu.preview.as_mut())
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

    /// Takes the preview away: the pointer left its row, or a later hover replaced it.
    fn close_history_preview(&mut self, level: usize, row: usize, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.as_mut()
            && menu
                .preview
                .as_ref()
                .is_some_and(|preview| preview.level == level && preview.row == row)
        {
            menu.preview = None;
            cx.notify();
        }
    }

    /// [`crate::popup::Single::ensure`]'s way back to the preview.
    fn preview_popup(this: &mut Self) -> Option<&mut crate::popup::Single> {
        this.menu.as_mut()?.preview.as_mut().map(|p| &mut p.popup)
    }

    /// The preview's panel: the picture, the first lines, or the path, with a footer saying the
    /// size (and the picture's dimensions or the text's encoding).
    fn history_preview_panel(
        &mut self,
        _max_h: Pixels,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let preview = self.menu.as_ref()?.preview.as_ref()?;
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
                .id("history-preview")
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
    fn close_history_preview_popup(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.as_mut() {
            menu.preview = None;
        }
        cx.notify();
    }

    /// [`crate::popup::Single::ensure`]'s way back to the submenu.
    fn submenu_popup(this: &mut Self) -> Option<&mut crate::popup::Single> {
        this.menu.as_mut()?.submenu.as_mut().map(|s| &mut s.popup)
    }

    /// The submenu's window went away (the menu closed or moved): forget it.
    fn close_history_submenu(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.as_mut() {
            menu.submenu = None;
        }
        cx.notify();
    }

    /// The submenu's panel: the history list, and beside it each folder opened from one of its
    /// rows, one column a level, drawn as the menu's rows are but without group lines.
    fn history_submenu_panel(
        &mut self,
        max_h: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let sub = menu.submenu.as_ref()?;
        let owner = sub.popup.owner();
        let mut columns: Vec<AnyElement> = Vec::with_capacity(sub.levels.len());
        for (level_ix, level) in sub.levels.iter().enumerate() {
            let actions: Vec<SidebarAction> = level
                .items
                .iter()
                .map(|(_, action)| action.clone())
                .collect();
            let icons = self.history_row_icons(&actions, window, cx);
            let mut rows: Vec<AnyElement> = Vec::with_capacity(level.items.len());
            for (ix, (label, action)) in level.items.iter().enumerate() {
                let action = action.clone();
                // The hover closure takes its own copy: the click one below keeps `action`.
                let hover_action = action.clone();
                let enabled = self.menu_row_enabled(&action);
                // The file's or folder's own icon, as the file list has one on each row.
                let shell_icon = icons.get(ix).cloned().flatten();
                // The full path under the pointer, as the mod's tooltip has it.
                let row_path = match &action {
                    SidebarAction::HistoryTab(path)
                    | SidebarAction::OpenFile(path)
                    | SidebarAction::FolderInMenu(path) => Some(path.display().to_string()),
                    _ => None,
                };
                // A folder row opens the column beside this one.
                let opens = matches!(action, SidebarAction::FolderInMenu(_));
                let glyph = if shell_icon.is_some() {
                    None
                } else {
                    menu_glyph(&action)
                };
                rows.push(
                    div()
                        .id(("history-submenu-item", level_ix * 1000 + ix))
                        .a11y_menu_item(label.clone(), enabled, false, opens)
                        .h(theme::h_ctl_sm() + theme::s_4())
                        .mx(theme::s_4())
                        .px(theme::s_8())
                        .flex()
                        .items_center()
                        .gap(theme::s_8())
                        .rounded(theme::r_8())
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
                        .when(opens, |d| {
                            d.child(
                                svg()
                                    .path(Icon::ChevronRight.path())
                                    .size(theme::icon_sm())
                                    .flex_none()
                                    .text_color(theme::text_subtle()),
                            )
                        })
                        .when_some(row_path, |d, path| {
                            d.tooltip(crate::workspace::tooltip(path))
                        })
                        // Pointing at a folder opens it in the column beside this one; pointing
                        // at anything else takes the columns past this one away, so moving off a
                        // list closes what it opened.
                        .on_hover(crate::popup::listener_in(
                            owner,
                            cx,
                            move |this, hovered: &bool, _, cx| {
                                if !*hovered {
                                    // Off the row: what it showed goes at once.
                                    this.close_history_preview(level_ix, ix, cx);
                                    return;
                                }
                                match &hover_action {
                                    SidebarAction::HistoryTab(path)
                                    | SidebarAction::FolderInMenu(path) => {
                                        this.close_history_preview(level_ix, ix, cx);
                                        this.expand_menu_folder(level_ix, path.clone(), cx)
                                    }
                                    SidebarAction::OpenFile(path) => {
                                        this.preview_history_row(level_ix, ix, path, cx)
                                    }
                                    _ => this.trim_menu_levels(level_ix + 1, cx),
                                }
                            },
                        ))
                        .on_click(crate::popup::listener_in(
                            owner,
                            cx,
                            move |this, e: &ClickEvent, window, cx| {
                                this.drop_stale_menu();
                                if this.menu.is_some() && enabled {
                                    match &action {
                                        // A folder opens beside its column, as its hover does.
                                        SidebarAction::FolderInMenu(path) => {
                                            this.expand_menu_folder(level_ix, path.clone(), cx)
                                        }
                                        // Shift shows the file in its folder, as the mod's rows do.
                                        SidebarAction::OpenFile(path) if e.modifiers().shift => {
                                            this.run_sidebar_action(
                                                SidebarAction::RevealFile(path.clone()),
                                                window,
                                                cx,
                                            );
                                        }
                                        _ => {
                                            this.run_sidebar_action(action.clone(), window, cx)
                                        }
                                    }
                                }
                                cx.notify();
                            },
                        ))
                        .into_any_element(),
                );
            }
            columns.push(
                div()
                    .id(("history-column", level_ix))
                    .w(crate::theme::scaled_px(220.))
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
                .id("history-submenu")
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

    /// The rows of a history list: the way back, then the closed tabs or the recent files.
    fn history_rows(&self, list: HistoryList, cx: &mut Context<Self>) -> Vec<SidebarRow> {
        let (tabs_max, files_max, opened_folders) = {
            let store = SettingsStore::global(cx);
            let s = &store.read(cx).settings;
            (s.history_tabs_max, s.history_files_max, s.recent.clone())
        };
        // No row back: the history menu is used like the Explorer History Menu mod's, whose
        // lists have no "back" either; closing and reopening the button gets the other list.
        let mut rows: Vec<SidebarRow> = Vec::new();
        match list {
            // The tabs opened most recently, those still open too (the Explorer History Menu
            // mod records them the same way): the tads still open come after, so the list is
            // never empty on a fresh start.
            HistoryList::Tabs => {
                let mut paths: Vec<PathBuf> = self.recent_tabs.iter().take(tabs_max).cloned().collect();
                // The folders Arke itself remembers opening, so the list isn't empty on the
                // first run of a build that records tab history from now on.
                for folder in opened_folders {
                    if !paths.iter().any(|p| crate::explorer::same_folder(p, &folder)) {
                        paths.push(folder);
                    }
                }
                for tab in &self.tabs {
                    let Some(path) = tab.view().read(cx).display_path().map(Path::to_path_buf) else {
                        continue;
                    };
                    if !paths.iter().any(|p| crate::explorer::same_folder(p, &path)) {
                        paths.push(path);
                    }
                }
                rows.extend(paths.into_iter().take(tabs_max).map(|path| {
                    let label = truncate_middle(
                        &path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string()),
                        HISTORY_TITLE_CHARS,
                    );
                    row(label.into(), SidebarAction::HistoryTab(path))
                }));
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
            HistoryList::Back => {}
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

    /// Up and Down: the row before or after, round the ends, as in a Windows menu.
    fn sidebar_menu_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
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

    /// Home and End: the first or the last row.
    fn sidebar_menu_edge(&mut self, last: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let Some(end) = menu.items.len().checked_sub(1) else {
            return;
        };
        menu.highlighted = Some(if last { end } else { 0 });
        cx.notify();
    }

    /// Enter: runs the highlighted row, as its click does (nothing when it can't run now).
    fn sidebar_menu_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_stale_menu();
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
        menu.items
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
                        menu.highlighted == Some(ix),
                    )
                    .when_some(
                        self.menu_shortcut(action, cx),
                        gpui::StatefulInteractiveElement::aria_keyshortcuts,
                    )
                    .when_some(menu.access.get(ix).copied().flatten(), |d, access| {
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
            menu.popup.ensure(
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
        // A row's list (the History button's), hanging off the menu's own popup, beside its row
        // in that popup's window: it stays while the menu is open, as a Windows submenu does.
        let beside = self.menu.as_ref().and_then(|menu| {
            let sub = menu.submenu.as_ref()?;
            let parent = std::rc::Rc::downgrade(menu.popup.state()?);
            let row_h = theme::h_ctl_sm() + theme::s_4();
            let top = theme::s_4() + row_h * sub.row as f32;
            Some((parent, top, row_h))
        });
        if let Some((parent, top, row_h)) = beside
            && let Some(menu) = self.menu.as_mut()
            && let Some(sub) = menu.submenu.as_mut()
        {
            sub.popup.ensure(
                || crate::popup::Anchor::Beside {
                    parent,
                    row: std::rc::Rc::new(move || {
                        Some(gpui::Bounds {
                            origin: gpui::point(gpui::px(0.), gpui::px(f32::from(top))),
                            size: gpui::size(gpui::px(1.), gpui::px(f32::from(row_h))),
                        })
                    }),
                    pad: theme::s_4(),
                },
                Self::submenu_popup,
                Self::history_submenu_panel,
                Self::close_history_submenu,
                window,
                cx,
            );
        }
        // A history row's preview, beside the row it names, in the column it is in.
        let preview_beside = self.menu.as_ref().and_then(|menu| {
            let sub = menu.submenu.as_ref()?;
            let preview = menu.preview.as_ref().filter(|preview| preview.ready)?;
            let parent = std::rc::Rc::downgrade(sub.popup.state()?);
            let row_h = theme::h_ctl_sm() + theme::s_4();
            let top = theme::s_4() + row_h * preview.row as f32;
            let left = crate::theme::scaled_px(220.) * preview.level as f32;
            Some((parent, top, left, row_h))
        });
        if let Some((parent, top, left, row_h)) = preview_beside
            && let Some(menu) = self.menu.as_mut()
            && let Some(preview) = menu.preview.as_mut()
        {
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
                Self::preview_popup,
                Self::history_preview_panel,
                Self::close_history_preview_popup,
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
                // Right opens the list a row opens ("Show hidden items ›"), Left goes back from
                // it; otherwise they do nothing (and don't reach what is behind).
                .on_action(cx.listener(|this, _: &MenuLeft, _, cx| {
                    if this.menu.as_ref().is_some_and(|m| m.parent.is_some()) {
                        this.open_menu_level(&super::super::arrange::LayoutAction::Back, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &MenuRight, _, cx| {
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
                    this.menu = None;
                    cx.notify();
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
    fn menu_row_enabled(&self, action: &SidebarAction) -> bool {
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
            let folder = matches!(
                action,
                SidebarAction::HistoryJump { .. } | SidebarAction::TimelineStep { .. }
            );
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
            let access = menu.access.get(ix).copied().flatten();
            rows.push(
                div()
                    .id(("sidebar-menu-item", ix))
                    .a11y_menu_item(label.clone(), enabled, checked, false)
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
                    // The row the arrow keys are on, as the file list's menu shows it.
                    .when(highlighted, |d| d.bg(theme::wash()))
                    .when_some(row_path, |d, path| {
                        d.tooltip(crate::workspace::tooltip(path))
                    })
                    .on_hover(crate::popup::listener_in(
                        owner,
                        cx,
                        move |this, hovered: &bool, window, cx| {
                            if *hovered {
                                this.open_history_submenu(ix, window, cx);
                            }
                        },
                    ))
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
                    // "Show hidden items ›": it opens a list.
                    .when(
                        matches!(&action, SidebarAction::Layout(layout) if layout.opens_list()),
                        |d| {
                            d.child(
                                svg()
                                    .path(Icon::ChevronRight.path())
                                    .flex_none()
                                    .size(theme::icon_sm())
                                    .text_color(theme::text_subtle()),
                            )
                        },
                    )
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
