use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceNameDarkAqua, NSBezierPath, NSButton, NSColor,
    NSCompositingOperation, NSControl, NSControlSize, NSControlTextEditingDelegate, NSEvent,
    NSFocusRingType, NSFontAttributeName, NSFontWeightRegular, NSForegroundColorAttributeName,
    NSImageView, NSLineBreakMode, NSMenu,
    NSMenuItem, NSMutableParagraphStyle, NSParagraphStyleAttributeName, NSProgressIndicator,
    NSResponder, NSScrollView, NSTableColumn, NSTableRowView, NSTableView, NSTableViewDataSource,
    NSTableViewDelegate, NSTableViewStyle, NSTextAlignment, NSTextField, NSTrackingArea,
    NSTrackingAreaOptions,
    NSUserInterfaceItemIdentification, NSView, NSViewBoundsDidChangeNotification,
};
use objc2_foundation::{
    NSAttributedStringKey, NSDictionary, NSNotification, NSNotificationCenter, NSPoint, NSRect,
    NSSize, NSString, ns_string,
};

use crate::app::{AccountState, App, Message, NewPlaylistSource, PlaylistSummary, PlaylistsLoadState, SidebarSelection};

use objc2_quartz_core::CAShapeLayer;

use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::theme::{
    ActionButton, ButtonStyle, SurfaceView, color_row_hover, color_subdued, color_text,
    color_tile_bg, font_medium, font_regular, increase_contrast, inset_rect, install_tracking_area,
    is_pointer_in_view, make_label, make_spinner, make_wrapping_label, symbol_with_color,
    table_hovered_row, update_focus_ring_layer,
};

pub struct AccountMenuTargetIvars {
    on_disconnect: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = AccountMenuTargetIvars]
    pub struct AccountMenuTarget;

    impl AccountMenuTarget {
        #[unsafe(method(disconnectClicked:))]
        fn disconnect_clicked(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_disconnect.borrow().as_ref() {
                cb();
            }
        }
    }
);

