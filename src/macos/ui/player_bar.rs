use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::NSObject;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSApplicationDidHideNotification,
    NSApplicationDidUnhideNotification, NSBezierPath, NSButton, NSControl, NSEvent,
    NSEventMask, NSEventType, NSFocusRingType, NSFontWeightSemibold, NSImageView, NSResponder,
    NSSlider, NSTextAlignment, NSTextField, NSTrackingArea, NSTrackingAreaOptions, NSView,
    NSWindow, NSWindowDidChangeOcclusionStateNotification, NSWindowDidDeminiaturizeNotification,
    NSWindowDidMiniaturizeNotification, NSWindowOcclusionState,
};
use objc2_foundation::{
    NSDate, NSDefaultRunLoopMode, NSNotification, NSNotificationCenter, NSNumber, NSPoint, NSRect,
    NSSize, NSString, NSTimer, ns_string,
};
use objc2_quartz_core::{CABasicAnimation, CALayer, CAMediaTiming};

use crate::app::{App, Message, PlaybackStatus, PlayerNotice};
use crate::model::{EntryId, Song, VideoId};
use crate::queue::RepeatMode;

use super::accent::{LitKey, RoomFill, current_accent_color, lit_key};
use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::flight::{
    CoverSlideHost, CoverSlideStyle, TrackSnapshot, TrackTransition, decide_track_transition,
    track_snapshot,
};
use super::motion::{
    CONTENT_DURATION, REDUCE_MOTION_FADE_DURATION, STRIP_META_SHIFT_PT, add_basic_f64,
    add_basic_opacity, content_timing, ease_out_timing, resolved_color,
    set_layer_background_color, without_implicit_actions,
};
use super::theme::{
    ActionButton, ButtonStyle, FocusRing, SurfaceView, canvas, font_medium, font_mono_digits,
    font_regular, format_time_f64, hairline, increase_contrast, ink, ink2, inset_rect,
    install_tracking_area, is_pointer_in_view, keyboard_focus_active, make_label, reduce_motion,
    rgba, symbol_with_color,
};

type FloatCb = RefCell<Option<Box<dyn Fn(f64)>>>;
type FlagCb = RefCell<Option<Box<dyn Fn(bool)>>>;
type TipCb = RefCell<Option<Box<dyn Fn(bool, f64, f64)>>>;
type AddToPlaylistCb = Rc<dyn Fn(Vec<Song>, &NSView)>;

const STRIP_H: f64 = 64.0;
const SEAM_H: f64 = 16.0;
const SEAM_RAIL_REST_H: f64 = 1.0;
const SEAM_FILL_REST_H: f64 = 2.0;
const SEAM_ACTIVE_H: f64 = 5.0;
const SEAM_FOCUS_H: f64 = 3.0;
const SEAM_SWEEP_W: f64 = 90.0;
const SEAM_DRIFT_SECS: f64 = 0.5;
const SEAM_THICKNESS_SECS: f64 = 0.16;
const TOAST_SECS: f64 = 2.2;
const SEEK_STEP_SECS: f64 = 5.0;
const VOL_SLIDER_W: f64 = 84.0;
const VOL_TRACK_PAD: f64 = 4.0;
const VOL_TRACK_W: f64 = 72.0;
const VOL_STEP: f64 = 0.05;

fn notice_title_text(message: &str) -> &'static str {
    if message.contains("No audio output device") {
        "No audio output device"
    } else {
        "Can't play this song"
    }
}

fn straight_quotes(s: &str) -> String {
    s.replace(['\u{2018}', '\u{2019}'], "'")
        .replace(['\u{201C}', '\u{201D}'], "\"")
        .replace(['\u{2013}', '\u{2014}'], "-")
}

fn clock_text(has_current: bool, pos: f64, dur: f64) -> String {
    if !has_current {
        return String::new();
    }
    let elapsed = format_time_f64(pos);
    if dur > 0.0 {
        format!("{elapsed} / {}", format_time_f64(dur))
    } else {
        elapsed
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SeamState {
    pub entry_id: Option<EntryId>,
    pub playing: bool,
    pub buffering: bool,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub width: f64,
    pub window_visible: bool,
    pub reduce_motion: bool,
    pub dragging: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeamFillAction {
    Keep,
    Static,
    Animate,
}

pub(crate) fn decide_seam_fill(
    prev: Option<SeamState>,
    cur: SeamState,
    presented_pos_secs: Option<f64>,
    has_anim: bool,
    force_seek: bool,
) -> SeamFillAction {
    if cur.entry_id.is_none() || cur.duration_secs <= 0.0 || cur.width <= 0.0 {
        let already_empty = !has_anim
            && prev.is_some_and(|p| {
                p.entry_id.is_none() || p.duration_secs <= 0.0 || p.width <= 0.0
            });
        return if already_empty {
            SeamFillAction::Keep
        } else {
            SeamFillAction::Static
        };
    }

    let static_now = cur.dragging
        || cur.buffering
        || !cur.playing
        || !cur.window_visible
        || cur.reduce_motion
        || cur.position_secs >= cur.duration_secs;
    if static_now {
        let unchanged = !force_seek
            && !has_anim
            && prev.is_some_and(|p| {
                (!p.playing
                    || p.buffering
                    || !p.window_visible
                    || p.reduce_motion
                    || p.dragging
                    || p.position_secs >= p.duration_secs)
                    && p.entry_id == cur.entry_id
                    && (p.width - cur.width).abs() <= 0.5
                    && (p.duration_secs - cur.duration_secs).abs() <= 0.05
                    && (p.position_secs - cur.position_secs).abs() < 0.001
            });
        return if unchanged {
            SeamFillAction::Keep
        } else {
            SeamFillAction::Static
        };
    }

    let Some(p) = prev else {
        return SeamFillAction::Animate;
    };
    if force_seek
        || !has_anim
        || !p.playing
        || p.buffering
        || !p.window_visible
        || p.reduce_motion
        || p.dragging
        || p.entry_id != cur.entry_id
        || (p.width - cur.width).abs() > 0.5
        || (p.duration_secs - cur.duration_secs).abs() > 0.05
    {
        return SeamFillAction::Animate;
    }
    if let Some(presented) = presented_pos_secs
        && (presented - cur.position_secs).abs() > SEAM_DRIFT_SECS
    {
        return SeamFillAction::Animate;
    }
    SeamFillAction::Keep
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeamSweepMode {
    Hidden,
    StillDim,
    Animate,
}

pub(crate) fn decide_seam_sweep(
    has_song: bool,
    buffering: bool,
    window_visible: bool,
    reduce_motion: bool,
) -> SeamSweepMode {
    if !has_song || !buffering || !window_visible {
        SeamSweepMode::Hidden
    } else if reduce_motion {
        SeamSweepMode::StillDim
    } else {
        SeamSweepMode::Animate
    }
}

fn view_window_visible(view: &NSView) -> bool {
    let Some(win) = view.window() else {
        return false;
    };
    let mtm = MainThreadMarker::from(view);
    !view.isHiddenOrHasHiddenAncestor()
        && !win.isMiniaturized()
        && win
            .occlusionState()
            .contains(NSWindowOcclusionState::Visible)
        && !NSApplication::sharedApplication(mtm).isHidden()
}

fn animate_layer_height(layer: &CALayer, target_h: f64, animate: bool) {
    let key = ns_string!("thickness");
    let cur_bounds = layer.bounds();
    if (cur_bounds.size.height - target_h).abs() < 0.05 {
        return;
    }
    let from_h = unsafe { layer.presentationLayer() }
        .map(|p| p.bounds().size.height)
        .unwrap_or(cur_bounds.size.height);
    without_implicit_actions(|| {
        layer.setBounds(NSRect::new(
            NSPoint::ZERO,
            NSSize::new(cur_bounds.size.width, target_h),
        ));
        if animate {
            let anim = CABasicAnimation::animationWithKeyPath(Some(ns_string!("bounds.size.height")));
            unsafe {
                anim.setFromValue(Some(&NSNumber::new_f64(from_h)));
                anim.setToValue(Some(&NSNumber::new_f64(target_h)));
            }
            anim.setDuration(SEAM_THICKNESS_SECS);
            layer.addAnimation_forKey(&anim, Some(key));
        } else {
            layer.removeAnimationForKey(key);
        }
    });
}

#[derive(Default)]
pub struct StripViewIvars {
    seam: RefCell<Option<Weak<SeamSlider>>>,
    room_open: Cell<bool>,
    fill: RoomFill,
    on_appearance_changed: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = StripViewIvars]
    pub struct StripView;

    impl StripView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        //let the seam overhang above y=0 receive clicks and hovers when active
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            let local = self.convertPoint_fromView(point, unsafe { self.superview() }.as_deref());
            let hit_seam = self
                .ivars()
                .seam
                .borrow()
                .as_ref()
                .and_then(|w| w.load())
                .filter(|seam| {
                    if seam.isHidden() || !seam.isEnabled() {
                        return false;
                    }
                    let f = seam.frame();
                    point_in_rect(local, f)
                });
            if let Some(seam) = hit_seam {
                Some(seam.into_super().into_super().into_super())
            } else {
                unsafe { msg_send![super(self), hitTest: point] }
            }
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.sync_fill();
            if let Some(cb) = self.ivars().on_appearance_changed.borrow().as_ref() {
                cb();
            }
        }
    }
);

impl StripView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(StripViewIvars::default());
        let view: Retained<Self> =
            unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        view.setWantsLayer(true);
        view.setClipsToBounds(false);
        if let Some(layer) = view.layer() {
            layer.setMasksToBounds(false);
        }
        view.sync_fill();
        view
    }

    fn sync_fill(&self) {
        self.ivars().fill.sync(self, self.ivars().room_open.get());
    }
}

pub struct StripArtworkButtonIvars {
    ring: FocusRing,
    pub slide: CoverSlideHost,
    peek: Retained<SurfaceView>,
    flying: Cell<bool>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    on_click: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = StripArtworkButtonIvars]
    pub struct StripArtworkButton;

    impl StripArtworkButton {
        #[unsafe(method(handleClick:))]
        fn handle_click(&self, _sender: Option<&NSObject>) {
            if self.isEnabled()
                && let Some(cb) = self.ivars().on_click.borrow().as_ref()
            {
                cb();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if event
                .charactersIgnoringModifiers()
                .is_some_and(|c| c.to_string() == " ")
            {
                let mtm = MainThreadMarker::from(self);
                let handled = NSApplication::sharedApplication(mtm)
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
            self.ivars()
                .peek
                .setHidden(self.ivars().flying.get() || !is_pointer_in_view(self));
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            if !self.ivars().flying.get() {
                self.ivars().peek.setHidden(false);
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().peek.setHidden(true);
        }

        // keep clicks over the cover or hover scrim on the button itself
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            if self.isHidden() || !self.isEnabled() {
                None
            } else {
                let local = self.convertPoint_fromView(point, unsafe { self.superview() }.as_deref());
                point_in_rect(local, self.bounds())
                    .then(|| self.retain().into_super().into_super().into_super())
            }
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                self.ivars().ring.set_focused(self, true);
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok {
                self.ivars().ring.set_focused(self, false);
            }
            ok
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, new_size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: new_size] };
            self.ivars().ring.sync(self);
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.ivars().ring.sync(self);
        }
    }
);

impl StripArtworkButton {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let slide = CoverSlideHost::new(mtm, 3.0);
        slide.set_frame(NSRect::new(NSPoint::ZERO, NSSize::new(40.0, 40.0)));

