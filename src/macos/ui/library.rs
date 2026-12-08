use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSBezierPath, NSColor, NSControl, NSControlSize,
    NSControlTextEditingDelegate, NSEvent, NSFontWeightSemibold, NSImageView, NSProgressIndicator,
    NSResponder, NSScrollView, NSTableColumn, NSTableRowView, NSTableView, NSTableViewDataSource,
    NSTableViewDelegate, NSTextAlignment, NSTextField, NSTrackingArea, NSTrackingAreaOptions,
    NSUserInterfaceItemIdentification, NSView, NSViewBoundsDidChangeNotification,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize, NSString, ns_string,
};

use crate::app::{AccountState, App, Message, NewPlaylistSource, PlaylistSummary, PlaylistsLoadState, SidebarSelection};

use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::theme::{
    ActionButton, ButtonStyle, SurfaceView, color_elevated, color_highlight, color_muted,
    color_row_hover, color_subdued, color_surface, color_text, color_tile_bg,
    font_medium, font_regular, font_semibold, increase_contrast, inset_rect, install_tracking_area,
    make_label, make_spinner, make_wrapping_label, symbol_with_color, table_hovered_row,
};

#[derive(Clone, PartialEq, Eq)]
struct LibraryRowModel {
    summary: PlaylistSummary,
    selected: bool,
    pending_edits: bool,
}

pub struct LibraryRowViewIvars {
    hovered: Cell<bool>,
    selected: Cell<bool>,
}

impl Default for LibraryRowViewIvars {
    fn default() -> Self {
        Self {
            hovered: Cell::new(false),
            selected: Cell::new(false),
        }
    }
}

define_class!(
    #[unsafe(super(NSTableRowView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = LibraryRowViewIvars]
    pub struct LibraryRowView;

    impl LibraryRowView {
        #[unsafe(method(drawSelectionInRect:))]
        fn draw_selection_in_rect(&self, _dirty_rect: NSRect) {
            // Selection drawn in drawBackgroundInRect so rail & expanded match cleanly
        }

        #[unsafe(method(drawBackgroundInRect:))]
        fn draw_background_in_rect(&self, _dirty_rect: NSRect) {
            let bounds = inset_rect(self.bounds(), 4.0, 2.0);
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 6.0, 6.0);
            if self.ivars().selected.get() || self.isSelected() {
                color_highlight().setFill();
                path.fill();
            } else if self.ivars().hovered.get() {
                color_row_hover().setFill();
                path.fill();
            }
        }
    }
);

impl LibraryRowView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(LibraryRowViewIvars::default());
        let v: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        v.setSelectionHighlightStyle(objc2_app_kit::NSTableViewSelectionHighlightStyle::None);
        v
    }

    fn set_hovered(&self, hovered: bool) {
        if self.ivars().hovered.replace(hovered) == hovered {
            return;
        }
        self.setNeedsDisplay(true);
    }
}

