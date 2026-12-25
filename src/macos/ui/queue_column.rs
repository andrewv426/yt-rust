use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceNameDarkAqua, NSBezierPath, NSColor, NSControl,
    NSControlTextEditingDelegate, NSEvent, NSFocusRingType, NSMenu, NSMenuItem, NSResponder,
    NSTableColumn, NSTableRowView, NSTableView, NSTableViewColumnAutoresizingStyle,
    NSTableViewDataSource, NSTableViewDelegate, NSTableViewStyle, NSTextField, NSTrackingArea,
    NSTrackingAreaOptions, NSUserInterfaceItemIdentification, NSView,
    NSViewBoundsDidChangeNotification,
};
use objc2_foundation::{
    NSIndexSet, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize, NSString, ns_string,
};

use crate::app::{Message, NewPlaylistSource, PlaylistSummary};
use crate::model::{EntryId, Song, VideoId};
use crate::queue::QueueEntry;

use super::theme::{
    EqualizerView, color_accent, color_row_hover, color_row_selected, color_subdued,
    color_subdued_selected, color_text, font_medium, font_regular, format_accessible_duration,
    inset_rect, install_tracking_area, make_label, symbol_image_semibold, table_hovered_row,
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct QueueRowModel {
    pub entry: QueueEntry,
    pub is_current: bool,
    pub is_played: bool,
    pub is_playing: bool,
}

impl QueueRowModel {
    pub fn ax_description(&self) -> String {
        let mut parts = Vec::new();
        if self.is_current {
            parts.push("Now playing".to_string());
        }
        parts.push(self.entry.song.title.clone());
        if !self.entry.song.artists.is_empty() {
            parts.push(self.entry.song.artist_names());
        }
        if let Some(album) = self.entry.song.album_name() {
            parts.push(album.to_string());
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
    pub(super) eq: Retained<EqualizerView>,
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

    pub(super) fn bind(&self, row: &QueueRowModel, is_selected: bool) {
        self.ivars()
            .title
            .setStringValue(&NSString::from_str(&row.entry.song.title));
        let artists = if row.entry.song.artists.is_empty() {
            "Unknown artist".to_string()
        } else {
            row.entry.song.artist_names()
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
    pub(super) mtm: MainThreadMarker,
    pub(super) rows: RefCell<Vec<QueueRowModel>>,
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
    pub(super) on_activate: RefCell<Option<Box<dyn Fn()>>>,
    pub(super) on_delete: RefCell<Option<Box<dyn Fn()>>>,
    pub(super) on_space: RefCell<Option<Box<dyn Fn()>>>,
    pub(super) on_focus: RefCell<Option<Box<dyn Fn(bool)>>>,
    pub(super) on_context_menu: RefCell<Option<Box<dyn Fn(isize) -> Option<Retained<NSMenu>>>>>,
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
    pub(super) fn new(mtm: MainThreadMarker) -> Retained<Self> {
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
    pub(super) send: Rc<dyn Fn(Message)>,
    pub(super) write_enabled: Cell<bool>,
    pub(super) can_write: Cell<bool>,
    pub(super) writable_playlists: RefCell<Vec<PlaylistSummary>>,
    pub(super) target_songs: RefCell<Vec<Song>>,
    pub(super) target_entry_ids: RefCell<Vec<EntryId>>,
    pub(super) target_video: RefCell<Option<VideoId>>,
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

pub(super) fn build_queue_context_menu(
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