        let peek = SurfaceView::new(mtm);
        peek.set_background(Some(rgba(0.0, 0.0, 0.0, 0.5)));
        peek.set_corner_radius(3.0);
        peek.set_blocks_window_drag(true);
        peek.setAccessibilityElement(false);
        peek.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(40.0, 40.0)));
        peek.setHidden(true);

        let icon = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "arrow.up.left.and.arrow.down.right",
            13.0,
            unsafe { NSFontWeightSemibold },
            &rgba(1.0, 1.0, 1.0, 1.0),
        ) {
            icon.setImage(Some(&img));
        }
        icon.setFrame(NSRect::new(NSPoint::new(11.0, 11.0), NSSize::new(18.0, 18.0)));
        icon.setAccessibilityElement(false);
        peek.addSubview(&icon);

        let this = Self::alloc(mtm).set_ivars(StripArtworkButtonIvars {
            ring: FocusRing::new(2.0, 3.0),
            slide: slide.clone(),
            peek: peek.clone(),
            flying: Cell::new(false),
            tracking_area: RefCell::new(None),
            on_click: RefCell::new(None),
        });
        let btn: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::new(16.0, 12.0), NSSize::new(40.0, 40.0))]
        };
        btn.setBordered(false);
        btn.setTitle(ns_string!(""));
        btn.setFocusRingType(NSFocusRingType::None);
        btn.setAccessibilityIdentifier(Some(ns_string!("bar.artwork")));
        btn.setAccessibilityLabel(Some(ns_string!("Open listening room")));
        btn.setToolTip(Some(ns_string!("Open listening room")));
        btn.addSubview(&slide.clip_view);
        btn.addSubview(&peek);
        unsafe {
            btn.setTarget(Some(&btn));
            btn.setAction(Some(sel!(handleClick:)));
        }
        btn
    }

    pub fn art(&self) -> &ArtView {
        &self.ivars().slide.art
    }

    pub fn set_flying_hidden(&self, hidden: bool) {
        self.ivars().flying.set(hidden);
        if hidden {
            self.ivars().peek.setHidden(true);
        }
        self.ivars().slide.set_flying_hidden(hidden);
    }
}

pub struct SeamSliderIvars {
    hovered: Cell<bool>,
    dragging: Cell<bool>,
    focused: Cell<bool>,
    pointer_frac: Cell<f64>,
    duration_secs: Cell<f64>,
    value_desc: RefCell<String>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    tracking_size: Cell<NSSize>,
    rail_layer: Retained<CALayer>,
    fill_layer: Retained<CALayer>,
    sweep_clip: Retained<CALayer>,
    sweep_layer: Retained<CALayer>,
    last_sweep_width: Cell<f64>,
    last_sweep_mode: Cell<SeamSweepMode>,
    last_seam_state: Cell<Option<SeamState>>,
    last_accent_key: Cell<Option<LitKey>>,
    force_seek: Cell<bool>,
    observed_window: RefCell<Option<Weak<NSWindow>>>,
    observer: RefCell<Option<Weak<PlayerBarObserver>>>,
    on_begin: RefCell<Option<Box<dyn Fn()>>>,
    on_change: FloatCb,
    on_end: FloatCb,
    on_step: FloatCb,
    on_tip_update: TipCb,
    on_visibility_changed: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSSlider, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SeamSliderIvars]
    pub struct SeamSlider;

    impl SeamSlider {
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                self.ivars().focused.set(true);
                self.sync_thickness();
                NSView::setNeedsDisplay(self, true);
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok {
                self.ivars().focused.set(false);
                self.sync_thickness();
                NSView::setNeedsDisplay(self, true);
            }
            ok
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            let bounds = self.bounds();
            let prev = self.ivars().tracking_size.get();
            //explicit rect instead of InVisibleRect so the 8 pt overhang above the strip receives events
            if self.ivars().tracking_area.borrow().is_none()
                || (prev.width - bounds.size.width).abs() > 0.5
                || (prev.height - bounds.size.height).abs() > 0.5
            {
                if let Some(old) = self.ivars().tracking_area.borrow_mut().take() {
                    self.removeTrackingArea(&old);
                }
                let area = unsafe {
                    NSTrackingArea::initWithRect_options_owner_userInfo(
                        NSTrackingArea::alloc(),
                        bounds,
                        NSTrackingAreaOptions::MouseEnteredAndExited
                            | NSTrackingAreaOptions::MouseMoved
                            | NSTrackingAreaOptions::ActiveInKeyWindow,
                        Some(self),
                        None,
                    )
                };
                self.addTrackingArea(&area);
                *self.ivars().tracking_area.borrow_mut() = Some(area);
                self.ivars().tracking_size.set(bounds.size);
            }
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
            self.rebind_window_observers();
            if let Some(cb) = self.ivars().on_visibility_changed.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(viewDidHide))]
        fn view_did_hide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidHide] };
            if let Some(cb) = self.ivars().on_visibility_changed.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.refresh_colors();
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(viewDidUnhide))]
        fn view_did_unhide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidUnhide] };
            if let Some(cb) = self.ivars().on_visibility_changed.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            if !self.isEnabled() {
                return;
            }
            self.ivars().hovered.set(true);
            self.update_pointer(event);
            self.sync_thickness();
            self.emit_tip();
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            if !self.isEnabled() {
                return;
            }
            self.ivars().hovered.set(true);
            self.update_pointer(event);
            self.sync_thickness();
            self.emit_tip();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovered.set(false);
            if !self.ivars().dragging.get() {
                self.sync_thickness();
                self.emit_tip();
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if !self.isEnabled() {
                return;
            }
            self.ivars().dragging.set(true);
            self.ivars().force_seek.set(true);
            self.sync_thickness();
            if let Some(cb) = self.ivars().on_begin.borrow().as_ref() {
                cb();
            }
            self.update_drag_from_event(event);
            if let Some(cb) = self.ivars().on_change.borrow().as_ref() {
                cb(self.doubleValue());
            }

            if let Some(win) = self.window() {
                let mask = NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
                loop {
                    let next = unsafe {
                        win.nextEventMatchingMask_untilDate_inMode_dequeue(
                            mask,
                            Some(&NSDate::distantFuture()),
                            NSDefaultRunLoopMode,
                            true,
                        )
                    };
                    let Some(ev) = next else {
                        break;
                    };
                    self.update_drag_from_event(&ev);
                    if ev.r#type() == NSEventType::LeftMouseUp {
                        break;
                    }
                    if let Some(cb) = self.ivars().on_change.borrow().as_ref() {
                        cb(self.doubleValue());
                    }
                }
            }

            self.ivars().dragging.set(false);
            self.ivars().force_seek.set(true);
            self.ivars().hovered.set(self.pointer_in_bounds());
            if let Some(cb) = self.ivars().on_end.borrow().as_ref() {
                cb(self.doubleValue());
            }
            self.sync_thickness();
            self.emit_tip();
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if !self.isEnabled() {
                return;
            }
            let delta = match event.keyCode() {
                123 | 125 => Some(-1.0),
                124 | 126 => Some(1.0),
                _ => None,
            };
            if let Some(dir) = delta {
                self.ivars().force_seek.set(true);
                if let Some(cb) = self.ivars().on_step.borrow().as_ref() {
                    cb(dir);
                    return;
                }
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }

        #[unsafe(method(handleAxAction:))]
        fn handle_ax_action(&self, _sender: Option<&NSObject>) {
            if !self.isEnabled() {
                return;
            }
            self.ivars().force_seek.set(true);
            if let Some(cb) = self.ivars().on_begin.borrow().as_ref() {
                cb();
            }
            if let Some(cb) = self.ivars().on_end.borrow().as_ref() {
                cb(self.doubleValue());
            }
        }

        #[unsafe(method_id(accessibilityValueDescription))]
        fn accessibility_value_description(&self) -> Option<Retained<NSString>> {
            Some(NSString::from_str(&self.ivars().value_desc.borrow()))
        }

        #[unsafe(method(accessibilityPerformIncrement))]
        fn accessibility_perform_increment(&self) -> bool {
            self.step_by_dir(1.0)
        }

        #[unsafe(method(accessibilityPerformDecrement))]
        fn accessibility_perform_decrement(&self) -> bool {
            self.step_by_dir(-1.0)
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            if self.isEnabled() && self.ivars().focused.get() && keyboard_focus_active() {
                ink().setStroke();
                let rect = inset_rect(self.bounds(), 1.0, 1.0);
                let path = NSBezierPath::bezierPathWithRect(rect);
                path.setLineWidth(2.0);
                path.stroke();
            }
        }
    }
);

impl SeamSlider {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let rail_layer = CALayer::new();
        rail_layer.setAnchorPoint(NSPoint::new(0.0, 0.5));
        rail_layer.setPosition(NSPoint::new(0.0, SEAM_H * 0.5));
        rail_layer.setBounds(NSRect::new(NSPoint::ZERO, NSSize::new(0.0, SEAM_RAIL_REST_H)));

        let fill_layer = CALayer::new();
        fill_layer.setAnchorPoint(NSPoint::new(0.0, 0.5));
        fill_layer.setPosition(NSPoint::new(0.0, SEAM_H * 0.5));
        fill_layer.setBounds(NSRect::new(NSPoint::ZERO, NSSize::new(0.0, SEAM_FILL_REST_H)));

        let sweep_clip = CALayer::new();
        sweep_clip.setAnchorPoint(NSPoint::ZERO);
        sweep_clip.setPosition(NSPoint::ZERO);
        sweep_clip.setBounds(NSRect::new(NSPoint::ZERO, NSSize::new(0.0, SEAM_H)));
        sweep_clip.setMasksToBounds(true);

        let sweep_layer = CALayer::new();
        sweep_layer.setAnchorPoint(NSPoint::new(0.0, 0.5));
        sweep_layer.setPosition(NSPoint::new(-SEAM_SWEEP_W, SEAM_H * 0.5));
        sweep_layer.setBounds(NSRect::new(
            NSPoint::ZERO,
            NSSize::new(SEAM_SWEEP_W, SEAM_FILL_REST_H),
        ));
        sweep_layer.setHidden(true);
        sweep_clip.addSublayer(&sweep_layer);

