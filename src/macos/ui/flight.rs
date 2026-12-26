use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak as RcWeak};

use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, NSObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSAccessibility, NSImage, NSResponder, NSView};
use objc2_foundation::{NSPoint, NSRect, NSSize, ns_string};
use objc2_quartz_core::{CALayer, CATransaction};

use crate::app::App;
use crate::model::EntryId;
use crate::queue::RepeatMode;

use super::accent::current_room_color;
use super::art::ArtView;
use super::motion::{
    CONTENT_DURATION, COVER_SLIDE_ROOM_PT, COVER_SLIDE_STRIP_PT, LEAVING_FADE_DURATION,
    REDUCE_MOTION_FADE_DURATION, ROOM_FILL_FADE_DURATION, ROOM_INFO_DELAY, ROOM_INFO_DURATION,
    ROOM_INFO_RISE_PT, add_basic_f64, add_basic_opacity, add_panel_spring_f64,
    add_panel_spring_point, add_panel_spring_rect, content_timing, ease_out_timing,
    image_to_layer_contents, presented_bounds, presented_corner_radius, presented_opacity,
    presented_position, presented_translation_y, reduce_motion, resolved_color,
    set_layer_cover_contents, set_transaction_completion, snapshot_view_contents,
    without_implicit_actions,
};
use super::queue_column::QUEUE_COL_W;
use super::theme::color_tile_bg;

pub const FLIGHT_COVER_LAYER: &str = "yt-rust.flight.cover";
pub const FLIGHT_LEAVING_LAYER: &str = "yt-rust.flight.leaving";
pub const FLIGHT_ROOM_FILL_LAYER: &str = "yt-rust.flight.roomFill";
pub const FLIGHT_ROOM_TEXT_LAYER: &str = "yt-rust.flight.roomText";
pub const FLIGHT_CLOSE_LAYER: &str = "yt-rust.flight.close";

const STRIP_RADIUS: f64 = 3.0;
const ROOM_RADIUS: f64 = 4.0;
const DIVIDER_W: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlideDir {
    Left,
    Right,
}

