use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, NSObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityListRole, NSAccessibilityPostNotification,
    NSAccessibilityRowRole, NSAccessibilitySelectedRowsChangedNotification,
    NSBezierPath, NSColor, NSEvent, NSEventMask,
    NSEventModifierFlags, NSFont, NSFontAttributeName, NSFontWeightRegular,
    NSForegroundColorAttributeName, NSImageView, NSResponder, NSText, NSTextAlignment, NSTextField,
    NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow,
};
use objc2_foundation::{
    NSArray, NSAttributedStringKey, NSDictionary, NSMutableAttributedString, NSPoint, NSRange,
    NSRect, NSSize, NSString, NSTimer, ns_string,
};
use objc2_quartz_core::CALayer;

use crate::app::{App, Message, SidebarSelection};
use crate::model::{PlaylistId, Song};
use crate::suggest;

use super::accent::is_view_dark;
use super::announce_text;
use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::motion::{
    HOVER_DURATION, add_slide_fade, presented_opacity, reduce_motion, snapshot_view_contents,
    without_implicit_actions,
};
use super::theme::{
    font_regular, hairline, ink, ink2, inset_rect, install_tracking_area, is_pointer_in_view,
    make_label, raised, selection, set_tinted_symbol,
};

const POP_PAD: f64 = 6.0;
const ROW_H: f64 = 34.0;
const HEADER_H: f64 = 26.0;
const POP_RADIUS: f64 = 8.0;
const ROW_RADIUS: f64 = 5.0;
const ART_SIZE: f64 = 20.0;
const ART_RADIUS: f64 = 3.0;
const POP_GAP_Y: f64 = 2.0;
const WINDOW_MARGIN: f64 = 8.0;
const MIN_POP_W: f64 = 260.0;
const CLOSE_DURATION: f64 = 0.08;

#[derive(Clone, PartialEq)]
enum SuggestionItem {
    Search {
        query: String,
    },
    Song {
        song: Song,
        artist_text: String,
    },
    Playlist {
        id: PlaylistId,
        title: String,
        thumbnail_url: Option<String>,
    },
}

impl SuggestionItem {
    fn accessibility_label(&self) -> String {
        match self {
            SuggestionItem::Search { query } => {
                format!("Search YouTube Music for \"{query}\"")
            }
            SuggestionItem::Song {
                song, artist_text, ..
            } => {
                if artist_text.is_empty() {
                    format!("{}, Song", song.title)
                } else {
                    format!("{}, {artist_text}, Song", song.title)
                }
            }
            SuggestionItem::Playlist { title, .. } => format!("{title}, Playlist"),
        }
    }
}

enum LayoutSlot {
    Header(Retained<NSTextField>),
    Row(Retained<SuggestionRowView>),
}

pub struct SuggestionsViewIvars {
    rows: RefCell<Vec<Retained<SuggestionRowView>>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SuggestionsViewIvars]
    pub struct SuggestionsView;

    impl SuggestionsView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.sync_shadow();
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let bg_path =
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, POP_RADIUS, POP_RADIUS);
            raised().setFill();
            bg_path.fill();

            let inset = inset_rect(bounds, 0.5, 0.5);
            let border = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                inset,
                POP_RADIUS - 0.5,
                POP_RADIUS - 0.5,
            );
            hairline().setStroke();
            border.setLineWidth(1.0);
            border.stroke();

            self.sync_shadow();
        }

        #[unsafe(method_id(accessibilityRows))]
        fn accessibility_rows(&self) -> Option<Retained<NSArray>> {
            let rows = self.ivars().rows.borrow();
            let refs: Vec<&AnyObject> = rows
                .iter()
                .map(|r| unsafe { &*(&**r as *const SuggestionRowView as *const AnyObject) })
                .collect();
            Some(NSArray::from_slice(&refs))
        }
    }
);