        let this = Self::alloc(mtm).set_ivars(SeamSliderIvars {
            hovered: Cell::new(false),
            dragging: Cell::new(false),
            focused: Cell::new(false),
            pointer_frac: Cell::new(0.0),
            duration_secs: Cell::new(0.0),
            value_desc: RefCell::new(String::new()),
            tracking_area: RefCell::new(None),
            tracking_size: Cell::new(NSSize::ZERO),
            rail_layer,
            fill_layer,
            sweep_clip,
            sweep_layer,
            last_sweep_width: Cell::new(0.0),
            last_sweep_mode: Cell::new(SeamSweepMode::Hidden),
            last_seam_state: Cell::new(None),
            last_accent_key: Cell::new(None),
            force_seek: Cell::new(false),
            observed_window: RefCell::new(None),
            observer: RefCell::new(None),
            on_begin: RefCell::new(None),
            on_change: RefCell::new(None),
            on_end: RefCell::new(None),
            on_step: RefCell::new(None),
            on_tip_update: RefCell::new(None),
            on_visibility_changed: RefCell::new(None),
        });
        let s: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(100.0, SEAM_H))]
        };
        s.setMinValue(0.0);
        s.setMaxValue(100.0);
        s.setDoubleValue(0.0);
        s.setContinuous(true);
        s.setFocusRingType(NSFocusRingType::None);
        s.setWantsLayer(true);
        if let Some(root) = s.layer() {
            root.setMasksToBounds(false);
            root.addSublayer(&s.ivars().rail_layer);
            root.addSublayer(&s.ivars().fill_layer);
            root.addSublayer(&s.ivars().sweep_clip);
        }
        s.refresh_colors();
        unsafe {
            s.setTarget(Some(&s));
            s.setAction(Some(sel!(handleAxAction:)));
        }
        s
    }

    fn rebind_window_observers(&self) {
        let Some(obs) = self.ivars().observer.borrow().as_ref().and_then(|w| w.load()) else {
            return;
        };
        let nc = NSNotificationCenter::defaultCenter();
        if let Some(old_win) = self
            .ivars()
            .observed_window
            .borrow_mut()
            .take()
            .and_then(|w| w.load())
        {
            unsafe {
                nc.removeObserver_name_object(
                    &obs,
                    Some(NSWindowDidMiniaturizeNotification),
                    Some(&old_win),
                );
                nc.removeObserver_name_object(
                    &obs,
                    Some(NSWindowDidDeminiaturizeNotification),
                    Some(&old_win),
                );
                nc.removeObserver_name_object(
                    &obs,
                    Some(NSWindowDidChangeOcclusionStateNotification),
                    Some(&old_win),
                );
            }
        }
        let mtm = MainThreadMarker::from(self);
        let app = NSApplication::sharedApplication(mtm);
        unsafe {
            nc.removeObserver_name_object(&obs, Some(NSApplicationDidHideNotification), Some(&app));
            nc.removeObserver_name_object(
                &obs,
                Some(NSApplicationDidUnhideNotification),
                Some(&app),
            );
        }
        if let Some(win) = self.window() {
            unsafe {
                nc.addObserver_selector_name_object(
                    &obs,
                    sel!(visibilityChanged:),
                    Some(NSWindowDidMiniaturizeNotification),
                    Some(&win),
                );
                nc.addObserver_selector_name_object(
                    &obs,
                    sel!(visibilityChanged:),
                    Some(NSWindowDidDeminiaturizeNotification),
                    Some(&win),
                );
                nc.addObserver_selector_name_object(
                    &obs,
                    sel!(visibilityChanged:),
                    Some(NSWindowDidChangeOcclusionStateNotification),
                    Some(&win),
                );
                nc.addObserver_selector_name_object(
                    &obs,
                    sel!(visibilityChanged:),
                    Some(NSApplicationDidHideNotification),
                    Some(&app),
                );
                nc.addObserver_selector_name_object(
                    &obs,
                    sel!(visibilityChanged:),
                    Some(NSApplicationDidUnhideNotification),
                    Some(&app),
                );
            }
            *self.ivars().observed_window.borrow_mut() = Some(Weak::from_retained(&win));
        }
    }

    fn pointer_in_bounds(&self) -> bool {
        let Some(win) = self.window() else {
            return false;
        };
        if !win.isKeyWindow() {
            return false;
        }
        let loc = self.convertPoint_fromView(win.mouseLocationOutsideOfEventStream(), None);
        let b = self.bounds();
        loc.x >= b.origin.x
            && loc.x < b.origin.x + b.size.width
            && loc.y >= b.origin.y
            && loc.y < b.origin.y + b.size.height
    }

    fn step_by_dir(&self, dir: f64) -> bool {
        if !self.isEnabled() {
            return false;
        }
        self.ivars().force_seek.set(true);
        if let Some(cb) = self.ivars().on_step.borrow().as_ref() {
            cb(dir);
            return true;
        }
        false
    }

    fn update_pointer(&self, event: &NSEvent) {
        let loc = self.convertPoint_fromView(event.locationInWindow(), None);
        let w = self.bounds().size.width.max(1.0);
        self.ivars().pointer_frac.set((loc.x / w).clamp(0.0, 1.0));
    }

    fn update_drag_from_event(&self, event: &NSEvent) {
        self.update_pointer(event);
        let frac = self.ivars().pointer_frac.get();
        let dur = self.ivars().duration_secs.get();
        self.setDoubleValue(frac * 100.0);
        if dur > 0.0 {
            *self.ivars().value_desc.borrow_mut() =
                format!("{} of {}", format_time_f64(frac * dur), format_time_f64(dur));
        }
        let w = self.bounds().size.width;
        let fill_h = self.target_fill_height();
        without_implicit_actions(|| {
            self.ivars().fill_layer.removeAnimationForKey(ns_string!("fill"));
            self.ivars().fill_layer.setBounds(NSRect::new(
                NSPoint::ZERO,
                NSSize::new((frac * w).max(0.0), fill_h),
            ));
        });
        self.emit_tip();
    }

    fn target_rail_height(&self) -> f64 {
        if self.isEnabled() && (self.ivars().hovered.get() || self.ivars().dragging.get()) {
            SEAM_ACTIVE_H
        } else if self.isEnabled() && self.ivars().focused.get() {
            SEAM_FOCUS_H
        } else {
            SEAM_RAIL_REST_H
        }
    }

    fn target_fill_height(&self) -> f64 {
        if self.isEnabled() && (self.ivars().hovered.get() || self.ivars().dragging.get()) {
            SEAM_ACTIVE_H
        } else if self.isEnabled() && self.ivars().focused.get() {
            SEAM_FOCUS_H
        } else {
            SEAM_FILL_REST_H
        }
    }

    fn sync_thickness(&self) {
        let animate = !reduce_motion();
        animate_layer_height(&self.ivars().rail_layer, self.target_rail_height(), animate);
        animate_layer_height(&self.ivars().fill_layer, self.target_fill_height(), animate);
    }

    fn emit_tip(&self) {
        let dur = self.ivars().duration_secs.get();
        let show = self.isEnabled()
            && dur > 0.0
            && (self.ivars().hovered.get() || self.ivars().dragging.get());
        if let Some(cb) = self.ivars().on_tip_update.borrow().as_ref() {
            cb(show, self.ivars().pointer_frac.get(), dur);
        }
    }

    fn sync_accent(&self) {
        let next_key = lit_key(self);
        let prev_key = self.ivars().last_accent_key.get();
        if prev_key == Some(next_key) {
            return;
        }
        self.ivars().last_accent_key.set(Some(next_key));
        set_layer_background_color(
            &self.ivars().fill_layer,
            self,
            &current_accent_color(),
            prev_key.is_some(),
        );
    }

    fn refresh_colors(&self) {
        let rail = resolved_color(self, &hairline()).CGColor();
        let sweep = resolved_color(self, &ink2()).CGColor();
        without_implicit_actions(|| {
            self.ivars().rail_layer.setBackgroundColor(Some(&rail));
            self.ivars().sweep_layer.setBackgroundColor(Some(&sweep));
        });
        self.ivars().last_accent_key.set(None);
        self.sync_accent();
    }

    fn sync_layer_width(&self, width: f64) {
        without_implicit_actions(|| {
            let rail_h = self.ivars().rail_layer.bounds().size.height;
            self.ivars()
                .rail_layer
                .setBounds(NSRect::new(NSPoint::ZERO, NSSize::new(width, rail_h)));
            self.ivars()
                .sweep_clip
                .setBounds(NSRect::new(NSPoint::ZERO, NSSize::new(width, SEAM_H)));
        });
    }

    fn apply_seam_state(&self, mut state: SeamState) {
        state.dragging = self.ivars().dragging.get();
        state.window_visible = view_window_visible(self);
        state.reduce_motion = reduce_motion();

        let width = state.width.max(0.0);
        let fill_key = ns_string!("fill");
        let has_anim = unsafe { self.ivars().fill_layer.animationForKey(fill_key) }.is_some();
        let presented_pos = if has_anim && width > 0.0 && state.duration_secs > 0.0 {
            unsafe { self.ivars().fill_layer.presentationLayer() }
                .map(|p| (p.bounds().size.width / width).clamp(0.0, 1.0) * state.duration_secs)
        } else {
            None
        };
        let force_seek = self.ivars().force_seek.replace(false);
        let prev = self.ivars().last_seam_state.get();

        let action = decide_seam_fill(prev, state, presented_pos, has_anim, force_seek);
        let fill_h = self.target_fill_height();
        let frac = if state.entry_id.is_some() && state.duration_secs > 0.0 {
            (state.position_secs / state.duration_secs).clamp(0.0, 1.0)
        } else {
            0.0
        };

        match action {
            SeamFillAction::Keep => {}
            SeamFillAction::Static => {
                without_implicit_actions(|| {
                    self.ivars().fill_layer.removeAnimationForKey(fill_key);
                    self.ivars().fill_layer.setBounds(NSRect::new(
                        NSPoint::ZERO,
                        NSSize::new(frac * width, fill_h),
                    ));
                });
            }
            SeamFillAction::Animate => {
                let remaining = (state.duration_secs - state.position_secs).max(0.0);
                without_implicit_actions(|| {
                    self.ivars().fill_layer.removeAnimationForKey(fill_key);
                    self.ivars().fill_layer.setBounds(NSRect::new(
                        NSPoint::ZERO,
                        NSSize::new(width, fill_h),
                    ));
                    if remaining > 0.0 {
                        let anim =
                            CABasicAnimation::animationWithKeyPath(Some(ns_string!("bounds.size.width")));
                        unsafe {
                            anim.setFromValue(Some(&NSNumber::new_f64(frac * width)));
                            anim.setToValue(Some(&NSNumber::new_f64(width)));
                        }
                        anim.setDuration(remaining);
                        self.ivars().fill_layer.addAnimation_forKey(&anim, Some(fill_key));
                    }
                });
            }
        }
        self.ivars().last_seam_state.set(Some(state));

        let sweep_key = ns_string!("sweep");
        let sweep_mode = decide_seam_sweep(
            state.entry_id.is_some(),
            state.buffering,
            state.window_visible,
            state.reduce_motion,
        );
        let width_changed = (self.ivars().last_sweep_width.get() - width).abs() > 0.5;
        let has_sweep = unsafe { self.ivars().sweep_layer.animationForKey(sweep_key) }.is_some();
        if sweep_mode != self.ivars().last_sweep_mode.get()
            || (sweep_mode == SeamSweepMode::Animate && (width_changed || !has_sweep))
            || (sweep_mode == SeamSweepMode::StillDim && width_changed)
        {
            self.ivars().last_sweep_mode.set(sweep_mode);
            self.ivars().last_sweep_width.set(width);
            without_implicit_actions(|| match sweep_mode {
                SeamSweepMode::Hidden => {
                    self.ivars().sweep_layer.removeAnimationForKey(sweep_key);
                    self.ivars().sweep_layer.setHidden(true);
                }
                SeamSweepMode::StillDim => {
                    self.ivars().sweep_layer.removeAnimationForKey(sweep_key);
                    self.ivars().sweep_layer.setHidden(false);
                    self.ivars().sweep_layer.setOpacity(0.35);
                    self.ivars()
                        .sweep_layer
                        .setPosition(NSPoint::new(0.0, SEAM_H * 0.5));
                    self.ivars().sweep_layer.setBounds(NSRect::new(
                        NSPoint::ZERO,
                        NSSize::new(width, SEAM_FILL_REST_H),
                    ));
                }
                SeamSweepMode::Animate => {
                    self.ivars().sweep_layer.setHidden(false);
                    self.ivars().sweep_layer.setOpacity(1.0);
                    self.ivars().sweep_layer.setBounds(NSRect::new(
                        NSPoint::ZERO,
                        NSSize::new(SEAM_SWEEP_W, SEAM_FILL_REST_H),
                    ));
                    self.ivars()
                        .sweep_layer
                        .setPosition(NSPoint::new(-SEAM_SWEEP_W, SEAM_H * 0.5));
                    let anim = CABasicAnimation::animationWithKeyPath(Some(ns_string!("position.x")));
                    unsafe {
                        anim.setFromValue(Some(&NSNumber::new_f64(-SEAM_SWEEP_W)));
                        anim.setToValue(Some(&NSNumber::new_f64(width)));
                    }
                    anim.setDuration(1.0);
                    anim.setRepeatCount(f32::INFINITY);
                    self.ivars()
                        .sweep_layer
                        .addAnimation_forKey(&anim, Some(sweep_key));
                }
            });
        }
        if !self.isEnabled() {
            self.ivars().hovered.set(false);
            self.sync_thickness();
            self.emit_tip();
        }
    }
}