pub struct LibraryCellIvars {
    art: Retained<ArtView>,
    title: Retained<NSTextField>,
    subtitle: Retained<NSTextField>,
    lock_icon: Retained<NSImageView>,
    spinner: Retained<NSProgressIndicator>,
    rail: Cell<bool>,
    has_lock: Cell<bool>,
    has_spinner: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = LibraryCellIvars]
    pub struct LibraryCellView;

    impl LibraryCellView {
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

impl LibraryCellView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let art = ArtView::new(mtm, 4.0);
        let title = make_label(mtm, "", &font_medium(14.0), &color_text());
        let subtitle = make_label(mtm, "", &font_regular(13.0), &color_subdued());
        let lock_icon = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "lock.fill",
            13.0,
            unsafe { NSFontWeightSemibold },
            &color_muted(),
        ) {
            lock_icon.setImage(Some(&img));
        }
        lock_icon.setAccessibilityElement(false);
        lock_icon.setHidden(true);

        let spinner = make_spinner(mtm, NSControlSize::Small);
        spinner.setHidden(true);

        let ivars = LibraryCellIvars {
            art: art.clone(),
            title: title.clone(),
            subtitle: subtitle.clone(),
            lock_icon: lock_icon.clone(),
            spinner: spinner.clone(),
            rail: Cell::new(false),
            has_lock: Cell::new(false),
            has_spinner: Cell::new(false),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        let cell: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(260.0, 64.0))]
        };
        cell.addSubview(&art);
        cell.addSubview(&title);
        cell.addSubview(&subtitle);
        cell.addSubview(&lock_icon);
        cell.addSubview(&spinner);
        cell
    }

    fn bind(&self, row: &LibraryRowModel, rail: bool, art_cache: &ArtCache) {
        self.ivars().rail.set(rail);
        self.ivars().has_lock.set(!row.summary.writable);
        self.ivars().has_spinner.set(row.pending_edits);

        art_cache.bind_art(
            &self.ivars().art,
            row.summary.thumbnail_url.as_deref(),
            ArtFallbackKind::Playlist,
        );
        self.ivars()
            .title
            .setStringValue(&NSString::from_str(&row.summary.title));
        self.ivars().title.setTextColor(Some(&color_text()));
        let sub = format!("Playlist · {}", row.summary.privacy.label());
        self.ivars()
            .subtitle
            .setStringValue(&NSString::from_str(&sub));
        self.ivars()
            .subtitle
            .setTextColor(Some(&color_subdued()));

        let ax_id = format!("library.playlist.{}", row.summary.id.0);
        self.setAccessibilityIdentifier(Some(&NSString::from_str(&ax_id)));
        let ax_label = format!(
            "{}, Playlist, {}",
            row.summary.title,
            row.summary.privacy.label()
        );
        self.setAccessibilityLabel(Some(&NSString::from_str(&ax_label)));
        self.setToolTip(Some(&NSString::from_str(&row.summary.title)));

        if row.pending_edits && !rail {
            self.ivars().spinner.setHidden(false);
            unsafe { self.ivars().spinner.startAnimation(None) };
        } else {
            unsafe { self.ivars().spinner.stopAnimation(None) };
            self.ivars().spinner.setHidden(true);
        }

        self.ivars().lock_icon.setHidden(rail || row.summary.writable);
        self.ivars().title.setHidden(rail);
        self.ivars().subtitle.setHidden(rail);
        self.layout_children();
    }

    fn layout_children(&self) {
        let bounds = self.bounds();
        let w = bounds.size.width;
        let h = bounds.size.height;
        let rail = self.ivars().rail.get();
        if rail {
            let x = ((w - 48.0) * 0.5).max(4.0);
            let y = ((h - 48.0) * 0.5).max(2.0);
            self.ivars()
                .art
                .setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(48.0, 48.0)));
            return;
        }
        let art_y = ((h - 48.0) * 0.5).max(4.0);
        self.ivars()
            .art
            .setFrame(NSRect::new(NSPoint::new(10.0, art_y), NSSize::new(48.0, 48.0)));

        let mut trailing_x = w - 12.0;
        if self.ivars().has_spinner.get() {
            trailing_x -= 18.0;
            self.ivars().spinner.setFrame(NSRect::new(
                NSPoint::new(trailing_x, (h - 16.0) * 0.5),
                NSSize::new(16.0, 16.0),
            ));
            trailing_x -= 6.0;
        }
        if self.ivars().has_lock.get() {
            trailing_x -= 16.0;
            self.ivars().lock_icon.setFrame(NSRect::new(
                NSPoint::new(trailing_x, (h - 16.0) * 0.5),
                NSSize::new(16.0, 16.0),
            ));
            trailing_x -= 6.0;
        }
        let text_x = 68.0;
        let text_w = (trailing_x - text_x).max(40.0);
        self.ivars()
            .title
            .setFrame(NSRect::new(NSPoint::new(text_x, 14.0), NSSize::new(text_w, 17.0)));
        self.ivars().subtitle.setFrame(NSRect::new(
            NSPoint::new(text_x, 33.0),
            NSSize::new(text_w, 16.0),
        ));
    }
}