impl SuggestionsView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SuggestionsViewIvars {
            rows: RefCell::new(Vec::new()),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        view.setWantsLayer(true);
        if let Some(layer) = view.layer() {
            layer.setMasksToBounds(false);
            let black = NSColor::blackColor().CGColor();
            layer.setShadowColor(Some(&black));
            layer.setShadowRadius(16.0);
            layer.setShadowOffset(NSSize::new(0.0, 8.0));
        }
        view.sync_shadow();
        view.setAccessibilityElement(false);
        view.setAccessibilityRole(Some(unsafe { NSAccessibilityListRole }));
        view.setAccessibilityIdentifier(Some(ns_string!("search.suggestions")));
        view.setAccessibilityLabel(Some(ns_string!("Search suggestions")));
        view.setHidden(true);
        view
    }

    fn sync_shadow(&self) {
        if let Some(layer) = self.layer() {
            layer.setShadowOpacity(if is_view_dark(self) { 0.45 } else { 0.13 });
        }
    }

    fn set_rows(&self, rows: Vec<Retained<SuggestionRowView>>) {
        *self.ivars().rows.borrow_mut() = rows;
    }
}

type IndexCallback = RefCell<Option<Box<dyn Fn(usize)>>>;

pub struct SuggestionRowIvars {
    index: Cell<usize>,
    selected: Cell<bool>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    title: Retained<NSTextField>,
    trailing: Option<Retained<NSTextField>>,
    icon_view: Retained<NSView>,
    on_hover: IndexCallback,
    on_pick: IndexCallback,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SuggestionRowIvars]
    pub struct SuggestionRowView;

    impl SuggestionRowView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            false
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
            if is_pointer_in_view(self)
                && let Some(cb) = self.ivars().on_hover.borrow().as_ref()
            {
                cb(self.ivars().index.get());
            }
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            if let Some(cb) = self.ivars().on_hover.borrow().as_ref() {
                cb(self.ivars().index.get());
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            if let Some(cb) = self.ivars().on_pick.borrow().as_ref() {
                cb(self.ivars().index.get());
            }
        }

        // labels and artwork would swallow clicks and hover, so the row answers everywhere
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: point] };
            hit.map(|_| Retained::into_super(self.retain()))
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            if self.ivars().selected.get() {
                let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    self.bounds(),
                    ROW_RADIUS,
                    ROW_RADIUS,
                );
                selection().setFill();
                path.fill();
            }
        }

        #[unsafe(method(accessibilityIndex))]
        fn accessibility_index(&self) -> isize {
            self.ivars().index.get() as isize
        }

        #[unsafe(method(isAccessibilitySelected))]
        fn is_accessibility_selected(&self) -> bool {
            self.ivars().selected.get()
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            if let Some(cb) = self.ivars().on_pick.borrow().as_ref() {
                cb(self.ivars().index.get());
                return true.into();
            }
            false
        }
    }
);

impl SuggestionRowView {
    fn new(
        mtm: MainThreadMarker,
        index: usize,
        label: &str,
        icon_view: Retained<NSView>,
        title: Retained<NSTextField>,
        trailing: Option<Retained<NSTextField>>,
        parent: &SuggestionsView,
    ) -> Retained<Self> {
        icon_view.setAccessibilityElement(false);
        title.setAccessibilityElement(false);
        if let Some(ref tr) = trailing {
            tr.setAccessibilityElement(false);
        }

        let this = Self::alloc(mtm).set_ivars(SuggestionRowIvars {
            index: Cell::new(index),
            selected: Cell::new(false),
            tracking_area: RefCell::new(None),
            title,
            trailing,
            icon_view,
            on_hover: RefCell::new(None),
            on_pick: RefCell::new(None),
        });
        let row: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        row.setWantsLayer(true);
        row.addSubview(&row.ivars().icon_view);
        row.addSubview(&row.ivars().title);
        if let Some(ref tr) = row.ivars().trailing {
            row.addSubview(tr);
        }
        row.setAccessibilityElement(true);
        row.setAccessibilityRole(Some(unsafe { NSAccessibilityRowRole }));
        row.setAccessibilityIndex(index as isize);
        row.setAccessibilitySelected(false);
        unsafe {
            row.setAccessibilityParent(Some(
                &*(parent as *const SuggestionsView as *const AnyObject),
            ));
        }
        row.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
            "search.suggestion.{index}"
        ))));
        row.setAccessibilityLabel(Some(&NSString::from_str(label)));
        row
    }

    fn set_selected(&self, selected: bool) {
        if self.ivars().selected.replace(selected) != selected {
            self.setAccessibilitySelected(selected);
            self.setNeedsDisplay(true);
        }
    }

    fn layout(&self, frame: NSRect) {
        self.setFrame(frame);
        let w = frame.size.width;
        let pad_x = 8.0;
        let icon_y = (ROW_H - ART_SIZE) * 0.5;
        self.ivars()
            .icon_view
            .setFrame(NSRect::new(NSPoint::new(pad_x, icon_y), NSSize::new(ART_SIZE, ART_SIZE)));

        let title_x = pad_x + ART_SIZE + 10.0;
        let title_h = 17.0;
        let title_y = (ROW_H - title_h) * 0.5;

        let title_right = if let Some(ref tr) = self.ivars().trailing {
            tr.sizeToFit();
            let tr_h = 16.0;
            let max_tr_w = (w * 0.4).max(48.0);
            let tr_w = tr.frame().size.width.min(max_tr_w);
            let tr_x = (w - pad_x - tr_w).max(title_x + 40.0);
            tr.setFrame(NSRect::new(
                NSPoint::new(tr_x, (ROW_H - tr_h) * 0.5),
                NSSize::new(tr_w, tr_h),
            ));
            tr_x - 8.0
        } else {
            w - pad_x
        };

        self.ivars().title.setFrame(NSRect::new(
            NSPoint::new(title_x, title_y),
            NSSize::new((title_right - title_x).max(0.0), title_h),
        ));
    }
}

