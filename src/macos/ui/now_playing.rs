use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceNameDarkAqua, NSBezierPath, NSColor, NSControl,
    NSControlTextEditingDelegate, NSEvent, NSFocusRingType, NSFontWeightSemibold, NSImageView,
    NSMenu, NSMenuItem, NSResponder, NSScrollView, NSTableColumn, NSTableRowView, NSTableView,
    NSTableViewColumnAutoresizingStyle, NSTableViewDataSource, NSTableViewDelegate, NSTableViewStyle,
    NSTextAlignment, NSTextField, NSTrackingArea, NSTrackingAreaOptions,
    NSUserInterfaceItemIdentification, NSView, NSViewBoundsDidChangeNotification,
};
use objc2_foundation::{
    NSIndexSet, NSMutableIndexSet, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize,
    NSString, ns_string,
};

use crate::app::{App, Message, NewPlaylistSource, PlaybackStatus, PlayerNotice, PlaylistSummary};
use crate::model::{EntryId, Song, VideoId};
use crate::queue::QueueEntry;

use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::theme::{
    ActionButton, ButtonStyle, EqualizerView, SurfaceView, color_accent,
    color_divider, color_elevated, color_highlight, color_row_hover, color_row_selected,
    color_subdued, color_subdued_selected, color_surface, color_text, font_medium, font_regular, font_semibold,
    format_accessible_duration, increase_contrast, inset_rect, install_tracking_area, make_label,
    make_wrapping_label, reduce_motion, symbol_image_semibold, symbol_with_color, table_hovered_row,
};

#[derive(Clone, PartialEq, Eq)]
struct QueueRowModel {
    entry: QueueEntry,
    is_current: bool,
    is_played: bool,
    is_playing: bool,
}

impl QueueRowModel {
    fn ax_description(&self) -> String {
        let mut parts = Vec::new();
        if self.is_current {
            parts.push("Now playing".to_string());
        }
        parts.push(self.entry.song.title.clone());
        if !self.entry.song.artists.is_empty() {
            parts.push(self.entry.song.artists.join(", "));
        }
        if let Some(album) = &self.entry.song.album {
            if !album.is_empty() {
                parts.push(album.clone());
            }
        }
        if let Some(dur) = self.entry.song.duration_secs {
            parts.push(format_accessible_duration(dur));
        }
        parts.join(", ")
    }
}

pub struct QueueRowViewIvars {
    hovered: Cell<bool>,
}

impl Default for QueueRowViewIvars {
    fn default() -> Self {
        Self {
            hovered: Cell::new(false),
        }
    }
}

define_class!(
    #[unsafe(super(NSTableRowView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = QueueRowViewIvars]
    pub struct QueueRowView;

    impl QueueRowView {
        #[unsafe(method(drawSelectionInRect:))]
        fn draw_selection_in_rect(&self, _dirty_rect: NSRect) {
            let bounds = inset_rect(self.bounds(), 2.0, 1.0);
            color_row_selected().setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 4.0, 4.0).fill();
        }

        #[unsafe(method(drawBackgroundInRect:))]
        fn draw_background_in_rect(&self, _dirty_rect: NSRect) {
            if self.isSelected() {
                return;
            }
            if self.ivars().hovered.get() {
                let bounds = inset_rect(self.bounds(), 2.0, 1.0);
                color_row_hover().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 4.0, 4.0).fill();
            }
        }
    }
);

impl QueueRowView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(QueueRowViewIvars::default());
        let rv: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        rv.setSelectionHighlightStyle(objc2_app_kit::NSTableViewSelectionHighlightStyle::Regular);
        rv
    }

    fn set_hovered(&self, hovered: bool) {
        if self.ivars().hovered.replace(hovered) == hovered {
            return;
        }
        self.setNeedsDisplay(true);
    }
}

pub struct QueueCellIvars {
    eq: Retained<EqualizerView>,
    title: Retained<NSTextField>,
    subtitle: Retained<NSTextField>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = QueueCellIvars]
    pub struct QueueCellView;

    impl QueueCellView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };
            self.layout_children();
        }
    }
);

impl QueueCellView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let eq = EqualizerView::new(mtm);
        eq.setHidden(true);
        let title = make_label(mtm, "", &font_medium(14.0), &color_text());
        let subtitle = make_label(mtm, "", &font_regular(13.0), &color_subdued());

        let ivars = QueueCellIvars {
            eq: eq.clone(),
            title: title.clone(),
            subtitle: subtitle.clone(),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        let cell: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(340.0, 48.0))]
        };
        cell.addSubview(&eq);
        cell.addSubview(&title);
        cell.addSubview(&subtitle);
        cell
    }

    fn bind(&self, row: &QueueRowModel, is_selected: bool) {
        self.ivars()
            .title
            .setStringValue(&NSString::from_str(&row.entry.song.title));
        let artists = if row.entry.song.artists.is_empty() {
            "Unknown artist".to_string()
        } else {
            row.entry.song.artists.join(", ")
        };
        self.ivars()
            .subtitle
            .setStringValue(&NSString::from_str(&artists));

        let sub_col = if is_selected {
            color_subdued_selected()
        } else {
            color_subdued()
        };
        if row.is_current {
            self.ivars().eq.setHidden(false);
            self.ivars().eq.set_playing(row.is_playing);
            self.ivars().title.setTextColor(Some(&color_accent()));
            self.ivars().subtitle.setTextColor(Some(&sub_col));
        } else {
            self.ivars().eq.set_playing(false);
            self.ivars().eq.setHidden(true);
            let title_col = if is_selected {
                color_text()
            } else if row.is_played {
                color_subdued()
            } else {
                color_text()
            };
            self.ivars().title.setTextColor(Some(&title_col));
            self.ivars().subtitle.setTextColor(Some(&sub_col));
        }
        let ax = row.ax_description();
        self.setAccessibilityLabel(Some(&NSString::from_str(&ax)));
        self.layout_children();
    }

    fn layout_children(&self) {
        let w = self.bounds().size.width;
        self.ivars()
            .eq
            .setFrame(NSRect::new(NSPoint::new(6.0, 16.0), NSSize::new(16.0, 16.0)));
        let tx = 28.0;
        let tw = (w - tx - 8.0).max(40.0);
        self.ivars()
            .title
            .setFrame(NSRect::new(NSPoint::new(tx, 6.0), NSSize::new(tw, 17.0)));
        self.ivars()
            .subtitle
            .setFrame(NSRect::new(NSPoint::new(tx, 25.0), NSSize::new(tw, 16.0)));
    }
}

