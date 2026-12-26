use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::Instant;

use block2::StackBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityCustomAction, NSAnimationContext, NSBezierPath, NSClipView,
    NSColor, NSControl,
    NSControlTextEditingDelegate, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType,
    NSFocusRingType, NSMenu, NSMenuItem, NSResponder, NSScrollView, NSTableColumn,
    NSTableRowView, NSTableView, NSTableViewAnimationOptions, NSTableViewColumnAutoresizingStyle,
    NSTableViewDataSource, NSTableViewDelegate, NSTableViewStyle, NSTextField, NSTrackingArea,
    NSTrackingAreaOptions, NSUserInterfaceItemIdentification, NSView,
    NSViewBoundsDidChangeNotification,
};
use objc2_foundation::{
    NSArray, NSDate, NSDefaultRunLoopMode, NSIndexSet, NSMutableIndexSet, NSNotification,
    NSNotificationCenter, NSNumber, NSPoint, NSRect, NSSize, NSString, ns_string,
};

use crate::app::{App, Message, NewPlaylistSource, PlaybackStatus, PlaylistSummary};
use crate::model::{EntryId, Song, VideoId};
use crate::queue::QueueEntry;

use super::accent::{RoomFill, current_accent_color, is_view_dark};
use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::highlight::RowHighlight;
use super::motion::{
    HOVER_DURATION, highlight_spring, presented_position, reduce_motion, without_implicit_actions,
};
use super::theme::{
    ActionButton, ButtonStyle, EqualizerView, SurfaceView, color_row_selected,
    font_medium, font_mono_digits, font_regular, font_semibold, format_accessible_duration,
    hairline, increase_contrast, ink, ink2, inset_rect, install_tracking_area, make_label, raised,
    rgba, table_shows_focus_ring,
};

pub const QUEUE_COL_W: f64 = 296.0;
const QUEUE_HEADER_H: f64 = 48.0;
const QUEUE_ROW_H: f64 = 46.0;
const QUEUE_PAD_X: f64 = 10.0;
const QUEUE_ART_SZ: f64 = 32.0;
const QUEUE_REMOVE_SZ: f64 = 28.0;
const DRAG_THRESHOLD: f64 = 4.0;
const AUTO_SCROLL_ZONE: f64 = 48.0;
const AUTO_SCROLL_MAX_SPEED: f64 = 420.0;

fn drag_target_index_at(top_y: f64, row_count: usize) -> usize {
    if row_count == 0 {
        return 0;
    }
    (top_y / QUEUE_ROW_H)
        .round()
        .clamp(0.0, (row_count - 1) as f64) as usize
}

fn auto_scroll_speed(pointer_y: f64, visible_height: f64) -> f64 {
    if visible_height <= 0.0 {
        return 0.0;
    }
    let zone = AUTO_SCROLL_ZONE.min(visible_height * 0.4);
    if zone <= 0.0 {
        return 0.0;
    }
    if pointer_y < zone {
        let frac = ((zone - pointer_y) / zone).clamp(0.0, 1.0);
        -AUTO_SCROLL_MAX_SPEED * frac * frac
    } else if pointer_y > visible_height - zone {
        let frac = ((pointer_y - (visible_height - zone)) / zone).clamp(0.0, 1.0);
        AUTO_SCROLL_MAX_SPEED * frac * frac
    } else {
        0.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DragSession {
    entry_id: EntryId,
    from_index: usize,
    to_index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DragUpdate {
    Keep(DragSession),
    Cancel,
}

fn reconcile_drag(session: &DragSession, new_ids: &[EntryId], pointer_row: usize) -> DragUpdate {
    let Some(new_from) = new_ids.iter().position(|&id| id == session.entry_id) else {
        return DragUpdate::Cancel;
    };
    let max_idx = new_ids.len().saturating_sub(1);
    DragUpdate::Keep(DragSession {
        entry_id: session.entry_id,
        from_index: new_from,
        to_index: pointer_row.min(max_idx),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum QueueUpdatePlan {
    None,
    FullReload,
    Move { from: usize, to: usize },
    Diff {
        removed: Vec<usize>,
        inserted: Vec<usize>,
    },
}

fn plan_queue_update(old_ids: &[EntryId], new_ids: &[EntryId]) -> QueueUpdatePlan {
    if old_ids == new_ids {
        return QueueUpdatePlan::None;
    }
    if old_ids.is_empty() || new_ids.is_empty() {
        return QueueUpdatePlan::FullReload;
    }
    let old_set: HashSet<EntryId> = old_ids.iter().copied().collect();
    let new_set: HashSet<EntryId> = new_ids.iter().copied().collect();
    if old_set.is_disjoint(&new_set) {
        return QueueUpdatePlan::FullReload;
    }
    if old_ids.len() == new_ids.len() && old_set == new_set {
        let lo = old_ids
            .iter()
            .zip(new_ids)
            .position(|(a, b)| a != b)
            .unwrap_or(0);
        let hi = old_ids
            .iter()
            .zip(new_ids)
            .rposition(|(a, b)| a != b)
            .unwrap_or(lo);
        if lo < hi {
            if old_ids[hi] == new_ids[lo] && old_ids[lo..hi] == new_ids[lo + 1..=hi] {
                return QueueUpdatePlan::Move { from: hi, to: lo };
            }
            if old_ids[lo] == new_ids[hi] && old_ids[lo + 1..=hi] == new_ids[lo..hi] {
                return QueueUpdatePlan::Move { from: lo, to: hi };
            }
        }
        return QueueUpdatePlan::FullReload;
    }
    let removed: Vec<usize> = old_ids
        .iter()
        .enumerate()
        .filter(|(_, id)| !new_set.contains(id))
        .map(|(i, _)| i)
        .collect();
    let inserted: Vec<usize> = new_ids
        .iter()
        .enumerate()
        .filter(|(_, id)| !old_set.contains(id))
        .map(|(i, _)| i)
        .collect();
    let kept_old = old_ids.iter().filter(|id| new_set.contains(id));
    let kept_new = new_ids.iter().filter(|id| old_set.contains(id));
    if kept_old.eq(kept_new) {
        QueueUpdatePlan::Diff { removed, inserted }
    } else {
        QueueUpdatePlan::FullReload
    }
}

fn index_set(indices: &[usize]) -> Retained<NSIndexSet> {
    let set = NSMutableIndexSet::indexSet();
    for &idx in indices {
        set.addIndex(idx);
    }
    set.into_super()
}

fn row_shift_for_drag(row: usize, from: usize, to: usize) -> f64 {
    if row == from {
        0.0
    } else if row > from && row <= to {
        -QUEUE_ROW_H
    } else if row < from && row >= to {
        QUEUE_ROW_H
    } else {
        0.0
    }
}

fn row_layer_anchor_y(row_view: &QueueRowView) -> f64 {
    row_view.layer().map(|l| l.anchorPoint().y).unwrap_or(0.0)
}

fn row_resting_pos_y(table: &NSTableView, row: usize, row_view: &QueueRowView) -> f64 {
    let frame = table.rectOfRow(row as isize);
    frame.origin.y + row_layer_anchor_y(row_view) * frame.size.height
}

fn set_row_pos_y_instant(row_view: &QueueRowView, target_y: f64) {
    let Some(layer) = row_view.layer() else {
        return;
    };
    let pos = layer.position();
    without_implicit_actions(|| {
        layer.removeAnimationForKey(ns_string!("position.y"));
        layer.setPosition(NSPoint::new(pos.x, target_y));
    });
}

fn animate_row_y_from(row_view: &QueueRowView, from_y: f64, target_y: f64) {
    let Some(layer) = row_view.layer() else {
        return;
    };
    let key = ns_string!("position.y");
    let pos = layer.position();
    without_implicit_actions(|| {
        layer.setPosition(NSPoint::new(pos.x, target_y));
    });
    if reduce_motion() || (from_y - target_y).abs() < 0.5 {
        layer.removeAnimationForKey(key);
        return;
    }
    let anim = highlight_spring(key);
    unsafe {
        anim.setFromValue(Some(&NSNumber::new_f64(from_y)));
        anim.setToValue(Some(&NSNumber::new_f64(target_y)));
    }
    layer.addAnimation_forKey(&anim, Some(key));
}

fn animate_row_y(row_view: &QueueRowView, target_y: f64) {
    let Some(layer) = row_view.layer() else {
        return;
    };
    let from_y = presented_position(&layer).y;
    animate_row_y_from(row_view, from_y, target_y);
}

fn move_announcement(title: &str, new_index: usize, total: usize) -> String {
    format!("Moved {title} to position {} of {total}", new_index + 1)
}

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

#[derive(Default)]
pub struct QueueRowViewIvars {
    lifted: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSTableRowView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = QueueRowViewIvars]
    pub struct QueueRowView;

    unsafe impl NSObjectProtocol for QueueRowView {}

    impl QueueRowView {
        #[unsafe(method(drawSelectionInRect:))]
        fn draw_selection_in_rect(&self, _dirty_rect: NSRect) {
            if self.ivars().lifted.get() {
                return;
            }
            let bounds = self.bounds();
            let table = unsafe { self.superview() }.and_then(|sv| sv.downcast::<QueueTableView>().ok());
            let row = table.as_ref().map(|tv| tv.rowForView(self)).unwrap_or(-1);
            let skip_fill = table
                .as_ref()
                .is_some_and(|tv| row >= 0 && tv.ivars().highlight.owns_selection(row));
            if !skip_fill {
                color_row_selected().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 6.0, 6.0).fill();
            }
            if let Some(tv) = table.as_ref()
                && table_shows_focus_ring(tv)
            {
                ink().setStroke();
                let ring = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    inset_rect(bounds, 1.0, 1.0),
                    5.0,
                    5.0,
                );
                ring.setLineWidth(2.0);
                ring.stroke();
            }
        }

        #[unsafe(method(drawBackgroundInRect:))]
        fn draw_background_in_rect(&self, _dirty_rect: NSRect) {
            if !self.ivars().lifted.get() {
                return;
            }
            let bounds = self.bounds();
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 6.0, 6.0);
            raised().setFill();
            path.fill();
            hairline().setStroke();
            let border = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                inset_rect(bounds, 0.5, 0.5),
                5.5,
                5.5,
            );
            border.setLineWidth(1.0);
            border.stroke();
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            if self.ivars().lifted.get()
                && let Some(layer) = self.layer()
            {
                let opacity = if is_view_dark(self) { 0.35 } else { 0.13 };
                without_implicit_actions(|| layer.setShadowOpacity(opacity));
            }
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(accessibilityPerformMoveUp:))]
        fn accessibility_perform_move_up(&self, _sender: Option<&NSObject>) -> bool {
            self.request_move(-1)
        }

        #[unsafe(method(accessibilityPerformMoveDown:))]
        fn accessibility_perform_move_down(&self, _sender: Option<&NSObject>) -> bool {
            self.request_move(1)
        }

        #[unsafe(method_id(accessibilityCustomActions))]
        fn accessibility_custom_actions(&self) -> Option<Retained<NSArray<NSAccessibilityCustomAction>>> {
            self.custom_actions()
        }
    }
);