pub struct SuggestionsOverlay {
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    art_cache: ArtCache,
    pub view: Retained<SuggestionsView>,
    open: Cell<bool>,
    query: RefCell<String>,
    items: RefCell<Vec<SuggestionItem>>,
    slots: RefCell<Vec<LayoutSlot>>,
    rows: RefCell<Vec<Retained<SuggestionRowView>>>,
    selected: Cell<Option<usize>>,
    monitor: RefCell<Option<Retained<AnyObject>>>,
    anchor: RefCell<Option<(Weak<NSView>, Weak<NSView>)>>,
    ghost_layer: Rc<RefCell<Option<Retained<CALayer>>>>,
    ghost_timer: RefCell<Option<Retained<NSTimer>>>,
    ghost_gen: Rc<Cell<u64>>,
}

impl Drop for SuggestionsOverlay {
    fn drop(&mut self) {
        self.clear_ghost();
        if let Some(tok) = self.monitor.borrow_mut().take() {
            unsafe { NSEvent::removeMonitor(&tok) };
        }
    }
}

impl SuggestionsOverlay {
    pub fn new(mtm: MainThreadMarker, send: Rc<dyn Fn(Message)>, art_cache: ArtCache) -> Self {
        Self {
            mtm,
            send,
            art_cache,
            view: SuggestionsView::new(mtm),
            open: Cell::new(false),
            query: RefCell::new(String::new()),
            items: RefCell::new(Vec::new()),
            slots: RefCell::new(Vec::new()),
            rows: RefCell::new(Vec::new()),
            selected: Cell::new(None),
            monitor: RefCell::new(None),
            anchor: RefCell::new(None),
            ghost_layer: Rc::new(RefCell::new(None)),
            ghost_timer: RefCell::new(None),
            ghost_gen: Rc::new(Cell::new(0)),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.get()
    }

    pub fn refresh_appearance(&self) {
        self.view.sync_shadow();
        self.view.setNeedsDisplay(true);
        for slot in self.slots.borrow().iter() {
            match slot {
                LayoutSlot::Header(label) => {
                    label.setTextColor(Some(&ink2()));
                    NSView::setNeedsDisplay(label, true);
                }
                LayoutSlot::Row(row) => {
                    NSView::setNeedsDisplay(&row.ivars().title, true);
                    if let Some(tr) = &row.ivars().trailing {
                        NSView::setNeedsDisplay(tr, true);
                    }
                    if let Some(iv) = row.ivars().icon_view.downcast_ref::<NSImageView>() {
                        iv.setContentTintColor(Some(&ink2()));
                    }
                    row.setNeedsDisplay(true);
                }
            }
        }
    }

    fn clear_ghost(&self) -> Option<f32> {
        self.ghost_gen.set(self.ghost_gen.get().wrapping_add(1));
        if let Some(timer) = self.ghost_timer.borrow_mut().take() {
            timer.invalidate();
        }
        let layer = self.ghost_layer.borrow_mut().take()?;
        let op = presented_opacity(&layer);
        without_implicit_actions(|| {
            layer.removeAllAnimations();
            layer.removeFromSuperlayer();
        });
        Some(op)
    }

    fn animate_open(&self) {
        let from_op = self.clear_ghost().unwrap_or(0.0);
        let from_dy = if reduce_motion() {
            0.0
        } else {
            -4.0 * (1.0 - from_op as f64)
        };
        if let Some(layer) = self.view.layer() {
            add_slide_fade(&layer, from_op, 1.0, from_dy, HOVER_DURATION);
        }
    }

    fn spawn_close_ghost(&self, from_op: f32) {
        let Some((_, root_w)) = self.anchor.borrow().clone() else {
            return;
        };
        let Some(root) = root_w.load() else {
            return;
        };
        let Some(root_layer) = root.layer() else {
            return;
        };
        let bounds = self.view.bounds();
        let frame = self.view.frame();
        if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 || from_op <= 0.01 {
            return;
        }
        let Some(picture) = snapshot_view_contents(&self.view, bounds) else {
            return;
        };
        let ghost = CALayer::new();
        let dark = is_view_dark(&self.view);
        let black = NSColor::blackColor().CGColor();
        without_implicit_actions(|| {
            ghost.setFrame(frame);
            ghost.setCornerRadius(POP_RADIUS);
            ghost.setMasksToBounds(false);
            ghost.setShadowColor(Some(&black));
            ghost.setShadowOpacity(if dark { 0.45 } else { 0.13 });
            ghost.setShadowRadius(16.0);
            ghost.setShadowOffset(NSSize::new(0.0, 8.0));
            unsafe { ghost.setContents(Some(&picture)) };
            ghost.setOpacity(from_op);
            root_layer.addSublayer(&ghost);
        });
        let token = self.ghost_gen.get().wrapping_add(1);
        self.ghost_gen.set(token);
        *self.ghost_layer.borrow_mut() = Some(ghost.clone());
        add_slide_fade(&ghost, from_op, 0.0, 0.0, CLOSE_DURATION);
        let gen_ref = self.ghost_gen.clone();
        let slot = self.ghost_layer.clone();
        let done = RcBlock::new(move |_t: NonNull<NSTimer>| {
            if gen_ref.get() == token
                && let Some(layer) = slot.borrow_mut().take()
            {
                without_implicit_actions(|| {
                    layer.removeFromSuperlayer();
                });
            }
        });
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_repeats_block(CLOSE_DURATION, false, &done)
        };
        *self.ghost_timer.borrow_mut() = Some(timer);
    }