pub struct QueueTableDelegateIvars {
    mtm: MainThreadMarker,
    rows: RefCell<Vec<QueueRowModel>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = QueueTableDelegateIvars]
    pub struct QueueTableDelegate;

    unsafe impl NSObjectProtocol for QueueTableDelegate {}

    unsafe impl NSTableViewDataSource for QueueTableDelegate {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows_in_table_view(&self, _table_view: &NSTableView) -> isize {
            self.ivars().rows.borrow().len() as isize
        }
    }

    unsafe impl NSControlTextEditingDelegate for QueueTableDelegate {}

    unsafe impl NSTableViewDelegate for QueueTableDelegate {
        #[unsafe(method_id(tableView:rowViewForRow:))]
        fn table_view_row_view_for_row(
            &self,
            _table_view: &NSTableView,
            row: isize,
        ) -> Option<Retained<NSTableRowView>> {
            let rv = QueueRowView::new(self.ivars().mtm);
            if let Some(m) = self.ivars().rows.borrow().get(row as usize) {
                let ax = m.ax_description();
                rv.setAccessibilityLabel(Some(&NSString::from_str(&ax)));
            }
            Some(rv.into_super())
        }

        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn table_view_view_for_table_column_row(
            &self,
            table_view: &NSTableView,
            _table_column: Option<&NSTableColumn>,
            row: isize,
        ) -> Option<Retained<NSView>> {
            self.build_cell(table_view, row)
        }

        #[unsafe(method(tableView:heightOfRow:))]
        fn table_view_height_of_row(&self, _table_view: &NSTableView, _row: isize) -> f64 {
            48.0
        }

        #[unsafe(method(tableView:didAddRowView:forRow:))]
        fn table_view_did_add_row_view_for_row(
            &self,
            table_view: &NSTableView,
            row_view: &NSTableRowView,
            row: isize,
        ) {
            if let (Some(tv), Some(rv)) = (
                table_view.downcast_ref::<QueueTableView>(),
                row_view.downcast_ref::<QueueRowView>(),
            ) {
                rv.set_hovered(tv.ivars().hovered_row.get() == Some(row));
            }
        }

        #[unsafe(method(tableView:didRemoveRowView:forRow:))]
        fn table_view_did_remove_row_view_for_row(
            &self,
            _table_view: &NSTableView,
            row_view: &NSTableRowView,
            _row: isize,
        ) {
            if let Some(rv) = row_view.downcast_ref::<QueueRowView>() {
                rv.set_hovered(false);
            }
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn table_view_selection_did_change(&self, notification: &NSNotification) {
            let Some(obj) = notification.object() else {
                return;
            };
            let Ok(tv) = obj.downcast::<NSTableView>() else {
                return;
            };
            let rows = self.ivars().rows.borrow();
            let count = rows.len() as isize;
            for r in 0..count {
                if let Some(view) = tv.viewAtColumn_row_makeIfNecessary(0, r, false) {
                    if let Ok(cell) = view.downcast::<QueueCellView>() {
                        if let Some(model) = rows.get(r as usize) {
                            cell.bind(model, tv.isRowSelected(r));
                        }
                    }
                }
            }
        }
    }
);

impl QueueTableDelegate {
    fn build_cell(&self, table_view: &NSTableView, row: isize) -> Option<Retained<NSView>> {
        let id = ns_string!("QueueCell");
        let cell =
            if let Some(reused) = unsafe { table_view.makeViewWithIdentifier_owner(id, None) } {
                reused.downcast::<QueueCellView>().ok()?
            } else {
                let created = QueueCellView::new(self.ivars().mtm);
                created.setIdentifier(Some(id));
                created
            };
        if let Some(model) = self.ivars().rows.borrow().get(row as usize) {
            cell.bind(model, table_view.isRowSelected(row));
        }
        Some(cell.into_super())
    }
}

pub struct QueueTableIvars {
    on_activate: RefCell<Option<Box<dyn Fn()>>>,
    on_delete: RefCell<Option<Box<dyn Fn()>>>,
    on_space: RefCell<Option<Box<dyn Fn()>>>,
    on_focus: RefCell<Option<Box<dyn Fn(bool)>>>,
    on_context_menu: RefCell<Option<Box<dyn Fn(isize) -> Option<Retained<NSMenu>>>>>,
    hovered_row: Cell<Option<isize>>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
}

impl Default for QueueTableIvars {
    fn default() -> Self {
        Self {
            on_activate: RefCell::new(None),
            on_delete: RefCell::new(None),
            on_space: RefCell::new(None),
            on_focus: RefCell::new(None),
            on_context_menu: RefCell::new(None),
            hovered_row: Cell::new(None),
            tracking_area: RefCell::new(None),
        }
    }
}

define_class!(
    #[unsafe(super(NSTableView, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = QueueTableIvars]
    pub struct QueueTableView;

    impl QueueTableView {
        #[unsafe(method(viewDidMoveToSuperview))]
        fn view_did_move_to_superview(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidMoveToSuperview] };
            let nc = NSNotificationCenter::defaultCenter();
            unsafe {
                nc.removeObserver_name_object(
                    self,
                    Some(NSViewBoundsDidChangeNotification),
                    None,
                );
            }
            if let Some(clip) = unsafe { self.superview() } {
                clip.setPostsBoundsChangedNotifications(true);
                unsafe {
                    nc.addObserver_selector_name_object(
                        self,
                        sel!(clipBoundsChanged:),
                        Some(NSViewBoundsDidChangeNotification),
                        Some(&clip),
                    );
                }
            }
            self.refresh_hover();
        }

        #[unsafe(method(clipBoundsChanged:))]
        fn clip_bounds_changed(&self, _note: &NSNotification) {
            self.refresh_hover();
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            install_tracking_area(
                self,
                &self.ivars().tracking_area,
                NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::ActiveInKeyWindow,
            );
            self.refresh_hover();
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            let _: () = unsafe { msg_send![super(self), mouseEntered: event] };
            self.refresh_hover();
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let _: () = unsafe { msg_send![super(self), mouseMoved: event] };
            self.refresh_hover();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, event: &NSEvent) {
            let _: () = unsafe { msg_send![super(self), mouseExited: event] };
            self.clear_hover();
        }

        #[unsafe(method(reloadData))]
        fn reload_data(&self) {
            self.clear_hover();
            let _: () = unsafe { msg_send![super(self), reloadData] };
            self.refresh_hover();
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                if let Some(cb) = self.ivars().on_focus.borrow().as_ref() {
                    cb(true);
                }
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok {
                if let Some(cb) = self.ivars().on_focus.borrow().as_ref() {
                    cb(false);
                }
            }
            ok
        }

        #[unsafe(method(doubleClickedRow:))]
        fn double_clicked_row(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_activate.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if let Some(chars) = event.charactersIgnoringModifiers() {
                let s = chars.to_string();
                if s == "\r" || s == "\n" {
                    if let Some(cb) = self.ivars().on_activate.borrow().as_ref() {
                        cb();
                        return;
                    }
                }
                if s == "\u{8}"
                    || s == "\u{7f}"
                    || s == "\u{f728}"
                    || event.keyCode() == 51
                    || event.keyCode() == 117
                {
                    if let Some(cb) = self.ivars().on_delete.borrow().as_ref() {
                        cb();
                        return;
                    }
                }
                if s == " " {
                    if let Some(cb) = self.ivars().on_space.borrow().as_ref() {
                        cb();
                        return;
                    }
                }
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, event: &NSEvent) -> Option<Retained<NSMenu>> {
            let pt = self.convertPoint_fromView(event.locationInWindow(), None);
            let row = self.rowAtPoint(pt);
            if row >= 0 && !self.isRowSelected(row) {
                let set = NSIndexSet::indexSetWithIndex(row as usize);
                self.selectRowIndexes_byExtendingSelection(&set, false);
            }
            self.ivars()
                .on_context_menu
                .borrow()
                .as_ref()
                .and_then(|cb| cb(row))
        }
    }
);