pub struct SidebarItemButtonIvars {
    symbol_name: RefCell<String>,
    symbol_size: Cell<f64>,
    label_text: RefCell<String>,
    hovered: Cell<bool>,
    focused: Cell<bool>,
    focus_layer: RefCell<Option<Retained<CAShapeLayer>>>,
    active: Cell<bool>,
    rail: Cell<bool>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    on_click: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SidebarItemButtonIvars]
    pub struct SidebarItemButton;

    impl SidebarItemButton {
        #[unsafe(method(handleClick:))]
        fn handle_click(&self, _sender: Option<&NSObject>) {
            if !self.isEnabled() {
                return;
            }
            if let Some(cb) = self.ivars().on_click.borrow().as_ref() {
                cb();
            }
        }

        // Let Space fall through to the Play/Pause menu item instead of pressing the button.
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let is_space = event
                .charactersIgnoringModifiers()
                .is_some_and(|c| c.to_string() == " ");
            if is_space {
                let mtm = MainThreadMarker::from(self);
                let handled = objc2_app_kit::NSApplication::sharedApplication(mtm)
                    .mainMenu()
                    .is_some_and(|menu| menu.performKeyEquivalent(event));
                if handled {
                    return;
                }
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            install_tracking_area(
                self,
                &self.ivars().tracking_area,
                NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveInKeyWindow,
            );
            let now_hovered = is_pointer_in_view(self);
            if self.ivars().hovered.replace(now_hovered) != now_hovered {
                NSView::setNeedsDisplay(self, true);
            }
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.ivars().hovered.set(true);
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovered.set(false);
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                self.ivars().focused.set(true);
                update_focus_ring_layer(self, &self.ivars().focus_layer, true, -3.0, 6.0);
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok {
                self.ivars().focused.set(false);
                update_focus_ring_layer(self, &self.ivars().focus_layer, false, -3.0, 6.0);
            }
            ok
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, new_size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: new_size] };
            update_focus_ring_layer(self, &self.ivars().focus_layer, self.ivars().focused.get(), -3.0, 6.0);
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            update_focus_ring_layer(self, &self.ivars().focus_layer, self.ivars().focused.get(), -3.0, 6.0);
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let bounds = self.bounds();
            let hovered = self.ivars().hovered.get() && self.isEnabled();
            let active = self.ivars().active.get();
            if hovered {
                let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 6.0, 6.0);
                color_row_hover().setFill();
                path.fill();
            }
            let fg = if active || hovered {
                color_text()
            } else {
                color_subdued()
            };
            let rail = self.ivars().rail.get();
            let sym = self.ivars().symbol_name.borrow();
            if let Some(img) = symbol_with_color(
                &sym,
                self.ivars().symbol_size.get(),
                unsafe { NSFontWeightRegular },
                &fg,
            ) {
                let sz = img.size();
                let dx = if rail {
                    (bounds.size.width - sz.width) * 0.5
                } else {
                    10.0 + (20.0 - sz.width) * 0.5
                };
                let dy = (bounds.size.height - sz.height) * 0.5;
                let rect = NSRect::new(NSPoint::new(dx, dy), sz);
                unsafe {
                    img.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                        rect,
                        NSRect::ZERO,
                        NSCompositingOperation::SourceOver,
                        1.0,
                        true,
                        None,
                    );
                }
            }
            if !rail {
                let text = self.ivars().label_text.borrow();
                if !text.is_empty() {
                    let ns_text = NSString::from_str(&text);
                    let font = if active { font_medium(13.0) } else { font_regular(13.0) };
                    let para = NSMutableParagraphStyle::new();
                    para.setAlignment(NSTextAlignment::Left);
                    para.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
                    let attrs: Retained<NSDictionary<NSAttributedStringKey, objc2::runtime::AnyObject>> = unsafe {
                        let keys: [&NSAttributedStringKey; 3] = [
                            NSFontAttributeName,
                            NSForegroundColorAttributeName,
                            NSParagraphStyleAttributeName,
                        ];
                        let vals: [&objc2::runtime::AnyObject; 3] = [
                            &*(&*font as *const objc2_app_kit::NSFont as *const objc2::runtime::AnyObject),
                            &*(&*fg as *const NSColor as *const objc2::runtime::AnyObject),
                            &*(&*para as *const NSMutableParagraphStyle as *const objc2::runtime::AnyObject),
                        ];
                        NSDictionary::from_slices(&keys, &vals)
                    };
                    let measured: NSSize =
                        unsafe { msg_send![&*ns_text, sizeWithAttributes: &*attrs] };
                    let x = 40.0;
                    let y = ((bounds.size.height - measured.height) * 0.5).round().max(0.0);
                    let draw_rect = NSRect::new(
                        NSPoint::new(x, y),
                        NSSize::new((bounds.size.width - x - 10.0).max(0.0), measured.height.ceil()),
                    );
                    let _: () = unsafe {
                        msg_send![&*ns_text, drawInRect: draw_rect, withAttributes: &*attrs]
                    };
                }
            }
        }
    }
);