impl QueueRowView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(QueueRowViewIvars::default());
        let rv: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        rv.setWantsLayer(true);
        rv.setSelectionHighlightStyle(objc2_app_kit::NSTableViewSelectionHighlightStyle::Regular);
        rv
    }

    fn custom_actions(&self) -> Option<Retained<NSArray<NSAccessibilityCustomAction>>> {
        let tv = unsafe { self.superview() }?.downcast::<QueueTableView>().ok()?;
        let row = tv.rowForView(self);
        let count = tv.numberOfRows();
        if row < 0 || count < 2 {
            return None;
        }
        let target: &ProtocolObject<dyn NSObjectProtocol> = ProtocolObject::from_ref(self);
        let mut actions = Vec::new();
        if row > 0 {
            let act = unsafe {
                NSAccessibilityCustomAction::initWithName_target_selector(
                    NSAccessibilityCustomAction::alloc(),
                    ns_string!("Move up"),
                    target,
                    sel!(accessibilityPerformMoveUp:),
                )
            };
            actions.push(act);
        }
        if row + 1 < count {
            let act = unsafe {
                NSAccessibilityCustomAction::initWithName_target_selector(
                    NSAccessibilityCustomAction::alloc(),
                    ns_string!("Move down"),
                    target,
                    sel!(accessibilityPerformMoveDown:),
                )
            };
            actions.push(act);
        }
        (!actions.is_empty()).then(|| NSArray::from_retained_slice(&actions))
    }

    fn set_lifted(&self, lifted: bool) {
        if self.ivars().lifted.replace(lifted) == lifted {
            return;
        }
        if let Some(layer) = self.layer() {
            without_implicit_actions(|| {
                if lifted {
                    layer.setZPosition(10.0);
                    layer.setShadowOpacity(if is_view_dark(self) { 0.35 } else { 0.13 });
                    layer.setShadowRadius(10.0);
                    layer.setShadowOffset(NSSize::new(0.0, -4.0));
                } else {
                    layer.setZPosition(0.0);
                    layer.setShadowOpacity(0.0);
                }
            });
        }
        self.setNeedsDisplay(true);
    }

    fn sync_hovered(&self, hovered: bool) {
        if let Some(cell) = self
            .subviews()
            .iter()
            .find_map(|sv| sv.downcast::<QueueCellView>().ok())
        {
            cell.set_hovered(hovered);
        }
    }

    fn request_move(&self, delta: isize) -> bool {
        let Some(tv) = unsafe { self.superview() }.and_then(|sv| sv.downcast::<QueueTableView>().ok())
        else {
            return false;
        };
        let row = tv.rowForView(self);
        if row < 0 {
            return false;
        }
        if let Some(cb) = tv.ivars().on_move_row.borrow().as_ref() {
            cb(row as usize, delta)
        } else {
            false
        }
    }
}