    pub fn close(&self) {
        if !self.open.replace(false) {
            return;
        }
        let from_op = self
            .view
            .layer()
            .map(|l| presented_opacity(&l))
            .unwrap_or(1.0);
        self.clear_ghost();
        self.selected.set(None);
        self.sync_selected_rows();
        self.spawn_close_ghost(from_op);
        if let Some(layer) = self.view.layer() {
            without_implicit_actions(|| layer.removeAllAnimations());
        }
        self.view.setHidden(true);
    }

    pub fn open_for_query(self: &Rc<Self>, query: &str, app: &App, select_first: bool) -> bool {
        let new_items = build_items(query, app);
        if new_items.is_empty() {
            self.close();
            return false;
        }
        let query_changed = *self.query.borrow() != query;
        let items_changed = *self.items.borrow() != new_items;
        let was_open = self.open.get();

        *self.query.borrow_mut() = query.to_string();
        if !was_open || query_changed || items_changed {
            self.rebuild(query, new_items);
        }

        self.open.set(true);
        self.view.setHidden(false);
        self.relayout_from_anchor();
        if !was_open {
            self.animate_open();
        }

        if select_first {
            self.set_selected(Some(0), true);
        } else if !was_open || query_changed {
            self.set_selected(None, false);
        }
        true
    }