impl SlideDir {
    // left travel brings the new cover in from +x and pushes the old cover to -x
    pub fn offset_sign(self) -> f64 {
        match self {
            SlideDir::Left => 1.0,
            SlideDir::Right => -1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackTransition {
    None,
    Fade,
    Slide(SlideDir),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackSnapshot {
    pub entry_id: EntryId,
    pub index: usize,
    pub queue_len: usize,
    pub history_len: usize,
    pub history_last: Option<EntryId>,
    pub max_entry_id: u64,
    pub repeat_all: bool,
    pub shuffle: bool,
}

pub fn track_snapshot(app: &App) -> Option<TrackSnapshot> {
    let entry = app.now_playing()?;
    let index = app.queue.current_index()?;
    let entries = app.queue.entries();
    let max_entry_id = entries.iter().map(|e| e.id.0).max().unwrap_or(entry.id.0);
    let history = app.queue.history();
    Some(TrackSnapshot {
        entry_id: entry.id,
        index,
        queue_len: entries.len(),
        history_len: history.len(),
        history_last: history.last().copied(),
        max_entry_id,
        repeat_all: app.queue.repeat() == RepeatMode::All,
        shuffle: app.queue.shuffle(),
    })
}

pub fn decide_track_transition(
    prev: Option<TrackSnapshot>,
    cur: Option<TrackSnapshot>,
) -> TrackTransition {
    let Some(cur) = cur else {
        return TrackTransition::None;
    };
    let Some(prev) = prev else {
        return TrackTransition::Fade;
    };
    if prev.entry_id == cur.entry_id {
        return TrackTransition::None;
    }
    if cur.entry_id.0 > prev.max_entry_id {
        return TrackTransition::Fade;
    }
    if cur.history_len < prev.history_len {
        return TrackTransition::Slide(SlideDir::Right);
    }
    if cur.history_len == prev.history_len + 1 && cur.history_last == Some(prev.entry_id) {
        // shuffle plays in its own order, so the list says nothing about direction
        if cur.shuffle {
            return TrackTransition::Slide(SlideDir::Left);
        }
        if cur.repeat_all
            && prev.queue_len > 1
            && prev.index + 1 == prev.queue_len
            && cur.index == 0
        {
            return TrackTransition::Slide(SlideDir::Left);
        }
        if cur.index > prev.index {
            return TrackTransition::Slide(SlideDir::Left);
        }
        if cur.index < prev.index {
            return TrackTransition::Slide(SlideDir::Right);
        }
    }
    TrackTransition::Fade
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    pub struct PassiveClipView;

    impl PassiveClipView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);

impl PassiveClipView {
    pub fn new(mtm: MainThreadMarker, corner_radius: f64) -> Retained<Self> {
        let view: Retained<Self> =
            unsafe { msg_send![super(Self::alloc(mtm).set_ivars(())), initWithFrame: NSRect::ZERO] };
        view.setWantsLayer(true);
        if let Some(layer) = view.layer() {
            layer.setMasksToBounds(true);
            layer.setCornerRadius(corner_radius);
        }
        view.setAccessibilityElement(false);
        view
    }
}

#[derive(Clone, Copy)]
pub enum CoverSlideStyle {
    Strip,
    Room,
}

#[derive(Clone)]
pub struct CoverSlideHost {
    pub clip_view: Retained<PassiveClipView>,
    pub art: Retained<ArtView>,
    old_layer: Rc<RefCell<Option<Retained<CALayer>>>>,
    slide_id: Rc<Cell<u64>>,
    flying_hidden: Rc<Cell<bool>>,
}

impl CoverSlideHost {
    pub fn new(mtm: MainThreadMarker, corner_radius: f64) -> Self {
        let clip_view = PassiveClipView::new(mtm, corner_radius);
        let art = ArtView::new(mtm, 0.0);
        clip_view.addSubview(&art);
        Self {
            clip_view,
            art,
            old_layer: Rc::new(RefCell::new(None)),
            slide_id: Rc::new(Cell::new(0)),
            flying_hidden: Rc::new(Cell::new(false)),
        }
    }

    pub fn set_frame(&self, frame: NSRect) {
        if self.clip_view.frame() != frame {
            self.clip_view.setFrame(frame);
        }
        let inner = NSRect::new(NSPoint::ZERO, frame.size);
        if self.art.frame() != inner {
            self.art.setFrame(inner);
        }
        if let Some(old) = self.old_layer.borrow().as_ref() {
            without_implicit_actions(|| {
                old.setFrame(inner);
            });
        }
    }

    pub fn set_flying_hidden(&self, hidden: bool) {
        self.flying_hidden.set(hidden);
        if hidden {
            self.cancel_animations();
        }
        if let Some(layer) = self.art.layer() {
            without_implicit_actions(|| {
                layer.setOpacity(if hidden { 0.0 } else { 1.0 });
            });
        }
    }

    pub fn cancel_animations(&self) {
        self.slide_id.set(self.slide_id.get().wrapping_add(1));
        let prev = self.old_layer.borrow_mut().take();
        if let Some(layer) = prev {
            without_implicit_actions(|| {
                layer.removeAllAnimations();
                layer.removeFromSuperlayer();
            });
        }
        if let Some(art_layer) = self.art.layer() {
            without_implicit_actions(|| {
                art_layer.removeAnimationForKey(ns_string!("slide.x"));
                art_layer.removeAnimationForKey(ns_string!("slide.opacity"));
                art_layer.removeAnimationForKey(ns_string!("transform.translation.x"));
            });
        }
    }

    pub fn transition(
        &self,
        old_img: Option<&NSImage>,
        transition: TrackTransition,
        style: CoverSlideStyle,
        scale: f64,
    ) {
        if transition == TrackTransition::None || self.flying_hidden.get() {
            return;
        }
        self.cancel_animations();
        let my_id = self.slide_id.get();

        let Some(clip_layer) = self.clip_view.layer() else {
            return;
        };
        let Some(art_layer) = self.art.layer() else {
            return;
        };

        let old_contents = old_img.and_then(image_to_layer_contents);
        let old_layer = old_contents.map(|cg| {
            let layer = CALayer::new();
            without_implicit_actions(|| {
                layer.setFrame(self.clip_view.bounds());
                set_layer_cover_contents(&layer, Some(&cg), scale);
                clip_layer.insertSublayer_atIndex(&layer, 0);
            });
            layer
        });
        *self.old_layer.borrow_mut() = old_layer.clone();

        let fade_only = reduce_motion() || matches!(transition, TrackTransition::Fade);
        let slide_id_weak = Rc::downgrade(&self.slide_id);
        let old_slot_weak = Rc::downgrade(&self.old_layer);

        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let block = RcBlock::new(move || {
            let (Some(id_cell), Some(slot)) = (slide_id_weak.upgrade(), old_slot_weak.upgrade())
            else {
                return;
            };
            if id_cell.get() != my_id {
                return;
            }
            let finished = slot.borrow_mut().take();
            if let Some(layer) = finished {
                without_implicit_actions(|| layer.removeFromSuperlayer());
            }
        });
        set_transaction_completion(&block);

        if fade_only {
            art_layer.setOpacity(1.0);
            add_basic_opacity(
                &art_layer,
                ns_string!("slide.opacity"),
                0.0,
                1.0,
                REDUCE_MOTION_FADE_DURATION,
                0.0,
                &ease_out_timing(),
            );
            if let Some(ref old) = old_layer {
                old.setOpacity(0.0);
                add_basic_opacity(
                    old,
                    ns_string!("slide.opacity"),
                    1.0,
                    0.0,
                    REDUCE_MOTION_FADE_DURATION,
                    0.0,
                    &ease_out_timing(),
                );
            }
        } else if let TrackTransition::Slide(dir) = transition {
            let sign = dir.offset_sign();
            match style {
                CoverSlideStyle::Strip => {
                    art_layer.setOpacity(1.0);
                    add_panel_spring_f64(
                        &art_layer,
                        ns_string!("transform.translation.x"),
                        sign * COVER_SLIDE_STRIP_PT,
                        0.0,
                    );
                    if let Some(ref old) = old_layer {
                        add_panel_spring_f64(
                            old,
                            ns_string!("transform.translation.x"),
                            0.0,
                            -sign * COVER_SLIDE_STRIP_PT,
                        );
                    }
                }
                CoverSlideStyle::Room => {
                    art_layer.setOpacity(1.0);
                    add_panel_spring_f64(
                        &art_layer,
                        ns_string!("transform.translation.x"),
                        sign * COVER_SLIDE_ROOM_PT,
                        0.0,
                    );
                    add_basic_opacity(
                        &art_layer,
                        ns_string!("slide.opacity"),
                        0.0,
                        1.0,
                        CONTENT_DURATION,
                        0.0,
                        &content_timing(),
                    );
                    if let Some(ref old) = old_layer {
                        old.setOpacity(0.0);
                        add_basic_f64(
                            old,
                            ns_string!("transform.translation.x"),
                            ns_string!("slide.x"),
                            0.0,
                            -sign * COVER_SLIDE_ROOM_PT,
                            CONTENT_DURATION,
                            0.0,
                            &ease_out_timing(),
                        );
                        add_basic_opacity(
                            old,
                            ns_string!("slide.opacity"),
                            1.0,
                            0.0,
                            CONTENT_DURATION,
                            0.0,
                            &ease_out_timing(),
                        );
                    }
                }
            }
        }

        CATransaction::commit();
    }
}

pub struct FlightTargets {
    pub root_view: Weak<NSView>,
    pub split_view: Weak<NSView>,
    pub lib_view: Weak<NSView>,
    pub main_col: Weak<NSView>,
    pub room_view: Weak<NSView>,
    pub room_info_view: Weak<NSView>,
    pub room_close_btn: Weak<NSView>,
    pub room_art_btn: Weak<NSView>,
    pub room_art: Weak<ArtView>,
    pub bar_art_btn: Weak<NSView>,
    pub bar_art: Weak<ArtView>,
    pub set_bar_flying: Rc<dyn Fn(bool)>,
    pub set_room_flying: Rc<dyn Fn(bool)>,
}

struct PendingSnapshot {
    opening: bool,
    reduce_motion: bool,
    cover_contents: Option<Retained<AnyObject>>,
    leaving_snapshot: Option<(Retained<AnyObject>, NSRect, f64)>,
    room_fill_color: Option<Retained<AnyObject>>,
    room_frame: NSRect,
    room_text_snapshot: Option<(Retained<AnyObject>, NSRect, f64)>,
    close_snapshot: Option<(Retained<AnyObject>, NSRect, f64)>,
    from_room_opacity: f32,
    from_info_opacity: f32,
    from_info_ty: f64,
}

struct ActiveFlight {
    opening: bool,
    reduce_motion: bool,
    target_rect: NSRect,
    cover_layer: Option<Retained<CALayer>>,
    room_fill_layer: Option<Retained<CALayer>>,
    overlays: Vec<Retained<CALayer>>,
}

struct FlightInner {
    targets: FlightTargets,
    flight_id: Cell<u64>,
    pending: RefCell<Option<PendingSnapshot>>,
    active: RefCell<Option<ActiveFlight>>,
}

pub struct FlightController {
    inner: Rc<FlightInner>,
}

impl FlightController {
    pub fn new(targets: FlightTargets) -> Self {
        Self {
            inner: Rc::new(FlightInner {
                targets,
                flight_id: Cell::new(0),
                pending: RefCell::new(None),
                active: RefCell::new(None),
            }),
        }
    }

    // run before room.render clears the big cover and before layout_all hides the leaving side
    pub fn prepare(&self, opening: bool, queue_open: bool) {
        let t = &self.inner.targets;
        let (Some(root), Some(split), Some(room_v), Some(info_v), Some(close_v)) = (
            t.root_view.load(),
            t.split_view.load(),
            t.room_view.load(),
            t.room_info_view.load(),
            t.room_close_btn.load(),
        ) else {
            return;
        };
        let scale = root.window().map(|w| w.backingScaleFactor()).unwrap_or(2.0);
        let still = reduce_motion();

        let cover_contents = t
            .room_art
            .load()
            .and_then(|a| a.image())
            .or_else(|| t.bar_art.load().and_then(|a| a.image()))
            .and_then(|img| image_to_layer_contents(&img))
            .or_else(|| {
                if !opening {
                    let art = t.room_art.load()?;
                    snapshot_view_contents(&art, art.bounds())
                } else {
                    None
                }
            });

        let mut from_room_opacity = if opening { 0.0 } else { 1.0 };
        let mut from_info_opacity = if opening { 0.0 } else { 1.0 };
        let mut from_info_ty = if opening { ROOM_INFO_RISE_PT } else { 0.0 };

        if opening {
            let split_b = split.bounds();
            let room_w = if queue_open {
                (split_b.size.width - QUEUE_COL_W - DIVIDER_W).max(0.0)
            } else {
                split_b.size.width
            };
            let cap_rect = NSRect::new(NSPoint::ZERO, NSSize::new(room_w, split_b.size.height));
            let leaving_snapshot = snapshot_view_contents(&split, cap_rect).map(|cg| {
                let frame = split.convertRect_toView(cap_rect, Some(&root));
                (cg, frame, scale)
            });
            if let Some(fill_layer) = self
                .inner
                .active
                .borrow()
                .as_ref()
                .and_then(|a| a.room_fill_layer.clone())
            {
                from_room_opacity = presented_opacity(&fill_layer);
            }
            *self.inner.pending.borrow_mut() = Some(PendingSnapshot {
                opening: true,
                reduce_motion: still,
                cover_contents,
                leaving_snapshot,
                room_fill_color: None,
                room_frame: NSRect::ZERO,
                room_text_snapshot: None,
                close_snapshot: None,
                from_room_opacity,
                from_info_opacity,
                from_info_ty,
            });
        } else {
            let room_frame = room_v.frame();
            let room_fill_color = room_v
                .layer()
                .and_then(|l| l.backgroundColor())
                .map(|cg| unsafe { Retained::cast_unchecked(cg) })
                .or_else(|| {
                    let cg = resolved_color(&room_v, &current_room_color()).CGColor();
                    Some(unsafe { Retained::cast_unchecked(cg) })
                });

            if let Some(rl) = room_v.layer() {
                from_room_opacity = presented_opacity(&rl);
            }
            if let Some(il) = info_v.layer() {
                from_info_opacity = presented_opacity(&il);
                from_info_ty = presented_translation_y(&il);
            }

            if still {
                let leaving_snapshot =
                    snapshot_view_contents(&room_v, room_v.bounds()).map(|cg| (cg, room_frame, scale));
                *self.inner.pending.borrow_mut() = Some(PendingSnapshot {
                    opening: false,
                    reduce_motion: true,
                    cover_contents,
                    leaving_snapshot,
                    room_fill_color,
                    room_frame,
                    room_text_snapshot: None,
                    close_snapshot: None,
                    from_room_opacity,
                    from_info_opacity,
                    from_info_ty,
                });
            } else {
                let info_rect = info_v.bounds();
                let room_text_snapshot = snapshot_view_contents(&info_v, info_rect).map(|cg| {
                    let frame = info_v.convertRect_toView(info_rect, Some(&root));
                    (cg, frame, scale)
                });
                let close_rect = close_v.bounds();
                let close_snapshot = snapshot_view_contents(&close_v, close_rect).map(|cg| {
                    let frame = close_v.convertRect_toView(close_rect, Some(&root));
                    (cg, frame, scale)
                });
                *self.inner.pending.borrow_mut() = Some(PendingSnapshot {
                    opening: false,
                    reduce_motion: false,
                    cover_contents,
                    leaving_snapshot: None,
                    room_fill_color,
                    room_frame,
                    room_text_snapshot,
                    close_snapshot,
                    from_room_opacity,
                    from_info_opacity,
                    from_info_ty,
                });
            }
        }
    }

    // run after layout_all hides the leaving side and places the destination frames
    pub fn commit(&self, opening: bool) {
        let Some(pending) = self.inner.pending.borrow_mut().take() else {
            return;
        };
        if pending.opening != opening {
            return;
        }
        let t = &self.inner.targets;
        let (Some(root), Some(root_layer), Some(room_v), Some(info_v), Some(lib_v), Some(mc_v)) = (
            t.root_view.load(),
            t.root_view.load().and_then(|v| v.layer()),
            t.room_view.load(),
            t.room_info_view.load(),
            t.lib_view.load(),
            t.main_col.load(),
        ) else {
            return;
        };

        let my_id = self.inner.flight_id.get().wrapping_add(1);
        self.inner.flight_id.set(my_id);

        let prev_active = self.inner.active.borrow_mut().take();
        let mut prev_cover = None;
        if let Some(prev) = prev_active {
            without_implicit_actions(|| {
                for layer in prev.overlays {
                    layer.removeAllAnimations();
                    layer.removeFromSuperlayer();
                }
            });
            prev_cover = prev.cover_layer;
        }

        if pending.reduce_motion {
            if let Some(cover) = prev_cover {
                without_implicit_actions(|| {
                    cover.removeAllAnimations();
                    cover.removeFromSuperlayer();
                });
            }
            (t.set_bar_flying)(false);
            (t.set_room_flying)(false);
            clear_view_flight_anims(&room_v);
            clear_view_flight_anims(&info_v);
            clear_view_flight_anims(&lib_v);
            clear_view_flight_anims(&mc_v);

            let mut overlays = Vec::new();
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            let inner_weak = Rc::downgrade(&self.inner);
            let block = RcBlock::new(move || finish_flight(inner_weak.clone(), my_id));
            set_transaction_completion(&block);

            if let Some((cg, frame, scale)) = pending.leaving_snapshot {
                let layer = make_snapshot_layer(FLIGHT_LEAVING_LAYER, &cg, frame, scale);
                if opening {
                    if let Some(rl) = room_v.layer() {
                        root_layer.insertSublayer_below(&layer, Some(&rl));
                    } else {
                        root_layer.addSublayer(&layer);
                    }
                } else {
                    layer.setZPosition(900.0);
                    root_layer.addSublayer(&layer);
                }
                layer.setOpacity(0.0);
                add_basic_opacity(
                    &layer,
                    ns_string!("flight.opacity"),
                    1.0,
                    0.0,
                    REDUCE_MOTION_FADE_DURATION,
                    0.0,
                    &ease_out_timing(),
                );
                overlays.push(layer);
            }
            if opening && let Some(rl) = room_v.layer() {
                rl.setOpacity(1.0);
                add_basic_opacity(
                    &rl,
                    ns_string!("flight.opacity"),
                    0.0,
                    1.0,
                    REDUCE_MOTION_FADE_DURATION,
                    0.0,
                    &ease_out_timing(),
                );
            }
            CATransaction::commit();

            *self.inner.active.borrow_mut() = Some(ActiveFlight {
                opening,
                reduce_motion: true,
                target_rect: NSRect::ZERO,
                cover_layer: None,
                room_fill_layer: None,
                overlays,
            });
            return;
        }

        let (Some(room_art_btn), Some(bar_art_btn)) = (t.room_art_btn.load(), t.bar_art_btn.load())
        else {
            if let Some(cover) = prev_cover {
                without_implicit_actions(|| cover.removeFromSuperlayer());
            }
            return;
        };

        let room_rect = rect_in_root(&room_art_btn, &root);
        let bar_rect = rect_in_root(&bar_art_btn, &root);
        let to_rect = if opening { room_rect } else { bar_rect };
        let to_radius = if opening { ROOM_RADIUS } else { STRIP_RADIUS };

        let (from_pos, from_bounds, from_radius, has_valid_start) = if let Some(ref cover) = prev_cover {
            (
                presented_position(cover),
                presented_bounds(cover),
                presented_corner_radius(cover),
                true,
            )
        } else {
            let from_rect = if opening { bar_rect } else { room_rect };
            let r = if opening { STRIP_RADIUS } else { ROOM_RADIUS };
            (
                rect_center(from_rect),
                NSRect::new(NSPoint::ZERO, from_rect.size),
                r,
                is_valid_rect(from_rect),
            )
        };

        // the strip has no cover to land on once nothing is playing
        let no_landing = !opening && bar_art_btn.isHidden();
        if !has_valid_start || !is_valid_rect(to_rect) || no_landing {
            if let Some(cover) = prev_cover {
                without_implicit_actions(|| cover.removeFromSuperlayer());
            }
            (t.set_bar_flying)(false);
            (t.set_room_flying)(false);
            clear_view_flight_anims(&room_v);
            clear_view_flight_anims(&info_v);
            clear_view_flight_anims(&lib_v);
            clear_view_flight_anims(&mc_v);
            return;
        }

        let cover_contents = if opening {
            pending.cover_contents.or_else(|| {
                let art = t.room_art.load()?;
                snapshot_view_contents(&art, art.bounds())
            })
        } else {
            pending.cover_contents
        };

        (t.set_bar_flying)(true);
        (t.set_room_flying)(true);

        let scale = root.window().map(|w| w.backingScaleFactor()).unwrap_or(2.0);
        let cover_layer = prev_cover.unwrap_or_else(|| {
            let layer = CALayer::new();
            layer.setName(Some(ns_string!(FLIGHT_COVER_LAYER)));
            layer.setZPosition(1000.0);
            layer.setMasksToBounds(true);
            let bg = resolved_color(&root, &color_tile_bg()).CGColor();
            layer.setBackgroundColor(Some(&bg));
            without_implicit_actions(|| {
                root_layer.addSublayer(&layer);
            });
            layer
        });

        let mut overlays = Vec::new();
        let mut room_fill_layer = None;

        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let inner_weak = Rc::downgrade(&self.inner);
        let block = RcBlock::new(move || finish_flight(inner_weak.clone(), my_id));
        set_transaction_completion(&block);

        if let Some(cg) = cover_contents.as_deref() {
            cover_layer.setBackgroundColor(None);
            set_layer_cover_contents(&cover_layer, Some(cg), scale);
        }

        let to_pos = rect_center(to_rect);
        let to_bounds = NSRect::new(NSPoint::ZERO, to_rect.size);
        cover_layer.setPosition(to_pos);
        cover_layer.setBounds(to_bounds);
        cover_layer.setCornerRadius(to_radius);
        add_panel_spring_point(&cover_layer, ns_string!("position"), from_pos, to_pos);
        add_panel_spring_rect(&cover_layer, ns_string!("bounds"), from_bounds, to_bounds);
        add_panel_spring_f64(&cover_layer, ns_string!("cornerRadius"), from_radius, to_radius);

        if opening {
            clear_view_flight_anims(&lib_v);
            clear_view_flight_anims(&mc_v);

            if let Some((cg, frame, snap_scale)) = pending.leaving_snapshot {
                let layer = make_snapshot_layer(FLIGHT_LEAVING_LAYER, &cg, frame, snap_scale);
                if let Some(rl) = room_v.layer() {
                    root_layer.insertSublayer_below(&layer, Some(&rl));
                } else {
                    root_layer.addSublayer(&layer);
                }
                layer.setOpacity(0.0);
                add_basic_opacity(
                    &layer,
                    ns_string!("flight.opacity"),
                    1.0,
                    0.0,
                    LEAVING_FADE_DURATION,
                    0.0,
                    &ease_out_timing(),
                );
                overlays.push(layer);
            }
            if let Some(rl) = room_v.layer() {
                rl.setOpacity(1.0);
                add_basic_opacity(
                    &rl,
                    ns_string!("flight.opacity"),
                    pending.from_room_opacity,
                    1.0,
                    ROOM_FILL_FADE_DURATION,
                    0.0,
                    &ease_out_timing(),
                );
            }
            if let Some(il) = info_v.layer() {
                il.setOpacity(1.0);
                add_basic_opacity(
                    &il,
                    ns_string!("flight.opacity"),
                    0.0,
                    1.0,
                    ROOM_INFO_DURATION,
                    ROOM_INFO_DELAY,
                    &content_timing(),
                );
                add_basic_f64(
                    &il,
                    ns_string!("transform.translation.y"),
                    ns_string!("flight.rise"),
                    ROOM_INFO_RISE_PT,
                    0.0,
                    ROOM_INFO_DURATION,
                    ROOM_INFO_DELAY,
                    &content_timing(),
                );
            }
        } else {
            clear_view_flight_anims(&room_v);
            clear_view_flight_anims(&info_v);

            if is_valid_rect(pending.room_frame) {
                let fill = CALayer::new();
                fill.setName(Some(ns_string!(FLIGHT_ROOM_FILL_LAYER)));
                fill.setZPosition(900.0);
                fill.setFrame(pending.room_frame);
                if let Some(cg) = pending.room_fill_color.as_deref() {
                    unsafe {
                        let ptr = cg as *const AnyObject as *const _;
                        fill.setBackgroundColor(Some(&*ptr));
                    }
                }
                fill.setOpacity(0.0);
                root_layer.addSublayer(&fill);
                add_basic_opacity(
                    &fill,
                    ns_string!("flight.opacity"),
                    pending.from_room_opacity,
                    0.0,
                    ROOM_FILL_FADE_DURATION,
                    0.0,
                    &ease_out_timing(),
                );
                room_fill_layer = Some(fill.clone());
                overlays.push(fill);
            }
            if let Some((cg, frame, snap_scale)) = pending.close_snapshot {
                let layer = make_snapshot_layer(FLIGHT_CLOSE_LAYER, &cg, frame, snap_scale);
                layer.setZPosition(910.0);
                layer.setOpacity(0.0);
                root_layer.addSublayer(&layer);
                add_basic_opacity(
                    &layer,
                    ns_string!("flight.opacity"),
                    pending.from_room_opacity,
                    0.0,
                    ROOM_FILL_FADE_DURATION,
                    0.0,
                    &ease_out_timing(),
                );
                overlays.push(layer);
            }
            if let Some((cg, frame, snap_scale)) = pending.room_text_snapshot {
                let layer = make_snapshot_layer(FLIGHT_ROOM_TEXT_LAYER, &cg, frame, snap_scale);
                layer.setZPosition(920.0);
                layer.setOpacity(0.0);
                root_layer.addSublayer(&layer);
                add_basic_opacity(
                    &layer,
                    ns_string!("flight.opacity"),
                    pending.from_info_opacity,
                    0.0,
                    ROOM_INFO_DURATION,
                    0.0,
                    &content_timing(),
                );
                add_basic_f64(
                    &layer,
                    ns_string!("transform.translation.y"),
                    ns_string!("flight.rise"),
                    pending.from_info_ty,
                    ROOM_INFO_RISE_PT,
                    ROOM_INFO_DURATION,
                    0.0,
                    &content_timing(),
                );
                overlays.push(layer);
            }
            for view in [&lib_v, &mc_v] {
                if let Some(layer) = view.layer() {
                    layer.setOpacity(1.0);
                    add_basic_opacity(
                        &layer,
                        ns_string!("flight.opacity"),
                        0.0,
                        1.0,
                        LEAVING_FADE_DURATION,
                        0.0,
                        &ease_out_timing(),
                    );
                }
            }
        }

        CATransaction::commit();

        *self.inner.active.borrow_mut() = Some(ActiveFlight {
            opening,
            reduce_motion: false,
            target_rect: to_rect,
            cover_layer: Some(cover_layer),
            room_fill_layer,
            overlays,
        });
    }

    // swap in the larger image as soon as ArtCache finishes loading it during flight
    pub fn update_cover_image(&self, img: Option<&NSImage>) {
        let Some(img) = img else {
            return;
        };
        let cover = self
            .inner
            .active
            .borrow()
            .as_ref()
            .and_then(|a| a.cover_layer.clone());
        let Some(cover) = cover else {
            return;
        };
        let scale = self
            .inner
            .targets
            .root_view
            .load()
            .and_then(|v| v.window())
            .map(|w| w.backingScaleFactor())
            .unwrap_or(2.0);
        if let Some(cg) = image_to_layer_contents(img) {
            without_implicit_actions(|| cover.setBackgroundColor(None));
            set_layer_cover_contents(&cover, Some(&cg), scale);
        }
    }

    pub fn retarget(&self) {
        let snapshot = {
            let active = self.inner.active.borrow();
            let Some(a) = active.as_ref() else {
                return;
            };
            (
                a.opening,
                a.reduce_motion,
                a.target_rect,
                a.cover_layer.clone(),
                a.room_fill_layer.clone(),
            )
        };
        let (opening, still, old_target, cover_layer, room_fill_layer) = snapshot;
        let t = &self.inner.targets;
        let Some(root) = t.root_view.load() else {
            return;
        };

        if let Some(fill) = room_fill_layer
            && let Some(split) = t.split_view.load()
        {
            let b = split.bounds();
            without_implicit_actions(|| {
                let frame = fill.frame();
                fill.setFrame(NSRect::new(
                    frame.origin,
                    NSSize::new(frame.size.width.min(b.size.width), b.size.height),
                ));
            });
        }

        if still {
            return;
        }
        let Some(cover) = cover_layer else {
            return;
        };
        let target_view = if opening {
            t.room_art_btn.load()
        } else {
            t.bar_art_btn.load()
        };
        let Some(target_view) = target_view else {
            return;
        };
        let new_target = rect_in_root(&target_view, &root);
        if !is_valid_rect(new_target) || rects_close(old_target, new_target) {
            return;
        }

        let from_pos = presented_position(&cover);
        let from_bounds = presented_bounds(&cover);
        let from_radius = presented_corner_radius(&cover);
        let to_pos = rect_center(new_target);
        let to_bounds = NSRect::new(NSPoint::ZERO, new_target.size);
        let to_radius = if opening { ROOM_RADIUS } else { STRIP_RADIUS };

        let my_id = self.inner.flight_id.get().wrapping_add(1);
        self.inner.flight_id.set(my_id);
        if let Some(active) = self.inner.active.borrow_mut().as_mut() {
            active.target_rect = new_target;
        }

        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let inner_weak = Rc::downgrade(&self.inner);
        let block = RcBlock::new(move || finish_flight(inner_weak.clone(), my_id));
        set_transaction_completion(&block);

        cover.setPosition(to_pos);
        cover.setBounds(to_bounds);
        cover.setCornerRadius(to_radius);
        add_panel_spring_point(&cover, ns_string!("position"), from_pos, to_pos);
        add_panel_spring_rect(&cover, ns_string!("bounds"), from_bounds, to_bounds);
        add_panel_spring_f64(&cover, ns_string!("cornerRadius"), from_radius, to_radius);
        CATransaction::commit();
    }
}

fn finish_flight(inner_weak: RcWeak<FlightInner>, my_id: u64) {
    let Some(inner) = inner_weak.upgrade() else {
        return;
    };
    if inner.flight_id.get() != my_id {
        return;
    }
    let finished = inner.active.borrow_mut().take();
    if let Some(active) = finished {
        without_implicit_actions(|| {
            if let Some(cover) = active.cover_layer {
                cover.removeAllAnimations();
                cover.removeFromSuperlayer();
            }
            for layer in active.overlays {
                layer.removeAllAnimations();
                layer.removeFromSuperlayer();
            }
        });
    }
    let t = &inner.targets;
    (t.set_bar_flying)(false);
    (t.set_room_flying)(false);
    for weak in [&t.room_view, &t.room_info_view, &t.lib_view, &t.main_col] {
        if let Some(view) = weak.load() {
            clear_view_flight_anims(&view);
        }
    }
}

fn clear_view_flight_anims(view: &NSView) {
    if let Some(layer) = view.layer() {
        without_implicit_actions(|| {
            layer.removeAnimationForKey(ns_string!("flight.opacity"));
            layer.removeAnimationForKey(ns_string!("flight.rise"));
            layer.setOpacity(1.0);
        });
    }
}

fn make_snapshot_layer(name: &str, contents: &AnyObject, frame: NSRect, scale: f64) -> Retained<CALayer> {
    let layer = CALayer::new();
    layer.setName(Some(&objc2_foundation::NSString::from_str(name)));
    without_implicit_actions(|| {
        layer.setFrame(frame);
        unsafe { layer.setContents(Some(contents)) };
        layer.setContentsScale(scale.max(1.0));
    });
    layer
}

fn rect_in_root(view: &NSView, root: &NSView) -> NSRect {
    view.convertRect_toView(view.bounds(), Some(root))
}

fn rect_center(r: NSRect) -> NSPoint {
    NSPoint::new(r.origin.x + r.size.width * 0.5, r.origin.y + r.size.height * 0.5)
}

fn is_valid_rect(r: NSRect) -> bool {
    r.size.width > 0.5 && r.size.height > 0.5
}

fn rects_close(a: NSRect, b: NSRect) -> bool {
    (a.origin.x - b.origin.x).abs() < 0.25
        && (a.origin.y - b.origin.y).abs() < 0.25
        && (a.size.width - b.size.width).abs() < 0.25
        && (a.size.height - b.size.height).abs() < 0.25
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(
        id: u64,
        index: usize,
        queue_len: usize,
        history_len: usize,
        history_last: Option<u64>,
        max_entry_id: u64,
        repeat_all: bool,
    ) -> TrackSnapshot {
        TrackSnapshot {
            entry_id: EntryId(id),
            index,
            queue_len,
            history_len,
            history_last: history_last.map(EntryId),
            max_entry_id,
            repeat_all,
            shuffle: false,
        }
    }

    #[test]
    fn first_song_and_cleared_queue_have_no_direction() {
        let first = snap(1, 0, 3, 0, None, 3, false);
        assert_eq!(decide_track_transition(None, Some(first)), TrackTransition::Fade);
        assert_eq!(decide_track_transition(Some(first), None), TrackTransition::None);
        assert_eq!(decide_track_transition(None, None), TrackTransition::None);
    }

    #[test]
    fn same_entry_id_does_not_animate() {
        let cur = snap(2, 1, 3, 1, Some(1), 3, false);
        let shifted = snap(2, 0, 2, 0, None, 3, false);
        assert_eq!(
            decide_track_transition(Some(cur), Some(cur)),
            TrackTransition::None
        );
        assert_eq!(
            decide_track_transition(Some(cur), Some(shifted)),
            TrackTransition::None
        );
    }

    #[test]
    fn next_and_natural_end_move_left_including_repeat_all_wrap() {
        let a = snap(1, 0, 3, 0, None, 3, false);
        let b = snap(2, 1, 3, 1, Some(1), 3, false);
        assert_eq!(
            decide_track_transition(Some(a), Some(b)),
            TrackTransition::Slide(SlideDir::Left)
        );

        let last = snap(3, 2, 3, 2, Some(2), 3, true);
        let wrapped = snap(1, 0, 3, 3, Some(3), 3, true);
        assert_eq!(
            decide_track_transition(Some(last), Some(wrapped)),
            TrackTransition::Slide(SlideDir::Left)
        );
    }

    #[test]
    fn previous_moves_right() {
        let b = snap(2, 1, 3, 1, Some(1), 3, false);
        let a = snap(1, 0, 3, 0, None, 3, false);
        assert_eq!(
            decide_track_transition(Some(b), Some(a)),
            TrackTransition::Slide(SlideDir::Right)
        );

        // going back across a repeat-all wrap still moves right
        let wrapped = snap(1, 0, 3, 3, Some(3), 3, true);
        let last = snap(3, 2, 3, 2, Some(2), 3, true);
        assert_eq!(
            decide_track_transition(Some(wrapped), Some(last)),
            TrackTransition::Slide(SlideDir::Right)
        );
    }

    #[test]
    fn queue_jumps_follow_list_order() {
        let a = snap(1, 0, 4, 0, None, 4, false);
        let d = snap(4, 3, 4, 1, Some(1), 4, false);
        assert_eq!(
            decide_track_transition(Some(a), Some(d)),
            TrackTransition::Slide(SlideDir::Left)
        );

        let b = snap(2, 1, 4, 2, Some(4), 4, false);
        assert_eq!(
            decide_track_transition(Some(d), Some(b)),
            TrackTransition::Slide(SlideDir::Right)
        );

        // non-wrap backward jump with repeat-all enabled still moves right
        let mid = snap(2, 1, 3, 1, Some(1), 3, true);
        let first = snap(1, 0, 3, 2, Some(2), 3, true);
        assert_eq!(
            decide_track_transition(Some(mid), Some(first)),
            TrackTransition::Slide(SlideDir::Right)
        );
    }

    #[test]
    fn shuffled_next_moves_left_wherever_it_lands() {
        let shuffled = |s: TrackSnapshot| Some(TrackSnapshot { shuffle: true, ..s });
        let c = shuffled(snap(3, 2, 4, 1, Some(4), 4, false));
        let a = shuffled(snap(1, 0, 4, 2, Some(3), 4, false));
        assert_eq!(decide_track_transition(c, a), TrackTransition::Slide(SlideDir::Left));
        assert_eq!(decide_track_transition(a, c), TrackTransition::Slide(SlideDir::Right));
    }

    #[test]
    fn playing_something_new_and_removing_current_fade() {
        let b = snap(2, 1, 3, 1, Some(1), 3, false);
        let play_now = snap(4, 2, 4, 2, Some(2), 4, false);
        assert_eq!(
            decide_track_transition(Some(b), Some(play_now)),
            TrackTransition::Fade
        );

        let replaced = snap(5, 0, 2, 0, None, 6, false);
        assert_eq!(
            decide_track_transition(Some(b), Some(replaced)),
            TrackTransition::Fade
        );

        let after_remove = snap(3, 1, 2, 1, Some(1), 3, false);
        assert_eq!(
            decide_track_transition(Some(b), Some(after_remove)),
            TrackTransition::Fade
        );
    }
}