pub struct VolumeSliderIvars {
    dragging: Cell<bool>,
    focused: Cell<bool>,
    expanded: Cell<bool>,
    on_change: FloatCb,
    on_end: FloatCb,
    on_step: FloatCb,
    on_state_changed: RefCell<Option<Box<dyn Fn()>>>,
}

impl Default for VolumeSliderIvars {
    fn default() -> Self {
        Self {
            dragging: Cell::new(false),
            focused: Cell::new(false),
            expanded: Cell::new(false),
            on_change: RefCell::new(None),
            on_end: RefCell::new(None),
            on_step: RefCell::new(None),
            on_state_changed: RefCell::new(None),
        }
    }
}

define_class!(
    #[unsafe(super(NSSlider, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = VolumeSliderIvars]
    pub struct VolumeSlider;

    impl VolumeSlider {
        //skip mouse hits when collapsed so the clock space beside the speaker stays inert
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            if !self.ivars().expanded.get() {
                None
            } else {
                unsafe { msg_send![super(self), hitTest: point] }
            }
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                self.ivars().focused.set(true);
                if let Some(cb) = self.ivars().on_state_changed.borrow().as_ref() {
                    cb();
                }
                NSView::setNeedsDisplay(self, true);
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok {
                self.ivars().focused.set(false);
                if let Some(cb) = self.ivars().on_state_changed.borrow().as_ref() {
                    cb();
                }
                NSView::setNeedsDisplay(self, true);
            }
            ok
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if !self.isEnabled() {
                return;
            }
            self.ivars().dragging.set(true);
            self.update_from_event(event);
            if let Some(cb) = self.ivars().on_change.borrow().as_ref() {
                cb(self.doubleValue());
            }

            if let Some(win) = self.window() {
                let mask = NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
                loop {
                    let next = unsafe {
                        win.nextEventMatchingMask_untilDate_inMode_dequeue(
                            mask,
                            Some(&NSDate::distantFuture()),
                            NSDefaultRunLoopMode,
                            true,
                        )
                    };
                    let Some(ev) = next else {
                        break;
                    };
                    self.update_from_event(&ev);
                    if ev.r#type() == NSEventType::LeftMouseUp {
                        break;
                    }
                    if let Some(cb) = self.ivars().on_change.borrow().as_ref() {
                        cb(self.doubleValue());
                    }
                }
            }

            self.ivars().dragging.set(false);
            if let Some(cb) = self.ivars().on_end.borrow().as_ref() {
                cb(self.doubleValue());
            }
            if let Some(cb) = self.ivars().on_state_changed.borrow().as_ref() {
                cb();
            }
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if !self.isEnabled() {
                return;
            }
            let delta = match event.keyCode() {
                123 | 125 => Some(-1.0),
                124 | 126 => Some(1.0),
                _ => None,
            };
            if let Some(dir) = delta
                && let Some(cb) = self.ivars().on_step.borrow().as_ref()
            {
                cb(dir);
                return;
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }

        #[unsafe(method(handleAxAction:))]
        fn handle_ax_action(&self, _sender: Option<&NSObject>) {
            if !self.isEnabled() {
                return;
            }
            if let Some(cb) = self.ivars().on_end.borrow().as_ref() {
                cb(self.doubleValue());
            }
        }

        #[unsafe(method_id(accessibilityValueDescription))]
        fn accessibility_value_description(&self) -> Option<Retained<NSString>> {
            let pct = self.doubleValue().round() as i64;
            Some(NSString::from_str(&format!("{pct}%")))
        }

        #[unsafe(method(accessibilityPerformIncrement))]
        fn accessibility_perform_increment(&self) -> bool {
            self.step_by_dir(1.0)
        }

        #[unsafe(method(accessibilityPerformDecrement))]
        fn accessibility_perform_decrement(&self) -> bool {
            self.step_by_dir(-1.0)
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let bounds = self.bounds();
            let track_h = 2.0;
            let track_y = (bounds.size.height - track_h) * 0.5;
            let track_rect = NSRect::new(
                NSPoint::new(VOL_TRACK_PAD, track_y),
                NSSize::new(VOL_TRACK_W, track_h),
            );
            hairline().setFill();
            NSBezierPath::fillRect(track_rect);

            let frac = (self.doubleValue() / 100.0).clamp(0.0, 1.0);
            if frac > 0.0 {
                ink().setFill();
                NSBezierPath::fillRect(NSRect::new(
                    NSPoint::new(VOL_TRACK_PAD, track_y),
                    NSSize::new(VOL_TRACK_W * frac, track_h),
                ));
            }

            if self.ivars().focused.get() && keyboard_focus_active() {
                ink().setStroke();
                let inset = inset_rect(bounds, 1.0, 1.0);
                let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inset, 3.0, 3.0);
                path.setLineWidth(2.0);
                path.stroke();
            }
        }
    }
);

impl VolumeSlider {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(VolumeSliderIvars::default());
        let s: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(VOL_SLIDER_W, 20.0))]
        };
        s.setMinValue(0.0);
        s.setMaxValue(100.0);
        s.setDoubleValue(100.0);
        s.setContinuous(true);
        s.setFocusRingType(NSFocusRingType::None);
        s.setAlphaValue(0.0);
        unsafe {
            s.setTarget(Some(&s));
            s.setAction(Some(sel!(handleAxAction:)));
        }
        s
    }

    fn set_expanded(&self, expanded: bool) {
        if self.ivars().expanded.replace(expanded) != expanded {
            self.setAlphaValue(if expanded { 1.0 } else { 0.0 });
        }
    }

    fn step_by_dir(&self, dir: f64) -> bool {
        if !self.isEnabled() {
            return false;
        }
        if let Some(cb) = self.ivars().on_step.borrow().as_ref() {
            cb(dir);
            return true;
        }
        false
    }

    fn update_from_event(&self, event: &NSEvent) {
        let loc = self.convertPoint_fromView(event.locationInWindow(), None);
        let pct = ((loc.x - VOL_TRACK_PAD) / VOL_TRACK_W).clamp(0.0, 1.0) * 100.0;
        self.setDoubleValue(pct);
        NSView::setNeedsDisplay(self, true);
    }
}

#[derive(Default)]
pub struct VolumeAreaViewIvars {
    hovered: Cell<bool>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    mute_btn: RefCell<Option<Weak<ActionButton>>>,
    slider: RefCell<Option<Weak<VolumeSlider>>>,
    on_open_changed: FlagCb,
    on_scroll: FloatCb,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = VolumeAreaViewIvars]
    pub struct VolumeAreaView;

    impl VolumeAreaView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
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
            self.refresh_open();
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            self.update_hover_from_event(event);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.update_hover_from_event(event);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovered.set(false);
            self.apply_open();
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let pt = self.convertPoint_fromView(event.locationInWindow(), None);
            let over_mute = self
                .ivars()
                .mute_btn
                .borrow()
                .as_ref()
                .and_then(|w| w.load())
                .is_some_and(|b| point_in_rect(pt, b.frame()));
            let over_slider = self
                .ivars()
                .slider
                .borrow()
                .as_ref()
                .and_then(|w| w.load())
                .is_some_and(|s| s.ivars().expanded.get() && point_in_rect(pt, s.frame()));
            if !over_mute && !over_slider {
                let _: () = unsafe { msg_send![super(self), scrollWheel: event] };
                return;
            }
            let delta = if event.hasPreciseScrollingDeltas() {
                (event.scrollingDeltaY() * 0.008).clamp(-0.2, 0.2)
            } else {
                (event.deltaY() * 0.04).clamp(-0.2, 0.2)
            };
            if delta.abs() > 0.0001
                && let Some(cb) = self.ivars().on_scroll.borrow().as_ref()
            {
                cb(delta);
            }
        }
    }
);

fn point_in_rect(pt: NSPoint, r: NSRect) -> bool {
    pt.x >= r.origin.x
        && pt.x < r.origin.x + r.size.width
        && pt.y >= r.origin.y
        && pt.y < r.origin.y + r.size.height
}

impl VolumeAreaView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(VolumeAreaViewIvars::default());
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    fn update_hover_from_event(&self, event: &NSEvent) {
        let pt = self.convertPoint_fromView(event.locationInWindow(), None);
        let over_mute = self
            .ivars()
            .mute_btn
            .borrow()
            .as_ref()
            .and_then(|w| w.load())
            .is_some_and(|b| point_in_rect(pt, b.frame()));
        let in_bounds = point_in_rect(pt, self.bounds());
        //open only once the pointer reaches the speaker, stay open across the slider
        let hovered = if self.ivars().hovered.get() {
            in_bounds
        } else {
            over_mute
        };
        self.ivars().hovered.set(hovered);
        self.apply_open();
    }

    fn refresh_open(&self) {
        let in_area = is_pointer_in_view(self);
        let over_mute = self
            .ivars()
            .mute_btn
            .borrow()
            .as_ref()
            .and_then(|w| w.load())
            .is_some_and(|b| is_pointer_in_view(&b));
        let hovered = if self.ivars().hovered.get() {
            in_area
        } else {
            over_mute
        };
        self.ivars().hovered.set(hovered);
        self.apply_open();
    }

    fn apply_open(&self) {
        let slider = self.ivars().slider.borrow().as_ref().and_then(|w| w.load());
        let pinned = slider
            .as_ref()
            .is_some_and(|s| s.ivars().focused.get() || s.ivars().dragging.get());
        let open = self.ivars().hovered.get() || pinned;
        if let Some(s) = slider {
            s.set_expanded(open);
        }
        if let Some(cb) = self.ivars().on_open_changed.borrow().as_ref() {
            cb(open);
        }
    }
}

#[derive(Default)]
pub struct PlayerBarObserverIvars {
    on_toast_timer: RefCell<Option<Box<dyn Fn()>>>,
    on_visibility_changed: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PlayerBarObserverIvars]
    pub struct PlayerBarObserver;

    impl PlayerBarObserver {
        #[unsafe(method(toastTimerFired:))]
        fn toast_timer_fired(&self, _timer: Option<&NSTimer>) {
            if let Some(cb) = self.ivars().on_toast_timer.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(visibilityChanged:))]
        fn visibility_changed(&self, _notification: &NSNotification) {
            if let Some(cb) = self.ivars().on_visibility_changed.borrow().as_ref() {
                cb();
            }
        }
    }
);

pub struct PlayerBar {
    art_cache: ArtCache,
    pub view: Retained<StripView>,
    pub artwork_button: Retained<StripArtworkButton>,
    track_title: Retained<NSTextField>,
    track_subtitle: Retained<NSTextField>,
    pub add_button: Retained<ActionButton>,
    notice_view: Retained<NSView>,
    pub notice_skip_btn: Retained<ActionButton>,
    pub notice_yt_btn: Retained<ActionButton>,
    pub shuffle_btn: Retained<ActionButton>,
    pub prev_btn: Retained<ActionButton>,
    pub play_pause_btn: Retained<ActionButton>,
    pub next_btn: Retained<ActionButton>,
    pub repeat_btn: Retained<ActionButton>,
    clock_label: Retained<NSTextField>,
    pub seek_slider: Retained<SeamSlider>,
    seek_tip: Retained<SurfaceView>,
    seek_tip_label: Retained<NSTextField>,
    pub player_toggle_btn: Retained<ActionButton>,
    vol_area: Retained<VolumeAreaView>,
    pub mute_btn: Retained<ActionButton>,
    pub volume_slider: Retained<VolumeSlider>,
    current_song: Rc<RefCell<Option<Song>>>,
    current_artists: Rc<RefCell<String>>,
    notice_text: Rc<RefCell<Option<String>>>,
    notice_video_id: Rc<RefCell<Option<VideoId>>>,
    toast_text: Rc<RefCell<Option<String>>>,
    toast_timer: RefCell<Option<Retained<NSTimer>>>,
    current_vol: Rc<Cell<f64>>,
    last_nonzero_vol: Rc<Cell<f64>>,
    volume_open: Rc<Cell<bool>>,
    write_enabled: Cell<bool>,
    last_is_playing: Cell<Option<bool>>,
    last_repeat: Cell<Option<RepeatMode>>,
    last_muted: Cell<Option<bool>>,
    last_column_visible: Cell<Option<bool>>,
    room_open_flag: Rc<Cell<bool>>,
    last_increase_contrast: Cell<bool>,
    last_seam_input: Cell<Option<SeamState>>,
    last_track: Cell<Option<TrackSnapshot>>,
    observer: Retained<PlayerBarObserver>,
}