pub struct LibraryTableDelegateIvars {
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    art_cache: ArtCache,
    rows: RefCell<Vec<LibraryRowModel>>,
    rail: Cell<bool>,
    suppress_selection: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = LibraryTableDelegateIvars]
    pub struct LibraryTableDelegate;

    unsafe impl NSObjectProtocol for LibraryTableDelegate {}

    unsafe impl NSTableViewDataSource for LibraryTableDelegate {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows_in_table_view(&self, _table_view: &NSTableView) -> isize {
            self.ivars().rows.borrow().len() as isize
        }
    }

    unsafe impl NSControlTextEditingDelegate for LibraryTableDelegate {}

    unsafe impl NSTableViewDelegate for LibraryTableDelegate {
        #[unsafe(method_id(tableView:rowViewForRow:))]
        fn table_view_row_view_for_row(
            &self,
            _table_view: &NSTableView,
            row: isize,
        ) -> Option<Retained<NSTableRowView>> {
            let rv = LibraryRowView::new(self.ivars().mtm);
            if let Some(model) = usize::try_from(row).ok().and_then(|i| self.ivars().rows.borrow().get(i).cloned()) {
                rv.ivars().selected.set(model.selected);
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
            if self.ivars().rail.get() {
                56.0
            } else {
                64.0
            }
        }

        #[unsafe(method(tableView:didAddRowView:forRow:))]
        fn table_view_did_add_row_view_for_row(
            &self,
            table_view: &NSTableView,
            row_view: &NSTableRowView,
            row: isize,
        ) {
            if let (Some(tv), Some(rv)) = (
                table_view.downcast_ref::<LibraryTableView>(),
                row_view.downcast_ref::<LibraryRowView>(),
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
            if let Some(rv) = row_view.downcast_ref::<LibraryRowView>() {
                rv.set_hovered(false);
            }
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn table_view_selection_did_change(&self, notification: &NSNotification) {
            if self.ivars().suppress_selection.get() {
                return;
            }
            let Some(obj) = notification.object() else {
                return;
            };
            let Ok(tv) = obj.downcast::<NSTableView>() else {
                return;
            };
            let idx = tv.selectedRow();
            if let Some(model) = usize::try_from(idx).ok().and_then(|i| self.ivars().rows.borrow().get(i).cloned()) {
                (self.ivars().send)(Message::SelectSidebar(SidebarSelection::Playlist(
                    model.summary.id,
                )));
            } else if let Some(prev) = self.ivars().rows.borrow().iter().position(|r| r.selected) {
                // Keep the active playlist row selected in the table when clicking blank space
                self.ivars().suppress_selection.set(true);
                let iset = objc2_foundation::NSIndexSet::indexSetWithIndex(prev);
                tv.selectRowIndexes_byExtendingSelection(&iset, false);
                self.ivars().suppress_selection.set(false);
            }
        }
    }
);

impl LibraryTableDelegate {
    fn build_cell(&self, table_view: &NSTableView, row: isize) -> Option<Retained<NSView>> {
        let id = ns_string!("LibraryCell");
        let cell = if let Some(reused) =
            unsafe { table_view.makeViewWithIdentifier_owner(id, None) }
        {
            reused.downcast::<LibraryCellView>().ok()?
        } else {
            let created = LibraryCellView::new(self.ivars().mtm);
            created.setIdentifier(Some(id));
            created
        };
        if let Some(model) = usize::try_from(row).ok().and_then(|i| self.ivars().rows.borrow().get(i).cloned()) {
            cell.bind(&model, self.ivars().rail.get(), &self.ivars().art_cache);
        }
        Some(cell.into_super())
    }
}

pub struct LibraryTableIvars {
    on_activate: RefCell<Option<Box<dyn Fn()>>>,
    hovered_row: Cell<Option<isize>>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
}

define_class!(
    #[unsafe(super(NSTableView, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = LibraryTableIvars]
    pub struct LibraryTableView;

    impl LibraryTableView {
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
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }
    }
);

impl LibraryTableView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(LibraryTableIvars {
            on_activate: RefCell::new(None),
            hovered_row: Cell::new(None),
            tracking_area: RefCell::new(None),
        });
        let tv: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        tv.setHeaderView(None);
        tv.setBackgroundColor(&NSColor::clearColor());
        tv.setIntercellSpacing(NSSize::new(0.0, 2.0));
        tv.setAllowsMultipleSelection(false);
        tv.setAllowsEmptySelection(true);
        tv.setAllowsTypeSelect(false);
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
                    if let Ok(lrv) = rv.downcast::<LibraryRowView>() {
                        lrv.set_hovered(false);
                    }
                }
            }
        }
        if let Some(r) = next {
            if r >= 0 && r < count {
                if let Some(rv) = self.rowViewAtRow_makeIfNecessary(r, false) {
                    if let Ok(lrv) = rv.downcast::<LibraryRowView>() {
                        lrv.set_hovered(true);
                    }
                }
            }
        }
    }
}