pub struct QueueCellIvars {
    art: Retained<ArtView>,
    eq_scrim: Retained<SurfaceView>,
    eq: Retained<EqualizerView>,
    title: Retained<NSTextField>,
    subtitle: Retained<NSTextField>,
    remove_btn: Retained<ActionButton>,
    entry_id: Cell<Option<EntryId>>,
    is_current: Cell<bool>,
    hovered: Cell<bool>,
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
    fn new(mtm: MainThreadMarker, send: Rc<dyn Fn(Message)>) -> Retained<Self> {
        let art = ArtView::new(mtm, 3.0);

        let eq_scrim = SurfaceView::new(mtm);
        eq_scrim.set_background(Some(rgba(0.0, 0.0, 0.0, 0.62)));
        eq_scrim.set_corner_radius(3.0);
        eq_scrim.set_blocks_window_drag(true);
        eq_scrim.setAccessibilityElement(false);
        eq_scrim.setHidden(true);

        let eq = EqualizerView::new(mtm);
        eq.set_on_art(true);
        eq_scrim.addSubview(&eq);

        let title = make_label(mtm, "", &font_medium(13.0), &ink());
        let subtitle = make_label(mtm, "", &font_regular(12.0), &ink2());

        let remove_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        remove_btn.set_symbol("xmark", 11.5, "Remove from queue");
        remove_btn.setHidden(true);

        let ivars = QueueCellIvars {
            art: art.clone(),
            eq_scrim: eq_scrim.clone(),
            eq: eq.clone(),
            title: title.clone(),
            subtitle: subtitle.clone(),
            remove_btn: remove_btn.clone(),
            entry_id: Cell::new(None),
            is_current: Cell::new(false),
            hovered: Cell::new(false),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        let cell: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(QUEUE_COL_W - 20.0, QUEUE_ROW_H))]
        };
        {
            let cell_w = Weak::from_retained(&cell);
            remove_btn.set_on_click(move || {
                if let Some(c) = cell_w.load()
                    && let Some(id) = c.ivars().entry_id.get()
                {
                    send(Message::RemoveFromQueue(vec![id]));
                }
            });
        }
        cell.addSubview(&art);
        cell.addSubview(&eq_scrim);
        cell.addSubview(&title);
        cell.addSubview(&subtitle);
        cell.addSubview(&remove_btn);
        cell
    }

    fn bind(&self, row: &QueueRowModel, is_selected: bool, hovered: bool, art_cache: &ArtCache) {
        self.ivars().entry_id.set(Some(row.entry.id));
        self.ivars().is_current.set(row.is_current);
        self.ivars().hovered.set(hovered);

        art_cache.bind_art(
            &self.ivars().art,
            row.entry.song.thumbnail_url.as_deref(),
            ArtFallbackKind::Song,
        );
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

        if row.is_current {
            self.ivars().eq_scrim.setHidden(false);
            self.ivars().eq.set_playing(row.is_playing);
            self.ivars().title.setTextColor(Some(&current_accent_color()));
            self.ivars().subtitle.setTextColor(Some(&ink2()));
        } else {
            self.ivars().eq.set_playing(false);
            self.ivars().eq_scrim.setHidden(true);
            let title_col = if is_selected || !row.is_played {
                ink()
            } else {
                ink2()
            };
            self.ivars().title.setTextColor(Some(&title_col));
            self.ivars().subtitle.setTextColor(Some(&ink2()));
        }
        self.ivars()
            .remove_btn
            .setHidden(!(hovered && !row.is_current));
        let ax = row.ax_description();
        self.setAccessibilityLabel(Some(&NSString::from_str(&ax)));
        self.layout_children();
    }

    fn set_hovered(&self, hovered: bool) {
        if self.ivars().hovered.replace(hovered) == hovered {
            return;
        }
        let show_remove = hovered && !self.ivars().is_current.get();
        self.ivars().remove_btn.setHidden(!show_remove);
        self.layout_children();
    }

    fn layout_children(&self) {
        let w = self.bounds().size.width;
        let art_y = (QUEUE_ROW_H - QUEUE_ART_SZ) * 0.5;
        let art_rect = NSRect::new(
            NSPoint::new(QUEUE_PAD_X, art_y),
            NSSize::new(QUEUE_ART_SZ, QUEUE_ART_SZ),
        );
        self.ivars().art.setFrame(art_rect);
        self.ivars().eq_scrim.setFrame(art_rect);
        self.ivars().eq.setFrame(NSRect::new(
            NSPoint::new((QUEUE_ART_SZ - 16.0) * 0.5, (QUEUE_ART_SZ - 16.0) * 0.5),
            NSSize::new(16.0, 16.0),
        ));

        let tx = QUEUE_PAD_X + QUEUE_ART_SZ + 10.0;
        let show_remove = !self.ivars().remove_btn.isHidden();
        let right_pad = if show_remove {
            QUEUE_PAD_X + QUEUE_REMOVE_SZ + 6.0
        } else {
            QUEUE_PAD_X
        };
        let tw = (w - tx - right_pad).max(40.0);
        self.ivars()
            .title
            .setFrame(NSRect::new(NSPoint::new(tx, 7.0), NSSize::new(tw, 17.0)));
        self.ivars()
            .subtitle
            .setFrame(NSRect::new(NSPoint::new(tx, 24.0), NSSize::new(tw, 16.0)));
        self.ivars().remove_btn.setFrame(NSRect::new(
            NSPoint::new(w - QUEUE_PAD_X - QUEUE_REMOVE_SZ, (QUEUE_ROW_H - QUEUE_REMOVE_SZ) * 0.5),
            NSSize::new(QUEUE_REMOVE_SZ, QUEUE_REMOVE_SZ),
        ));
    }
}

pub struct QueueTableDelegateIvars {
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    art_cache: ArtCache,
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
            QUEUE_ROW_H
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
                rv.sync_hovered(tv.ivars().highlight.hovered_row() == Some(row));
                if row >= 0 {
                    tv.apply_drag_to_new_row_view(row as usize, rv);
                }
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
                rv.set_lifted(false);
                rv.sync_hovered(false);
            }
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn table_view_selection_did_change(&self, notification: &NSNotification) {
            let Some(obj) = notification.object() else {
                return;
            };
            let Ok(tv) = obj.downcast::<QueueTableView>() else {
                return;
            };
            tv.refresh_hover();
            let rows = self.ivars().rows.borrow();
            let hovered = tv.ivars().highlight.hovered_row();
            for r in 0..rows.len() as isize {
                if let Some(view) = tv.viewAtColumn_row_makeIfNecessary(0, r, false)
                    && let Ok(cell) = view.downcast::<QueueCellView>()
                    && let Some(model) = rows.get(r as usize)
                {
                    cell.bind(model, tv.isRowSelected(r), hovered == Some(r), &self.ivars().art_cache);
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
                let created = QueueCellView::new(self.ivars().mtm, self.ivars().send.clone());
                created.setIdentifier(Some(id));
                created
            };
        let hovered = table_view
            .downcast_ref::<QueueTableView>()
            .is_some_and(|tv| tv.ivars().highlight.hovered_row() == Some(row));
        if let Some(model) = self.ivars().rows.borrow().get(row as usize) {
            cell.bind(
                model,
                table_view.isRowSelected(row),
                hovered,
                &self.ivars().art_cache,
            );
        }
        Some(cell.into_super())
    }
}

type MoveRowCb = RefCell<Option<Box<dyn Fn(usize, isize) -> bool>>>;
type EntryIdCb = RefCell<Option<Box<dyn Fn(usize) -> Option<EntryId>>>>;
type DropEntryCb = RefCell<Option<Box<dyn Fn(EntryId, usize)>>>;
type ContextMenuCb = RefCell<Option<Box<dyn Fn(isize) -> Option<Retained<NSMenu>>>>>;

struct ActiveDrag {
    session: DragSession,
    grab_offset_y: f64,
    last_win_pt: NSPoint,
    dragged_top_y: f64,
    last_shift: HashMap<usize, f64>,
    cancelled_externally: bool,
}

pub struct QueueTableIvars {
    on_activate: RefCell<Option<Box<dyn Fn()>>>,
    on_delete: RefCell<Option<Box<dyn Fn()>>>,
    on_space: RefCell<Option<Box<dyn Fn()>>>,
    on_move_row: MoveRowCb,
    on_entry_id: EntryIdCb,
    on_drop_entry: DropEntryCb,
    on_context_menu: ContextMenuCb,
    active_drag: RefCell<Option<ActiveDrag>>,
    pending_drop_settle: Cell<Option<(EntryId, f64)>>,
    highlight: RowHighlight,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
}