impl PlayerBar {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        art_cache: ArtCache,
        on_add_to_playlist: AddToPlaylistCb,
    ) -> Self {
        let view = StripView::new(mtm);

        let artwork_button = StripArtworkButton::new(mtm);
        artwork_button.setHidden(true);
        {
            let send = send.clone();
            *artwork_button.ivars().on_click.borrow_mut() = Some(Box::new(move || {
                send(Message::ToggleRoom);
            }));
        }

        let track_title = make_label(mtm, "", &font_medium(13.0), &ink());
        track_title.setWantsLayer(true);
        track_title.setAccessibilityIdentifier(Some(ns_string!("bar.title")));
        track_title.setHidden(true);

        let track_subtitle = make_label(mtm, "", &font_regular(12.0), &ink2());
        track_subtitle.setWantsLayer(true);
        track_subtitle.setAccessibilityIdentifier(Some(ns_string!("bar.subtitle")));
        track_subtitle.setHidden(true);

        let add_button = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        add_button.set_symbol("plus", 14.0, "Add to playlist");
        add_button.setAccessibilityIdentifier(Some(ns_string!("bar.add")));
        add_button.setHidden(true);

        let current_song: Rc<RefCell<Option<Song>>> = Rc::new(RefCell::new(None));
        let current_artists: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));
        let notice_text: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let notice_video_id: Rc<RefCell<Option<VideoId>>> = Rc::new(RefCell::new(None));
        let toast_text: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

        {
            let song_ref = current_song.clone();
            let add_weak = Weak::from_retained(&add_button);
            add_button.set_on_click(move || {
                if let (Some(song), Some(btn)) = (song_ref.borrow().clone(), add_weak.load()) {
                    on_add_to_playlist(vec![song], &btn);
                }
            });
        }

        let notice_view = NSView::new(mtm);
        notice_view.setAccessibilityIdentifier(Some(ns_string!("player.notice")));
        notice_view.setHidden(true);

        let notice_skip_btn = ActionButton::new(mtm, ButtonStyle::Text);
        notice_skip_btn.set_label_text("Skip");
        notice_skip_btn.setToolTip(Some(ns_string!("Skip to next song")));
        notice_skip_btn.setAccessibilityIdentifier(Some(ns_string!("player.notice.skip")));
        {
            let send = send.clone();
            notice_skip_btn.set_on_click(move || send(Message::Next));
        }

        let notice_yt_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        notice_yt_btn.set_symbol("arrow.up.right.square", 13.5, "Open on YouTube");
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
        notice_view.addSubview(&notice_skip_btn);
        notice_view.addSubview(&notice_yt_btn);

        let shuffle_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        shuffle_btn.set_symbol("shuffle", 13.5, "Shuffle");
        shuffle_btn.setAccessibilityIdentifier(Some(ns_string!("transport.shuffle")));
        unsafe { shuffle_btn.setAccessibilityValue(Some(ns_string!("off"))) };
        {
            let send = send.clone();
            shuffle_btn.set_on_click(move || send(Message::ToggleShuffle));
        }

        let prev_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        prev_btn.set_symbol("backward.end.fill", 13.5, "Previous");
        prev_btn.setAccessibilityIdentifier(Some(ns_string!("transport.previous")));
        {
            let send = send.clone();
            prev_btn.set_on_click(move || send(Message::Previous));
        }

        let play_pause_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        play_pause_btn.set_play_pause_morph(false, "Play");
        play_pause_btn.setAccessibilityIdentifier(Some(ns_string!("transport.playPause")));
        {
            let send = send.clone();
            play_pause_btn.set_on_click(move || send(Message::PlayPause));
        }

        let next_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        next_btn.set_symbol("forward.end.fill", 13.5, "Next");
        next_btn.setAccessibilityIdentifier(Some(ns_string!("transport.next")));
        {
            let send = send.clone();
            next_btn.set_on_click(move || send(Message::Next));
        }

        let repeat_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        repeat_btn.set_symbol("repeat", 13.5, "Repeat");
        repeat_btn.setAccessibilityIdentifier(Some(ns_string!("transport.repeat")));
        unsafe { repeat_btn.setAccessibilityValue(Some(ns_string!("Off"))) };
        {
            let send = send.clone();
            repeat_btn.set_on_click(move || send(Message::CycleRepeat));
        }

        let clock_label = make_label(mtm, "", &font_mono_digits(12.0), &ink2());
        clock_label.setAlignment(NSTextAlignment::Right);
        clock_label.setAccessibilityIdentifier(Some(ns_string!("transport.elapsed")));
        clock_label.setHidden(true);

        let seek_slider = SeamSlider::new(mtm);
        seek_slider.setAccessibilityIdentifier(Some(ns_string!("transport.seek")));
        seek_slider.setAccessibilityLabel(Some(ns_string!("Playback position")));
        *view.ivars().seam.borrow_mut() = Some(Weak::from_retained(&seek_slider));

        let seek_tip = SurfaceView::new(mtm);
        seek_tip.set_background(Some(ink()));
        seek_tip.set_corner_radius(4.0);
        seek_tip.setAccessibilityElement(false);
        seek_tip.setHidden(true);

        let seek_tip_label = make_label(mtm, "0:00", &font_mono_digits(11.0), &canvas());
        seek_tip_label.setAlignment(NSTextAlignment::Center);
        seek_tip_label.setAccessibilityElement(false);
        seek_tip.addSubview(&seek_tip_label);

        {
            let tip_w = Weak::from_retained(&seek_tip);
            let lbl_w = Weak::from_retained(&seek_tip_label);
            let view_w = Weak::from_retained(&view);
            *seek_slider.ivars().on_tip_update.borrow_mut() =
                Some(Box::new(move |show, frac, dur| {
                    let (Some(tip), Some(lbl), Some(v)) =
                        (tip_w.load(), lbl_w.load(), view_w.load())
                    else {
                        return;
                    };
                    if !show || dur <= 0.0 {
                        tip.setHidden(true);
                        return;
                    }
                    let txt = format_time_f64(frac * dur);
                    lbl.setStringValue(&NSString::from_str(&txt));
                    let w = v.bounds().size.width;
                    let tw = (lbl.sizeThatFits(NSSize::new(120.0, 20.0)).width.ceil() + 14.0)
                        .max(40.0);
                    let th = 20.0;
                    let min_cx = tw * 0.5 + 8.0;
                    let max_cx = (w - tw * 0.5 - 8.0).max(min_cx);
                    let cx = (frac * w).clamp(min_cx, max_cx);
                    tip.setFrame(NSRect::new(
                        NSPoint::new((cx - tw * 0.5).round(), -28.0),
                        NSSize::new(tw, th),
                    ));
                    lbl.setFrame(NSRect::new(
                        NSPoint::new(4.0, 2.5),
                        NSSize::new(tw - 8.0, 15.0),
                    ));
                    tip.setHidden(false);
                }));
        }
        {
            let send = send.clone();
            *seek_slider.ivars().on_begin.borrow_mut() = Some(Box::new(move || {
                send(Message::BeginSeek);
            }));
        }
        {
            let send = send.clone();
            let weak_s = Weak::from_retained(&seek_slider);
            *seek_slider.ivars().on_change.borrow_mut() = Some(Box::new(move |pct| {
                let dur = weak_s
                    .load()
                    .map(|s| s.ivars().duration_secs.get())
                    .unwrap_or(0.0);
                if dur > 0.0 {
                    send(Message::SeekTo((pct / 100.0) * dur));
                }
            }));
        }
        {
            let send = send.clone();
            let weak_s = Weak::from_retained(&seek_slider);
            *seek_slider.ivars().on_end.borrow_mut() = Some(Box::new(move |pct| {
                let dur = weak_s
                    .load()
                    .map(|s| s.ivars().duration_secs.get())
                    .unwrap_or(0.0);
                let target = if dur > 0.0 { (pct / 100.0) * dur } else { 0.0 };
                send(Message::EndSeek(target));
            }));
        }
        {
            let send = send.clone();
            *seek_slider.ivars().on_step.borrow_mut() = Some(Box::new(move |dir| {
                send(Message::SeekBy(dir * SEEK_STEP_SECS));
            }));
        }

        let player_toggle_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        player_toggle_btn.set_symbol("text.alignleft", 14.0, "Queue");
        player_toggle_btn.setAccessibilityIdentifier(Some(ns_string!("bar.playerToggle")));
        {
            let send = send.clone();
            player_toggle_btn.set_on_click(move || send(Message::ToggleQueue));
        }

        let current_vol = Rc::new(Cell::new(1.0));
        let last_nonzero_vol = Rc::new(Cell::new(1.0));
        let volume_open = Rc::new(Cell::new(false));

        let vol_area = VolumeAreaView::new(mtm);
        let mute_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        mute_btn.set_symbol("speaker.wave.2", 14.0, "Mute");
        {
            let cur_vol = current_vol.clone();
            let last_nz = last_nonzero_vol.clone();
            let send = send.clone();
            mute_btn.set_on_click(move || {
                if cur_vol.get() <= 0.001 {
                    let restore = last_nz.get();
                    let target = if restore > 0.01 { restore } else { 0.5 };
                    send(Message::SetVolume(target));
                } else {
                    send(Message::SetVolume(0.0));
                }
            });
        }

        let volume_slider = VolumeSlider::new(mtm);
        volume_slider.setAccessibilityIdentifier(Some(ns_string!("transport.volume")));
        volume_slider.setAccessibilityLabel(Some(ns_string!("Volume")));
        {
            let send = send.clone();
            *volume_slider.ivars().on_change.borrow_mut() = Some(Box::new(move |pct| {
                send(Message::SetVolume(pct / 100.0));
            }));
        }
        {
            let send = send.clone();
            *volume_slider.ivars().on_end.borrow_mut() = Some(Box::new(move |pct| {
                send(Message::SetVolume(pct / 100.0));
            }));
        }
        {
            let send = send.clone();
            *volume_slider.ivars().on_step.borrow_mut() = Some(Box::new(move |dir| {
                send(Message::AdjustVolume(dir * VOL_STEP));
            }));
        }
        {
            let va_w = Weak::from_retained(&vol_area);
            *volume_slider.ivars().on_state_changed.borrow_mut() = Some(Box::new(move || {
                if let Some(va) = va_w.load() {
                    va.refresh_open();
                }
            }));
        }
        {
            let send = send;
            *vol_area.ivars().on_scroll.borrow_mut() = Some(Box::new(move |delta| {
                send(Message::AdjustVolume(delta));
            }));
        }
        *vol_area.ivars().mute_btn.borrow_mut() = Some(Weak::from_retained(&mute_btn));
        *vol_area.ivars().slider.borrow_mut() = Some(Weak::from_retained(&volume_slider));
        vol_area.addSubview(&volume_slider);
        vol_area.addSubview(&mute_btn);

        let observer: Retained<PlayerBarObserver> = unsafe {
            msg_send![
                super(PlayerBarObserver::alloc(mtm).set_ivars(PlayerBarObserverIvars::default())),
                init
            ]
        };
        *seek_slider.ivars().observer.borrow_mut() = Some(Weak::from_retained(&observer));

        {
            let view_w = Weak::from_retained(&view);
            let clock_w = Weak::from_retained(&clock_label);
            let vol_open_ref = volume_open.clone();
            *vol_area.ivars().on_open_changed.borrow_mut() = Some(Box::new(move |open| {
                if vol_open_ref.replace(open) != open
                    && let (Some(v), Some(clk)) = (view_w.load(), clock_w.load())
                {
                    layout_clock(v.bounds().size.width, open, &clk);
                }
            }));
        }

        {
            let seam_w = Weak::from_retained(&seek_slider);
            let tip_w = Weak::from_retained(&seek_tip);
            let tip_lbl_w = Weak::from_retained(&seek_tip_label);
            *view.ivars().on_appearance_changed.borrow_mut() = Some(Box::new(move || {
                if let Some(s) = seam_w.load() {
                    s.refresh_colors();
                }
                if let (Some(tip), Some(lbl)) = (tip_w.load(), tip_lbl_w.load()) {
                    tip.set_background(Some(ink()));
                    lbl.setTextColor(Some(&canvas()));
                }
            }));
        }

        let bar = Self {
            art_cache,
            view,
            artwork_button,
            track_title,
            track_subtitle,
            add_button,
            notice_view,
            notice_skip_btn,
            notice_yt_btn,
            shuffle_btn,
            prev_btn,
            play_pause_btn,
            next_btn,
            repeat_btn,
            clock_label,
            seek_slider,
            seek_tip,
            seek_tip_label,
            player_toggle_btn,
            vol_area,
            mute_btn,
            volume_slider,
            current_song,
            current_artists,
            notice_text,
            notice_video_id,
            toast_text,
            toast_timer: RefCell::new(None),
            current_vol,
            last_nonzero_vol,
            volume_open,
            write_enabled: Cell::new(true),
            last_is_playing: Cell::new(None),
            last_repeat: Cell::new(None),
            last_muted: Cell::new(None),
            last_column_visible: Cell::new(None),
            room_open_flag: Rc::new(Cell::new(false)),
            last_increase_contrast: Cell::new(increase_contrast()),
            last_seam_input: Cell::new(None),
            last_track: Cell::new(None),
            observer,
        };

        {
            let seam_w = Weak::from_retained(&bar.seek_slider);
            let sync_vis = Rc::new(move || {
                if let Some(s) = seam_w.load()
                    && let Some(mut st) = s.ivars().last_seam_state.get()
                {
                    st.width = s.bounds().size.width;
                    s.apply_seam_state(st);
                }
            });
            let sv1 = sync_vis.clone();
            *bar.seek_slider.ivars().on_visibility_changed.borrow_mut() =
                Some(Box::new(move || sv1()));
            *bar.observer.ivars().on_visibility_changed.borrow_mut() =
                Some(Box::new(move || sync_vis()));
        }

        {
            let toast_ref = bar.toast_text.clone();
            let song_ref = bar.current_song.clone();
            let artists_ref = bar.current_artists.clone();
            let notice_ref = bar.notice_text.clone();
            let sub_w = Weak::from_retained(&bar.track_subtitle);
            let add_w = Weak::from_retained(&bar.add_button);
            let notice_w = Weak::from_retained(&bar.notice_view);
            let view_w = Weak::from_retained(&bar.view);
            let title_w = Weak::from_retained(&bar.track_title);
            let art_w = Weak::from_retained(&bar.artwork_button);
            let room_flag = bar.room_open_flag.clone();
            let skip_w = Weak::from_retained(&bar.notice_skip_btn);
            let yt_w = Weak::from_retained(&bar.notice_yt_btn);
            let play_w = Weak::from_retained(&bar.play_pause_btn);
            let shuf_w = Weak::from_retained(&bar.shuffle_btn);
            let prev_w = Weak::from_retained(&bar.prev_btn);
            let next_w = Weak::from_retained(&bar.next_btn);
            let rep_w = Weak::from_retained(&bar.repeat_btn);
            let clk_w = Weak::from_retained(&bar.clock_label);
            let q_w = Weak::from_retained(&bar.player_toggle_btn);
            let va_w = Weak::from_retained(&bar.vol_area);
            let mute_w = Weak::from_retained(&bar.mute_btn);
            let vsl_w = Weak::from_retained(&bar.volume_slider);
            let seam_w = Weak::from_retained(&bar.seek_slider);
            let vol_open_ref = bar.volume_open.clone();

            *bar.observer.ivars().on_toast_timer.borrow_mut() = Some(Box::new(move || {
                *toast_ref.borrow_mut() = None;
                let (
                    Some(view),
                    Some(art),
                    Some(title),
                    Some(sub),
                    Some(add),
                    Some(notice_v),
                    Some(skip_b),
                    Some(yt_b),
                    Some(shuf),
                    Some(prev),
                    Some(play),
                    Some(next),
                    Some(rep),
                    Some(clk),
                    Some(q),
                    Some(va),
                    Some(mute),
                    Some(vsl),
                    Some(seam),
                ) = (
                    view_w.load(),
                    art_w.load(),
                    title_w.load(),
                    sub_w.load(),
                    add_w.load(),
                    notice_w.load(),
                    skip_w.load(),
                    yt_w.load(),
                    shuf_w.load(),
                    prev_w.load(),
                    play_w.load(),
                    next_w.load(),
                    rep_w.load(),
                    clk_w.load(),
                    q_w.load(),
                    va_w.load(),
                    mute_w.load(),
                    vsl_w.load(),
                    seam_w.load(),
                )
                else {
                    return;
                };
                let has_song = song_ref.borrow().is_some();
                let show_left = has_song && !room_flag.get();
                let notice = notice_ref.borrow().clone();
                let artists = artists_ref.borrow().clone();
                add.set_symbol("plus", 14.0, "Add to playlist");
                apply_left_line(
                    show_left,
                    None,
                    notice.as_deref(),
                    &artists,
                    &sub,
                    &add,
                    &notice_v,
                );
                layout_strip(
                    view.bounds().size.width,
                    show_left,
                    !add.isHidden(),
                    !notice_v.isHidden(),
                    vol_open_ref.get(),
                    &track_refs(&art, &title, &sub, &add, &notice_v, &skip_b, &yt_b),
                    &center_refs(&shuf, &prev, &play, &next, &rep),
                    &clk,
                    &q,
                    &va,
                    &mute,
                    &vsl,
                    &seam,
                );
            }));
        }

        bar.view.addSubview(&bar.artwork_button);
        bar.view.addSubview(&bar.track_title);
        bar.view.addSubview(&bar.track_subtitle);
        bar.view.addSubview(&bar.add_button);
        bar.view.addSubview(&bar.notice_view);

        bar.view.addSubview(&bar.shuffle_btn);
        bar.view.addSubview(&bar.prev_btn);
        bar.view.addSubview(&bar.play_pause_btn);
        bar.view.addSubview(&bar.next_btn);
        bar.view.addSubview(&bar.repeat_btn);

        bar.view.addSubview(&bar.clock_label);
        bar.view.addSubview(&bar.vol_area);
        bar.view.addSubview(&bar.player_toggle_btn);
        bar.view.addSubview(&bar.seek_slider);
        bar.view.addSubview(&bar.seek_tip);

        bar
    }

    pub fn show_toast(&self, text: &str) {
        let clean = straight_quotes(text);
        *self.toast_text.borrow_mut() = Some(clean.clone());
        let has_song = self.current_song.borrow().is_some();
        let notice = self.notice_text.borrow().clone();
        if has_song && notice.is_none() {
            if clean.starts_with("Added to ") && clean != "Added to queue" {
                self.add_button.set_symbol("checkmark", 14.0, "Added");
            } else {
                self.add_button.set_symbol("plus", 14.0, "Add to playlist");
            }
        }
        apply_left_line(
            has_song,
            Some(&clean),
            notice.as_deref(),
            &self.current_artists.borrow(),
            &self.track_subtitle,
            &self.add_button,
            &self.notice_view,
        );
        self.layout(self.view.bounds().size.width);

        if let Some(old) = self.toast_timer.borrow_mut().take() {
            old.invalidate();
        }
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                TOAST_SECS,
                &self.observer,
                sel!(toastTimerFired:),
                None,
                false,
            )
        };
        *self.toast_timer.borrow_mut() = Some(timer);
    }

    pub fn layout(&self, width: f64) {
        let view_rect = NSRect::new(self.view.frame().origin, NSSize::new(width, STRIP_H));
        if self.view.frame() != view_rect {
            self.view.setFrame(view_rect);
        }
        let show_left = self.current_song.borrow().is_some() && !self.room_open_flag.get();
        layout_strip(
            width,
            show_left,
            !self.add_button.isHidden(),
            !self.notice_view.isHidden(),
            self.volume_open.get(),
            &track_refs(
                &self.artwork_button,
                &self.track_title,
                &self.track_subtitle,
                &self.add_button,
                &self.notice_view,
                &self.notice_skip_btn,
                &self.notice_yt_btn,
            ),
            &center_refs(
                &self.shuffle_btn,
                &self.prev_btn,
                &self.play_pause_btn,
                &self.next_btn,
                &self.repeat_btn,
            ),
            &self.clock_label,
            &self.player_toggle_btn,
            &self.vol_area,
            &self.mute_btn,
            &self.volume_slider,
            &self.seek_slider,
        );
        if let Some(mut st) = self.last_seam_input.get() {
            st.width = width;
            self.last_seam_input.set(Some(st));
            self.seek_slider.apply_seam_state(st);
        }
    }

    //lightweight progress path that avoids redrawing labels unless the displayed second changed
    pub fn sync_seam(&self, app: &App) {
        let now = app.now_playing();
        let has_current = now.is_some();
        let dur = app
            .player
            .duration_secs
            .or_else(|| now.and_then(|e| e.song.duration_secs.map(|d| d as f64)))
            .unwrap_or(0.0);
        let pos = app.player.position_secs.max(0.0);
        let unplayable = matches!(app.player.notice, Some(PlayerNotice::Unplayable { .. }));
        let playing = has_current && app.player.status == PlaybackStatus::Playing && !unplayable;
        let buffering = has_current && app.player.status == PlaybackStatus::Buffering && !unplayable;
        let state = SeamState {
            entry_id: now.map(|e| e.id),
            playing,
            buffering,
            position_secs: pos,
            duration_secs: dur,
            width: self.view.bounds().size.width,
            window_visible: view_window_visible(&self.seek_slider),
            reduce_motion: reduce_motion(),
            dragging: self.seek_slider.ivars().dragging.get(),
        };
        self.last_seam_input.set(Some(state));
        self.seek_slider.apply_seam_state(state);
    }

    // the part of the strip that changes while a song plays; progress updates run only this
    pub fn sync_time(&self, app: &App) {
        let now = app.now_playing();
        let has_current = now.is_some();
        let dur = app
            .player
            .duration_secs
            .or_else(|| now.and_then(|e| e.song.duration_secs.map(|d| d as f64)))
            .unwrap_or(0.0);
        let pos = app.player.position_secs.max(0.0);
        let pct = if dur > 0.0 {
            (pos / dur * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };

        let clk = clock_text(has_current, pos, dur);
        self.clock_label.setHidden(!has_current);
        if has_current {
            self.clock_label.setStringValue(&NSString::from_str(&clk));
            self.clock_label.setTextColor(Some(&ink2()));
        }

        let seek_enabled = has_current
            && app.player.loaded
            && dur > 0.0
            && app.player.notice.is_none();
        self.seek_slider.setEnabled(seek_enabled);
        self.seek_slider.ivars().duration_secs.set(dur);
        if !self.seek_slider.ivars().dragging.get() {
            self.seek_slider.setDoubleValue(pct);
        }
        let val_desc = if has_current && dur > 0.0 {
            format!("{} of {}", format_time_f64(pos), format_time_f64(dur))
        } else if has_current {
            format_time_f64(pos)
        } else {
            String::new()
        };
        *self.seek_slider.ivars().value_desc.borrow_mut() = val_desc;
        layout_clock(self.view.bounds().size.width, self.volume_open.get(), &self.clock_label);
        self.sync_seam(app);
    }

    pub fn render(&self, app: &App) {
        self.write_enabled.set(app.write_enabled);
        let contrast_changed =
            increase_contrast() != self.last_increase_contrast.replace(increase_contrast());
        if contrast_changed {
            self.seek_slider.refresh_colors();
            self.seek_tip.set_background(Some(ink()));
            self.seek_tip_label.setTextColor(Some(&canvas()));
        }

        let now = app.now_playing();
        let has_current = now.is_some();
        let room_open = app.player.room_open;
        self.room_open_flag.set(room_open);
        self.view.ivars().room_open.set(room_open);

        let (notice_msg, notice_vid) = match &app.player.notice {
            Some(PlayerNotice::Unplayable { video_id, message }) => {
                (Some(message.clone()), Some(video_id.clone()))
            }
            None => (None, None),
        };
        *self.notice_text.borrow_mut() = notice_msg.clone();
        *self.notice_video_id.borrow_mut() = notice_vid;

        let toast = self.toast_text.borrow().clone();
        let old_img = self.artwork_button.art().image();
        let cur_track = track_snapshot(app);
        let prev_track = self.last_track.replace(cur_track);
        let transition = if !room_open {
            decide_track_transition(prev_track, cur_track)
        } else {
            TrackTransition::None
        };

        if let Some(entry) = now {
            *self.current_song.borrow_mut() = Some(entry.song.clone());
            self.art_cache.bind_art(
                self.artwork_button.art(),
                entry.song.thumbnail_url.as_deref(),
                ArtFallbackKind::Song,
            );
            let artists = if entry.song.artists.is_empty() {
                "Unknown artist".to_string()
            } else {
                entry.song.artist_names()
            };
            *self.current_artists.borrow_mut() = artists.clone();
            self.track_title
                .setStringValue(&NSString::from_str(&entry.song.title));
            self.track_title.setTextColor(Some(&ink()));
            self.notice_skip_btn.setEnabled(app.can_next());
            if toast.is_none() {
                self.add_button.set_symbol("plus", 14.0, "Add to playlist");
            }
            self.add_button.setEnabled(app.can_write_playlists());

            if room_open {
                self.artwork_button.setHidden(true);
                self.track_title.setHidden(true);
                self.track_subtitle.setHidden(true);
                self.add_button.setHidden(true);
                self.notice_view.setHidden(true);
            } else {
                self.artwork_button.setHidden(false);
                self.track_title.setHidden(false);
                self.add_button
                    .setHidden(!app.write_enabled || notice_msg.is_some());
                apply_left_line(
                    true,
                    toast.as_deref(),
                    notice_msg.as_deref(),
                    &artists,
                    &self.track_subtitle,
                    &self.add_button,
                    &self.notice_view,
                );
            }
        } else {
            *self.current_song.borrow_mut() = None;
            self.current_artists.borrow_mut().clear();
            self.artwork_button.setHidden(true);
            self.track_title.setHidden(true);
            self.add_button.setHidden(true);
            self.notice_view.setHidden(true);
            apply_left_line(
                false,
                toast.as_deref(),
                None,
                "",
                &self.track_subtitle,
                &self.add_button,
                &self.notice_view,
            );
        }

        //transport controls
        self.shuffle_btn.setEnabled(has_current);
        let shuffle_on = app.queue.shuffle();
        self.shuffle_btn
            .set_active_accent(has_current && shuffle_on, has_current && shuffle_on);
        unsafe {
            self.shuffle_btn.setAccessibilityValue(Some(if shuffle_on {
                ns_string!("on")
            } else {
                ns_string!("off")
            }));
        }

        self.prev_btn.setEnabled(has_current && app.can_previous());
        self.next_btn.setEnabled(has_current && app.can_next());
        self.play_pause_btn.setEnabled(has_current);
        self.play_pause_btn.set_active_accent(has_current, false);

        let is_playing = matches!(
            app.player.status,
            PlaybackStatus::Playing | PlaybackStatus::Buffering
        );
        if self.last_is_playing.get() != Some(is_playing) {
            self.last_is_playing.set(Some(is_playing));
            self.play_pause_btn
                .set_play_pause_morph(is_playing, if is_playing { "Pause" } else { "Play" });
        }

        self.repeat_btn.setEnabled(has_current);
        let repeat = app.queue.repeat();
        if self.last_repeat.get() != Some(repeat) {
            self.last_repeat.set(Some(repeat));
            let (rep_sym, rep_val) = match repeat {
                RepeatMode::Off => ("repeat", "Off"),
                RepeatMode::All => ("repeat", "All"),
                RepeatMode::One => ("repeat.1", "One"),
            };
            self.repeat_btn.set_symbol(rep_sym, 13.5, "Repeat");
            unsafe {
                self.repeat_btn
                    .setAccessibilityValue(Some(&NSString::from_str(rep_val)));
            }
        }
        let rep_active = repeat != RepeatMode::Off;
        self.repeat_btn
            .set_active_accent(has_current && rep_active, has_current && rep_active);

        self.sync_time(app);

        //right cluster
        if self.last_column_visible.get() != Some(app.player.queue_open) {
            self.last_column_visible.set(Some(app.player.queue_open));
            let label = if app.player.queue_open {
                "Hide queue"
            } else {
                "Queue"
            };
            self.player_toggle_btn
                .set_symbol("text.alignleft", 14.0, label);
        }
        self.player_toggle_btn
            .set_active_accent(app.player.queue_open, false);

        let vol = app.player.volume.clamp(0.0, 1.0);
        self.current_vol.set(vol);
        if vol > 0.01 {
            self.last_nonzero_vol.set(vol);
        }
        self.mute_btn.setEnabled(true);
        self.volume_slider.setEnabled(true);
        let muted = vol <= 0.001;
        if self.last_muted.get() != Some(muted) {
            self.last_muted.set(Some(muted));
            if muted {
                self.mute_btn.set_symbol("speaker.slash", 14.0, "Unmute");
            } else {
                self.mute_btn.set_symbol("speaker.wave.2", 14.0, "Mute");
            }
        }
        if !self.volume_slider.ivars().dragging.get() {
            self.volume_slider.setDoubleValue(vol * 100.0);
            NSView::setNeedsDisplay(&self.volume_slider, true);
        }

        if contrast_changed {
            for btn in [
                &self.add_button,
                &self.notice_skip_btn,
                &self.notice_yt_btn,
                &self.shuffle_btn,
                &self.prev_btn,
                &self.play_pause_btn,
                &self.next_btn,
                &self.repeat_btn,
                &self.player_toggle_btn,
                &self.mute_btn,
            ] {
                NSView::setNeedsDisplay(btn, true);
            }
            NSView::setNeedsDisplay(&self.seek_slider, true);
            NSView::setNeedsDisplay(&self.volume_slider, true);
        }

        self.sync_accent();
        self.layout(self.view.bounds().size.width);

        if transition != TrackTransition::None {
            let scale = self
                .view
                .window()
                .map(|w| w.backingScaleFactor())
                .unwrap_or(2.0);
            self.artwork_button.ivars().slide.transition(
                old_img.as_deref(),
                transition,
                CoverSlideStyle::Strip,
                scale,
            );
            animate_strip_meta(&self.track_title, &self.track_subtitle, transition);
        }
    }

    pub fn sync_accent(&self) {
        self.seek_slider.sync_accent();
        self.shuffle_btn.sync_accent();
        self.repeat_btn.sync_accent();
        self.view.sync_fill();
    }
}