pub struct LibraryPanel {
    send: Rc<dyn Fn(Message)>,
    pub view: Retained<SurfaceView>,
    pub toggle_btn: Retained<ActionButton>,
    title_label: Retained<NSTextField>,
    pub new_btn: Retained<ActionButton>,
    scroll_view: Retained<NSScrollView>,
    pub table_view: Retained<LibraryTableView>,
    table_delegate: Retained<LibraryTableDelegate>,
    card_view: Retained<SurfaceView>,
    card_title: Retained<NSTextField>,
    card_body: Retained<NSTextField>,
    card_spinner: Retained<NSProgressIndicator>,
    pub card_button: Retained<ActionButton>,
    skeleton_container: Retained<SurfaceView>,
    skeleton_tiles: Vec<(Retained<SurfaceView>, Retained<SurfaceView>, Retained<SurfaceView>)>,
    rail_mode: Cell<bool>,
    should_show_card: Cell<bool>,
    should_show_skeleton: Cell<bool>,
    card_spinning: Cell<bool>,
    last_increase_contrast: Cell<bool>,
    card_action_kind: RefCell<Option<CardActionKind>>,
    last_rows: RefCell<Vec<LibraryRowModel>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CardActionKind {
    Connect,
    CancelSignIn,
    RetryPlaylists,
    NewPlaylist,
}

impl LibraryPanel {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        art_cache: ArtCache,
        on_toggle_collapse: impl Fn() + 'static,
    ) -> Self {
        let view = SurfaceView::new(mtm);
        view.set_background(Some(color_surface()));
        view.set_corner_radius(8.0);
        view.setAccessibilityIdentifier(Some(ns_string!("library.panel")));

        let toggle_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        toggle_btn.set_symbol("sidebar.left", 16.0, "Collapse library");
        toggle_btn.setAccessibilityIdentifier(Some(ns_string!("library.toggle")));
        toggle_btn.set_on_click(on_toggle_collapse);

        let title_label = make_label(mtm, "Playlists", &font_semibold(15.0), &color_text());

        let new_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        new_btn.set_symbol("plus", 16.0, "New Playlist");
        new_btn.setAccessibilityIdentifier(Some(ns_string!("library.new")));
        let send_new = send.clone();
        new_btn.set_on_click(move || {
            send_new(Message::OpenNewPlaylistSheet {
                source: NewPlaylistSource::Standalone,
            });
        });

        let table_view = LibraryTableView::new(mtm);
        let col = NSTableColumn::initWithIdentifier(
            NSTableColumn::alloc(mtm),
            ns_string!("Playlist"),
        );
        col.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::AutoresizingMask);
        table_view.addTableColumn(&col);

        let delegate_ivars = LibraryTableDelegateIvars {
            mtm,
            send: send.clone(),
            art_cache: art_cache.clone(),
            rows: RefCell::new(Vec::new()),
            rail: Cell::new(false),
            suppress_selection: Cell::new(false),
        };
        let table_delegate: Retained<LibraryTableDelegate> = unsafe {
            msg_send![super(LibraryTableDelegate::alloc(mtm).set_ivars(delegate_ivars)), init]
        };
        let ds_proto: &ProtocolObject<dyn NSTableViewDataSource> =
            ProtocolObject::from_ref(&*table_delegate);
        let dl_proto: &ProtocolObject<dyn NSTableViewDelegate> =
            ProtocolObject::from_ref(&*table_delegate);
        unsafe {
            table_view.setDataSource(Some(ds_proto));
            table_view.setDelegate(Some(dl_proto));
        }