    pub fn update_for_query(self: &Rc<Self>, query: &str, app: &App) {
        let new_items = build_items(query, app);
        if new_items.is_empty() {
            *self.query.borrow_mut() = query.to_string();
            self.close();
            return;
        }
        let query_changed = *self.query.borrow() != query;
        let items_changed = *self.items.borrow() != new_items;
        let was_open = self.open.get();

        *self.query.borrow_mut() = query.to_string();
        if !was_open || query_changed || items_changed {
            self.rebuild(query, new_items);
            self.set_selected(None, false);
        }

        self.open.set(true);
        self.view.setHidden(false);
        self.relayout_from_anchor();
        if !was_open {
            self.animate_open();
        }
    }

    /// Re-sync open suggestions on app render without closing, stealing focus, or moving selection.
    pub fn refresh(self: &Rc<Self>, app: &App) {
        if !self.open.get() {
            return;
        }
        let query = self.query.borrow().clone();
        let new_items = build_items(&query, app);
        if new_items.is_empty() {
            self.close();
            return;
        }
        if *self.items.borrow() == new_items {
            return;
        }
        let prev_sel = self.selected.get();
        let new_len = new_items.len();
        self.rebuild(&query, new_items);
        let kept = prev_sel.map(|i| i.min(new_len - 1));
        self.set_selected(kept, false);
        self.relayout_from_anchor();
    }

    pub fn move_selection(&self, delta: isize) -> bool {
        if !self.open.get() {
            return false;
        }
        let count = self.items.borrow().len();
        if count == 0 {
            return false;
        }
        let next = match self.selected.get() {
            None if delta >= 0 => 0,
            None => count - 1,
            Some(cur) => {
                let c = count as isize;
                ((cur as isize + delta).rem_euclid(c)) as usize
            }
        };
        self.set_selected(Some(next), true);
        true
    }

    /// Activates the highlighted row when one is chosen; returns false when the caller should submit normally.
    pub fn submit_selected(&self) -> bool {
        if !self.open.get() {
            return false;
        }
        let Some(idx) = self.selected.get() else {
            self.close();
            return false;
        };
        self.activate_index(idx);
        true
    }

    pub fn layout_below(&self, search_box: &NSView, root_view: &NSView) {
        *self.anchor.borrow_mut() = Some((
            Weak::from_retained(&search_box.retain()),
            Weak::from_retained(&root_view.retain()),
        ));
        if !self.open.get() {
            return;
        }
        let root_bounds = root_view.bounds();
        let root_w = root_bounds.size.width;
        let root_h = root_bounds.size.height;
        if root_w <= 0.0 || root_h <= 0.0 {
            return;
        }

        let box_in_root = search_box.convertRect_toView(search_box.bounds(), Some(root_view));
        let max_w = (root_w - WINDOW_MARGIN * 2.0).max(0.0);
        let pop_w = box_in_root.size.width.max(MIN_POP_W).min(max_w);
        let max_x = (root_w - WINDOW_MARGIN - pop_w).max(WINDOW_MARGIN);
        let pop_x = box_in_root.origin.x.clamp(WINDOW_MARGIN, max_x);
        let pop_y = box_in_root.origin.y + box_in_root.size.height + POP_GAP_Y;

        let content_h = self.content_height();
        let max_h = (root_h - pop_y - WINDOW_MARGIN).max(0.0);
        let pop_h = content_h.min(max_h);
        without_implicit_actions(|| {
            self.view
                .setFrame(NSRect::new(NSPoint::new(pop_x, pop_y), NSSize::new(pop_w, pop_h)));

            let inner_w = (pop_w - POP_PAD * 2.0).max(0.0);
            let mut y = POP_PAD;
            for slot in self.slots.borrow().iter() {
                match slot {
                    LayoutSlot::Header(label) => {
                        label.setFrame(NSRect::new(
                            NSPoint::new(POP_PAD + 8.0, y + 8.0),
                            NSSize::new((inner_w - 16.0).max(0.0), 14.0),
                        ));
                        y += HEADER_H;
                    }
                    LayoutSlot::Row(row) => {
                        row.layout(NSRect::new(
                            NSPoint::new(POP_PAD, y),
                            NSSize::new(inner_w, ROW_H),
                        ));
                        y += ROW_H;
                    }
                }
            }
        });
    }