impl QueueTableView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(QueueTableIvars::default());
        let tv: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        tv.setStyle(NSTableViewStyle::Plain);
        tv.setHeaderView(None);
        tv.setBackgroundColor(&NSColor::clearColor());
        tv.setIntercellSpacing(NSSize::new(0.0, 2.0));
        tv.setAllowsMultipleSelection(true);
        tv.setAllowsEmptySelection(true);
        tv.setColumnAutoresizingStyle(
            NSTableViewColumnAutoresizingStyle::UniformColumnAutoresizingStyle,
        );
        tv.setFocusRingType(NSFocusRingType::None);
        tv.setAccessibilityIdentifier(Some(ns_string!("queue.table")));
        tv.setAccessibilityLabel(Some(ns_string!("Queue")));
        unsafe {
            tv.setTarget(Some(&tv));
            tv.setDoubleAction(Some(sel!(doubleClickedRow:)));
        }
        tv
    }

    fn refresh_hover(&self) {
        self.set_hovered_row(table_hovered_row(self));
    }

    fn clear_hover(&self) {
        self.set_hovered_row(None);
    }

    fn set_hovered_row(&self, next: Option<isize>) {
        let prev = self.ivars().hovered_row.replace(next);
        if prev == next {
            return;
        }
        let count = self.numberOfRows();
        if let Some(r) = prev {
            if r >= 0 && r < count {
                if let Some(rv) = self.rowViewAtRow_makeIfNecessary(r, false) {
                    if let Ok(qrv) = rv.downcast::<QueueRowView>() {
                        qrv.set_hovered(false);
                    }
                }
            }
        }
        if let Some(r) = next {
            if r >= 0 && r < count {
                if let Some(rv) = self.rowViewAtRow_makeIfNecessary(r, false) {
                    if let Ok(qrv) = rv.downcast::<QueueRowView>() {
                        qrv.set_hovered(true);
                    }
                }
            }
        }
    }
}

pub struct QueueMenuTargetIvars {
    send: Rc<dyn Fn(Message)>,
    write_enabled: Cell<bool>,
    can_write: Cell<bool>,
    writable_playlists: RefCell<Vec<PlaylistSummary>>,
    target_songs: RefCell<Vec<Song>>,
    target_entry_ids: RefCell<Vec<EntryId>>,
    target_video: RefCell<Option<VideoId>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = QueueMenuTargetIvars]
    pub struct QueueMenuTarget;

    impl QueueMenuTarget {
        #[unsafe(method(playSelected:))]
        fn play_selected(&self, _sender: Option<&NSObject>) {
            if let Some(id) = self.ivars().target_entry_ids.borrow().first().copied() {
                (self.ivars().send)(Message::PlayQueueEntry(id));
            }
        }

        #[unsafe(method(removeSelected:))]
        fn remove_selected(&self, _sender: Option<&NSObject>) {
            let ids = self.ivars().target_entry_ids.borrow().clone();
            if !ids.is_empty() {
                (self.ivars().send)(Message::RemoveFromQueue(ids));
            }
        }

        #[unsafe(method(openOnYouTube:))]
        fn open_on_youtube(&self, _sender: Option<&NSObject>) {
            if let Some(vid) = self.ivars().target_video.borrow().clone() {
                (self.ivars().send)(Message::OpenOnYouTube(vid));
            }
        }

        #[unsafe(method(addToSpecificPlaylist:))]
        fn add_to_specific_playlist(&self, sender: Option<&NSMenuItem>) {
            let Some(item) = sender else {
                return;
            };
            let idx = item.tag() as usize;
            let songs = self.ivars().target_songs.borrow().clone();
            if let Some(pl) = self.ivars().writable_playlists.borrow().get(idx).cloned() {
                if !songs.is_empty() {
                    (self.ivars().send)(Message::AddSongsToPlaylist {
                        playlist_id: pl.id,
                        songs,
                    });
                }
            }
        }

        #[unsafe(method(newPlaylistWithSongs:))]
        fn new_playlist_with_songs(&self, _sender: Option<&NSObject>) {
            let songs = self.ivars().target_songs.borrow().clone();
            if !songs.is_empty() {
                (self.ivars().send)(Message::OpenNewPlaylistSheet {
                    source: NewPlaylistSource::AddSongs(songs),
                });
            }
        }
    }
);

pub struct NowPlayingPanel {
    pub view: Retained<SurfaceView>,
    header_title: Retained<NSTextField>,
    more_btn: Retained<ActionButton>,
    pub close_btn: Retained<ActionButton>,
    embed_box: Retained<SurfaceView>,
    artwork: Retained<ArtView>,
    art_cache: ArtCache,
    quality_label: Retained<NSTextField>,
    placeholder: Retained<SurfaceView>,
    placeholder_icon: Retained<NSImageView>,
    placeholder_label: Retained<NSTextField>,
    lower_scroll: Retained<NSScrollView>,
    lower_doc: Retained<SurfaceView>,
    title_label: Retained<NSTextField>,
    subtitle_label: Retained<NSTextField>,
    add_btn: Retained<ActionButton>,
    notice_card: Retained<SurfaceView>,
    notice_icon: Retained<NSImageView>,
    notice_title: Retained<NSTextField>,
    notice_sub: Retained<NSTextField>,
    notice_skip_btn: Retained<ActionButton>,
    notice_yt_btn: Retained<ActionButton>,
    queue_card: Retained<SurfaceView>,
    queue_divider: Retained<SurfaceView>,
    queue_header_label: Retained<NSTextField>,
    queue_clear_btn: Retained<ActionButton>,
    queue_scroll: Retained<NSScrollView>,
    pub queue_table: Retained<QueueTableView>,
    queue_delegate: Retained<QueueTableDelegate>,
    menu_target: Retained<QueueMenuTarget>,
    current_song: Rc<RefCell<Option<Song>>>,
    current_entry_id: Rc<RefCell<Option<EntryId>>>,
    notice_video_id: Rc<RefCell<Option<VideoId>>>,
    last_current_id: Cell<Option<EntryId>>,
    last_rows: RefCell<Vec<QueueRowModel>>,
    has_notice: Cell<bool>,
    notice_is_blocked: Cell<bool>,
    write_enabled: Cell<bool>,
    last_increase_contrast: Cell<bool>,
    last_reduce_motion: Cell<bool>,
    was_hidden: Cell<bool>,
}