        let tv_weak = Weak::from_retained(&table_view);
        let td_weak = Weak::from_retained(&table_delegate);
        let send_enter = send.clone();
        *table_view.ivars().on_activate.borrow_mut() = Some(Box::new(move || {
            if let (Some(tv), Some(td)) = (tv_weak.load(), td_weak.load()) {
                let row = tv.selectedRow();
                if row >= 0 {
                    if let Some(m) = td.ivars().rows.borrow().get(row as usize) {
                        send_enter(Message::SelectSidebar(SidebarSelection::Playlist(
                            m.summary.id.clone(),
                        )));
                    }
                }
            }
        }));

        let scroll_view = NSScrollView::new(mtm);
        scroll_view.setDrawsBackground(false);
        scroll_view.setHasVerticalScroller(true);
        scroll_view.setHasHorizontalScroller(false);
        scroll_view.setAutohidesScrollers(true);
        scroll_view.setBorderType(objc2_app_kit::NSBorderType::NoBorder);
        scroll_view.setDocumentView(Some(&table_view));

        let card_view = SurfaceView::new(mtm);
        card_view.set_background(Some(color_elevated()));
        card_view.set_corner_radius(8.0);
        card_view.setAccessibilityIdentifier(Some(ns_string!("library.card")));
        card_view.setHidden(true);

        let card_title = make_wrapping_label(
            mtm,
            "Bring your YouTube playlists",
            &font_semibold(14.0),
            &color_text(),
            NSTextAlignment::Left,
        );
        let card_body = make_wrapping_label(
            mtm,
            "Connect your Google account to see and edit your playlists.",
            &font_regular(13.0),
            &color_subdued(),
            NSTextAlignment::Left,
        );
        let card_spinner = make_spinner(mtm, NSControlSize::Small);
        card_spinner.setHidden(true);

        let card_button = ActionButton::new(mtm, ButtonStyle::SolidPill);
        card_button.set_label_text("Connect Google Account");
        card_button.setAccessibilityIdentifier(Some(ns_string!("library.connect")));

        card_view.addSubview(&card_title);
        card_view.addSubview(&card_body);
        card_view.addSubview(&card_spinner);
        card_view.addSubview(&card_button);

        let skeleton_container = SurfaceView::new(mtm);
        skeleton_container.set_background(None);
        skeleton_container.setHidden(true);
        let mut skeleton_tiles = Vec::new();
        for _ in 0..3 {
            let tile = SurfaceView::new(mtm);
            tile.set_background(Some(color_tile_bg()));
            tile.set_corner_radius(4.0);
            let line1 = SurfaceView::new(mtm);
            line1.set_background(Some(color_tile_bg()));
            line1.set_corner_radius(4.0);
            let line2 = SurfaceView::new(mtm);
            line2.set_background(Some(color_tile_bg()));
            line2.set_corner_radius(4.0);
            skeleton_container.addSubview(&tile);
            skeleton_container.addSubview(&line1);
            skeleton_container.addSubview(&line2);
            skeleton_tiles.push((tile, line1, line2));
        }

        view.addSubview(&toggle_btn);
        view.addSubview(&title_label);
        view.addSubview(&new_btn);
        view.addSubview(&scroll_view);
        view.addSubview(&card_view);
        view.addSubview(&skeleton_container);