struct TrackRefs<'a> {
    art: &'a StripArtworkButton,
    title: &'a NSTextField,
    subtitle: &'a NSTextField,
    add: &'a ActionButton,
    notice_view: &'a NSView,
    skip_btn: &'a ActionButton,
    yt_btn: &'a ActionButton,
}

fn track_refs<'a>(
    art: &'a StripArtworkButton,
    title: &'a NSTextField,
    subtitle: &'a NSTextField,
    add: &'a ActionButton,
    notice_view: &'a NSView,
    skip_btn: &'a ActionButton,
    yt_btn: &'a ActionButton,
) -> TrackRefs<'a> {
    TrackRefs { art, title, subtitle, add, notice_view, skip_btn, yt_btn }
}

struct CenterRefs<'a> {
    shuffle: &'a ActionButton,
    prev: &'a ActionButton,
    play: &'a ActionButton,
    next: &'a ActionButton,
    repeat: &'a ActionButton,
}

fn center_refs<'a>(
    shuffle: &'a ActionButton,
    prev: &'a ActionButton,
    play: &'a ActionButton,
    next: &'a ActionButton,
    repeat: &'a ActionButton,
) -> CenterRefs<'a> {
    CenterRefs { shuffle, prev, play, next, repeat }
}

fn apply_left_line(
    has_song: bool,
    toast: Option<&str>,
    notice_msg: Option<&str>,
    artists: &str,
    subtitle: &NSTextField,
    add_button: &ActionButton,
    notice_view: &NSView,
) {
    if let Some(msg) = toast {
        subtitle.setAccessibilityIdentifier(Some(ns_string!("toast")));
        subtitle.setStringValue(&NSString::from_str(msg));
        subtitle.setTextColor(Some(&ink()));
        subtitle.setToolTip(None);
        subtitle.setHidden(false);
        notice_view.setHidden(!(has_song && notice_msg.is_some()));
        if notice_msg.is_some() {
            add_button.setHidden(true);
        }
        return;
    }

    if let (true, Some(raw_msg)) = (has_song, notice_msg) {
        let shown = notice_title_text(raw_msg);
        subtitle.setAccessibilityIdentifier(Some(ns_string!("player.notice.title")));
        subtitle.setStringValue(&NSString::from_str(shown));
        subtitle.setTextColor(Some(&ink()));
        subtitle.setToolTip(Some(&NSString::from_str(&straight_quotes(raw_msg))));
        subtitle.setHidden(false);
        add_button.setHidden(true);
        notice_view.setHidden(false);
        return;
    }

    notice_view.setHidden(true);
    subtitle.setAccessibilityIdentifier(Some(ns_string!("bar.subtitle")));
    subtitle.setToolTip(None);
    if has_song {
        subtitle.setStringValue(&NSString::from_str(artists));
        subtitle.setTextColor(Some(&ink2()));
        subtitle.setHidden(false);
    } else {
        subtitle.setHidden(true);
    }
}