impl NowPlayingPanel {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        art_cache: ArtCache,
        on_add_to_playlist: Rc<dyn Fn(Vec<Song>, &NSView)>,
        _on_toast: Rc<dyn Fn(&str)>,
    ) -> Self {
        let view = SurfaceView::new(mtm);
        view.set_background(Some(color_surface()));
        view.set_corner_radius(8.0);
        view.setAccessibilityIdentifier(Some(ns_string!("player.pane")));

        let header_title = make_label(mtm, "Now playing", &font_semibold(15.0), &color_text());

        let more_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        more_btn.set_symbol("ellipsis", 16.0, "More options");

        let close_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        close_btn.set_symbol("xmark", 15.0, "Hide Now Playing");
        close_btn.setAccessibilityIdentifier(Some(ns_string!("player.close")));
        {
            let send = send.clone();
            close_btn.set_on_click(move || send(Message::SetPlayerColumnVisible(false)));
        }

        let embed_box = SurfaceView::new(mtm);
        embed_box.set_background(None);
        embed_box.set_corner_radius(0.0);

        let artwork = ArtView::new(mtm, 8.0);
        artwork.setAccessibilityIdentifier(Some(ns_string!("player.artwork")));
        embed_box.addSubview(&artwork);

        let placeholder = SurfaceView::new(mtm);
        placeholder.set_background(Some(color_elevated()));
        placeholder.set_corner_radius(0.0);
        placeholder.setAccessibilityIdentifier(Some(ns_string!("player.placeholder")));

        let placeholder_icon = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "music.note",
            32.0,
            unsafe { NSFontWeightSemibold },
            &color_subdued(),
        ) {
            placeholder_icon.setImage(Some(&img));
        }
        placeholder_icon.setAccessibilityElement(false);

        let placeholder_label = make_wrapping_label(
            mtm,
            "Nothing playing",
            &font_medium(14.0),
            &color_subdued(),
            NSTextAlignment::Center,
        );
        placeholder.addSubview(&placeholder_icon);
        placeholder.addSubview(&placeholder_label);
        embed_box.addSubview(&placeholder);

        let lower_doc = SurfaceView::new(mtm);
        lower_doc.set_background(None);

        let lower_scroll = NSScrollView::new(mtm);
        lower_scroll.setDrawsBackground(false);
        lower_scroll.setHasVerticalScroller(true);
        lower_scroll.setHasHorizontalScroller(false);
        lower_scroll.setAutohidesScrollers(true);
        lower_scroll.setBorderType(objc2_app_kit::NSBorderType::NoBorder);
        lower_scroll.setDocumentView(Some(&lower_doc));

        let title_label = make_label(mtm, "", &font_semibold(20.0), &color_text());
        title_label.setAccessibilityIdentifier(Some(ns_string!("player.title")));

        let subtitle_label = make_label(mtm, "", &font_regular(14.0), &color_subdued());
        subtitle_label.setAccessibilityIdentifier(Some(ns_string!("player.subtitle")));

        let quality_label = make_label(mtm, "", &font_medium(12.0), &color_subdued());
        quality_label.setAccessibilityIdentifier(Some(ns_string!("player.quality")));
        quality_label.setHidden(true);

        let add_btn = ActionButton::new(mtm, ButtonStyle::RoundOutlined);
        add_btn.set_symbol("plus", 14.0, "Add to Playlist");

        let current_song: Rc<RefCell<Option<Song>>> = Rc::new(RefCell::new(None));
        let current_entry_id: Rc<RefCell<Option<EntryId>>> = Rc::new(RefCell::new(None));
        let notice_video_id: Rc<RefCell<Option<VideoId>>> = Rc::new(RefCell::new(None));
        {
            let song_ref = current_song.clone();
            let add_weak = Weak::from_retained(&add_btn);
            let cb = on_add_to_playlist.clone();
            add_btn.set_on_click(move || {
                if let (Some(song), Some(btn)) = (song_ref.borrow().clone(), add_weak.load()) {
                    cb(vec![song], &btn);
                }
            });
        }

        let notice_card = SurfaceView::new(mtm);
        notice_card.set_background(Some(color_highlight()));
        notice_card.set_corner_radius(6.0);
        notice_card.setAccessibilityIdentifier(Some(ns_string!("player.notice")));
        notice_card.setHidden(true);

        let notice_icon = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "exclamationmark.triangle.fill",
            17.0,
            unsafe { NSFontWeightSemibold },
            &color_subdued(),
        ) {
            notice_icon.setImage(Some(&img));
        }
        notice_icon.setAccessibilityElement(false);

        let notice_title = make_wrapping_label(
            mtm,
            "",
            &font_medium(13.0),
            &color_text(),
            NSTextAlignment::Left,
        );
        notice_title.setAccessibilityIdentifier(Some(ns_string!("player.notice.title")));
        let notice_sub = make_wrapping_label(
            mtm,
            "",
            &font_regular(12.0),
            &color_subdued(),
            NSTextAlignment::Left,
        );

        let notice_skip_btn = ActionButton::new(mtm, ButtonStyle::SolidPill);
        notice_skip_btn.set_label_text("Skip");
        notice_skip_btn.setToolTip(Some(ns_string!("Skip to next song")));
        notice_skip_btn.setAccessibilityIdentifier(Some(ns_string!("player.notice.skip")));
        {
            let send = send.clone();
            notice_skip_btn.set_on_click(move || send(Message::Next));
        }

        let notice_yt_btn = ActionButton::new(mtm, ButtonStyle::Text);
        notice_yt_btn.set_label_text("Open on YouTube");
        notice_yt_btn.setToolTip(Some(ns_string!("Open on YouTube")));
        notice_yt_btn.setAccessibilityIdentifier(Some(ns_string!("player.notice.youtube")));
        {
            let nvid = notice_video_id.clone();
            let send = send.clone();
            notice_yt_btn.set_on_click(move || {
                if let Some(vid) = nvid.borrow().clone() {
                    send(Message::OpenOnYouTube(vid));
                }
            });
        }

        notice_card.addSubview(&notice_icon);
        notice_card.addSubview(&notice_title);
        notice_card.addSubview(&notice_sub);
        notice_card.addSubview(&notice_skip_btn);
        notice_card.addSubview(&notice_yt_btn);

        let queue_card = SurfaceView::new(mtm);
        queue_card.set_background(Some(color_elevated()));
        queue_card.set_corner_radius(8.0);

        let queue_divider = SurfaceView::new(mtm);
        queue_divider.set_background(Some(color_divider()));

        let queue_header_label = make_label(mtm, "Queue · 0", &font_semibold(15.0), &color_text());
        queue_header_label.setAccessibilityIdentifier(Some(ns_string!("queue.header")));

        let queue_clear_btn = ActionButton::new(mtm, ButtonStyle::Text);
        queue_clear_btn.set_label_text("Clear");
        queue_clear_btn.setAccessibilityLabel(Some(ns_string!("Clear queue")));
        queue_clear_btn.setToolTip(Some(ns_string!("Clear queue")));
        {
            let send = send.clone();
            queue_clear_btn.set_on_click(move || send(Message::ClearQueue));
        }

        let queue_table = QueueTableView::new(mtm);
        let qcol =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("QueueEntry"));
        qcol.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::AutoresizingMask);
        queue_table.addTableColumn(&qcol);

        let queue_delegate: Retained<QueueTableDelegate> = unsafe {
            msg_send![
                super(QueueTableDelegate::alloc(mtm).set_ivars(QueueTableDelegateIvars {
                    mtm,
                    rows: RefCell::new(Vec::new()),
                })),
                init
            ]
        };
        let qds: &ProtocolObject<dyn NSTableViewDataSource> =
            ProtocolObject::from_ref(&*queue_delegate);
        let qdl: &ProtocolObject<dyn NSTableViewDelegate> =
            ProtocolObject::from_ref(&*queue_delegate);
        unsafe {
            queue_table.setDataSource(Some(qds));
            queue_table.setDelegate(Some(qdl));
        }

        let queue_scroll = NSScrollView::new(mtm);
        queue_scroll.setDrawsBackground(false);
        queue_scroll.setHasVerticalScroller(true);
        queue_scroll.setHasHorizontalScroller(false);
        queue_scroll.setAutohidesScrollers(true);
        queue_scroll.setBorderType(objc2_app_kit::NSBorderType::NoBorder);
        queue_scroll.setDocumentView(Some(&queue_table));

        queue_card.addSubview(&queue_header_label);
        queue_card.addSubview(&queue_clear_btn);
        queue_card.addSubview(&queue_scroll);

        lower_doc.addSubview(&title_label);
        lower_doc.addSubview(&subtitle_label);
        lower_doc.addSubview(&quality_label);
        lower_doc.addSubview(&add_btn);
        lower_doc.addSubview(&notice_card);
        lower_doc.addSubview(&queue_divider);
        lower_doc.addSubview(&queue_card);

        view.addSubview(&header_title);
        view.addSubview(&more_btn);
        view.addSubview(&close_btn);
        view.addSubview(&embed_box);
        view.addSubview(&lower_scroll);

        let menu_target: Retained<QueueMenuTarget> = unsafe {
            msg_send![
                super(QueueMenuTarget::alloc(mtm).set_ivars(QueueMenuTargetIvars {
                    send: send.clone(),
                    write_enabled: Cell::new(true),
                    can_write: Cell::new(false),
                    writable_playlists: RefCell::new(Vec::new()),
                    target_songs: RefCell::new(Vec::new()),
                    target_entry_ids: RefCell::new(Vec::new()),
                    target_video: RefCell::new(None),
                })),
                init
            ]
        };

        // Wire double-click, delete, space, focus, context menu on queue_table
        {
            let tv_weak = Weak::from_retained(&queue_table);
            let qd_weak = Weak::from_retained(&queue_delegate);
            let send_act = send.clone();
            *queue_table.ivars().on_activate.borrow_mut() = Some(Box::new(move || {
                if let (Some(tv), Some(qd)) = (tv_weak.load(), qd_weak.load()) {
                    let row = tv.clickedRow();
                    let target_row = if row >= 0 {
                        Some(row as usize)
                    } else {
                        let first = tv.selectedRowIndexes().firstIndex();
                        (first != objc2_foundation::NSNotFound as usize).then_some(first)
                    };
                    if let Some(idx) = target_row {
                        if let Some(m) = qd.ivars().rows.borrow().get(idx) {
                            send_act(Message::PlayQueueEntry(m.entry.id));
                        }
                    }
                }
            }));
        }
        {
            let tv_weak = Weak::from_retained(&queue_table);
            let qd_weak = Weak::from_retained(&queue_delegate);
            let send_del = send.clone();
            *queue_table.ivars().on_delete.borrow_mut() = Some(Box::new(move || {
                if let (Some(tv), Some(qd)) = (tv_weak.load(), qd_weak.load()) {
                    let indices = tv.selectedRowIndexes();
                    let rows = qd.ivars().rows.borrow();
                    let mut ids = Vec::new();
                    let mut cur = indices.firstIndex();
                    while cur != objc2_foundation::NSNotFound as usize {
                        if let Some(m) = rows.get(cur) {
                            ids.push(m.entry.id);
                        }
                        cur = indices.indexGreaterThanIndex(cur);
                    }
                    if !ids.is_empty() {
                        send_del(Message::RemoveFromQueue(ids));
                    }
                }
            }));
        }
        {
            let send_sp = send.clone();
            *queue_table.ivars().on_space.borrow_mut() = Some(Box::new(move || {
                send_sp(Message::PlayPause);
            }));
        }
        {
            let qc_weak = Weak::from_retained(&queue_card);
            *queue_table.ivars().on_focus.borrow_mut() = Some(Box::new(move |focused| {
                if let Some(qc) = qc_weak.load() {
                    qc.set_focus_ring(focused);
                    if focused {
                        qc.scrollRectToVisible(qc.bounds());
                    }
                }
            }));
        }
        {
            let tv_weak = Weak::from_retained(&queue_table);
            let qd_weak = Weak::from_retained(&queue_delegate);
            let mt_weak = Weak::from_retained(&menu_target);
            *queue_table.ivars().on_context_menu.borrow_mut() = Some(Box::new(move |row| {
                let (Some(tv), Some(qd), Some(mt)) =
                    (tv_weak.load(), qd_weak.load(), mt_weak.load())
                else {
                    return None;
                };
                if row < 0 {
                    return None;
                }
                let indices = tv.selectedRowIndexes();
                let rows = qd.ivars().rows.borrow();
                let mut songs = Vec::new();
                let mut ids = Vec::new();
                let mut cur = indices.firstIndex();
                while cur != objc2_foundation::NSNotFound as usize {
                    if let Some(m) = rows.get(cur) {
                        songs.push(m.entry.song.clone());
                        ids.push(m.entry.id);
                    }
                    cur = indices.indexGreaterThanIndex(cur);
                }
                if ids.is_empty() {
                    return None;
                }
                let first_vid = songs.first().map(|s| s.video_id.clone());
                *mt.ivars().target_songs.borrow_mut() = songs;
                *mt.ivars().target_entry_ids.borrow_mut() = ids;
                *mt.ivars().target_video.borrow_mut() = first_vid;
                Some(build_queue_context_menu(mtm, &mt, true))
            }));
        }

        // Header more button menu
        {
            let more_weak = Weak::from_retained(&more_btn);
            let mt_weak = Weak::from_retained(&menu_target);
            let song_ref = current_song.clone();
            let id_ref = current_entry_id.clone();
            more_btn.set_on_click(move || {
                let (Some(btn), Some(mt), Some(song), Some(eid)) = (
                    more_weak.load(),
                    mt_weak.load(),
                    song_ref.borrow().clone(),
                    *id_ref.borrow(),
                ) else {
                    return;
                };
                *mt.ivars().target_video.borrow_mut() = Some(song.video_id.clone());
                *mt.ivars().target_songs.borrow_mut() = vec![song];
                *mt.ivars().target_entry_ids.borrow_mut() = vec![eid];
                let menu = build_queue_context_menu(mtm, &mt, false);
                let bounds = btn.bounds();
                menu.popUpMenuPositioningItem_atLocation_inView(
                    None,
                    NSPoint::new(0.0, bounds.size.height + 4.0),
                    Some(&btn),
                );
            });
        }

        Self {
            view,
            header_title,
            more_btn,
            close_btn,
            embed_box,
            artwork,
            art_cache,
            quality_label,
            placeholder,
            placeholder_icon,
            placeholder_label,
            lower_scroll,
            lower_doc,
            title_label,
            subtitle_label,
            add_btn,
            notice_card,
            notice_icon,
            notice_title,
            notice_sub,
            notice_skip_btn,
            notice_yt_btn,
            queue_card,
            queue_divider,
            queue_header_label,
            queue_clear_btn,
            queue_scroll,
            queue_table,
            queue_delegate,
            menu_target,
            current_song,
            current_entry_id,
            notice_video_id,
            last_current_id: Cell::new(None),
            last_rows: RefCell::new(Vec::new()),
            has_notice: Cell::new(false),
            notice_is_blocked: Cell::new(false),
            write_enabled: Cell::new(true),
            last_increase_contrast: Cell::new(increase_contrast()),
            last_reduce_motion: Cell::new(reduce_motion()),
            was_hidden: Cell::new(true),
        }
    }

    pub fn selected_queue_entries(&self) -> (Vec<EntryId>, Vec<Song>) {
        let indices = self.queue_table.selectedRowIndexes();
        let rows = self.queue_delegate.ivars().rows.borrow();
        let mut ids = Vec::new();
        let mut songs = Vec::new();
        let mut cur = indices.firstIndex();
        while cur != objc2_foundation::NSNotFound as usize {
            if let Some(m) = rows.get(cur) {
                ids.push(m.entry.id);
                songs.push(m.entry.song.clone());
            }
            cur = indices.indexGreaterThanIndex(cur);
        }
        (ids, songs)
    }

    fn stop_visible_equalizers(&self) {
        let count = self.queue_table.numberOfRows();
        for r in 0..count {
            if let Some(view) = self.queue_table.viewAtColumn_row_makeIfNecessary(0, r, false) {
                if let Ok(cell) = view.downcast::<QueueCellView>() {
                    cell.ivars().eq.stop_timer();
                }
            }
        }
    }

    fn rebind_visible_cells(&self) {
        let rows = self.queue_delegate.ivars().rows.borrow();
        let count = rows.len() as isize;
        for r in 0..count {
            if let Some(view) = self.queue_table.viewAtColumn_row_makeIfNecessary(0, r, false) {
                if let Ok(cell) = view.downcast::<QueueCellView>() {
                    if let Some(model) = rows.get(r as usize) {
                        cell.bind(model, self.queue_table.isRowSelected(r));
                    }
                }
            }
        }
    }

    pub fn layout(&self) {
        let bounds = self.view.bounds();
        let w = bounds.size.width;
        let h = bounds.size.height;
        if w <= 0.0 || h <= 0.0 {
            return;
        }

        // 1. Header (56 pt)
        self.header_title.setFrame(NSRect::new(
            NSPoint::new(16.0, 19.0),
            NSSize::new((w - 104.0).max(60.0), 19.0),
        ));
        self.more_btn
            .setFrame(NSRect::new(NSPoint::new(w - 84.0, 12.0), NSSize::new(32.0, 32.0)));
        self.close_btn
            .setFrame(NSRect::new(NSPoint::new(w - 46.0, 12.0), NSSize::new(32.0, 32.0)));

        // 2. Square album artwork, capped so the queue keeps room on short windows
        let embed_w = (w - 32.0).max(200.0);
        let embed_h = embed_w.min((h * 0.42).floor()).max(160.0);
        let embed_y = 56.0;
        let embed_box_rect = NSRect::new(NSPoint::new(16.0, embed_y), NSSize::new(embed_w, embed_h));
        if self.embed_box.frame() != embed_box_rect {
            self.embed_box.setFrame(embed_box_rect);
        }
        let inner_embed_rect = NSRect::new(NSPoint::ZERO, NSSize::new(embed_w, embed_h));
        let art_rect = NSRect::new(
            NSPoint::new(((embed_w - embed_h) * 0.5).floor(), 0.0),
            NSSize::new(embed_h, embed_h),
        );
        if self.artwork.frame() != art_rect {
            self.artwork.setFrame(art_rect);
        }
        if self.placeholder.frame() != inner_embed_rect {
            self.placeholder.setFrame(inner_embed_rect);
        }
        self.placeholder_icon.setFrame(NSRect::new(
            NSPoint::new((embed_w - 40.0) * 0.5, embed_h * 0.5 - 32.0),
            NSSize::new(40.0, 40.0),
        ));
        self.placeholder_label.setFrame(NSRect::new(
            NSPoint::new(16.0, embed_h * 0.5 + 14.0),
            NSSize::new((embed_w - 32.0).max(40.0), 22.0),
        ));

        // 3. Lower scroll region
        let lower_y = embed_y + embed_h + 12.0;
        let avail_lower_h = (h - lower_y - 12.0).max(0.0);
        let content_w = (w - 32.0).max(200.0);

        let lower_rect = NSRect::new(
            NSPoint::new(16.0, lower_y),
            NSSize::new(content_w, avail_lower_h),
        );
        if self.lower_scroll.frame() != lower_rect {
            self.lower_scroll.setFrame(lower_rect);
        }

        let has_current = self.current_song.borrow().is_some();
        let mut cy = 0.0;

        if has_current {
            let add_space = if self.write_enabled.get() { 42.0 } else { 0.0 };
            let title_w = (content_w - add_space).max(80.0);
            self.title_label
                .setFrame(NSRect::new(NSPoint::new(0.0, cy), NSSize::new(title_w, 28.0)));
            self.subtitle_label.setFrame(NSRect::new(
                NSPoint::new(0.0, cy + 30.0),
                NSSize::new(title_w, 20.0),
            ));
            self.add_btn.setFrame(NSRect::new(
                NSPoint::new(content_w - 32.0, cy + 8.0),
                NSSize::new(32.0, 32.0),
            ));
            cy += 58.0;
            if !self.quality_label.isHidden() {
                self.quality_label
                    .setFrame(NSRect::new(NSPoint::new(0.0, cy - 4.0), NSSize::new(title_w, 16.0)));
                cy += 16.0;
            }
        }

        if self.has_notice.get() {
            let text_w = (content_w - 52.0).max(60.0);
            let title_h = self
                .notice_title
                .sizeThatFits(NSSize::new(text_w, 400.0))
                .height
                .ceil()
                .max(18.0);
            let nh = if self.notice_is_blocked.get() {
                let btn_y = 10.0 + title_h + 6.0;
                self.notice_title.setFrame(NSRect::new(
                    NSPoint::new(40.0, 10.0),
                    NSSize::new(text_w, title_h),
                ));
                self.notice_skip_btn.setFrame(NSRect::new(
                    NSPoint::new(40.0, btn_y),
                    NSSize::new(66.0, 26.0),
                ));
                self.notice_yt_btn.setFrame(NSRect::new(
                    NSPoint::new(114.0, btn_y),
                    NSSize::new(134.0, 26.0),
                ));
                btn_y + 26.0 + 10.0
            } else {
                let sub_h = self
                    .notice_sub
                    .sizeThatFits(NSSize::new(text_w, 400.0))
                    .height
                    .ceil()
                    .max(16.0);
                self.notice_title.setFrame(NSRect::new(
                    NSPoint::new(40.0, 8.0),
                    NSSize::new(text_w, title_h),
                ));
                self.notice_sub.setFrame(NSRect::new(
                    NSPoint::new(40.0, 8.0 + title_h + 2.0),
                    NSSize::new(text_w, sub_h),
                ));
                8.0 + title_h + 2.0 + sub_h + 8.0
            };
            self.notice_card.setFrame(NSRect::new(
                NSPoint::new(0.0, cy),
                NSSize::new(content_w, nh),
            ));
            self.notice_icon
                .setFrame(NSRect::new(NSPoint::new(11.0, 11.0), NSSize::new(22.0, 22.0)));
            cy += nh + 10.0;
        }

        // 1 pt divider separating metadata/notices from the Queue section
        self.queue_divider
            .setFrame(NSRect::new(NSPoint::new(0.0, cy), NSSize::new(content_w, 1.0)));
        cy += 8.0;

        // Queue card fills remaining height (or at least 2 rows when cramped so lower_scroll scrolls as a unit)
        let min_queue_card_h = 44.0 + 98.0 + 8.0;
        let qh = (avail_lower_h - cy).max(min_queue_card_h);
        self.queue_card.setFrame(NSRect::new(
            NSPoint::new(0.0, cy),
            NSSize::new(content_w, qh),
        ));
        self.queue_header_label.setFrame(NSRect::new(
            NSPoint::new(12.0, 14.0),
            NSSize::new((content_w - 84.0).max(60.0), 19.0),
        ));
        self.queue_clear_btn.setFrame(NSRect::new(
            NSPoint::new(content_w - 64.0, 9.0),
            NSSize::new(54.0, 28.0),
        ));
        let qscroll_rect = NSRect::new(
            NSPoint::new(4.0, 44.0),
            NSSize::new((content_w - 8.0).max(40.0), (qh - 48.0).max(0.0)),
        );
        if self.queue_scroll.frame() != qscroll_rect {
            self.queue_scroll.setFrame(qscroll_rect);
        }
        let target_col_w = (content_w - 14.0).max(40.0);
        if let Some(col) = self.queue_table.tableColumns().firstObject() {
            if (col.width() - target_col_w).abs() > 0.5 {
                col.setWidth(target_col_w);
            }
        }

        let total_doc_h = (cy + qh).max(avail_lower_h);
        let doc_rect = NSRect::new(NSPoint::ZERO, NSSize::new(content_w, total_doc_h));
        if self.lower_doc.frame() != doc_rect {
            self.lower_doc.setFrame(doc_rect);
        }
    }

    pub fn render(&self, app: &App) {
        self.write_enabled.set(app.write_enabled);
        let visible = app.player.column_visible;
        self.view.setHidden(!visible);

        let cur_contrast = increase_contrast();
        let cur_motion = reduce_motion();
        let ax_opts_changed = cur_contrast != self.last_increase_contrast.replace(cur_contrast)
            || cur_motion != self.last_reduce_motion.replace(cur_motion);
        if ax_opts_changed {
            self.header_title.setTextColor(Some(&color_text()));
            self.queue_divider.set_background(Some(color_divider()));
            if let Some(img) = symbol_with_color(
                "music.note",
                32.0,
                unsafe { NSFontWeightSemibold },
                &color_subdued(),
            ) {
                self.placeholder_icon.setImage(Some(&img));
            }
            if let Some(img) = symbol_with_color(
                "exclamationmark.triangle.fill",
                17.0,
                unsafe { NSFontWeightSemibold },
                &color_subdued(),
            ) {
                self.notice_icon.setImage(Some(&img));
            }
        }

        // Placeholder until a song is loaded, then its artwork
        let show_placeholder = app.queue.is_empty() || !app.player.loaded;
        self.placeholder.setHidden(!show_placeholder);
        self.artwork.setHidden(show_placeholder);
        if !show_placeholder {
            let url = app
                .now_playing()
                .and_then(|e| e.song.thumbnail_url.as_deref());
            self.art_cache
                .bind_art_sized(&self.artwork, url, 1088, ArtFallbackKind::Song);
        }
        match app.player.stream_label.as_deref() {
            Some(label) if !show_placeholder => {
                self.quality_label.setStringValue(&NSString::from_str(label));
                self.quality_label.setTextColor(Some(&color_subdued()));
                self.quality_label.setHidden(false);
            }
            _ => self.quality_label.setHidden(true),
        }
        if show_placeholder {
            let msg = if app.queue.is_empty() {
                "Nothing playing"
            } else {
                "Press play to start"
            };
            self.placeholder_label
                .setStringValue(&NSString::from_str(msg));
            self.placeholder_label.setTextColor(Some(&color_subdued()));
        }

        // Update menu target capabilities
        {
            let mt = self.menu_target.ivars();
            mt.write_enabled.set(app.write_enabled);
            mt.can_write.set(app.can_write_playlists());
            *mt.writable_playlists.borrow_mut() = app
                .writable_playlists()
                .into_iter()
                .cloned()
                .collect();
        }

        // Current song title block
        if let Some(entry) = app.now_playing() {
            *self.current_song.borrow_mut() = Some(entry.song.clone());
            *self.current_entry_id.borrow_mut() = Some(entry.id);
            self.more_btn.setEnabled(true);
            self.title_label.setHidden(false);
            self.subtitle_label.setHidden(false);
            self.add_btn.setHidden(!app.write_enabled);
            self.add_btn.setEnabled(app.can_write_playlists());

            self.title_label
                .setStringValue(&NSString::from_str(&entry.song.title));
            self.title_label.setTextColor(Some(&color_text()));
            let artists = if entry.song.artists.is_empty() {
                "Unknown artist".to_string()
            } else {
                entry.song.artists.join(", ")
            };
            self.subtitle_label
                .setStringValue(&NSString::from_str(&artists));
            self.subtitle_label.setTextColor(Some(&color_subdued()));
        } else {
            *self.current_song.borrow_mut() = None;
            *self.current_entry_id.borrow_mut() = None;
            self.more_btn.setEnabled(false);
            self.title_label.setHidden(true);
            self.subtitle_label.setHidden(true);
            self.add_btn.setHidden(true);
        }

        // Notice card
        match &app.player.notice {
            Some(PlayerNotice::Unplayable { video_id, message }) => {
                self.has_notice.set(true);
                self.notice_is_blocked.set(true);
                self.notice_card.setHidden(false);
                self.notice_title.setStringValue(&NSString::from_str(message));
                self.notice_title.setTextColor(Some(&color_text()));
                self.notice_sub.setHidden(true);
                self.notice_skip_btn.setHidden(false);
                self.notice_skip_btn.setEnabled(app.can_next());
                self.notice_yt_btn.setHidden(false);
                *self.notice_video_id.borrow_mut() = Some(video_id.clone());
            }
            None => {
                self.has_notice.set(false);
                self.notice_is_blocked.set(false);
                self.notice_card.setHidden(true);
                *self.notice_video_id.borrow_mut() = None;
            }
        }

        // Queue card
        let entries = app.queue.entries();
        let q_header = format!("Queue · {}", entries.len());
        self.queue_header_label
            .setStringValue(&NSString::from_str(&q_header));
        self.queue_header_label.setTextColor(Some(&color_text()));
        self.queue_clear_btn.setEnabled(!entries.is_empty());

        let cur_id = app.queue.current_id();
        let is_playing = matches!(
            app.player.status,
            PlaybackStatus::Playing | PlaybackStatus::Buffering
        );
        let models: Vec<QueueRowModel> = entries
            .iter()
            .map(|e| QueueRowModel {
                entry: e.clone(),
                is_current: cur_id == Some(e.id),
                is_played: app.queue.is_played(e.id),
                is_playing: cur_id == Some(e.id) && is_playing,
            })
            .collect();

        if !visible {
            self.was_hidden.set(true);
            self.stop_visible_equalizers();
        }

        let rows_changed = *self.last_rows.borrow() != models;
        if rows_changed || ax_opts_changed {
            let selected_ids: Vec<EntryId> = {
                let prev_rows = self.queue_delegate.ivars().rows.borrow();
                let indices = self.queue_table.selectedRowIndexes();
                let mut ids = Vec::new();
                let mut cur = indices.firstIndex();
                while cur != objc2_foundation::NSNotFound as usize {
                    if let Some(m) = prev_rows.get(cur) {
                        ids.push(m.entry.id);
                    }
                    cur = indices.indexGreaterThanIndex(cur);
                }
                ids
            };

            self.stop_visible_equalizers();
            *self.last_rows.borrow_mut() = models.clone();
            *self.queue_delegate.ivars().rows.borrow_mut() = models.clone();
            self.queue_table.reloadData();

            if !selected_ids.is_empty() {
                let restore = NSMutableIndexSet::indexSet();
                for (idx, m) in models.iter().enumerate() {
                    if selected_ids.contains(&m.entry.id) {
                        restore.addIndex(idx);
                    }
                }
                if restore.count() > 0 {
                    self.queue_table
                        .selectRowIndexes_byExtendingSelection(&restore, false);
                }
            }
            if visible {
                self.was_hidden.set(false);
            }
        } else if visible && self.was_hidden.replace(false) {
            self.rebind_visible_cells();
        }

        if cur_id != self.last_current_id.get() {
            self.last_current_id.set(cur_id);
            if let Some(cid) = cur_id {
                if let Some(row_idx) = entries.iter().position(|e| e.id == cid) {
                    self.queue_table.scrollRowToVisible(row_idx as isize);
                }
            }
        }

        self.layout();
    }
}