impl Default for QueueTableIvars {
    fn default() -> Self {
        Self {
            on_activate: RefCell::new(None),
            on_delete: RefCell::new(None),
            on_space: RefCell::new(None),
            on_move_row: RefCell::new(None),
            on_entry_id: RefCell::new(None),
            on_drop_entry: RefCell::new(None),
            on_context_menu: RefCell::new(None),
            active_drag: RefCell::new(None),
            pending_drop_settle: Cell::new(None),
            highlight: RowHighlight::new(0.0, 0.0, 6.0),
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

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.ivars().highlight.update_appearance(self);
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                self.redraw_selected_rows();
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok {
                self.redraw_selected_rows();
            }
            ok
        }

        #[unsafe(method(reloadData))]
        fn reload_data(&self) {
            self.clear_hover();
            let _: () = unsafe { msg_send![super(self), reloadData] };
            self.refresh_hover();
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let mods = event.modifierFlags();
            let multi_mod = mods.intersects(
                NSEventModifierFlags::Command
                    | NSEventModifierFlags::Shift
                    | NSEventModifierFlags::Option
                    | NSEventModifierFlags::Control,
            );
            let count = self.numberOfRows();
            let start_pt = self.convertPoint_fromView(event.locationInWindow(), None);
            let from_row = self.rowAtPoint(start_pt);
            if multi_mod || event.clickCount() >= 2 || from_row < 0 || count < 2 {
                let _: () = unsafe { msg_send![super(self), mouseDown: event] };
                return;
            }
            let Some(win) = self.window() else {
                let _: () = unsafe { msg_send![super(self), mouseDown: event] };
                return;
            };
            let from = from_row as usize;
            let entry_id = self
                .ivars()
                .on_entry_id
                .borrow()
                .as_ref()
                .and_then(|cb| cb(from));
            let Some(entry_id) = entry_id else {
                let _: () = unsafe { msg_send![super(self), mouseDown: event] };
                return;
            };

            let grab_offset_y = start_pt.y - self.rectOfRow(from_row).origin.y;
            let mut dragging = false;
            let mut cancelled = false;
            let mut last_win_pt = event.locationInWindow();
            let mut last_tick = Instant::now();
            let mask =
                NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp | NSEventMask::KeyDown;

            loop {
                if dragging
                    && self
                        .ivars()
                        .active_drag
                        .borrow()
                        .as_ref()
                        .is_some_and(|d| d.cancelled_externally)
                {
                    cancelled = true;
                    break;
                }
                let scroll_speed = if dragging {
                    self.current_auto_scroll_speed(last_win_pt)
                } else {
                    0.0
                };
                let wait = if scroll_speed != 0.0 {
                    1.0 / 60.0
                } else {
                    0.05
                };
                let next = unsafe {
                    win.nextEventMatchingMask_untilDate_inMode_dequeue(
                        mask,
                        Some(&NSDate::dateWithTimeIntervalSinceNow(wait)),
                        NSDefaultRunLoopMode,
                        true,
                    )
                };
                let now = Instant::now();
                let dt = now.saturating_duration_since(last_tick).as_secs_f64().min(0.05);
                last_tick = now;

                let Some(ev) = next else {
                    if dragging && self.step_auto_scroll(last_win_pt, dt) {
                        self.update_drag_from_win_pt(last_win_pt);
                    }
                    continue;
                };
                match ev.r#type() {
                    NSEventType::KeyDown => {
                        if ev.keyCode() == 53 {
                            cancelled = true;
                            break;
                        }
                    }
                    NSEventType::LeftMouseDragged => {
                        last_win_pt = ev.locationInWindow();
                        let cur_pt = self.convertPoint_fromView(last_win_pt, None);
                        let dy = cur_pt.y - start_pt.y;
                        if !dragging && dy.abs() < DRAG_THRESHOLD {
                            continue;
                        }
                        if !dragging {
                            dragging = true;
                            self.clear_hover();
                            let row_count = self.numberOfRows().max(0) as usize;
                            let dragged_top_y = (cur_pt.y - grab_offset_y)
                                .clamp(0.0, (row_count.saturating_sub(1) as f64) * QUEUE_ROW_H);
                            let to = drag_target_index_at(dragged_top_y, row_count);
                            *self.ivars().active_drag.borrow_mut() = Some(ActiveDrag {
                                session: DragSession {
                                    entry_id,
                                    from_index: from,
                                    to_index: to,
                                },
                                grab_offset_y,
                                last_win_pt,
                                dragged_top_y,
                                last_shift: HashMap::new(),
                                cancelled_externally: false,
                            });
                        }
                        self.update_drag_from_win_pt(last_win_pt);
                        let _ = self.step_auto_scroll(last_win_pt, dt);
                    }
                    NSEventType::LeftMouseUp => {
                        break;
                    }
                    _ => {}
                }
            }

            let finished = self.ivars().active_drag.borrow_mut().take();
            if dragging && let Some(drag) = finished {
                let cancelled = cancelled || drag.cancelled_externally;
                let row_count = self.numberOfRows().max(0) as usize;
                if cancelled {
                    self.reset_all_row_views(row_count);
                    self.refresh_hover();
                } else if drag.session.to_index != drag.session.from_index {
                    self.unlift_all_row_views(row_count);
                    self.ivars()
                        .pending_drop_settle
                        .set(Some((drag.session.entry_id, drag.dragged_top_y)));
                    if let Some(cb) = self.ivars().on_drop_entry.borrow().as_ref() {
                        cb(drag.session.entry_id, drag.session.to_index);
                    }
                    // settle locally if the move did not apply synchronously
                    if let Some((pending_id, drop_top_y)) =
                        self.ivars().pending_drop_settle.take()
                        && pending_id == drag.session.entry_id
                        && let Some(rv) =
                            self.rowViewAtRow_makeIfNecessary(drag.session.from_index as isize, false)
                        && let Ok(qrv) = rv.downcast::<QueueRowView>()
                    {
                        let from_y = drop_top_y + row_layer_anchor_y(&qrv) * QUEUE_ROW_H;
                        let target_y = row_resting_pos_y(self, drag.session.from_index, &qrv);
                        animate_row_y_from(&qrv, from_y, target_y);
                    }
                    self.refresh_hover();
                } else {
                    self.reset_all_row_views(row_count);
                    if let Some(rv) =
                        self.rowViewAtRow_makeIfNecessary(drag.session.from_index as isize, false)
                        && let Ok(qrv) = rv.downcast::<QueueRowView>()
                    {
                        let from_y = drag.dragged_top_y + row_layer_anchor_y(&qrv) * QUEUE_ROW_H;
                        let target_y = row_resting_pos_y(self, drag.session.from_index, &qrv);
                        animate_row_y_from(&qrv, from_y, target_y);
                    }
                    self.refresh_hover();
                }
            } else if !cancelled {
                let set = NSIndexSet::indexSetWithIndex(from);
                self.selectRowIndexes_byExtendingSelection(&set, false);
                let _ = win.makeFirstResponder(Some(self));
            }
        }