        Self {
            send,
            view,
            toggle_btn,
            title_label,
            new_btn,
            scroll_view,
            table_view,
            table_delegate,
            card_view,
            card_title,
            card_body,
            card_spinner,
            card_button,
            skeleton_container,
            skeleton_tiles,
            rail_mode: Cell::new(false),
            should_show_card: Cell::new(false),
            should_show_skeleton: Cell::new(false),
            card_spinning: Cell::new(false),
            last_increase_contrast: Cell::new(increase_contrast()),
            card_action_kind: RefCell::new(None),
            last_rows: RefCell::new(Vec::new()),
        }
    }

    pub fn set_rail_mode(&self, rail: bool) {
        if self.rail_mode.get() != rail {
            self.rail_mode.set(rail);
            self.table_delegate.ivars().rail.set(rail);
            self.toggle_btn.set_symbol(
                "sidebar.left",
                16.0,
                if rail {
                    "Expand library"
                } else {
                    "Collapse library"
                },
            );
            if rail {
                self.card_view.setHidden(true);
                self.skeleton_container.setHidden(true);
                unsafe { self.card_spinner.stopAnimation(None) };
            } else {
                self.card_view.setHidden(!self.should_show_card.get());
                self.skeleton_container.setHidden(!self.should_show_skeleton.get());
                if self.should_show_card.get() && self.card_spinning.get() {
                    self.card_spinner.setHidden(false);
                    unsafe { self.card_spinner.startAnimation(None) };
                }
            }
            self.table_view.reloadData();
            self.layout();
        }
    }

    pub fn layout(&self) {
        let bounds = self.view.bounds();
        let w = bounds.size.width;
        let h = bounds.size.height;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let rail = self.rail_mode.get();

        let body_top = if rail {
            self.title_label.setHidden(true);
            self.toggle_btn.setFrame(NSRect::new(
                NSPoint::new((w - 32.0) * 0.5, 12.0),
                NSSize::new(32.0, 32.0),
            ));
            if !self.new_btn.isHidden() {
                self.new_btn.setFrame(NSRect::new(
                    NSPoint::new((w - 32.0) * 0.5, 50.0),
                    NSSize::new(32.0, 32.0),
                ));
                90.0
            } else {
                54.0
            }
        } else {
            self.title_label.setHidden(false);
            self.toggle_btn
                .setFrame(NSRect::new(NSPoint::new(12.0, 12.0), NSSize::new(32.0, 32.0)));
            self.title_label.setFrame(NSRect::new(
                NSPoint::new(50.0, 19.0),
                NSSize::new((w - 102.0).max(40.0), 19.0),
            ));
            self.new_btn.setFrame(NSRect::new(
                NSPoint::new(w - 44.0, 12.0),
                NSSize::new(32.0, 32.0),
            ));
            56.0
        };

        let body_h = (h - body_top - 8.0).max(0.0);
        self.scroll_view.setFrame(NSRect::new(
            NSPoint::new(4.0, body_top),
            NSSize::new((w - 8.0).max(0.0), body_h),
        ));
        if let Some(col) = self.table_view.tableColumns().firstObject() {
            col.setWidth((w - 12.0).max(40.0));
        }

        if !self.card_view.isHidden() {
            let card_w = (w - 24.0).max(160.0);
            self.card_title.setFrame(NSRect::new(
                NSPoint::new(14.0, 14.0),
                NSSize::new(card_w - 28.0, 38.0),
            ));
            let title_sz = self.card_title.sizeThatFits(NSSize::new(card_w - 28.0, 200.0));
            let title_h = title_sz.height.ceil().max(20.0);
            self.card_title.setFrame(NSRect::new(
                NSPoint::new(14.0, 14.0),
                NSSize::new(card_w - 28.0, title_h),
            ));

            let mut y = 14.0 + title_h + 6.0;
            if !self.card_body.isHidden() {
                let body_sz = self.card_body.sizeThatFits(NSSize::new(card_w - 28.0, 200.0));
                let bh = body_sz.height.ceil().max(18.0);
                self.card_body.setFrame(NSRect::new(
                    NSPoint::new(14.0, y),
                    NSSize::new(card_w - 28.0, bh),
                ));
                y += bh + 14.0;
            }
            if !self.card_spinner.isHidden() {
                self.card_spinner
                    .setFrame(NSRect::new(NSPoint::new(14.0, y), NSSize::new(18.0, 18.0)));
                y += 26.0;
            }
            if !self.card_button.isHidden() {
                let btn_w = (card_w - 28.0).min(184.0);
                self.card_button.setFrame(NSRect::new(
                    NSPoint::new(14.0, y),
                    NSSize::new(btn_w, 32.0),
                ));
                y += 32.0 + 14.0;
            } else {
                y += 2.0;
            }
            self.card_view.setFrame(NSRect::new(
                NSPoint::new(12.0, body_top + 6.0),
                NSSize::new(card_w, y),
            ));
        }

        if !self.skeleton_container.isHidden() {
            self.skeleton_container.setFrame(NSRect::new(
                NSPoint::new(12.0, body_top + 6.0),
                NSSize::new((w - 24.0).max(0.0), 210.0),
            ));
            let sw = (w - 24.0).max(80.0);
            for (i, (tile, l1, l2)) in self.skeleton_tiles.iter().enumerate() {
                let y = (i as f64) * 64.0 + 4.0;
                tile.setFrame(NSRect::new(NSPoint::new(0.0, y), NSSize::new(48.0, 48.0)));
                l1.setFrame(NSRect::new(
                    NSPoint::new(60.0, y + 8.0),
                    NSSize::new((sw - 72.0).max(40.0), 14.0),
                ));
                l2.setFrame(NSRect::new(
                    NSPoint::new(60.0, y + 28.0),
                    NSSize::new(((sw - 72.0) * 0.65).max(30.0), 11.0),
                ));
            }
        }
    }

    pub fn render(&self, app: &App) {
        self.new_btn.setHidden(!app.write_enabled);
        self.new_btn.setEnabled(app.can_write_playlists());

        let cur_contrast = increase_contrast();
        let contrast_changed = self.last_increase_contrast.get() != cur_contrast;
        self.last_increase_contrast.set(cur_contrast);

        let rail = self.rail_mode.get();
        let playlists = app.playlists();
        let show_rows = matches!(app.account, AccountState::Connected { .. }) && !playlists.is_empty();

        if show_rows {
            self.scroll_view.setHidden(false);
            self.should_show_card.set(false);
            self.should_show_skeleton.set(false);
            self.card_spinning.set(false);
            self.card_view.setHidden(true);
            unsafe { self.card_spinner.stopAnimation(None) };
            self.skeleton_container.setHidden(true);

            let selected_pid = match &app.sidebar_selection {
                SidebarSelection::Playlist(pid) => Some(pid),
                SidebarSelection::Home | SidebarSelection::Search => None,
            };

            let new_models: Vec<LibraryRowModel> = playlists
                .iter()
                .map(|p| LibraryRowModel {
                    summary: p.clone(),
                    selected: selected_pid == Some(&p.id),
                    pending_edits: app.playlist_has_pending_edits(&p.id),
                })
                .collect();

            if *self.last_rows.borrow() != new_models || contrast_changed {
                *self.last_rows.borrow_mut() = new_models.clone();
                *self.table_delegate.ivars().rows.borrow_mut() = new_models.clone();
                self.table_delegate.ivars().suppress_selection.set(true);
                self.table_view.reloadData();
                if let Some(sel_idx) = new_models.iter().position(|r| r.selected) {
                    let iset = objc2_foundation::NSIndexSet::indexSetWithIndex(sel_idx);
                    self.table_view.selectRowIndexes_byExtendingSelection(&iset, false);
                } else {
                    unsafe { self.table_view.deselectAll(None) };
                }
                self.table_delegate.ivars().suppress_selection.set(false);
            }
        } else {
            self.scroll_view.setHidden(true);
            *self.last_rows.borrow_mut() = Vec::new();
            *self.table_delegate.ivars().rows.borrow_mut() = Vec::new();
            self.table_view.reloadData();

            match &app.account {
                AccountState::Connected {
                    playlists: PlaylistsLoadState::Loading { .. },
                    ..
                } => {
                    self.should_show_card.set(false);
                    self.should_show_skeleton.set(true);
                    self.card_spinning.set(false);
                }
                AccountState::Connected {
                    playlists: PlaylistsLoadState::Failed,
                    ..
                } => {
                    self.should_show_card.set(true);
                    self.should_show_skeleton.set(false);
                    self.set_card(
                        "Couldn’t load playlists",
                        Some("Check your connection."),
                        false,
                        Some(("Retry", CardActionKind::RetryPlaylists)),
                    );
                }
                AccountState::Connected {
                    playlists: PlaylistsLoadState::Loaded(_),
                    ..
                } => {
                    self.should_show_card.set(true);
                    self.should_show_skeleton.set(false);
                    let action = if app.write_enabled {
                        Some(("New Playlist", CardActionKind::NewPlaylist))
                    } else {
                        None
                    };
                    self.set_card(
                        "Create your first playlist",
                        Some("It’s private to you."),
                        false,
                        action,
                    );
                }
                AccountState::SignedOut => {
                    self.should_show_card.set(true);
                    self.should_show_skeleton.set(false);
                    self.set_card(
                        "Bring your YouTube playlists",
                        Some("Connect your Google account to see and edit your playlists."),
                        false,
                        Some(("Connect Google Account", CardActionKind::Connect)),
                    );
                }
                AccountState::SigningIn => {
                    self.should_show_card.set(true);
                    self.should_show_skeleton.set(false);
                    self.set_card(
                        "Finish signing in in your browser",
                        None,
                        true,
                        Some(("Cancel", CardActionKind::CancelSignIn)),
                    );
                }
                AccountState::TimedOut => {
                    self.should_show_card.set(true);
                    self.should_show_skeleton.set(false);
                    self.set_card(
                        "Sign-in timed out",
                        Some("The browser didn’t finish signing in."),
                        false,
                        Some(("Try Again", CardActionKind::Connect)),
                    );
                }
                AccountState::ReconnectRequired => {
                    self.should_show_card.set(true);
                    self.should_show_skeleton.set(false);
                    self.set_card(
                        "Reconnect your Google account",
                        Some("Your access expired or was removed."),
                        false,
                        Some(("Reconnect", CardActionKind::Connect)),
                    );
                }
            }

            if rail {
                self.card_view.setHidden(true);
                self.skeleton_container.setHidden(true);
                unsafe { self.card_spinner.stopAnimation(None) };
            } else {
                self.card_view.setHidden(!self.should_show_card.get());
                self.skeleton_container.setHidden(!self.should_show_skeleton.get());
            }
        }
        self.layout();
    }

    fn set_card(
        &self,
        title: &str,
        body: Option<&str>,
        spinning: bool,
        action: Option<(&str, CardActionKind)>,
    ) {
        self.card_spinning.set(spinning);
        self.card_view.setHidden(self.rail_mode.get());
        self.card_title.setStringValue(&NSString::from_str(title));
        self.card_title.setTextColor(Some(&color_text()));
        if let Some(b) = body {
            self.card_body.setHidden(false);
            self.card_body.setStringValue(&NSString::from_str(b));
            self.card_body.setTextColor(Some(&color_subdued()));
        } else {
            self.card_body.setHidden(true);
        }
        if spinning && !self.rail_mode.get() {
            self.card_spinner.setHidden(false);
            unsafe { self.card_spinner.startAnimation(None) };
        } else {
            unsafe { self.card_spinner.stopAnimation(None) };
            self.card_spinner.setHidden(true);
        }
        if let Some((btn_label, kind)) = action {
            self.card_button.setHidden(false);
            self.card_button.set_label_text(btn_label);
            if *self.card_action_kind.borrow() != Some(kind) {
                *self.card_action_kind.borrow_mut() = Some(kind);
                let send = self.send.clone();
                self.card_button.set_on_click(move || match kind {
                    CardActionKind::Connect => send(Message::StartSignIn),
                    CardActionKind::CancelSignIn => send(Message::CancelSignIn),
                    CardActionKind::RetryPlaylists => send(Message::RetryLoadPlaylists),
                    CardActionKind::NewPlaylist => send(Message::OpenNewPlaylistSheet {
                        source: NewPlaylistSource::Standalone,
                    }),
                });
            }
        } else {
            self.card_button.setHidden(true);
            *self.card_action_kind.borrow_mut() = None;
        }
    }
}