fn build_queue_context_menu(
    mtm: MainThreadMarker,
    target: &QueueMenuTarget,
    include_play: bool,
) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    if let Some(dark) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
        let _: () = unsafe { msg_send![&*menu, setAppearance: Some(&*dark)] };
    }

    if include_play {
        let play = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                ns_string!("Play Now"),
                Some(sel!(playSelected:)),
                ns_string!(""),
            )
        };
        if let Some(img) = symbol_image_semibold("play.fill", 13.0) {
            play.setImage(Some(&img));
        }
        unsafe { play.setTarget(Some(target)) };
        menu.addItem(&play);
    }

    if target.ivars().write_enabled.get() {
        let add_item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                ns_string!("Add to Playlist"),
                None,
                ns_string!(""),
            )
        };
        if let Some(img) = symbol_image_semibold("plus.circle", 13.0) {
            add_item.setImage(Some(&img));
        }
        let can_write = target.ivars().can_write.get();
        add_item.setEnabled(can_write);
        if can_write {
            let sub = NSMenu::new(mtm);
            sub.setAutoenablesItems(false);
            if let Some(dark) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
                let _: () = unsafe { msg_send![&*sub, setAppearance: Some(&*dark)] };
            }
            let playlists = target.ivars().writable_playlists.borrow();
            for (idx, pl) in playlists.iter().enumerate() {
                let pitem = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(&pl.title),
                        Some(sel!(addToSpecificPlaylist:)),
                        ns_string!(""),
                    )
                };
                pitem.setTag(idx as isize);
                if let Some(img) = symbol_image_semibold("music.note.list", 13.0) {
                    pitem.setImage(Some(&img));
                }
                unsafe { pitem.setTarget(Some(target)) };
                sub.addItem(&pitem);
            }
            if !playlists.is_empty() {
                sub.addItem(&NSMenuItem::separatorItem(mtm));
            }
            let new_item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    ns_string!("New Playlist…"),
                    Some(sel!(newPlaylistWithSongs:)),
                    ns_string!(""),
                )
            };
            if let Some(img) = symbol_image_semibold("plus", 13.0) {
                new_item.setImage(Some(&img));
            }
            unsafe { new_item.setTarget(Some(target)) };
            sub.addItem(&new_item);
            add_item.setSubmenu(Some(&sub));
        }
        menu.addItem(&add_item);
    }

    let remove = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Remove from Queue"),
            Some(sel!(removeSelected:)),
            ns_string!(""),
        )
    };
    if let Some(img) = symbol_image_semibold("trash", 13.0) {
        remove.setImage(Some(&img));
    }
    unsafe { remove.setTarget(Some(target)) };
    menu.addItem(&remove);

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    let yt = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Open on YouTube"),
            Some(sel!(openOnYouTube:)),
            ns_string!(""),
        )
    };
    if let Some(img) = symbol_image_semibold("arrow.up.right.square", 13.0) {
        yt.setImage(Some(&img));
    }
    unsafe { yt.setTarget(Some(target)) };
    menu.addItem(&yt);

    menu
}
