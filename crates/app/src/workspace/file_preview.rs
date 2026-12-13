//! The file list's hover preview: the Folder Hover Menu mod's preview in the list itself. The
//! pointer resting on a file's row or tile for a moment shows what the file is, in a window of
//! its own beside the pointer; another item, leaving it, scrolling, another pane or folder, or
//! Shift where the setting says so takes it away. The box, the read and the settings are the
//! folder menu's own (`sidebar/folder_menu.rs` draws the same box for its file rows); what is
//! here is the rest on a list item and the window beside it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{AnyElement, App, Context, EntityId, Pixels, Point, Window, prelude::*};

use super::sidebar::folder_menu::{
    PreviewContent, PreviewRead, preview_body, preview_content, previews_on, read_preview,
};
use super::Workspace;
use crate::settings::SettingsStore;

/// How long the pointer rests on an item before its preview reads and shows: the mod's
/// `previewDelayMs`, the same rest the folder menu's file rows wait.
const PREVIEW_DELAY: std::time::Duration = std::time::Duration::from_millis(180);
/// How far the pointer moves while it rests on the same item before the box follows it: a box
/// that jumps with every pixel is a box that flickers.
const PREVIEW_FOLLOW: f32 = 24.;
/// The gap between the pointer and the box, in points at 96 DPI: the box sits beside the
/// pointer, never on it.
const PREVIEW_GAP: f32 = 12.;

/// Numbers every preview: a read detached from the preview that asked (another item, another
/// folder, the pointer gone) can't fill in the one that numbers its state alike.
static NEXT_PREVIEW: AtomicU64 = AtomicU64::new(1);

/// One item's preview: whose file, where the pointer was, its window and what it shows.
pub(in crate::workspace) struct FilePreview {
    /// The file the pointer rests on (`None` once it left, with the preview).
    pub(super) path: PathBuf,
    /// The pane whose list it is: a tab or side that no longer shows this folder takes the
    /// preview away before the next frame.
    pub(super) view: EntityId,
    entries: std::sync::Weak<Vec<arke_core::Entry>>,
    /// Where the pointer was on it, in the window: the box goes beside that point.
    pub(super) position: Point<Pixels>,
    /// The window the box is drawn in, kept here so it closes with the preview.
    pub(super) popup: crate::popup::Single,
    /// What the file is: loading until its read answers.
    pub(super) content: PreviewContent,
    /// This preview's number: a read from another rest lands nowhere.
    pub(super) epoch: u64,
}

impl Workspace {
    /// Whether a preview may show with Shift as it is now: the setting on, and Shift the way the
    /// setting says (the mod's `previewEnabled && (previewWithShift == shiftDown)`), the rule the
    /// folder menu's file rows follow too.
    pub(in crate::workspace) fn previews_now(&self, shift: bool, cx: &App) -> bool {
        SettingsStore::try_global(cx).is_none_or(|store| {
            let store = store.read(cx);
            previews_on(
                store.settings.folder_menu_preview,
                store.settings.folder_menu_preview_shift,
                shift,
            )
        })
    }