fn animate_strip_meta(title: &NSTextField, subtitle: &NSTextField, transition: TrackTransition) {
    let still = reduce_motion();
    let shift = match (still, transition) {
        (false, TrackTransition::Slide(dir)) => Some(dir.offset_sign() * STRIP_META_SHIFT_PT),
        _ => None,
    };
    for view in [title, subtitle] {
        let Some(layer) = view.layer() else {
            continue;
        };
        without_implicit_actions(|| {
            layer.removeAnimationForKey(ns_string!("slide.opacity"));
            layer.removeAnimationForKey(ns_string!("slide.x"));
            layer.setOpacity(1.0);
            if let Some(dx) = shift {
                add_basic_opacity(
                    &layer,
                    ns_string!("slide.opacity"),
                    0.0,
                    1.0,
                    CONTENT_DURATION,
                    0.0,
                    &content_timing(),
                );
                add_basic_f64(
                    &layer,
                    ns_string!("transform.translation.x"),
                    ns_string!("slide.x"),
                    dx,
                    0.0,
                    CONTENT_DURATION,
                    0.0,
                    &content_timing(),
                );
            } else {
                add_basic_opacity(
                    &layer,
                    ns_string!("slide.opacity"),
                    0.0,
                    1.0,
                    REDUCE_MOTION_FADE_DURATION,
                    0.0,
                    &ease_out_timing(),
                );
            }
        });
    }
}