impl SidebarItemButton {
    fn new(mtm: MainThreadMarker, symbol: &str, symbol_size: f64, label: &str) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SidebarItemButtonIvars {
            symbol_name: RefCell::new(symbol.to_string()),
            symbol_size: Cell::new(symbol_size),
            label_text: RefCell::new(label.to_string()),
            hovered: Cell::new(false),
            focused: Cell::new(false),
            focus_layer: RefCell::new(None),
            active: Cell::new(false),
            rail: Cell::new(false),
            tracking_area: RefCell::new(None),
            on_click: RefCell::new(None),
        });
        let btn: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(32.0, 34.0))]
        };
        btn.setBordered(false);
        btn.setFocusRingType(NSFocusRingType::None);
        let ns_label = NSString::from_str(label);
        btn.setTitle(&ns_label);
        btn.setAccessibilityLabel(Some(&ns_label));
        btn.setToolTip(Some(&ns_label));
        unsafe {
            btn.setTarget(Some(&btn));
            btn.setAction(Some(sel!(handleClick:)));
        }
        btn
    }

    fn set_symbol(&self, symbol: &str, symbol_size: f64) {
        *self.ivars().symbol_name.borrow_mut() = symbol.to_string();
        self.ivars().symbol_size.set(symbol_size);
        NSView::setNeedsDisplay(self, true);
    }

    fn set_label(&self, label: &str, ax_and_tooltip: &str) {
        *self.ivars().label_text.borrow_mut() = label.to_string();
        self.setTitle(&NSString::from_str(label));
        let ns_ax = NSString::from_str(ax_and_tooltip);
        self.setAccessibilityLabel(Some(&ns_ax));
        self.setToolTip(Some(&ns_ax));
        NSView::setNeedsDisplay(self, true);
    }

    fn set_active(&self, active: bool) {
        if self.ivars().active.replace(active) != active {
            NSView::setNeedsDisplay(self, true);
        }
    }

    fn set_rail(&self, rail: bool) {
        if self.ivars().rail.replace(rail) != rail {
            NSView::setNeedsDisplay(self, true);
        }
    }

    fn set_on_click(&self, cb: impl Fn() + 'static) {
        *self.ivars().on_click.borrow_mut() = Some(Box::new(cb));
    }
}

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
            if self.ivars().selected.get() || self.isSelected() {
                return;
            }
            if self.ivars().hovered.get() {
                let b = self.bounds();
                let dx = if b.size.width < 100.0 {
                    ((b.size.width - 40.0) * 0.5).max(0.0)
                } else {
                    0.0
                };
                let bounds = inset_rect(b, dx, 0.0);
                let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 6.0, 6.0);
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
        let art = ArtView::new(mtm, 3.0);
        let title = make_label(mtm, "", &font_regular(13.0), &color_subdued());
        let subtitle = make_label(mtm, "", &font_regular(12.0), &color_subdued());
        subtitle.setHidden(true);
        let lock_icon = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "lock.fill",
            11.0,
            unsafe { NSFontWeightRegular },
            &color_subdued(),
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
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(188.0, 34.0))]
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
        if row.selected {
            self.ivars().title.setFont(Some(&font_medium(13.0)));
            self.ivars().title.setTextColor(Some(&color_text()));
        } else {
            self.ivars().title.setFont(Some(&font_regular(13.0)));
            self.ivars().title.setTextColor(Some(&color_subdued()));
        }
        if let Some(img) = symbol_with_color(
            "lock.fill",
            11.0,
            unsafe { NSFontWeightRegular },
            &color_subdued(),
        ) {
            self.ivars().lock_icon.setImage(Some(&img));
        }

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
        self.ivars().subtitle.setHidden(true);
        self.layout_children();
    }

    fn layout_children(&self) {
        let bounds = self.bounds();
        let w = bounds.size.width;
        let h = bounds.size.height;
        let rail = self.ivars().rail.get();
        if rail {
            let x = ((w - 28.0) * 0.5).max(0.0);
            let y = ((h - 28.0) * 0.5).max(0.0);
            self.ivars()
                .art
                .setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(28.0, 28.0)));
            return;
        }
        let art_y = ((h - 20.0) * 0.5).max(0.0);
        self.ivars()
            .art
            .setFrame(NSRect::new(NSPoint::new(10.0, art_y), NSSize::new(20.0, 20.0)));

        let mut trailing_x = w - 10.0;
        if self.ivars().has_spinner.get() {
            trailing_x -= 14.0;
            self.ivars().spinner.setFrame(NSRect::new(
                NSPoint::new(trailing_x, (h - 14.0) * 0.5),
                NSSize::new(14.0, 14.0),
            ));
            trailing_x -= 6.0;
        }
        if self.ivars().has_lock.get() {
            trailing_x -= 12.0;
            self.ivars().lock_icon.setFrame(NSRect::new(
                NSPoint::new(trailing_x, (h - 12.0) * 0.5),
                NSSize::new(12.0, 12.0),
            ));
            trailing_x -= 6.0;
        }
        let text_x = 40.0;
        let text_w = (trailing_x - text_x).max(20.0);
        self.ivars()
            .title
            .setFrame(NSRect::new(NSPoint::new(text_x, ((h - 17.0) * 0.5).round()), NSSize::new(text_w, 17.0)));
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
                40.0
            } else {
                34.0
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
        tv.setStyle(NSTableViewStyle::Plain);
        tv.setIntercellSpacing(NSSize::new(0.0, 0.0));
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
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    pub view: Retained<SurfaceView>,
    top_drag_view: Retained<SurfaceView>,
    pub toggle_btn: Retained<SidebarItemButton>,
    pub home_btn: Retained<SidebarItemButton>,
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
    pub account_btn: Retained<SidebarItemButton>,
    account_menu_target: Retained<AccountMenuTarget>,
    skeleton_container: Retained<SurfaceView>,
    skeleton_tiles: Vec<(Retained<SurfaceView>, Retained<SurfaceView>)>,
    rail_mode: Cell<bool>,
    is_connected: Cell<bool>,
    should_show_card: Cell<bool>,
    should_show_skeleton: Cell<bool>,
    card_spinning: Cell<bool>,
    last_increase_contrast: Cell<bool>,
    last_account_key: RefCell<Option<String>>,
    last_channel_name: RefCell<Option<String>>,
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
        on_request_disconnect: Rc<dyn Fn()>,
    ) -> Self {
        let view = SurfaceView::new(mtm);
        view.set_background(None);
        view.set_corner_radius(0.0);
        view.set_blocks_window_drag(true);
        view.setAccessibilityIdentifier(Some(ns_string!("library.panel")));

        let top_drag_view = SurfaceView::new(mtm);
        top_drag_view.set_background(None);
        top_drag_view.set_blocks_window_drag(false);

        let toggle_btn = SidebarItemButton::new(mtm, "sidebar.left", 15.0, "Collapse sidebar");
        toggle_btn.set_rail(true);
        toggle_btn.setAccessibilityIdentifier(Some(ns_string!("library.toggle")));
        toggle_btn.set_on_click(on_toggle_collapse);

        let home_btn = SidebarItemButton::new(mtm, "house", 15.0, "Home");
        home_btn.setAccessibilityIdentifier(Some(ns_string!("topbar.home")));
        {
            let send_home = send.clone();
            home_btn.set_on_click(move || send_home(Message::SelectSidebar(SidebarSelection::Home)));
        }

        let title_label = make_label(mtm, "Playlists", &font_regular(11.0), &color_subdued());

        let new_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        new_btn.set_symbol("plus", 14.0, "New Playlist");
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
        card_view.set_background(None);
        card_view.set_corner_radius(0.0);
        card_view.setAccessibilityIdentifier(Some(ns_string!("library.card")));
        card_view.setHidden(true);

        let card_title = make_wrapping_label(
            mtm,
            "",
            &font_medium(13.0),
            &color_text(),
            NSTextAlignment::Left,
        );
        let card_body = make_wrapping_label(
            mtm,
            "Connect Google to see your YouTube playlists here.",
            &font_regular(13.0),
            &color_subdued(),
            NSTextAlignment::Left,
        );
        let card_spinner = make_spinner(mtm, NSControlSize::Small);
        card_spinner.setHidden(true);

        let card_button = ActionButton::new(mtm, ButtonStyle::SolidPill);
        card_button.set_label_text("Connect");
        card_button.setAccessibilityIdentifier(Some(ns_string!("topbar.account")));

        card_view.addSubview(&card_title);
        card_view.addSubview(&card_body);
        card_view.addSubview(&card_spinner);
        card_view.addSubview(&card_button);

        let account_btn = SidebarItemButton::new(mtm, "person", 15.0, "Account");
        account_btn.setAccessibilityIdentifier(Some(ns_string!("library.account.hidden")));
        account_btn.setHidden(true);

        let disc_cb = on_request_disconnect;
        let account_menu_target: Retained<AccountMenuTarget> = unsafe {
            msg_send![
                super(AccountMenuTarget::alloc(mtm).set_ivars(AccountMenuTargetIvars {
                    on_disconnect: RefCell::new(Some(Box::new(move || disc_cb()))),
                })),
                init
            ]
        };

        let skeleton_container = SurfaceView::new(mtm);
        skeleton_container.set_background(None);
        skeleton_container.setHidden(true);
        let mut skeleton_tiles = Vec::new();
        for _ in 0..3 {
            let tile = SurfaceView::new(mtm);
            tile.set_background(Some(color_tile_bg()));
            tile.set_corner_radius(3.0);
            let line1 = SurfaceView::new(mtm);
            line1.set_background(Some(color_tile_bg()));
            line1.set_corner_radius(3.0);
            skeleton_container.addSubview(&tile);
            skeleton_container.addSubview(&line1);
            skeleton_tiles.push((tile, line1));
        }

        view.addSubview(&top_drag_view);
        view.addSubview(&toggle_btn);
        view.addSubview(&home_btn);
        view.addSubview(&title_label);
        view.addSubview(&new_btn);
        view.addSubview(&scroll_view);
        view.addSubview(&card_view);
        view.addSubview(&skeleton_container);
        view.addSubview(&account_btn);

        Self {
            mtm,
            send,
            view,
            top_drag_view,
            toggle_btn,
            home_btn,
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
            account_btn,
            account_menu_target,
            skeleton_container,
            skeleton_tiles,
            rail_mode: Cell::new(false),
            is_connected: Cell::new(false),
            should_show_card: Cell::new(false),
            should_show_skeleton: Cell::new(false),
            card_spinning: Cell::new(false),
            last_increase_contrast: Cell::new(increase_contrast()),
            last_account_key: RefCell::new(None),
            last_channel_name: RefCell::new(None),
            card_action_kind: RefCell::new(None),
            last_rows: RefCell::new(Vec::new()),
        }
    }

    pub fn set_rail_mode(&self, rail: bool) {
        if self.rail_mode.get() != rail {
            self.rail_mode.set(rail);
            self.table_delegate.ivars().rail.set(rail);
            self.home_btn.set_rail(rail);
            self.account_btn.set_rail(rail);
            let toggle_tip = if rail {
                "Expand sidebar"
            } else {
                "Collapse sidebar"
            };
            self.toggle_btn.set_label(toggle_tip, toggle_tip);
            self.sync_account_visibility_and_ids();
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

    fn sync_account_visibility_and_ids(&self) {
        let rail = self.rail_mode.get();
        let connected = self.is_connected.get();
        let show_bottom_account = connected || rail;
        self.account_btn.setHidden(!show_bottom_account);
        if show_bottom_account {
            self.account_btn
                .setAccessibilityIdentifier(Some(ns_string!("topbar.account")));
            self.card_button
                .setAccessibilityIdentifier(Some(ns_string!("library.connect")));
        } else {
            self.account_btn
                .setAccessibilityIdentifier(Some(ns_string!("library.account.hidden")));
            self.card_button
                .setAccessibilityIdentifier(Some(ns_string!("topbar.account")));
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
        let connected = self.is_connected.get();

        self.top_drag_view
            .setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(w, 48.0)));

        let (body_top, body_bottom, scroll_x, scroll_w) = if rail {
            self.title_label.setHidden(true);
            let item_x = ((w - 40.0) * 0.5).max(0.0);
            self.home_btn
                .setFrame(NSRect::new(NSPoint::new(item_x, 56.0), NSSize::new(40.0, 40.0)));
            let top = if connected && !self.new_btn.isHidden() {
                self.new_btn.setFrame(NSRect::new(
                    NSPoint::new(((w - 28.0) * 0.5).max(0.0), 102.0),
                    NSSize::new(28.0, 28.0),
                ));
                136.0
            } else {
                102.0
            };
            self.toggle_btn.setFrame(NSRect::new(
                NSPoint::new(item_x, (h - 50.0).max(0.0)),
                NSSize::new(40.0, 40.0),
            ));
            self.account_btn.setFrame(NSRect::new(
                NSPoint::new(item_x, (h - 90.0).max(0.0)),
                NSSize::new(40.0, 40.0),
            ));
            (top, (h - 94.0).max(top), 0.0, w)
        } else {
            self.toggle_btn.setFrame(NSRect::new(
                NSPoint::new((w - 38.0).max(0.0), 10.0),
                NSSize::new(28.0, 28.0),
            ));
            self.home_btn.setFrame(NSRect::new(
                NSPoint::new(10.0, 56.0),
                NSSize::new((w - 20.0).max(40.0), 34.0),
            ));
            self.title_label.setHidden(!connected);
            let top = if connected {
                self.title_label.setFrame(NSRect::new(
                    NSPoint::new(20.0, 113.0),
                    NSSize::new((w - 68.0).max(40.0), 14.0),
                ));
                self.new_btn.setFrame(NSRect::new(
                    NSPoint::new((w - 38.0).max(0.0), 106.0),
                    NSSize::new(28.0, 28.0),
                ));
                138.0
            } else {
                106.0
            };
            self.account_btn.setFrame(NSRect::new(
                NSPoint::new(10.0, (h - 44.0).max(0.0)),
                NSSize::new((w - 20.0).max(40.0), 34.0),
            ));
            let bottom = if connected { (h - 54.0).max(top) } else { h };
            (top, bottom, 10.0, (w - 20.0).max(0.0))
        };

        let body_h = (body_bottom - body_top).max(0.0);
        self.scroll_view.setFrame(NSRect::new(
            NSPoint::new(scroll_x, body_top),
            NSSize::new(scroll_w, body_h),
        ));
        if let Some(col) = self.table_view.tableColumns().firstObject() {
            col.setWidth(scroll_w.max(40.0));
        }

        if !self.card_view.isHidden() {
            let card_w = (w - 40.0).max(120.0);
            let mut y = 0.0;
            if !self.card_title.isHidden() {
                let title_sz = self.card_title.sizeThatFits(NSSize::new(card_w, 200.0));
                let title_h = title_sz.height.ceil().max(18.0);
                self.card_title.setFrame(NSRect::new(
                    NSPoint::new(0.0, y),
                    NSSize::new(card_w, title_h),
                ));
                y += title_h + 6.0;
            }
            if !self.card_body.isHidden() {
                let body_sz = self.card_body.sizeThatFits(NSSize::new(card_w, 200.0));
                let bh = body_sz.height.ceil().max(18.0);
                self.card_body.setFrame(NSRect::new(
                    NSPoint::new(0.0, y),
                    NSSize::new(card_w, bh),
                ));
                y += bh + 12.0;
            }
            if !self.card_spinner.isHidden() {
                self.card_spinner
                    .setFrame(NSRect::new(NSPoint::new(0.0, y), NSSize::new(16.0, 16.0)));
                y += 24.0;
            }
            if !self.card_button.isHidden() {
                let btn_w = (self.card_button.fitting_width() + 20.0).clamp(64.0, card_w);
                self.card_button.setFrame(NSRect::new(
                    NSPoint::new(0.0, y),
                    NSSize::new(btn_w, 30.0),
                ));
                y += 30.0;
            }
            self.card_view.setFrame(NSRect::new(
                NSPoint::new(20.0, body_top + 4.0),
                NSSize::new(card_w, y),
            ));
        }

        if !self.skeleton_container.isHidden() {
            let sw = (w - 20.0).max(60.0);
            self.skeleton_container.setFrame(NSRect::new(
                NSPoint::new(10.0, body_top),
                NSSize::new(sw, 110.0),
            ));
            for (i, (tile, l1)) in self.skeleton_tiles.iter().enumerate() {
                let y = (i as f64) * 34.0 + 7.0;
                tile.setFrame(NSRect::new(NSPoint::new(10.0, y), NSSize::new(20.0, 20.0)));
                let line_w = (sw - 50.0) * if i == 1 { 0.65 } else if i == 2 { 0.8 } else { 0.9 };
                l1.setFrame(NSRect::new(
                    NSPoint::new(40.0, y + 5.0),
                    NSSize::new(line_w.max(30.0), 10.0),
                ));
            }
        }
    }

    pub fn render(&self, app: &App) {
        let connected = matches!(app.account, AccountState::Connected { .. });
        self.is_connected.set(connected);
        self.new_btn.setHidden(!connected || !app.write_enabled);
        self.new_btn.setEnabled(app.can_write_playlists());
        self.home_btn
            .set_active(matches!(app.sidebar_selection, SidebarSelection::Home));

        let cur_contrast = increase_contrast();
        let contrast_changed = self.last_increase_contrast.get() != cur_contrast;
        self.last_increase_contrast.set(cur_contrast);
        if contrast_changed {
            NSView::setNeedsDisplay(&self.home_btn, true);
            NSView::setNeedsDisplay(&self.account_btn, true);
            NSView::setNeedsDisplay(&self.toggle_btn, true);
        }

        self.sync_account_button(app);
        self.sync_account_visibility_and_ids();

        let rail = self.rail_mode.get();
        let playlists = app.playlists();
        let show_rows = connected && !playlists.is_empty();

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
                        Some("Couldn’t load playlists"),
                        Some("Check your connection."),
                        false,
                        Some(("Retry", ButtonStyle::SolidPill, CardActionKind::RetryPlaylists)),
                    );
                }
                AccountState::Connected {
                    playlists: PlaylistsLoadState::Loaded(_),
                    ..
                } => {
                    self.should_show_card.set(true);
                    self.should_show_skeleton.set(false);
                    let action = if app.write_enabled {
                        Some(("New playlist", ButtonStyle::SolidPill, CardActionKind::NewPlaylist))
                    } else {
                        None
                    };
                    self.set_card(
                        Some("Create your first playlist"),
                        Some("It’s private to you."),
                        false,
                        action,
                    );
                }
                AccountState::SignedOut => {
                    self.should_show_card.set(true);
                    self.should_show_skeleton.set(false);
                    self.set_card(
                        None,
                        Some("Connect Google to see your YouTube playlists here."),
                        false,
                        Some(("Connect", ButtonStyle::SolidPill, CardActionKind::Connect)),
                    );
                }
                AccountState::SigningIn => {
                    self.should_show_card.set(true);
                    self.should_show_skeleton.set(false);
                    self.set_card(
                        Some("Finish signing in in your browser"),
                        None,
                        true,
                        Some(("Cancel", ButtonStyle::Text, CardActionKind::CancelSignIn)),
                    );
                }
                AccountState::TimedOut => {
                    self.should_show_card.set(true);
                    self.should_show_skeleton.set(false);
                    self.set_card(
                        Some("Sign-in timed out"),
                        Some("The browser didn’t finish signing in."),
                        false,
                        Some(("Try again", ButtonStyle::SolidPill, CardActionKind::Connect)),
                    );
                }
                AccountState::ReconnectRequired => {
                    self.should_show_card.set(true);
                    self.should_show_skeleton.set(false);
                    self.set_card(
                        Some("Reconnect your Google account"),
                        Some("Your access expired or was removed."),
                        false,
                        Some(("Reconnect", ButtonStyle::SolidPill, CardActionKind::Connect)),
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

    fn sync_account_button(&self, app: &App) {
        let (key, channel) = match &app.account {
            AccountState::SignedOut => ("signed_out", None),
            AccountState::TimedOut => ("timed_out", None),
            AccountState::SigningIn => ("signing_in", None),
            AccountState::ReconnectRequired => ("reconnect", None),
            AccountState::Connected { channel_name, .. } => ("connected", channel_name.clone()),
        };

        let changed = self.last_account_key.borrow().as_deref() != Some(key)
            || *self.last_channel_name.borrow() != channel;
        if !changed {
            return;
        }
        *self.last_account_key.borrow_mut() = Some(key.to_string());
        *self.last_channel_name.borrow_mut() = channel.clone();

        match key {
            "connected" => {
                let display_name = channel
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Google Account")
                    .to_string();
                self.account_btn.set_symbol("person", 15.0);
                self.account_btn.set_label("Account", &display_name);
                let mtm = self.mtm;
                let btn_weak = Weak::from_retained(&self.account_btn);
                let target = self.account_menu_target.clone();
                self.account_btn.set_on_click(move || {
                    let Some(btn) = btn_weak.load() else {
                        return;
                    };
                    let menu = NSMenu::new(mtm);
                    menu.setAutoenablesItems(false);
                    if let Some(dark) =
                        NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua })
                    {
                        let _: () = unsafe { msg_send![&*menu, setAppearance: Some(&*dark)] };
                    }
                    let name_item = unsafe {
                        NSMenuItem::initWithTitle_action_keyEquivalent(
                            NSMenuItem::alloc(mtm),
                            &NSString::from_str(&display_name),
                            None,
                            ns_string!(""),
                        )
                    };
                    name_item.setEnabled(false);
                    menu.addItem(&name_item);
                    menu.addItem(&NSMenuItem::separatorItem(mtm));

                    let disc_item = unsafe {
                        NSMenuItem::initWithTitle_action_keyEquivalent(
                            NSMenuItem::alloc(mtm),
                            ns_string!("Disconnect…"),
                            Some(sel!(disconnectClicked:)),
                            ns_string!(""),
                        )
                    };
                    unsafe {
                        disc_item.setTarget(Some(&target));
                    }
                    menu.addItem(&disc_item);

                    let pt = NSPoint::new(0.0, 0.0);
                    menu.popUpMenuPositioningItem_atLocation_inView(None, pt, Some(&btn));
                });
            }
            "signing_in" => {
                self.account_btn.set_symbol("person", 15.0);
                self.account_btn.set_label("Cancel", "Cancel sign-in");
                let send = self.send.clone();
                self.account_btn
                    .set_on_click(move || send(Message::CancelSignIn));
            }
            "reconnect" => {
                self.account_btn.set_symbol("person", 15.0);
                self.account_btn.set_label("Reconnect", "Reconnect Google account");
                let send = self.send.clone();
                self.account_btn
                    .set_on_click(move || send(Message::StartSignIn));
            }
            "timed_out" => {
                self.account_btn.set_symbol("person", 15.0);
                self.account_btn.set_label("Try again", "Try signing in again");
                let send = self.send.clone();
                self.account_btn
                    .set_on_click(move || send(Message::StartSignIn));
            }
            _ => {
                self.account_btn.set_symbol("person", 15.0);
                self.account_btn.set_label("Connect", "Connect Google account");
                let send = self.send.clone();
                self.account_btn
                    .set_on_click(move || send(Message::StartSignIn));
            }
        }
    }

    fn set_card(
        &self,
        title: Option<&str>,
        body: Option<&str>,
        spinning: bool,
        action: Option<(&str, ButtonStyle, CardActionKind)>,
    ) {
        self.card_spinning.set(spinning);
        self.card_view.setHidden(self.rail_mode.get());
        if let Some(t) = title {
            self.card_title.setHidden(false);
            self.card_title.setStringValue(&NSString::from_str(t));
            self.card_title.setTextColor(Some(&color_text()));
        } else {
            self.card_title.setHidden(true);
        }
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
        if let Some((btn_label, style, kind)) = action {
            self.card_button.setHidden(false);
            self.card_button.set_style(style);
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