    /// The pointer is on the file `path` at `position` in the list of the pane `view`: its
    /// preview shows beside the pointer once it has rested [`PREVIEW_DELAY`]. Resting on the same
    /// item keeps the rest running (a move inside a row does not start it again) and a shown
    /// preview follows the pointer; another item reads afresh. Nothing shows while Shift (or its
    /// absence) suppresses previews, or for a list that isn't the pane in front.
    pub(in crate::workspace) fn preview_hover(
        &mut self,
        view: EntityId,
        path: PathBuf,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if view != self.active_view().entity_id() || !self.previews_now(window.modifiers().shift, cx)
        {
            self.close_file_preview(cx);
            return;
        }
        let same = self.preview_pointer.as_ref().is_some_and(|(on, _)| *on == path);
        self.preview_pointer = Some((path.clone(), position));
        // Shown: it belongs to this item and follows the pointer rather than being read again.
        let shown = self
            .file_preview
            .as_ref()
            .map(|preview| (preview.path == path, preview.position));
        match shown {
            Some((true, was)) => {
                let moved = f32::from(was.x - position.x)
                    .abs()
                    .max(f32::from(was.y - position.y).abs());
                if moved >= f32::from(crate::theme::scaled_px(PREVIEW_FOLLOW)) {
                    if let Some(preview) = self.file_preview.as_mut() {
                        preview.position = position;
                    }
                    cx.notify();
                }
                return;
            }
            // Another item: what the last one showed goes before this one's rest is armed.
            Some((false, _)) => self.close_file_preview(cx),
            None => {}
        }
        // This very item already waits: let its rest run out instead of starting it again.
        if same && self.preview_rest.as_ref().is_some_and(|(on, _)| *on == path) {
            return;
        }
        self.preview_rest = None;
        let Some(items) = self.active_view().read(cx).view() else { return };
        let entries = std::sync::Arc::downgrade(&items);
        let waiting = path.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DELAY).await;
            let _ = this.update_in(cx, |this, window, cx| {
                // The rest was replaced, or the pointer left this item meanwhile.
                if !this.preview_rest.as_ref().is_some_and(|(on, _)| *on == waiting)
                    || !this
                        .preview_pointer
                        .as_ref()
                        .is_some_and(|(on, _)| *on == waiting)
                {
                    return;
                }
                // Shift may have come or gone while the pointer rested.
                if !this.previews_now(window.modifiers().shift, cx) {
                    return;
                }
                let active = this.active_view();
                if active.entity_id() != view || !active.read(cx).view().is_some_and(|items| {
                    entries.ptr_eq(&std::sync::Arc::downgrade(&items))
                }) {
                    this.close_file_preview(cx);
                    return;
                }
                this.show_file_preview(waiting, entries, cx);
            });
        });
        self.preview_rest = Some((path, task));
    }

    /// Shows what `path` is beside the pointer: its window opens on the next frame and fills in
    /// when the read, on a thread of its own, answers.
    fn show_file_preview(&mut self, path: PathBuf, entries: std::sync::Weak<Vec<arke_core::Entry>>, cx: &mut Context<Self>) {
        let Some((view, position)) = self
            .preview_pointer
            .as_ref()
            .map(|(_, position)| (self.active_view().entity_id(), *position))
        else {
            return;
        };
        let epoch = NEXT_PREVIEW.fetch_add(1, Ordering::Relaxed);
        self.file_preview = Some(FilePreview {
            path: path.clone(),
            view,
            entries,
            position,
            popup: crate::popup::Single::new(),
            content: PreviewContent::Loading,
            epoch,
        });
        self.preview_rest = None;
        cx.notify();
        let (tx, rx) = flume::bounded::<PreviewRead>(1);
        crate::explorer::spawn_thread("file-preview", move || {
            let _ = tx.send(read_preview(&path));
        });
        cx.spawn(async move |this, cx| {
            if let Ok(read) = rx.recv_async().await {
                let content = preview_content(read);
                let _ = this.update(cx, |this, cx| {
                    let Some(preview) = this.file_preview.as_mut() else {
                        return;
                    };
                    // A later rest, or a preview taken away, throws this answer away.
                    if preview.epoch != epoch {
                        return;
                    }
                    preview.content = content;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The pointer left the file `path` (its row or tile): its preview, or the rest waiting for
    /// it, goes. A leave that arrives after the pointer already went to another item leaves that
    /// item's preview alone.
    pub(in crate::workspace) fn preview_left(&mut self, path: &Path, cx: &mut Context<Self>) {
        let left = match &self.preview_pointer {
            Some((on, _)) => Some(on.as_path() == path),
            None => None,
        };
        match left {
            Some(true) | None => self.close_file_preview(cx),
            // The pointer is on another item now: this row's leave came late.
            Some(false) => {}
        }
    }

    /// The list scrolled: what it previewed was beside a row that moved out from under the
    /// pointer. Nothing showing or waiting costs nothing here.
    pub(in crate::workspace) fn preview_scrolled(&mut self, cx: &mut Context<Self>) {
        if self.file_preview.is_some() || self.preview_rest.is_some() {
            self.close_file_preview(cx);
        }
    }

    /// Takes the preview, its rest and the item the pointer is on away. The window of the preview
    /// goes with it: a window whose preview is gone draws nothing and removes itself.
    pub(in crate::workspace) fn close_file_preview(&mut self, cx: &mut Context<Self>) {
        let preview = self.file_preview.take();
        let rest = self.preview_rest.take();
        let pointer = self.preview_pointer.take();
        // Its window may be in the middle of this very update: drawing it again once the update
        // is done finds no preview and removes it, rather than waiting for the next frame.
        if let Some(window) = preview.as_ref().and_then(|preview| preview.popup.window()) {
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, _| window.refresh());
            });
        }
        if preview.is_some() || rest.is_some() || pointer.is_some() {
            cx.notify();
        }
    }

    /// The preview's window, drawn from the owner's render as every popup is: beside the pointer,
    /// down and to the right of it, or up and to the left where it doesn't fit there, so it never
    /// covers the pointer. It goes when the pane in front no longer shows the folder it is in.
    pub(in crate::workspace) fn render_file_preview(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preview) = self.file_preview.as_ref() else {
            return;
        };
        let (view, position) = (preview.view, preview.position);
        let parent = preview.path.parent().map(Path::to_path_buf);
        // Another tab or side came forward, or the list went elsewhere: the box belongs to what
        // is shown, and what is shown is no longer the folder it was beside.
        let active = self.active_view().clone();
        let stale = active.entity_id() != view || {
            let shown = active.read(cx);
            shown.display_path() != parent.as_deref()
                || !shown.view().is_some_and(|items| {
                    preview.entries.ptr_eq(&std::sync::Arc::downgrade(&items))
                })
        };
        if stale {
            self.close_file_preview(cx);
            return;
        }
        let gap = f32::from(crate::theme::scaled_px(PREVIEW_GAP)) * window.scale_factor();
        let gap = gap.round() as i32;
        let (x, y) = crate::popup::to_screen(window, position);
        let (at, flip) = ((x + gap, y + gap), (x - gap, y - gap));
        let Some(preview) = self.file_preview.as_mut() else {
            return;
        };
        // Show once at its final size, without a loading popup that grows into the image.
        if matches!(&preview.content, PreviewContent::Loading) {
            return;
        }
        preview.popup.ensure(
            || crate::popup::Anchor::At(at.0, at.1),
            Self::file_preview_slot,
            Self::file_preview_panel,
            Self::close_file_preview_window,
            window,
            cx,
        );
        // Down and to the right of the pointer, or its far corner up and to the left of it where
        // that doesn't fit: the box never covers the pointer, and moves with it as it goes.
        if let Some(state) = preview.popup.state() {
            state.move_to(crate::popup::Moved { at, flip }, cx);
        }
    }

    /// [`crate::popup::Single::ensure`]'s way back to the preview.
    fn file_preview_slot(this: &mut Self) -> Option<&mut crate::popup::Single> {
        this.file_preview.as_mut().map(|preview| &mut preview.popup)
    }

    /// The preview's panel: the box the folder menu draws for its own file rows, with the same
    /// setting for the footer's numbers.
    fn file_preview_panel(
        &mut self,
        _max_h: Pixels,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let app: &App = cx;
        let info = SettingsStore::try_global(app)
            .is_none_or(|store| store.read(app).settings.folder_menu_preview_info);
        let preview = self.file_preview.as_ref()?;
        Some(preview_body(&preview.path, &preview.content, info))
    }

    /// The preview's window was dismissed (a press beside it, the window it belongs to going away
    /// or moving): the preview goes.
    fn close_file_preview_window(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.close_file_preview(cx);
    }
}