        #[unsafe(method(doubleClickedRow:))]
        fn double_clicked_row(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_activate.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let mods = event.modifierFlags();
            let opt_only = mods.contains(NSEventModifierFlags::Option)
                && !mods.intersects(NSEventModifierFlags::Command | NSEventModifierFlags::Control);
            if opt_only {
                let delta = match event.keyCode() {
                    126 => Some(-1),
                    125 => Some(1),
                    _ => None,
                };
                if let Some(d) = delta {
                    let row = self.selectedRow();
                    if self.numberOfSelectedRows() == 1 && row >= 0 {
                        if let Some(cb) = self.ivars().on_move_row.borrow().as_ref() {
                            let _ = cb(row as usize, d);
                        }
                        return;
                    }
                }
            }
            let plain = !mods.intersects(
                NSEventModifierFlags::Command
                    | NSEventModifierFlags::Option
                    | NSEventModifierFlags::Control,
            );
            if plain
                && let Some(chars) = event.charactersIgnoringModifiers()
            {
                let s = chars.to_string();
                let key_code = event.keyCode();
                if (s == "\r" || s == "\n" || key_code == 36 || key_code == 76)
                    && let Some(cb) = self.ivars().on_activate.borrow().as_ref()
                {
                    cb();
                    return;
                }
                if (s == "\u{8}"
                    || s == "\u{7f}"
                    || s == "\u{f728}"
                    || key_code == 51
                    || key_code == 117)
                    && let Some(cb) = self.ivars().on_delete.borrow().as_ref()
                {
                    cb();
                    return;
                }
                if s == " "
                    && let Some(cb) = self.ivars().on_space.borrow().as_ref()
                {
                    cb();
                    return;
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
        tv.setWantsLayer(true);
        tv.setRowHeight(QUEUE_ROW_H);
        tv.setHeaderView(None);
        tv.setBackgroundColor(&NSColor::clearColor());
        tv.setIntercellSpacing(NSSize::new(0.0, 0.0));
        tv.setAllowsMultipleSelection(true);
        tv.setAllowsEmptySelection(true);
        tv.setAllowsTypeSelect(false);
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
        let (prev, next) = self.ivars().highlight.refresh(self);
        if prev != next {
            self.sync_row(prev, false);
            self.sync_row(next, true);
        }
    }

    fn clear_hover(&self) {
        if let Some(prev) = self.ivars().highlight.clear(self) {
            self.sync_row(Some(prev), false);
        }
    }

    fn sync_row(&self, row: Option<isize>, hovered: bool) {
        let Some(r) = row else {
            return;
        };
        if r >= 0
            && r < self.numberOfRows()
            && let Some(rv) = self.rowViewAtRow_makeIfNecessary(r, false)
            && let Ok(qrv) = rv.downcast::<QueueRowView>()
        {
            qrv.sync_hovered(hovered);
        }
    }

    fn redraw_selected_rows(&self) {
        let count = self.numberOfRows();
        let indices = self.selectedRowIndexes();
        let mut cur = indices.firstIndex();
        while cur != objc2_foundation::NSNotFound as usize {
            let row = cur as isize;
            if row < count
                && let Some(rv) = self.rowViewAtRow_makeIfNecessary(row, false)
            {
                rv.setNeedsDisplay(true);
            }
            cur = indices.indexGreaterThanIndex(cur);
        }
    }

    fn clip_view(&self) -> Option<Retained<NSClipView>> {
        unsafe { self.superview() }?.downcast::<NSClipView>().ok()
    }

    fn current_auto_scroll_speed(&self, win_pt: NSPoint) -> f64 {
        let Some(clip) = self.clip_view() else {
            return 0.0;
        };
        let bounds = clip.bounds();
        let pt = clip.convertPoint_fromView(win_pt, None);
        auto_scroll_speed(pt.y - bounds.origin.y, bounds.size.height)
    }

    fn step_auto_scroll(&self, win_pt: NSPoint, dt: f64) -> bool {
        let speed = self.current_auto_scroll_speed(win_pt);
        if speed == 0.0 || dt <= 0.0 {
            return false;
        }
        let Some(clip) = self.clip_view() else {
            return false;
        };
        let scroll = self.enclosingScrollView();
        let bounds = clip.bounds();
        let doc_h = self.bounds().size.height;
        let max_y = (doc_h - bounds.size.height).max(0.0);
        let next_y = (bounds.origin.y + speed * dt).clamp(0.0, max_y);
        if (next_y - bounds.origin.y).abs() <= 0.05 {
            return false;
        }
        clip.scrollToPoint(NSPoint::new(bounds.origin.x, next_y));
        if let Some(sv) = scroll {
            sv.reflectScrolledClipView(&clip);
        }
        true
    }

    fn update_drag_from_win_pt(&self, win_pt: NSPoint) {
        let row_count = self.numberOfRows().max(0) as usize;
        if row_count == 0 {
            return;
        }
        let cur_pt = self.convertPoint_fromView(win_pt, None);
        let (from, dragged_top_y, updates) = {
            let mut guard = self.ivars().active_drag.borrow_mut();
            let Some(drag) = guard.as_mut() else {
                return;
            };
            if drag.cancelled_externally {
                return;
            }
            drag.last_win_pt = win_pt;
            let max_top = row_count.saturating_sub(1) as f64 * QUEUE_ROW_H;
            let top = (cur_pt.y - drag.grab_offset_y).clamp(0.0, max_top);
            let to = drag_target_index_at(top, row_count);
            drag.dragged_top_y = top;
            drag.session.to_index = to;
            let from = drag.session.from_index;
            let mut updates = Vec::new();
            for r in 0..row_count {
                if r == from {
                    continue;
                }
                let shift = row_shift_for_drag(r, from, to);
                if drag.last_shift.get(&r).copied().unwrap_or(0.0) != shift {
                    drag.last_shift.insert(r, shift);
                    updates.push((r, shift));
                }
            }
            (from, top, updates)
        };
        if let Some(rv) = self.rowViewAtRow_makeIfNecessary(from as isize, false)
            && let Ok(qrv) = rv.downcast::<QueueRowView>()
        {
            qrv.set_lifted(true);
            set_row_pos_y_instant(&qrv, dragged_top_y + row_layer_anchor_y(&qrv) * QUEUE_ROW_H);
        }
        for (r, shift) in updates {
            if let Some(rv) = self.rowViewAtRow_makeIfNecessary(r as isize, false)
                && let Ok(qrv) = rv.downcast::<QueueRowView>()
            {
                let resting = row_resting_pos_y(self, r, &qrv);
                animate_row_y(&qrv, resting + shift);
            }
        }
    }

    fn apply_drag_to_new_row_view(&self, row: usize, rv: &QueueRowView) {
        let mut guard = self.ivars().active_drag.borrow_mut();
        let Some(drag) = guard.as_mut() else {
            return;
        };
        if drag.cancelled_externally {
            return;
        }
        if row == drag.session.from_index {
            rv.set_lifted(true);
            set_row_pos_y_instant(rv, drag.dragged_top_y + row_layer_anchor_y(rv) * QUEUE_ROW_H);
        } else {
            rv.set_lifted(false);
            let shift = row_shift_for_drag(row, drag.session.from_index, drag.session.to_index);
            drag.last_shift.insert(row, shift);
            if shift != 0.0 {
                let resting = row_resting_pos_y(self, row, rv);
                set_row_pos_y_instant(rv, resting + shift);
            }
        }
    }

    fn reconcile_active_drag(&self, new_ids: &[EntryId]) {
        let Some((session, grab_offset_y, last_win_pt)) = self
            .ivars()
            .active_drag
            .borrow()
            .as_ref()
            .filter(|d| !d.cancelled_externally)
            .map(|d| (d.session.clone(), d.grab_offset_y, d.last_win_pt))
        else {
            return;
        };
        let cur_pt = self.convertPoint_fromView(last_win_pt, None);
        let max_top = new_ids.len().saturating_sub(1) as f64 * QUEUE_ROW_H;
        let top = (cur_pt.y - grab_offset_y).clamp(0.0, max_top);
        let pointer_row = drag_target_index_at(top, new_ids.len());
        match reconcile_drag(&session, new_ids, pointer_row) {
            DragUpdate::Cancel => {
                if let Some(drag) = self.ivars().active_drag.borrow_mut().as_mut() {
                    drag.cancelled_externally = true;
                }
                self.reset_all_row_views(self.numberOfRows().max(0) as usize);
            }
            DragUpdate::Keep(updated) => {
                {
                    let mut guard = self.ivars().active_drag.borrow_mut();
                    if let Some(drag) = guard.as_mut() {
                        drag.session = updated.clone();
                        drag.dragged_top_y = top;
                        drag.last_shift.clear();
                        for r in 0..new_ids.len() {
                            if r != updated.from_index {
                                let shift = row_shift_for_drag(r, updated.from_index, updated.to_index);
                                drag.last_shift.insert(r, shift);
                            }
                        }
                    }
                }
                for r in 0..new_ids.len() {
                    if let Some(rv) = self.rowViewAtRow_makeIfNecessary(r as isize, false)
                        && let Ok(qrv) = rv.downcast::<QueueRowView>()
                    {
                        if r == updated.from_index {
                            qrv.set_lifted(true);
                            set_row_pos_y_instant(
                                &qrv,
                                top + row_layer_anchor_y(&qrv) * QUEUE_ROW_H,
                            );
                        } else {
                            qrv.set_lifted(false);
                            let shift =
                                row_shift_for_drag(r, updated.from_index, updated.to_index);
                            let resting = row_resting_pos_y(self, r, &qrv);
                            set_row_pos_y_instant(&qrv, resting + shift);
                        }
                    }
                }
            }
        }
    }

    fn unlift_all_row_views(&self, row_count: usize) {
        for r in 0..row_count {
            if let Some(rv) = self.rowViewAtRow_makeIfNecessary(r as isize, false)
                && let Ok(qrv) = rv.downcast::<QueueRowView>()
            {
                qrv.set_lifted(false);
            }
        }
    }

    fn reset_all_row_views(&self, row_count: usize) {
        for r in 0..row_count {
            if let Some(rv) = self.rowViewAtRow_makeIfNecessary(r as isize, false)
                && let Ok(qrv) = rv.downcast::<QueueRowView>()
            {
                qrv.set_lifted(false);
                let resting = row_resting_pos_y(self, r, &qrv);
                set_row_pos_y_instant(&qrv, resting);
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
            if let Some(pl) = self.ivars().writable_playlists.borrow().get(idx).cloned()
                && !songs.is_empty()
            {
                (self.ivars().send)(Message::AddSongsToPlaylist {
                    playlist_id: pl.id,
                    songs,
                });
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

fn build_queue_context_menu(mtm: MainThreadMarker, target: &QueueMenuTarget) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);

    let play = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Play now"),
            Some(sel!(playSelected:)),
            ns_string!(""),
        )
    };
    unsafe { play.setTarget(Some(target)) };
    menu.addItem(&play);

    if target.ivars().write_enabled.get() {
        let add_item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                ns_string!("Add to playlist"),
                None,
                ns_string!(""),
            )
        };
        let can_write = target.ivars().can_write.get();
        add_item.setEnabled(can_write);
        if can_write {
            let sub = NSMenu::new(mtm);
            sub.setAutoenablesItems(false);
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
                unsafe { pitem.setTarget(Some(target)) };
                sub.addItem(&pitem);
            }
            if !playlists.is_empty() {
                sub.addItem(&NSMenuItem::separatorItem(mtm));
            }
            let new_item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    ns_string!("New playlist…"),
                    Some(sel!(newPlaylistWithSongs:)),
                    ns_string!(""),
                )
            };
            unsafe { new_item.setTarget(Some(target)) };
            sub.addItem(&new_item);
            add_item.setSubmenu(Some(&sub));
        }
        menu.addItem(&add_item);
    }

    let remove = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Remove from queue"),
            Some(sel!(removeSelected:)),
            ns_string!(""),
        )
    };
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
    unsafe { yt.setTarget(Some(target)) };
    menu.addItem(&yt);

    menu
}