    pub fn install_event_monitor(
        self: &Rc<Self>,
        window: &NSWindow,
        search_box: &NSView,
        is_blocked: Rc<dyn Fn() -> bool>,
        on_open_from_click: Rc<dyn Fn()>,
        on_focus_search: Rc<dyn Fn()>,
    ) {
        if self.monitor.borrow().is_some() {
            return;
        }
        let me = Rc::downgrade(self);
        let mtm = self.mtm;
        let win_w = Weak::from_retained(&window.retain());
        let box_w = Weak::from_retained(&search_box.retain());

        let block = RcBlock::new(move |event_ptr: NonNull<NSEvent>| -> *mut NSEvent {
            let event = unsafe { event_ptr.as_ref() };
            let Some(me) = me.upgrade() else {
                return event_ptr.as_ptr();
            };
            let Some(win) = win_w.load() else {
                return event_ptr.as_ptr();
            };
            let matches_win = event
                .window(mtm)
                .is_some_and(|ew| Retained::as_ptr(&ew) == Retained::as_ptr(&win));
            if !matches_win {
                return event_ptr.as_ptr();
            }

            let kind = event.r#type();
            if kind == objc2_app_kit::NSEventType::LeftMouseDown
                || kind == objc2_app_kit::NSEventType::RightMouseDown
            {
                let pt = event.locationInWindow();
                let in_pop = me.is_open() && point_in_view(&me.view, pt);
                let in_box = box_w.load().is_some_and(|b| point_in_view(&b, pt));
                if me.is_open() && !in_pop && !in_box {
                    me.close();
                } else if kind == objc2_app_kit::NSEventType::LeftMouseDown
                    && in_box
                    && !me.is_open()
                    && !is_blocked()
                {
                    // clicks inside an active field editor bypass GlobalSearchField::mouseDown:
                    on_open_from_click();
                }
                return event_ptr.as_ptr();
            }

            if kind == objc2_app_kit::NSEventType::KeyDown && !is_blocked() {
                let mods = event.modifierFlags();
                let has_cmd_opt_ctrl = mods.intersects(
                    NSEventModifierFlags::Command
                        | NSEventModifierFlags::Option
                        | NSEventModifierFlags::Control,
                );
                if !has_cmd_opt_ctrl
                    && event.characters().is_some_and(|c| c.to_string() == "/")
                    && !is_text_focused(&win)
                {
                    on_focus_search();
                    return std::ptr::null_mut();
                }
            }

            event_ptr.as_ptr()
        });

        let mask = NSEventMask::LeftMouseDown
            | NSEventMask::RightMouseDown
            | NSEventMask::KeyDown;
        let token = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) };
        *self.monitor.borrow_mut() = token;
    }

    fn relayout_from_anchor(&self) {
        let pair = self.anchor.borrow().clone();
        if let Some((sb_w, root_w)) = pair
            && let (Some(sb), Some(root)) = (sb_w.load(), root_w.load())
        {
            self.layout_below(&sb, &root);
        }
    }

    fn content_height(&self) -> f64 {
        let mut h = POP_PAD * 2.0;
        for slot in self.slots.borrow().iter() {
            h += match slot {
                LayoutSlot::Header(_) => HEADER_H,
                LayoutSlot::Row(_) => ROW_H,
            };
        }
        h
    }

    fn rebuild(self: &Rc<Self>, query: &str, new_items: Vec<SuggestionItem>) {
        // detach old subviews before creating the new section headers and rows
        for slot in self.slots.borrow_mut().drain(..) {
            match slot {
                LayoutSlot::Header(label) => label.removeFromSuperview(),
                LayoutSlot::Row(row) => row.removeFromSuperview(),
            }
        }
        self.rows.borrow_mut().clear();

        let has_query = !query.trim().is_empty();
        let mut slots = Vec::new();
        let mut rows = Vec::new();
        let mut shown_songs_header = false;
        let mut shown_playlists_header = false;

        let font_title = font_regular(13.0);
        let font_end = font_regular(12.0);
        let font_cap = font_regular(11.0);
        let color_ink = ink();
        let color_ink2 = ink2();

        for (idx, item) in new_items.iter().enumerate() {
            match item {
                SuggestionItem::Song { .. } if !shown_songs_header => {
                    shown_songs_header = true;
                    let cap = make_label(self.mtm, "In your playlists", &font_cap, &color_ink2);
                    cap.setAccessibilityElement(false);
                    self.view.addSubview(&cap);
                    slots.push(LayoutSlot::Header(cap));
                }
                SuggestionItem::Playlist { .. } if !shown_playlists_header => {
                    shown_playlists_header = true;
                    let cap = make_label(self.mtm, "Playlists", &font_cap, &color_ink2);
                    cap.setAccessibilityElement(false);
                    self.view.addSubview(&cap);
                    slots.push(LayoutSlot::Header(cap));
                }
                _ => {}
            }

            let row = match item {
                SuggestionItem::Search { query: q } => {
                    let icon = NSImageView::new(self.mtm);
                    set_tinted_symbol(
                        &icon,
                        "magnifyingglass",
                        14.0,
                        unsafe { NSFontWeightRegular },
                        &color_ink2,
                    );
                    let title = make_label(
                        self.mtm,
                        &format!("Search YouTube Music for \"{q}\""),
                        &font_title,
                        &color_ink,
                    );
                    let end = make_label(self.mtm, "Return", &font_end, &color_ink2);
                    end.setAlignment(NSTextAlignment::Right);
                    SuggestionRowView::new(
                        self.mtm,
                        idx,
                        &item.accessibility_label(),
                        Retained::into_super(Retained::into_super(icon)),
                        title,
                        Some(end),
                        &self.view,
                    )
                }
                SuggestionItem::Song { song, artist_text } => {
                    let art = ArtView::new(self.mtm, ART_RADIUS);
                    self.art_cache
                        .bind_art(&art, song.thumbnail_url.as_deref(), ArtFallbackKind::Song);
                    let title = make_label(self.mtm, "", &font_title, &color_ink2);
                    title.setAttributedStringValue(&attributed_match(
                        &song.title,
                        query,
                        &font_title,
                        &color_ink,
                        &color_ink2,
                    ));
                    let end = if artist_text.is_empty() {
                        None
                    } else {
                        let lbl = make_label(self.mtm, "", &font_end, &color_ink2);
                        lbl.setAlignment(NSTextAlignment::Right);
                        lbl.setAttributedStringValue(&attributed_match(
                            artist_text,
                            query,
                            &font_end,
                            &color_ink,
                            &color_ink2,
                        ));
                        Some(lbl)
                    };
                    SuggestionRowView::new(
                        self.mtm,
                        idx,
                        &item.accessibility_label(),
                        Retained::into_super(art),
                        title,
                        end,
                        &self.view,
                    )
                }
                SuggestionItem::Playlist {
                    title: pl_title,
                    thumbnail_url,
                    ..
                } => {
                    let art = ArtView::new(self.mtm, ART_RADIUS);
                    self.art_cache
                        .bind_art(&art, thumbnail_url.as_deref(), ArtFallbackKind::Playlist);
                    let title = make_label(self.mtm, "", &font_title, &color_ink);
                    if has_query {
                        title.setAttributedStringValue(&attributed_match(
                            pl_title,
                            query,
                            &font_title,
                            &color_ink,
                            &color_ink2,
                        ));
                    } else {
                        title.setStringValue(&NSString::from_str(pl_title));
                    }
                    SuggestionRowView::new(
                        self.mtm,
                        idx,
                        &item.accessibility_label(),
                        Retained::into_super(art),
                        title,
                        None,
                        &self.view,
                    )
                }
            };

            let me_hover = Rc::downgrade(self);
            *row.ivars().on_hover.borrow_mut() = Some(Box::new(move |i| {
                if let Some(me) = me_hover.upgrade() {
                    me.set_selected(Some(i), false);
                }
            }));
            let me_pick = Rc::downgrade(self);
            *row.ivars().on_pick.borrow_mut() = Some(Box::new(move |i| {
                if let Some(me) = me_pick.upgrade() {
                    me.activate_index(i);
                }
            }));

            self.view.addSubview(&row);
            rows.push(row.clone());
            slots.push(LayoutSlot::Row(row));
        }

        self.view.set_rows(rows.clone());
        *self.items.borrow_mut() = new_items;
        *self.rows.borrow_mut() = rows;
        *self.slots.borrow_mut() = slots;
    }

    fn activate_index(&self, idx: usize) {
        let item = self.items.borrow().get(idx).cloned();
        self.close();
        if let Some(item) = item {
            dispatch_pick(&self.send, &item);
        }
    }

    fn set_selected(&self, next: Option<usize>, announce: bool) {
        let prev = self.selected.replace(next);
        self.sync_selected_rows();
        if prev != next {
            unsafe {
                NSAccessibilityPostNotification(
                    &self.view,
                    NSAccessibilitySelectedRowsChangedNotification,
                );
            }
        }
        if announce && let Some(idx) = next {
            let items = self.items.borrow();
            if let Some(item) = items.get(idx) {
                let msg = format!("{}, {} of {}", item.accessibility_label(), idx + 1, items.len());
                announce_text(&msg);
            }
        }
    }

    fn sync_selected_rows(&self) {
        let sel = self.selected.get();
        for (i, row) in self.rows.borrow().iter().enumerate() {
            row.set_selected(sel == Some(i));
        }
    }
}