fn layout_clock(width: f64, volume_open: bool, clock_label: &NSTextField) {
    let queue_x = width - 16.0 - 28.0;
    let mute_x = queue_x - 6.0 - 28.0;
    let anchor_right = if volume_open {
        mute_x - VOL_SLIDER_W - 14.0
    } else {
        mute_x - 14.0
    };
    let max_w = 104.0;
    let need = clock_label
        .sizeThatFits(NSSize::new(max_w, 16.0))
        .width
        .ceil()
        .clamp(0.0, max_w);
    clock_label.setFrame(NSRect::new(
        NSPoint::new((anchor_right - need).max(0.0), 24.0),
        NSSize::new(need, 16.0),
    ));
}

#[allow(clippy::too_many_arguments)]
fn layout_strip(
    width: f64,
    has_song: bool,
    show_add: bool,
    show_notice: bool,
    volume_open: bool,
    left: &TrackRefs<'_>,
    center: &CenterRefs<'_>,
    clock_label: &NSTextField,
    queue_btn: &ActionButton,
    vol_area: &VolumeAreaView,
    mute_btn: &ActionButton,
    volume_slider: &VolumeSlider,
    seam: &SeamSlider,
) {
    //seam spans the full width centered on y=0
    seam.setFrame(NSRect::new(
        NSPoint::new(0.0, -SEAM_H * 0.5),
        NSSize::new(width, SEAM_H),
    ));
    seam.sync_layer_width(width);

    //center transport stays dead-center in the window
    let btn_sz = 28.0;
    let play_sz = 36.0;
    let gap = 8.0;
    let cluster_w = btn_sz * 4.0 + play_sz + gap * 4.0;
    let center_x = ((width - cluster_w) * 0.5).round();
    let btn_y = (STRIP_H - btn_sz) * 0.5;
    let play_y = (STRIP_H - play_sz) * 0.5;

    let mut cx = center_x;
    center.shuffle.setFrame(NSRect::new(
        NSPoint::new(cx, btn_y),
        NSSize::new(btn_sz, btn_sz),
    ));
    cx += btn_sz + gap;
    center.prev.setFrame(NSRect::new(
        NSPoint::new(cx, btn_y),
        NSSize::new(btn_sz, btn_sz),
    ));
    cx += btn_sz + gap;
    center.play.setFrame(NSRect::new(
        NSPoint::new(cx, play_y),
        NSSize::new(play_sz, play_sz),
    ));
    cx += play_sz + gap;
    center.next.setFrame(NSRect::new(
        NSPoint::new(cx, btn_y),
        NSSize::new(btn_sz, btn_sz),
    ));
    cx += btn_sz + gap;
    center.repeat.setFrame(NSRect::new(
        NSPoint::new(cx, btn_y),
        NSSize::new(btn_sz, btn_sz),
    ));

    //left zone (keep the artwork slot frame stable even when hidden so a flight can read it)
    left.art
        .setFrame(NSRect::new(NSPoint::new(16.0, 12.0), NSSize::new(40.0, 40.0)));
    let left_limit = (center_x - 16.0).max(80.0);
    if has_song {
        let copy_x = 16.0 + 40.0 + 12.0;
        let skip_w = left.skip_btn.fitting_width().max(38.0);
        let notice_w = skip_w + 2.0 + 28.0;
        let trailing_w = if show_notice {
            12.0 + notice_w
        } else if show_add {
            12.0 + 28.0
        } else {
            0.0
        };
        let max_copy_w = (left_limit - copy_x - trailing_w).max(40.0);
        let title_need = left
            .title
            .sizeThatFits(NSSize::new(max_copy_w, 18.0))
            .width
            .ceil();
        let sub_need = left
            .subtitle
            .sizeThatFits(NSSize::new(max_copy_w, 16.0))
            .width
            .ceil();
        let copy_w = title_need.max(sub_need).clamp(40.0, max_copy_w);
        left.title.setFrame(NSRect::new(
            NSPoint::new(copy_x, 14.0),
            NSSize::new(copy_w, 18.0),
        ));
        left.subtitle.setFrame(NSRect::new(
            NSPoint::new(copy_x, 33.0),
            NSSize::new(copy_w, 16.0),
        ));
        left.add.setFrame(NSRect::new(
            NSPoint::new(copy_x + copy_w + 12.0, 18.0),
            NSSize::new(28.0, 28.0),
        ));
        left.notice_view.setFrame(NSRect::new(
            NSPoint::new(copy_x + copy_w + 12.0, 18.0),
            NSSize::new(notice_w, 28.0),
        ));
        left.skip_btn.setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(skip_w, 28.0),
        ));
        left.yt_btn.setFrame(NSRect::new(
            NSPoint::new(skip_w + 2.0, 0.0),
            NSSize::new(28.0, 28.0),
        ));
    } else if !left.subtitle.isHidden() {
        let max_copy_w = (left_limit - 16.0).max(40.0);
        let need = left
            .subtitle
            .sizeThatFits(NSSize::new(max_copy_w, 16.0))
            .width
            .ceil()
            .clamp(40.0, max_copy_w);
        left.subtitle.setFrame(NSRect::new(
            NSPoint::new(16.0, 24.0),
            NSSize::new(need, 16.0),
        ));
    }

    //right zone
    let queue_x = width - 16.0 - 28.0;
    queue_btn.setFrame(NSRect::new(
        NSPoint::new(queue_x, btn_y),
        NSSize::new(28.0, 28.0),
    ));
    let vol_area_w = VOL_SLIDER_W + 28.0;
    let vol_area_x = queue_x - 6.0 - vol_area_w;
    vol_area.setFrame(NSRect::new(
        NSPoint::new(vol_area_x, 0.0),
        NSSize::new(vol_area_w, STRIP_H),
    ));
    volume_slider.setFrame(NSRect::new(
        NSPoint::new(0.0, 22.0),
        NSSize::new(VOL_SLIDER_W, 20.0),
    ));
    mute_btn.setFrame(NSRect::new(
        NSPoint::new(VOL_SLIDER_W, btn_y),
        NSSize::new(28.0, 28.0),
    ));
    layout_clock(width, volume_open, clock_label);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playing_state() -> SeamState {
        SeamState {
            entry_id: Some(EntryId(1)),
            playing: true,
            buffering: false,
            position_secs: 10.0,
            duration_secs: 180.0,
            width: 860.0,
            window_visible: true,
            reduce_motion: false,
            dragging: false,
        }
    }

    #[test]
    fn decide_seam_fill_keeps_running_animation_within_half_second() {
        let prev = playing_state();
        let mut cur = prev;
        cur.position_secs = 10.4;
        assert_eq!(
            decide_seam_fill(Some(prev), cur, Some(10.0), true, false),
            SeamFillAction::Keep
        );
        cur.position_secs = 10.5;
        assert_eq!(
            decide_seam_fill(Some(prev), cur, Some(10.0), true, false),
            SeamFillAction::Keep
        );
        cur.position_secs = 10.51;
        assert_eq!(
            decide_seam_fill(Some(prev), cur, Some(10.0), true, false),
            SeamFillAction::Animate
        );
        assert_eq!(
            decide_seam_fill(Some(prev), prev, None, true, false),
            SeamFillAction::Keep
        );
    }

    #[test]
    fn decide_seam_fill_restarts_on_play_pause_seek_song_resize_and_visibility() {
        let prev = playing_state();
        assert_eq!(
            decide_seam_fill(None, prev, None, false, false),
            SeamFillAction::Animate
        );

        let mut paused = prev;
        paused.playing = false;
        assert_eq!(
            decide_seam_fill(Some(prev), paused, Some(10.0), true, false),
            SeamFillAction::Static
        );
        assert_eq!(
            decide_seam_fill(Some(paused), paused, None, false, false),
            SeamFillAction::Keep
        );
        assert_eq!(
            decide_seam_fill(Some(paused), prev, None, false, false),
            SeamFillAction::Animate
        );

        assert_eq!(
            decide_seam_fill(Some(prev), prev, Some(10.0), true, true),
            SeamFillAction::Animate
        );

        let mut next_song = prev;
        next_song.entry_id = Some(EntryId(2));
        assert_eq!(
            decide_seam_fill(Some(prev), next_song, Some(10.0), true, false),
            SeamFillAction::Animate
        );

        let mut resized = prev;
        resized.width = 1020.0;
        assert_eq!(
            decide_seam_fill(Some(prev), resized, Some(10.0), true, false),
            SeamFillAction::Animate
        );

        let mut hidden = prev;
        hidden.window_visible = false;
        assert_eq!(
            decide_seam_fill(Some(prev), hidden, Some(10.0), true, false),
            SeamFillAction::Static
        );
        assert_eq!(
            decide_seam_fill(Some(hidden), prev, None, false, false),
            SeamFillAction::Animate
        );

        let mut buffering = prev;
        buffering.buffering = true;
        assert_eq!(
            decide_seam_fill(Some(prev), buffering, Some(10.0), true, false),
            SeamFillAction::Static
        );
        assert_eq!(
            decide_seam_fill(Some(buffering), prev, None, false, false),
            SeamFillAction::Animate
        );

        let mut reduced = prev;
        reduced.reduce_motion = true;
        assert_eq!(
            decide_seam_fill(Some(prev), reduced, Some(10.0), true, false),
            SeamFillAction::Static
        );

        let mut empty = prev;
        empty.entry_id = None;
        assert_eq!(
            decide_seam_fill(Some(prev), empty, Some(10.0), true, false),
            SeamFillAction::Static
        );
        assert_eq!(
            decide_seam_fill(Some(empty), empty, None, false, false),
            SeamFillAction::Keep
        );
    }

    #[test]
    fn decide_seam_sweep_stops_when_hidden_or_playing() {
        assert_eq!(
            decide_seam_sweep(true, true, true, false),
            SeamSweepMode::Animate
        );
        assert_eq!(
            decide_seam_sweep(true, true, true, true),
            SeamSweepMode::StillDim
        );
        assert_eq!(
            decide_seam_sweep(true, true, false, false),
            SeamSweepMode::Hidden
        );
        assert_eq!(
            decide_seam_sweep(true, false, true, false),
            SeamSweepMode::Hidden
        );
        assert_eq!(
            decide_seam_sweep(false, true, true, false),
            SeamSweepMode::Hidden
        );
    }

    #[test]
    fn clock_and_notice_text_avoid_em_dashes_and_curly_quotes() {
        assert_eq!(clock_text(false, 12.0, 180.0), "");
        assert_eq!(clock_text(true, 74.0, 243.0), "1:14 / 4:03");
        assert_eq!(clock_text(true, 0.0, 0.0), "0:00");
        assert_eq!(notice_title_text("This song can\u{2019}t be played here."), "Can't play this song");
        assert_eq!(
            notice_title_text("No audio output device is available."),
            "No audio output device"
        );
        assert_eq!(
            straight_quotes("This song can\u{2019}t play \u{2014} retry"),
            "This song can't play - retry"
        );
    }
}