pub struct QueueColumn {
    pub view: Retained<SurfaceView>,
    header_group: Retained<NSView>,
    header_title: Retained<NSTextField>,
    header_count: Retained<NSTextField>,
    pub clear_btn: Retained<ActionButton>,
    empty_label: Retained<NSTextField>,
    scroll_view: Retained<NSScrollView>,
    pub queue_table: Retained<QueueTableView>,
    queue_delegate: Retained<QueueTableDelegate>,
    menu_target: Retained<QueueMenuTarget>,
    art_cache: ArtCache,
    last_current_id: Cell<Option<EntryId>>,
    last_rows: RefCell<Vec<QueueRowModel>>,
    last_increase_contrast: Cell<bool>,
    last_reduce_motion: Cell<bool>,
    was_hidden: Cell<bool>,
    in_room: Rc<Cell<bool>>,
    fill: Rc<RoomFill>,
}

impl QueueColumn {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        art_cache: ArtCache,
        on_announce: Rc<dyn Fn(&str)>,
    ) -> Self {
        let view = SurfaceView::new(mtm);
        view.set_blocks_window_drag(true);
        view.setClipsToBounds(true);
        if let Some(layer) = view.layer() {
            layer.setMasksToBounds(true);
        }
        view.setAccessibilityIdentifier(Some(ns_string!("queue.pane")));

        let header_group = NSView::new(mtm);
        header_group.setAccessibilityIdentifier(Some(ns_string!("queue.header")));

        let header_title = make_label(mtm, "Up next", &font_semibold(13.0), &ink());
        let header_count = make_label(mtm, "", &font_mono_digits(13.0), &ink2());
        header_count.setHidden(true);
        header_group.addSubview(&header_title);
        header_group.addSubview(&header_count);

        let clear_btn = ActionButton::new(mtm, ButtonStyle::Text);
        clear_btn.set_label_text("Clear");
        clear_btn.setAccessibilityLabel(Some(ns_string!("Clear queue")));
        clear_btn.setToolTip(Some(ns_string!("Clear queue")));
        clear_btn.setHidden(true);
        {
            let send = send.clone();
            clear_btn.set_on_click(move || send(Message::ClearQueue));
        }

        let empty_label = make_label(
            mtm,
            "Nothing queued. Play a song to start.",
            &font_regular(13.0),
            &ink2(),
        );
        empty_label.setAccessibilityIdentifier(Some(ns_string!("queue.empty")));

        let queue_table = QueueTableView::new(mtm);
        let qcol =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("QueueEntry"));
        qcol.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::AutoresizingMask);
        queue_table.addTableColumn(&qcol);

        let queue_delegate: Retained<QueueTableDelegate> = unsafe {
            msg_send![
                super(QueueTableDelegate::alloc(mtm).set_ivars(QueueTableDelegateIvars {
                    mtm,
                    send: send.clone(),
                    art_cache: art_cache.clone(),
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

        let scroll_view = NSScrollView::new(mtm);
        scroll_view.setDrawsBackground(false);
        scroll_view.setHasVerticalScroller(true);
        scroll_view.setHasHorizontalScroller(false);
        scroll_view.setAutohidesScrollers(true);
        scroll_view.setBorderType(objc2_app_kit::NSBorderType::NoBorder);
        scroll_view.setDocumentView(Some(&queue_table));
        scroll_view.setHidden(true);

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
                    if let Some(idx) = target_row
                        && let Some(m) = qd.ivars().rows.borrow().get(idx)
                    {
                        send_act(Message::PlayQueueEntry(m.entry.id));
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
            let qd_weak = Weak::from_retained(&queue_delegate);
            let send_move = send.clone();
            let ann = on_announce.clone();
            *queue_table.ivars().on_move_row.borrow_mut() = Some(Box::new(move |from, delta| {
                let Some(qd) = qd_weak.load() else {
                    return false;
                };
                let (id, title, total) = {
                    let rows = qd.ivars().rows.borrow();
                    let Some(m) = rows.get(from) else {
                        return false;
                    };
                    (m.entry.id, m.entry.song.title.clone(), rows.len())
                };
                if total < 2 {
                    return false;
                }
                let to = (from as isize + delta).clamp(0, (total - 1) as isize) as usize;
                if to == from {
                    return false;
                }
                send_move(Message::MoveQueueEntry { id, to_index: to });
                ann(&move_announcement(&title, to, total));
                true
            }));
        }
        {
            let qd_weak = Weak::from_retained(&queue_delegate);
            *queue_table.ivars().on_entry_id.borrow_mut() = Some(Box::new(move |idx| {
                let qd = qd_weak.load()?;
                qd.ivars().rows.borrow().get(idx).map(|m| m.entry.id)
            }));
        }
        {
            let qd_weak = Weak::from_retained(&queue_delegate);
            let send_drop = send;
            let ann = on_announce;
            *queue_table.ivars().on_drop_entry.borrow_mut() = Some(Box::new(move |id, to| {
                let Some(qd) = qd_weak.load() else {
                    return;
                };
                let (from, title, total) = {
                    let rows = qd.ivars().rows.borrow();
                    let Some(pos) = rows.iter().position(|m| m.entry.id == id) else {
                        return;
                    };
                    (pos, rows[pos].entry.song.title.clone(), rows.len())
                };
                let target = to.min(total.saturating_sub(1));
                if target != from {
                    send_drop(Message::MoveQueueEntry {
                        id,
                        to_index: target,
                    });
                    ann(&move_announcement(&title, target, total));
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
                Some(build_queue_context_menu(mtm, &mt))
            }));
        }

        let in_room = Rc::new(Cell::new(false));
        let fill = Rc::new(RoomFill::default());
        {
            let v_w = Weak::from_retained(&view);
            let in_room_r = in_room.clone();
            let fill_r = fill.clone();
            view.set_on_appearance_changed(Some(Box::new(move || {
                if let Some(v) = v_w.load() {
                    fill_r.sync(&v, in_room_r.get());
                }
            })));
        }

        view.addSubview(&header_group);
        view.addSubview(&clear_btn);
        view.addSubview(&empty_label);
        view.addSubview(&scroll_view);

        Self {
            view,
            header_group,
            header_title,
            header_count,
            clear_btn,
            empty_label,
            scroll_view,
            queue_table,
            queue_delegate,
            menu_target,
            art_cache,
            last_current_id: Cell::new(None),
            last_rows: RefCell::new(Vec::new()),
            last_increase_contrast: Cell::new(increase_contrast()),
            last_reduce_motion: Cell::new(reduce_motion()),
            in_room,
            fill,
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
            if let Some(view) = self.queue_table.viewAtColumn_row_makeIfNecessary(0, r, false)
                && let Ok(cell) = view.downcast::<QueueCellView>()
            {
                cell.ivars().eq.set_playing(false);
            }
        }
    }

    fn rebind_visible_cells(&self) {
        let rows = self.queue_delegate.ivars().rows.borrow();
        let hovered = self.queue_table.ivars().highlight.hovered_row();
        for r in 0..rows.len() as isize {
            if let Some(view) = self.queue_table.viewAtColumn_row_makeIfNecessary(0, r, false)
                && let Ok(cell) = view.downcast::<QueueCellView>()
                && let Some(model) = rows.get(r as usize)
            {
                cell.bind(
                    model,
                    self.queue_table.isRowSelected(r),
                    hovered == Some(r),
                    &self.art_cache,
                );
            }
        }
    }

    pub fn layout(&self) {
        let bounds = self.view.bounds();
        // keep queue content at full column width so the moving edge uncovers instead of squeezing it
        let w = QUEUE_COL_W;
        let h = bounds.size.height;
        if h <= 0.0 {
            return;
        }

        let clear_w = self.clear_btn.fitting_width().max(42.0);
        self.clear_btn.setFrame(NSRect::new(
            NSPoint::new(w - 10.0 - clear_w, (QUEUE_HEADER_H - 28.0) * 0.5),
            NSSize::new(clear_w, 28.0),
        ));

        let header_w = (w - 20.0 - clear_w - 14.0).max(80.0);
        self.header_group.setFrame(NSRect::new(
            NSPoint::new(20.0, 0.0),
            NSSize::new(header_w, QUEUE_HEADER_H),
        ));
        let title_sz = self.header_title.sizeThatFits(NSSize::new(header_w, 18.0));
        let title_w = title_sz.width.ceil();
        let title_h = title_sz.height.ceil();
        let title_y = ((QUEUE_HEADER_H - title_h) * 0.5).round();
        self.header_title.setFrame(NSRect::new(
            NSPoint::new(0.0, title_y),
            NSSize::new(title_w, title_h),
        ));
        let count_x = title_w + 4.0;
        self.header_count.setFrame(NSRect::new(
            NSPoint::new(count_x, title_y),
            NSSize::new((header_w - count_x).max(0.0), title_h),
        ));

        self.empty_label.setFrame(NSRect::new(
            NSPoint::new(20.0, QUEUE_HEADER_H),
            NSSize::new((w - 40.0).max(60.0), 18.0),
        ));

        let scroll_rect = NSRect::new(
            NSPoint::new(QUEUE_PAD_X, QUEUE_HEADER_H),
            NSSize::new((w - QUEUE_PAD_X * 2.0).max(40.0), (h - QUEUE_HEADER_H - 16.0).max(0.0)),
        );
        if self.scroll_view.frame() != scroll_rect {
            self.scroll_view.setFrame(scroll_rect);
        }
        let target_col_w = scroll_rect.size.width.max(40.0);
        if let Some(col) = self.queue_table.tableColumns().firstObject()
            && (col.width() - target_col_w).abs() > 0.5
        {
            col.setWidth(target_col_w);
        }
    }

    pub fn sync_accent(&self) {
        self.fill.sync(&self.view, self.in_room.get());
        let rows = self.queue_delegate.ivars().rows.borrow();
        let Some(row) = rows.iter().position(|m| m.is_current) else {
            return;
        };
        if let Some(cell) = self
            .queue_table
            .viewAtColumn_row_makeIfNecessary(0, row as isize, false)
            .and_then(|view| view.downcast::<QueueCellView>().ok())
        {
            cell.ivars().eq.sync_accent();
            cell.ivars().title.setTextColor(Some(&current_accent_color()));
        }
    }

    pub fn render(&self, app: &App) {
        let visible = app.player.queue_open;
        self.view.setHidden(!visible);
        self.in_room.set(app.player.room_open);
        self.sync_accent();

        let cur_contrast = increase_contrast();
        let cur_motion = reduce_motion();
        let ax_opts_changed = cur_contrast != self.last_increase_contrast.replace(cur_contrast)
            || cur_motion != self.last_reduce_motion.replace(cur_motion);
        if ax_opts_changed {
            self.header_title.setTextColor(Some(&ink()));
            self.header_count.setTextColor(Some(&ink2()));
            self.empty_label.setTextColor(Some(&ink2()));
            self.queue_table
                .ivars()
                .highlight
                .update_appearance(&self.queue_table);
        }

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

        let entries = app.queue.entries();
        let up_count = app
            .queue
            .current_index()
            .map(|idx| entries.len().saturating_sub(idx + 1))
            .unwrap_or(0);
        if up_count > 0 {
            self.header_count
                .setStringValue(&NSString::from_str(&up_count.to_string()));
            self.header_count.setHidden(false);
        } else {
            self.header_count.setStringValue(ns_string!(""));
            self.header_count.setHidden(true);
        }
        self.clear_btn.setHidden(entries.is_empty());
        self.clear_btn.setEnabled(!entries.is_empty());

        let is_empty = entries.is_empty();
        self.empty_label.setHidden(!is_empty);
        self.scroll_view.setHidden(is_empty);

        let cur_id = app.queue.current_id();
        let is_playing = matches!(
            app.player.status,
            PlaybackStatus::Playing | PlaybackStatus::Buffering
        );
        let models: Vec<QueueRowModel> = app
            .queue
            .entries_with_played()
            .map(|(e, is_played)| QueueRowModel {
                entry: e.clone(),
                is_current: cur_id == Some(e.id),
                is_played,
                is_playing: cur_id == Some(e.id) && is_playing,
            })
            .collect();

        if !visible {
            self.was_hidden.set(true);
            self.stop_visible_equalizers();
        }

        let rows_changed = *self.last_rows.borrow() != models;
        let new_ids: Vec<EntryId> = models.iter().map(|m| m.entry.id).collect();
        if rows_changed || ax_opts_changed {
            let old_ids: Vec<EntryId> = self
                .queue_delegate
                .ivars()
                .rows
                .borrow()
                .iter()
                .map(|m| m.entry.id)
                .collect();
            let plan = if ax_opts_changed {
                QueueUpdatePlan::FullReload
            } else {
                plan_queue_update(&old_ids, &new_ids)
            };

            match plan {
                QueueUpdatePlan::None => {
                    let prev_rows = self.last_rows.borrow().clone();
                    *self.last_rows.borrow_mut() = models.clone();
                    *self.queue_delegate.ivars().rows.borrow_mut() = models.clone();
                    let hovered = self.queue_table.ivars().highlight.hovered_row();
                    for (idx, model) in models.iter().enumerate() {
                        if prev_rows.get(idx) != Some(model)
                            && let Some(view) =
                                self.queue_table.viewAtColumn_row_makeIfNecessary(0, idx as isize, false)
                            && let Ok(cell) = view.downcast::<QueueCellView>()
                        {
                            cell.bind(
                                model,
                                self.queue_table.isRowSelected(idx as isize),
                                hovered == Some(idx as isize),
                                &self.art_cache,
                            );
                        }
                    }
                }
                QueueUpdatePlan::Move { from, to } => {
                    let moved_id = new_ids[to];
                    let pending_settle = self.queue_table.ivars().pending_drop_settle.take();
                    let lo = from.min(to);
                    let hi = from.max(to);
                    let prev_pos_y: HashMap<EntryId, f64> = if pending_settle.is_none() {
                        let mut map = HashMap::new();
                        for (r, &old_id) in old_ids.iter().enumerate().take(hi + 1).skip(lo) {
                            if let Some(rv) =
                                self.queue_table.rowViewAtRow_makeIfNecessary(r as isize, false)
                                && let Ok(qrv) = rv.downcast::<QueueRowView>()
                            {
                                let y = qrv
                                    .layer()
                                    .map(|l| presented_position(&l).y)
                                    .unwrap_or_else(|| row_resting_pos_y(&self.queue_table, r, &qrv));
                                map.insert(old_id, y);
                            }
                        }
                        map
                    } else {
                        HashMap::new()
                    };

                    *self.last_rows.borrow_mut() = models.clone();
                    *self.queue_delegate.ivars().rows.borrow_mut() = models.clone();

                    let tv = &self.queue_table;
                    let move_block = StackBlock::new(|ctx: NonNull<NSAnimationContext>| {
                        unsafe { ctx.as_ref() }.setDuration(0.0);
                        tv.beginUpdates();
                        tv.moveRowAtIndex_toIndex(from as isize, to as isize);
                        tv.endUpdates();
                    });
                    NSAnimationContext::runAnimationGroup(&move_block);
                    self.rebind_visible_cells();

                    if let Some((pid, drop_top_y)) = pending_settle
                        && pid == moved_id
                    {
                        // neighbors were already shifted during drag, only settle the dropped row
                        self.queue_table.reset_all_row_views(models.len());
                        if let Some(rv) =
                            self.queue_table.rowViewAtRow_makeIfNecessary(to as isize, false)
                            && let Ok(qrv) = rv.downcast::<QueueRowView>()
                        {
                            let from_y = drop_top_y + row_layer_anchor_y(&qrv) * QUEUE_ROW_H;
                            let target_y = row_resting_pos_y(&self.queue_table, to, &qrv);
                            animate_row_y_from(&qrv, from_y, target_y);
                        }
                    } else if !reduce_motion() {
                        for (r, new_id) in new_ids.iter().enumerate().take(hi + 1).skip(lo) {
                            if let Some(&from_y) = prev_pos_y.get(new_id)
                                && let Some(rv) =
                                    self.queue_table.rowViewAtRow_makeIfNecessary(r as isize, false)
                                && let Ok(qrv) = rv.downcast::<QueueRowView>()
                            {
                                let target_y = row_resting_pos_y(&self.queue_table, r, &qrv);
                                animate_row_y_from(&qrv, from_y, target_y);
                            }
                        }
                    }
                    self.queue_table.refresh_hover();
                }
                QueueUpdatePlan::Diff { removed, inserted } => {
                    self.queue_table.clear_hover();
                    *self.last_rows.borrow_mut() = models.clone();
                    *self.queue_delegate.ivars().rows.borrow_mut() = models.clone();
                    let still = reduce_motion();
                    let dur = if still { 0.0 } else { HOVER_DURATION };
                    let opts = if still {
                        NSTableViewAnimationOptions::empty()
                    } else {
                        NSTableViewAnimationOptions::EffectFade
                    };
                    let tv = &self.queue_table;
                    let removed_set = (!removed.is_empty()).then(|| index_set(&removed));
                    let inserted_set = (!inserted.is_empty()).then(|| index_set(&inserted));
                    let diff_block = StackBlock::new(|ctx: NonNull<NSAnimationContext>| {
                        unsafe { ctx.as_ref() }.setDuration(dur);
                        tv.beginUpdates();
                        if let Some(ref set) = removed_set {
                            tv.removeRowsAtIndexes_withAnimation(set, opts);
                        }
                        if let Some(ref set) = inserted_set {
                            tv.insertRowsAtIndexes_withAnimation(set, opts);
                        }
                        tv.endUpdates();
                    });
                    NSAnimationContext::runAnimationGroup(&diff_block);
                    self.rebind_visible_cells();
                    self.queue_table.refresh_hover();
                }
                QueueUpdatePlan::FullReload => {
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
                }
            }
            self.queue_table.reconcile_active_drag(&new_ids);
            if visible {
                self.was_hidden.set(false);
            }
        } else if visible && self.was_hidden.replace(false) {
            self.rebind_visible_cells();
        }

        if cur_id != self.last_current_id.get() {
            self.last_current_id.set(cur_id);
            if self.queue_table.ivars().active_drag.borrow().is_none()
                && let Some(cid) = cur_id
                && let Some(row_idx) = entries.iter().position(|e| e.id == cid)
            {
                self.queue_table.scrollRowToVisible(row_idx as isize);
            }
        }

        self.layout();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_target_clamps_to_row_bounds_and_shifts_neighbors() {
        assert_eq!(drag_target_index_at(QUEUE_ROW_H, 4), 1);
        assert_eq!(drag_target_index_at(QUEUE_ROW_H * 2.0, 4), 2);
        assert_eq!(drag_target_index_at(-500.0, 4), 0);
        assert_eq!(drag_target_index_at(500.0, 4), 3);

        // moving down from 1 to 3 shifts 2 and 3 up by one row
        assert_eq!(row_shift_for_drag(0, 1, 3), 0.0);
        assert_eq!(row_shift_for_drag(1, 1, 3), 0.0);
        assert_eq!(row_shift_for_drag(2, 1, 3), -QUEUE_ROW_H);
        assert_eq!(row_shift_for_drag(3, 1, 3), -QUEUE_ROW_H);

        // moving up from 3 to 1 shifts 1 and 2 down by one row
        assert_eq!(row_shift_for_drag(0, 3, 1), 0.0);
        assert_eq!(row_shift_for_drag(1, 3, 1), QUEUE_ROW_H);
        assert_eq!(row_shift_for_drag(2, 3, 1), QUEUE_ROW_H);
        assert_eq!(row_shift_for_drag(3, 3, 1), 0.0);
    }

    #[test]
    fn move_announcement_uses_one_based_position() {
        assert_eq!(
            move_announcement("Back In Black", 0, 5),
            "Moved Back In Black to position 1 of 5"
        );
    }

    #[test]
    fn auto_scroll_speed_ramps_toward_edges_and_clamps() {
        assert_eq!(auto_scroll_speed(150.0, 300.0), 0.0);
        assert_eq!(auto_scroll_speed(0.0, 0.0), 0.0);

        let top_gentle = auto_scroll_speed(36.0, 300.0);
        let top_fast = auto_scroll_speed(8.0, 300.0);
        let top_edge = auto_scroll_speed(-20.0, 300.0);
        assert!(top_gentle < 0.0);
        assert!(top_fast < top_gentle);
        assert_eq!(top_edge, -AUTO_SCROLL_MAX_SPEED);

        let bot_gentle = auto_scroll_speed(264.0, 300.0);
        let bot_fast = auto_scroll_speed(292.0, 300.0);
        let bot_edge = auto_scroll_speed(340.0, 300.0);
        assert!(bot_gentle > 0.0);
        assert!(bot_fast > bot_gentle);
        assert_eq!(bot_edge, AUTO_SCROLL_MAX_SPEED);
    }

    #[test]
    fn reconcile_drag_tracks_entry_id_across_queue_changes() {
        let session = DragSession {
            entry_id: EntryId(20),
            from_index: 1,
            to_index: 3,
        };

        // song change without reorder keeps the drag unchanged
        assert_eq!(
            reconcile_drag(&session, &[EntryId(10), EntryId(20), EntryId(30), EntryId(40)], 3),
            DragUpdate::Keep(session.clone())
        );

        // row inserted above shifts from_index down, drop stays at pointer_row
        assert_eq!(
            reconcile_drag(
                &session,
                &[EntryId(99), EntryId(10), EntryId(20), EntryId(30), EntryId(40)],
                3
            ),
            DragUpdate::Keep(DragSession {
                entry_id: EntryId(20),
                from_index: 2,
                to_index: 3,
            })
        );

        // rows removed below clamp pointer_row to the last valid index
        assert_eq!(
            reconcile_drag(&session, &[EntryId(20), EntryId(30)], 5),
            DragUpdate::Keep(DragSession {
                entry_id: EntryId(20),
                from_index: 0,
                to_index: 1,
            })
        );

        // dragged row removed cancels quietly
        assert_eq!(
            reconcile_drag(&session, &[EntryId(10), EntryId(30), EntryId(40)], 2),
            DragUpdate::Cancel
        );
        assert_eq!(reconcile_drag(&session, &[], 0), DragUpdate::Cancel);
    }

    #[test]
    fn plan_queue_update_picks_move_diff_or_full_reload() {
        let ids = |xs: &[u64]| xs.iter().copied().map(EntryId).collect::<Vec<_>>();

        assert_eq!(plan_queue_update(&ids(&[1, 2, 3]), &ids(&[1, 2, 3])), QueueUpdatePlan::None);
        assert_eq!(
            plan_queue_update(&ids(&[1, 2, 3]), &ids(&[4, 5, 6])),
            QueueUpdatePlan::FullReload
        );
        assert_eq!(
            plan_queue_update(&[], &ids(&[1, 2])),
            QueueUpdatePlan::FullReload
        );
        assert_eq!(
            plan_queue_update(&ids(&[1, 2, 3, 4]), &ids(&[1, 3, 4, 2])),
            QueueUpdatePlan::Move { from: 1, to: 3 }
        );
        assert_eq!(
            plan_queue_update(&ids(&[1, 2, 3, 4]), &ids(&[1, 4, 2, 3])),
            QueueUpdatePlan::Move { from: 3, to: 1 }
        );
        assert_eq!(
            plan_queue_update(&ids(&[1, 2, 3, 4]), &ids(&[1, 3, 4])),
            QueueUpdatePlan::Diff {
                removed: vec![1],
                inserted: vec![],
            }
        );
        assert_eq!(
            plan_queue_update(&ids(&[1, 2, 3]), &ids(&[1, 9, 2, 3])),
            QueueUpdatePlan::Diff {
                removed: vec![],
                inserted: vec![1],
            }
        );
        assert_eq!(
            plan_queue_update(&ids(&[1, 2, 3, 4]), &ids(&[4, 3, 2, 1])),
            QueueUpdatePlan::FullReload
        );
    }
}