fn dispatch_pick(send: &Rc<dyn Fn(Message)>, item: &SuggestionItem) {
    match item {
        SuggestionItem::Search { query } => send(Message::SubmitSearch(query.clone())),
        SuggestionItem::Song { song, .. } => send(Message::PlayNow(vec![song.clone()])),
        SuggestionItem::Playlist { id, .. } => {
            send(Message::SelectSidebar(SidebarSelection::Playlist(id.clone())))
        }
    }
}

fn build_items(query: &str, app: &App) -> Vec<SuggestionItem> {
    let trimmed = query.trim();
    let res = suggest::suggest(trimmed, app.playlists(), app.loaded_playlists());
    let mut items = Vec::with_capacity(1 + res.songs.len() + res.playlists.len());
    if !trimmed.is_empty() {
        items.push(SuggestionItem::Search {
            query: trimmed.to_string(),
        });
    }
    for song in res.songs {
        let artist_text = song
            .artists
            .iter()
            .map(|a| a.name.as_str())
            .filter(|n| !n.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        items.push(SuggestionItem::Song {
            song: song.clone(),
            artist_text,
        });
    }
    for pl in res.playlists {
        items.push(SuggestionItem::Playlist {
            id: pl.id.clone(),
            title: pl.title.clone(),
            thumbnail_url: pl.thumbnail_url.clone(),
        });
    }
    items
}

fn attributed_match(
    text: &str,
    query: &str,
    font: &NSFont,
    matched_color: &NSColor,
    rest_color: &NSColor,
) -> Retained<NSMutableAttributedString> {
    let base_attrs: Retained<NSDictionary<NSAttributedStringKey, AnyObject>> = unsafe {
        let keys: [&NSAttributedStringKey; 2] =
            [NSFontAttributeName, NSForegroundColorAttributeName];
        let vals: [&AnyObject; 2] = [
            &*(font as *const NSFont as *const AnyObject),
            &*(rest_color as *const NSColor as *const AnyObject),
        ];
        NSDictionary::from_slices(&keys, &vals)
    };
    let ns_text = NSString::from_str(text);
    let attr = unsafe {
        NSMutableAttributedString::initWithString_attributes(
            NSMutableAttributedString::alloc(),
            &ns_text,
            Some(&base_attrs),
        )
    };
    for range in suggest::matched_ranges(text, query) {
        let ns_range = utf16_range(text, range);
        if ns_range.length > 0 {
            unsafe {
                attr.addAttribute_value_range(
                    NSForegroundColorAttributeName,
                    matched_color,
                    ns_range,
                );
            }
        }
    }
    attr
}

fn utf16_range(s: &str, range: std::ops::Range<usize>) -> NSRange {
    let start = s[..range.start].encode_utf16().count();
    let len = s[range.start..range.end].encode_utf16().count();
    NSRange::new(start, len)
}

fn point_in_view(view: &NSView, win_pt: NSPoint) -> bool {
    let local = view.convertPoint_fromView(win_pt, None);
    let b = view.bounds();
    local.x >= b.origin.x
        && local.x <= b.origin.x + b.size.width
        && local.y >= b.origin.y
        && local.y <= b.origin.y + b.size.height
}

fn is_text_focused(window: &NSWindow) -> bool {
    window.firstResponder().is_some_and(|fr| {
        fr.clone().downcast::<NSText>().is_ok() || fr.downcast::<NSTextField>().is_ok()
    })
}
