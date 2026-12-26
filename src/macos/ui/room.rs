use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::NSObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSBezierPath, NSButton, NSColor, NSControl, NSEvent,
    NSFocusRingType, NSLineBreakMode, NSParagraphStyle, NSMutableParagraphStyle, NSResponder,
    NSTextAlignment, NSTextField, NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{
    NSDictionary, NSPoint, NSRect, NSSize, NSString, NSTimer, ns_string,
};

use crate::app::{App, Message};
use crate::model::{CatalogRequest, EntryId, Song};

use super::accent::RoomFill;
use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::flight::{
    CoverSlideHost, CoverSlideStyle, TrackSnapshot, TrackTransition, decide_track_transition,
    track_snapshot,
};
use super::motion::{
    CONTENT_DURATION, REDUCE_MOTION_FADE_DURATION, ROOM_TITLE_RISE_PT, add_basic_f64,
    add_basic_opacity, content_timing, ease_out_timing, reduce_motion, without_implicit_actions,
};
use super::theme::{
    ActionButton, ButtonStyle, FocusRing, font_mono_digits, font_regular, font_semibold,
    format_duration, hairline, increase_contrast, ink, ink2, install_tracking_area,
    is_pointer_in_view, make_label,
};

const CLOSE_SZ: f64 = 28.0;
const CLOSE_RIGHT: f64 = 16.0;
const CLOSE_TOP: f64 = 10.0;
const ADD_SZ: f64 = 28.0;
const NEXT_ROW_H: f64 = 34.0;
const NEXT_HEADER_H: f64 = 16.0;
const NEXT_HEADER_GAP: f64 = 6.0;
const MAX_NEXT_ROWS: usize = 5;
const TOAST_SECS: f64 = 2.2;
// NSTextField draws text 2 pt inset from its frame origin
const TEXT_INSET_X: f64 = 2.0;

fn apply_meta_line_views(
    toast: Option<&str>,
    album: Option<&str>,
    stream: Option<&str>,
    album_btn: &RoomLinkButton,
    quality_label: &NSTextField,
) {
    if let Some(msg) = toast {
        album_btn.setHidden(true);
        quality_label.setAccessibilityIdentifier(Some(ns_string!("toast")));
        quality_label.setStringValue(&NSString::from_str(msg));
        quality_label.setTextColor(Some(&ink()));
        quality_label.setHidden(false);
        return;
    }
    quality_label.setAccessibilityIdentifier(Some(ns_string!("player.quality")));
    quality_label.setTextColor(Some(&ink2()));
    match (album, stream) {
        (Some(a), Some(s)) => {
            album_btn.set_label_text(a);
            album_btn.setHidden(false);
            quality_label.setStringValue(&NSString::from_str(&format!(", {s}")));
            quality_label.setHidden(false);
        }
        (Some(a), None) => {
            album_btn.set_label_text(a);
            album_btn.setHidden(false);
            quality_label.setStringValue(ns_string!(""));
            quality_label.setHidden(true);
        }
        (None, Some(s)) => {
            album_btn.set_label_text("");
            album_btn.setHidden(true);
            quality_label.setStringValue(&NSString::from_str(s));
            quality_label.setHidden(false);
        }
        (None, None) => {
            album_btn.set_label_text("");
            album_btn.setHidden(true);
            quality_label.setStringValue(ns_string!(""));
            quality_label.setHidden(true);
        }
    }
}

// the album link centers its text but a label draws from the top, so the label moves down to share the baseline
fn place_meta_line(album_btn: &RoomLinkButton, quality_label: &NSTextField, line: NSRect) {
    let text_h = quality_label.sizeThatFits(line.size).height.min(line.size.height);
    let label_y = line.origin.y + ((line.size.height - text_h) * 0.5).round();
    let mut label_x = line.origin.x;
    if !album_btn.isHidden() {
        let max_w = if quality_label.isHidden() {
            line.size.width
        } else {
            (line.size.width * 0.6).max(60.0)
        };
        let album_w = album_btn.fitting_width().min(max_w).max(20.0);
        album_btn.setFrame(NSRect::new(line.origin, NSSize::new(album_w, line.size.height)));
        label_x += album_w;
    }
    let right = line.origin.x + line.size.width;
    quality_label.setFrame(NSRect::new(
        NSPoint::new(label_x - TEXT_INSET_X, label_y),
        NSSize::new((right - label_x + TEXT_INSET_X).max(0.0), text_h),
    ));
}

fn fitted_art_px(cov_pt: f64, backing_scale: f64) -> u32 {
    let raw = (cov_pt * backing_scale.max(1.0)).ceil() as u32;
    if raw <= 420 {
        420
    } else if raw <= 640 {
        640
    } else if raw <= 840 {
        840
    } else {
        1088
    }
}

fn room_text_attrs(
    font: &objc2_app_kit::NSFont,
    color: &NSColor,
    align: NSTextAlignment,
) -> Retained<NSDictionary<objc2_foundation::NSAttributedStringKey, objc2::runtime::AnyObject>> {
    let style = NSMutableParagraphStyle::new();
    style.setAlignment(align);
    style.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    let fg_key = unsafe { objc2_app_kit::NSForegroundColorAttributeName };
    let font_key = unsafe { objc2_app_kit::NSFontAttributeName };
    let para_key = unsafe { objc2_app_kit::NSParagraphStyleAttributeName };
    let para: &NSParagraphStyle = &style;
    NSDictionary::from_slices(
        &[font_key, fg_key, para_key],
        &[font.as_ref(), color.as_ref(), para.as_ref()],
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct RoomMetrics {
    pad_x: f64,
    gap: f64,
    cov: f64,
    info_x: f64,
    info_w: f64,
    top_y: f64,
    block_h: f64,
    max_next: usize,
}

fn compute_room_metrics(w: f64, h: f64, meta_h: f64, total_next: usize) -> RoomMetrics {
    let (pad_x, gap, desired_cov, info_min_w): (f64, f64, f64, f64) = if w >= 1100.0 {
        (64.0, 56.0, 420.0, 320.0)
    } else if w >= 760.0 {
        (48.0, 40.0, 320.0, 300.0)
    } else {
        (24.0, 24.0, 220.0, 280.0)
    };
    let top_min = 48.0;
    let bottom_pad = 24.0;
    let avail_w = (w - pad_x * 2.0 - gap - info_min_w).max(160.0);
    let avail_h = (h - top_min - bottom_pad).max(160.0);
    let cov = desired_cov.min(avail_w).min(avail_h).max(160.0);
    let info_x = pad_x + cov + gap;
    let info_w = (w - info_x - pad_x).max(120.0);

    let desired_next = if w < 1000.0 { 3 } else { MAX_NEXT_ROWS };
    let shown_cap = total_next.min(desired_next);
    let next_overhead = NEXT_HEADER_H + NEXT_HEADER_GAP;
    let max_fit_rows = if shown_cap == 0 {
        0
    } else {
        let free_for_next = (avail_h - meta_h - 20.0 - next_overhead).max(0.0);
        ((free_for_next / NEXT_ROW_H).floor() as usize).min(shown_cap)
    };
    let next_block_h = if max_fit_rows > 0 {
        next_overhead + max_fit_rows as f64 * NEXT_ROW_H
    } else {
        next_overhead + 18.0
    };
    let min_info_h = meta_h + 20.0 + next_block_h;
    let block_h = cov.max(min_info_h).min(avail_h);
    let top_y = ((h - block_h) * 0.5).max(top_min);

    RoomMetrics {
        pad_x,
        gap,
        cov,
        info_x,
        info_w,
        top_y,
        block_h,
        max_next: max_fit_rows,
    }
}

#[derive(Default)]
pub struct RoomViewIvars {
    fill: RoomFill,
    has_right_hairline: Cell<bool>,
    on_escape: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RoomViewIvars]
    pub struct RoomView;

    impl RoomView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            true
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_escape.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let is_esc = event.keyCode() == 53
                || event
                    .charactersIgnoringModifiers()
                    .is_some_and(|c| c.to_string() == "\u{1b}");
            if is_esc
                && let Some(cb) = self.ivars().on_escape.borrow().as_ref()
            {
                cb();
                return;
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.ivars().fill.sync(self, true);
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let bounds = self.bounds();
            if self.ivars().has_right_hairline.get() && bounds.size.width >= 1.0 {
                hairline().setFill();
                NSBezierPath::fillRect(NSRect::new(
                    NSPoint::new(bounds.size.width - 1.0, 0.0),
                    NSSize::new(1.0, bounds.size.height),
                ));
            }
        }
    }
);

impl RoomView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RoomViewIvars::default());
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        view.setWantsLayer(true);
        view.setAccessibilityIdentifier(Some(ns_string!("player.pane")));
        view.setAccessibilityLabel(Some(ns_string!("Listening room")));
        view
    }

    pub fn set_right_hairline(&self, show: bool) {
        if self.ivars().has_right_hairline.replace(show) != show {
            self.setNeedsDisplay(true);
        }
    }
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    pub struct RoomGroupView;

    impl RoomGroupView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        // the group spans the whole room, so only its children may take the mouse
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: point] };
            hit.filter(|v| !std::ptr::eq::<NSView>(&**v, self as &NSView))
        }
    }
);

impl RoomGroupView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let view: Retained<Self> =
            unsafe { msg_send![super(Self::alloc(mtm).set_ivars(())), initWithFrame: NSRect::ZERO] };
        view.setWantsLayer(true);
        view
    }
}

pub struct RoomCoverButtonIvars {
    ring: FocusRing,
    pub slide: CoverSlideHost,
    on_click: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RoomCoverButtonIvars]
    pub struct RoomCoverButton;

    impl RoomCoverButton {
        #[unsafe(method(handleClick:))]
        fn handle_click(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_click.borrow().as_ref() {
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

impl RoomCoverButton {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let slide = CoverSlideHost::new(mtm, 4.0);
        let this = Self::alloc(mtm).set_ivars(RoomCoverButtonIvars {
            ring: FocusRing::new(2.0, 4.0),
            slide: slide.clone(),
            on_click: RefCell::new(None),
        });
        let btn: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        btn.setBordered(false);
        btn.setTitle(ns_string!(""));
        btn.setFocusRingType(NSFocusRingType::None);
        btn.setAccessibilityIdentifier(Some(ns_string!("player.artwork")));
        btn.setAccessibilityLabel(Some(ns_string!("Close listening room")));
        btn.setToolTip(Some(ns_string!("Close listening room")));
        btn.addSubview(&slide.clip_view);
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
        self.ivars().slide.set_flying_hidden(hidden);
    }

    fn set_size(&self, frame: NSRect) {
        if self.frame() != frame {
            self.setFrame(frame);
        }
        let inner = NSRect::new(NSPoint::ZERO, frame.size);
        self.ivars().slide.set_frame(inner);
    }
}

pub struct RoomLinkButtonIvars {
    ring: FocusRing,
    font_size: Cell<f64>,
    subdued: Cell<bool>,
    hovered: Cell<bool>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    on_click: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RoomLinkButtonIvars]
    pub struct RoomLinkButton;

    impl RoomLinkButton {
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

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let text = self.title();
            if text.length() == 0 {
                return;
            }
            let bounds = self.bounds();
            let hovered = self.ivars().hovered.get() && self.isEnabled();
            let fg = if hovered || !self.ivars().subdued.get() {
                ink()
            } else {
                ink2()
            };
            let font = font_regular(self.ivars().font_size.get());
            let attrs = room_text_attrs(&font, &fg, NSTextAlignment::Left);
            let measured: NSSize = unsafe { msg_send![&*text, sizeWithAttributes: &*attrs] };
            let draw_w = measured.width.ceil().min(bounds.size.width);
            let y = ((bounds.size.height - measured.height) * 0.5).round().max(0.0);
            let rect = NSRect::new(
                NSPoint::new(0.0, y),
                NSSize::new(bounds.size.width, measured.height.ceil()),
            );
            let _: () = unsafe { msg_send![&*text, drawInRect: rect, withAttributes: &*attrs] };
            if hovered && draw_w > 0.0 {
                let baseline = y + font.ascender();
                fg.setFill();
                NSBezierPath::fillRect(NSRect::new(
                    NSPoint::new(0.0, (baseline + 2.0).round()),
                    NSSize::new(draw_w, 1.0),
                ));
            }
        }
    }
);

impl RoomLinkButton {
    fn new(mtm: MainThreadMarker, font_size: f64, subdued: bool) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RoomLinkButtonIvars {
            ring: FocusRing::new(2.0, 3.0),
            font_size: Cell::new(font_size),
            subdued: Cell::new(subdued),
            hovered: Cell::new(false),
            tracking_area: RefCell::new(None),
            on_click: RefCell::new(None),
        });
        let btn: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        btn.setBordered(false);
        btn.setTitle(ns_string!(""));
        btn.setFocusRingType(NSFocusRingType::None);
        unsafe {
            btn.setTarget(Some(&btn));
            btn.setAction(Some(sel!(handleClick:)));
        }
        btn
    }

    fn set_label_text(&self, text: &str) {
        let title = NSString::from_str(text);
        self.setTitle(&title);
        self.setAccessibilityLabel(Some(&title));
        NSView::setNeedsDisplay(self, true);
    }

    fn fitting_width(&self) -> f64 {
        let text = self.title();
        if text.length() == 0 {
            return 0.0;
        }
        let attrs = room_text_attrs(&font_regular(self.ivars().font_size.get()), &ink(), NSTextAlignment::Left);
        let measured: NSSize = unsafe { msg_send![&*text, sizeWithAttributes: &*attrs] };
        measured.width.ceil()
    }
}

type EntryClickCb = RefCell<Option<Box<dyn Fn(EntryId)>>>;
type AddToPlaylistCb = Rc<dyn Fn(Vec<Song>, &NSView)>;

pub struct RoomNextRowIvars {
    ring: FocusRing,
    entry_id: Cell<Option<EntryId>>,
    title: RefCell<String>,
    artist: RefCell<String>,
    duration: RefCell<String>,
    hovered: Cell<bool>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    on_click: EntryClickCb,
}

define_class!(
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RoomNextRowIvars]
    pub struct RoomNextRowButton;

    impl RoomNextRowButton {
        #[unsafe(method(handleClick:))]
        fn handle_click(&self, _sender: Option<&NSObject>) {
            if let (Some(id), Some(cb)) = (
                self.ivars().entry_id.get(),
                self.ivars().on_click.borrow().as_ref(),
            ) {
                cb(id);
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

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let b = self.bounds();
            hairline().setFill();
            NSBezierPath::fillRect(NSRect::new(NSPoint::ZERO, NSSize::new(b.size.width, 1.0)));

            let dur_w = 40.0;
            let gap = 16.0;
            let show_artist = b.size.width >= 260.0;
            let avail = (b.size.width - dur_w - if show_artist { gap * 2.0 } else { gap }).max(40.0);
            let title_w = if show_artist { (avail / 1.8).floor() } else { avail };
            let artist_x = title_w + gap;
            let artist_w = (avail - title_w).max(0.0);

            let fg_sec = if self.ivars().hovered.get() { ink() } else { ink2() };
            let title_font = font_regular(13.0);
            let sec_font = font_regular(12.0);
            let dur_font = font_mono_digits(12.0);

            let title_ns = NSString::from_str(&self.ivars().title.borrow());
            let title_attrs = room_text_attrs(&title_font, &ink(), NSTextAlignment::Left);
            let ts: NSSize = unsafe { msg_send![&*title_ns, sizeWithAttributes: &*title_attrs] };
            let ty = ((b.size.height - ts.height) * 0.5).round();
            let trect = NSRect::new(NSPoint::new(0.0, ty), NSSize::new(title_w, ts.height.ceil()));
            let _: () = unsafe { msg_send![&*title_ns, drawInRect: trect, withAttributes: &*title_attrs] };

            if show_artist && artist_w > 16.0 {
                let artist_ns = NSString::from_str(&self.ivars().artist.borrow());
                let artist_attrs = room_text_attrs(&sec_font, &fg_sec, NSTextAlignment::Left);
                let asz: NSSize = unsafe { msg_send![&*artist_ns, sizeWithAttributes: &*artist_attrs] };
                let ay = ((b.size.height - asz.height) * 0.5).round();
                let arect = NSRect::new(
                    NSPoint::new(artist_x, ay),
                    NSSize::new(artist_w, asz.height.ceil()),
                );
                let _: () = unsafe { msg_send![&*artist_ns, drawInRect: arect, withAttributes: &*artist_attrs] };
            }

            let dur_ns = NSString::from_str(&self.ivars().duration.borrow());
            let dur_attrs = room_text_attrs(&dur_font, &fg_sec, NSTextAlignment::Right);
            let dsz: NSSize = unsafe { msg_send![&*dur_ns, sizeWithAttributes: &*dur_attrs] };
            let dy = ((b.size.height - dsz.height) * 0.5).round();
            let drect = NSRect::new(
                NSPoint::new(b.size.width - dur_w, dy),
                NSSize::new(dur_w, dsz.height.ceil()),
            );
            let _: () = unsafe { msg_send![&*dur_ns, drawInRect: drect, withAttributes: &*dur_attrs] };
        }
    }
);

impl RoomNextRowButton {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RoomNextRowIvars {
            ring: FocusRing::new(-3.0, 4.0),
            entry_id: Cell::new(None),
            title: RefCell::new(String::new()),
            artist: RefCell::new(String::new()),
            duration: RefCell::new(String::new()),
            hovered: Cell::new(false),
            tracking_area: RefCell::new(None),
            on_click: RefCell::new(None),
        });
        let btn: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        btn.setBordered(false);
        btn.setTitle(ns_string!(""));
        btn.setFocusRingType(NSFocusRingType::None);
        unsafe {
            btn.setTarget(Some(&btn));
            btn.setAction(Some(sel!(handleClick:)));
        }
        btn
    }

    fn bind(&self, id: EntryId, title: &str, artist: &str, dur: &str) {
        self.ivars().entry_id.set(Some(id));
        *self.ivars().title.borrow_mut() = title.to_string();
        *self.ivars().artist.borrow_mut() = artist.to_string();
        *self.ivars().duration.borrow_mut() = dur.to_string();
        let ax = format!("Play {title}, {artist}, {dur}");
        self.setAccessibilityLabel(Some(&NSString::from_str(&ax)));
        NSView::setNeedsDisplay(self, true);
    }
}

#[derive(Default)]
pub struct RoomObserverIvars {
    on_toast_timer: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RoomObserverIvars]
    pub struct RoomObserver;

    impl RoomObserver {
        #[unsafe(method(toastTimerFired:))]
        fn toast_timer_fired(&self, _timer: Option<&NSTimer>) {
            if let Some(cb) = self.ivars().on_toast_timer.borrow().as_ref() {
                cb();
            }
        }
    }
);

pub struct RoomPanel {
    pub view: Retained<RoomView>,
    pub close_btn: Retained<ActionButton>,
    pub artwork_btn: Retained<RoomCoverButton>,
    pub info_view: Retained<RoomGroupView>,
    title_block: Retained<RoomGroupView>,
    title_label: Retained<NSTextField>,
    pub artist_btn: Retained<RoomLinkButton>,
    pub album_btn: Retained<RoomLinkButton>,
    quality_label: Retained<NSTextField>,
    pub add_btn: Retained<ActionButton>,
    next_header: Retained<NSTextField>,
    next_empty: Retained<NSTextField>,
    pub next_rows: Vec<Retained<RoomNextRowButton>>,
    art_cache: ArtCache,
    current_song: Rc<RefCell<Option<Song>>>,
    current_artist_req: Rc<RefCell<Option<CatalogRequest>>>,
    current_album_req: Rc<RefCell<Option<CatalogRequest>>>,
    album_text: Rc<RefCell<Option<String>>>,
    stream_text: Rc<RefCell<Option<String>>>,
    toast_text: Rc<RefCell<Option<String>>>,
    meta_line: Rc<Cell<NSRect>>,
    toast_timer: RefCell<Option<Retained<NSTimer>>>,
    observer: Retained<RoomObserver>,
    upcoming_count: Cell<usize>,
    last_increase_contrast: Cell<bool>,
    last_visible: Cell<bool>,
    last_cov_px: Cell<u32>,
    last_art_url: RefCell<Option<String>>,
    last_track: Cell<Option<TrackSnapshot>>,
}

impl RoomPanel {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        art_cache: ArtCache,
        on_add_to_playlist: AddToPlaylistCb,
    ) -> Self {
        let view = RoomView::new(mtm);
        {
            let send = send.clone();
            *view.ivars().on_escape.borrow_mut() = Some(Box::new(move || {
                send(Message::SetRoomOpen(false));
            }));
        }

        let close_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        close_btn.set_symbol("xmark", 15.0, "Close listening room");
        close_btn.setAccessibilityIdentifier(Some(ns_string!("player.close")));
        {
            let send = send.clone();
            close_btn.set_on_click(move || send(Message::SetRoomOpen(false)));
        }

        let artwork_btn = RoomCoverButton::new(mtm);
        {
            let send = send.clone();
            *artwork_btn.ivars().on_click.borrow_mut() = Some(Box::new(move || {
                send(Message::SetRoomOpen(false));
            }));
        }

        let title_label = make_label(mtm, "", &font_semibold(40.0), &ink());
        title_label.setUsesSingleLineMode(false);
        title_label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        title_label.setMaximumNumberOfLines(3);
        if let Some(cell) = title_label.cell() {
            cell.setWraps(true);
            cell.setTruncatesLastVisibleLine(true);
        }
        title_label.setAccessibilityIdentifier(Some(ns_string!("player.title")));

        let artist_btn = RoomLinkButton::new(mtm, 15.0, false);
        artist_btn.setAccessibilityIdentifier(Some(ns_string!("player.subtitle")));

        let album_btn = RoomLinkButton::new(mtm, 12.0, true);
        album_btn.setAccessibilityIdentifier(Some(ns_string!("player.album")));
        album_btn.setHidden(true);

        let quality_label = make_label(mtm, "", &font_regular(12.0), &ink2());
        quality_label.setAccessibilityIdentifier(Some(ns_string!("player.quality")));
        quality_label.setHidden(true);

        let add_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        add_btn.set_symbol("plus", 14.0, "Add to playlist");

        let current_song: Rc<RefCell<Option<Song>>> = Rc::new(RefCell::new(None));
        let current_artist_req: Rc<RefCell<Option<CatalogRequest>>> = Rc::new(RefCell::new(None));
        let current_album_req: Rc<RefCell<Option<CatalogRequest>>> = Rc::new(RefCell::new(None));
        let album_text: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let stream_text: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let toast_text: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

        {
            let req = current_artist_req.clone();
            let send = send.clone();
            *artist_btn.ivars().on_click.borrow_mut() = Some(Box::new(move || {
                if let Some(r) = req.borrow().clone() {
                    send(Message::SetRoomOpen(false));
                    send(Message::OpenCatalog(r));
                }
            }));
        }
        {
            let req = current_album_req.clone();
            let send = send.clone();
            *album_btn.ivars().on_click.borrow_mut() = Some(Box::new(move || {
                if let Some(r) = req.borrow().clone() {
                    send(Message::SetRoomOpen(false));
                    send(Message::OpenCatalog(r));
                }
            }));
        }
        {
            let song_ref = current_song.clone();
            let add_weak = Weak::from_retained(&add_btn);
            add_btn.set_on_click(move || {
                if let (Some(song), Some(btn)) = (song_ref.borrow().clone(), add_weak.load()) {
                    on_add_to_playlist(vec![song], &btn);
                }
            });
        }

        let next_header = make_label(mtm, "Up next", &font_regular(11.0), &ink2());
        let next_empty = make_label(mtm, "Nothing after this song.", &font_regular(13.0), &ink2());
        next_empty.setHidden(true);

        let info_view = RoomGroupView::new(mtm);
        let title_block = RoomGroupView::new(mtm);
        info_view.addSubview(&title_block);

        let mut next_rows = Vec::with_capacity(MAX_NEXT_ROWS);
        for _ in 0..MAX_NEXT_ROWS {
            let row = RoomNextRowButton::new(mtm);
            let send = send.clone();
            *row.ivars().on_click.borrow_mut() = Some(Box::new(move |id| {
                send(Message::PlayQueueEntry(id));
            }));
            row.setHidden(true);
            info_view.addSubview(&row);
            next_rows.push(row);
        }

        let observer: Retained<RoomObserver> = unsafe {
            msg_send![
                super(RoomObserver::alloc(mtm).set_ivars(RoomObserverIvars::default())),
                init
            ]
        };

        view.addSubview(&close_btn);
        view.addSubview(&artwork_btn);
        view.addSubview(&info_view);
        title_block.addSubview(&title_label);
        title_block.addSubview(&artist_btn);
        title_block.addSubview(&album_btn);
        title_block.addSubview(&quality_label);
        title_block.addSubview(&add_btn);
        info_view.addSubview(&next_header);
        info_view.addSubview(&next_empty);

        let panel = Self {
            view,
            close_btn,
            artwork_btn,
            info_view,
            title_block,
            title_label,
            artist_btn,
            album_btn,
            quality_label,
            add_btn,
            next_header,
            next_empty,
            next_rows,
            art_cache,
            current_song,
            current_artist_req,
            current_album_req,
            album_text,
            stream_text,
            toast_text,
            meta_line: Rc::new(Cell::new(NSRect::ZERO)),
            toast_timer: RefCell::new(None),
            observer,
            upcoming_count: Cell::new(0),
            last_increase_contrast: Cell::new(increase_contrast()),
            last_visible: Cell::new(false),
            last_cov_px: Cell::new(0),
            last_art_url: RefCell::new(None),
            last_track: Cell::new(None),
        };

        {
            let toast_ref = panel.toast_text.clone();
            let alb_ref = panel.album_text.clone();
            let str_ref = panel.stream_text.clone();
            let line_ref = panel.meta_line.clone();
            let alb_w = Weak::from_retained(&panel.album_btn);
            let qual_w = Weak::from_retained(&panel.quality_label);
            let add_w = Weak::from_retained(&panel.add_btn);
            *panel.observer.ivars().on_toast_timer.borrow_mut() = Some(Box::new(move || {
                *toast_ref.borrow_mut() = None;
                if let Some(add) = add_w.load() {
                    add.set_symbol("plus", 14.0, "Add to playlist");
                }
                if let (Some(alb), Some(qual)) = (alb_w.load(), qual_w.load()) {
                    apply_meta_line_views(
                        None,
                        alb_ref.borrow().as_deref(),
                        str_ref.borrow().as_deref(),
                        &alb,
                        &qual,
                    );
                    place_meta_line(&alb, &qual, line_ref.get());
                }
            }));
        }

        panel
    }

    pub fn show_toast(&self, text: &str) {
        *self.toast_text.borrow_mut() = Some(text.to_string());
        if text.starts_with("Added to ") && text != "Added to queue" {
            self.add_btn.set_symbol("checkmark", 14.0, "Added");
        }
        self.apply_meta_line();
        self.layout();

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

    fn apply_meta_line(&self) {
        apply_meta_line_views(
            self.toast_text.borrow().as_deref(),
            self.album_text.borrow().as_deref(),
            self.stream_text.borrow().as_deref(),
            &self.album_btn,
            &self.quality_label,
        );
    }

    fn bind_artwork_if_open(&self, cov_pt: f64) {
        if !self.last_visible.get() {
            return;
        }
        let scale = self
            .view
            .window()
            .map(|w| w.backingScaleFactor())
            .unwrap_or(2.0);
        let px = fitted_art_px(cov_pt, scale);
        let url = self.last_art_url.borrow().clone();
        if self.last_cov_px.replace(px) != px || self.artwork_btn.art().represented_url().is_none() {
            self.art_cache.bind_art_sized(
                self.artwork_btn.art(),
                url.as_deref(),
                px,
                ArtFallbackKind::Song,
            );
        }
    }

    pub fn layout(&self) {
        let bounds = self.view.bounds();
        let w = bounds.size.width;
        let h = bounds.size.height;
        if w <= 0.0 || h <= 0.0 {
            return;
        }

        if self.info_view.frame() != bounds {
            self.info_view.setFrame(bounds);
        }
        if self.title_block.frame() != bounds {
            self.title_block.setFrame(bounds);
        }

        self.close_btn.setFrame(NSRect::new(
            NSPoint::new(w - CLOSE_RIGHT - CLOSE_SZ, CLOSE_TOP),
            NSSize::new(CLOSE_SZ, CLOSE_SZ),
        ));

        let show_meta = !self.album_btn.isHidden() || !self.quality_label.isHidden();
        let show_add = !self.add_btn.isHidden();
        let approx_info_w = compute_room_metrics(w, h, 140.0, self.upcoming_count.get()).info_w;
        let title_h = self
            .title_label
            .sizeThatFits(NSSize::new(approx_info_w, 150.0))
            .height
            .ceil()
            .clamp(44.0, 148.0);
        let meta_h = title_h
            + 10.0
            + 20.0
            + if show_meta { 6.0 + 18.0 } else { 0.0 }
            + if show_add { 10.0 + ADD_SZ } else { 0.0 };

        let m = compute_room_metrics(w, h, meta_h, self.upcoming_count.get());

        self.artwork_btn.set_size(NSRect::new(
            NSPoint::new(m.pad_x, m.top_y),
            NSSize::new(m.cov, m.cov),
        ));
        self.bind_artwork_if_open(m.cov);

        let mut cy = m.top_y;
        self.title_label.setFrame(NSRect::new(
            NSPoint::new(m.info_x - TEXT_INSET_X, cy),
            NSSize::new(m.info_w + TEXT_INSET_X, title_h),
        ));
        cy += title_h + 10.0;

        let artist_w = self.artist_btn.fitting_width().min(m.info_w).max(40.0);
        self.artist_btn.setFrame(NSRect::new(
            NSPoint::new(m.info_x, cy),
            NSSize::new(artist_w, 20.0),
        ));
        cy += 20.0;

        if show_meta {
            cy += 6.0;
            let line = NSRect::new(NSPoint::new(m.info_x, cy), NSSize::new(m.info_w, 18.0));
            self.meta_line.set(line);
            place_meta_line(&self.album_btn, &self.quality_label, line);
            cy += 18.0;
        }

        if show_add {
            cy += 10.0;
            self.add_btn.setFrame(NSRect::new(
                NSPoint::new(m.info_x - 7.0, cy),
                NSSize::new(ADD_SZ, ADD_SZ),
            ));
            cy += ADD_SZ;
        }

        let upcoming = self.upcoming_count.get();
        let next_rows_h = if m.max_next > 0 {
            NEXT_HEADER_H + NEXT_HEADER_GAP + m.max_next as f64 * NEXT_ROW_H
        } else {
            NEXT_HEADER_H + NEXT_HEADER_GAP + 18.0
        };
        let next_bottom_y = (m.top_y + m.block_h - next_rows_h).max(cy + 20.0);
        let mut ny = next_bottom_y;
        self.next_header.setFrame(NSRect::new(
            NSPoint::new(m.info_x - TEXT_INSET_X, ny),
            NSSize::new(m.info_w + TEXT_INSET_X, NEXT_HEADER_H),
        ));
        ny += NEXT_HEADER_H + NEXT_HEADER_GAP;

        if upcoming == 0 || m.max_next == 0 {
            self.next_empty.setHidden(upcoming > 0);
            self.next_empty.setFrame(NSRect::new(
                NSPoint::new(m.info_x - TEXT_INSET_X, ny),
                NSSize::new(m.info_w + TEXT_INSET_X, 18.0),
            ));
            for row in &self.next_rows {
                row.setHidden(true);
            }
        } else {
            self.next_empty.setHidden(true);
            for (i, row) in self.next_rows.iter().enumerate() {
                if i < m.max_next {
                    row.setHidden(false);
                    row.setFrame(NSRect::new(
                        NSPoint::new(m.info_x, ny + i as f64 * NEXT_ROW_H),
                        NSSize::new(m.info_w, NEXT_ROW_H),
                    ));
                } else {
                    row.setHidden(true);
                }
            }
        }
    }

    pub fn sync_accent(&self) {
        self.view.ivars().fill.sync(&self.view, true);
    }

    pub fn render(&self, app: &App) {
        let visible = app.player.room_open;
        self.sync_accent();
        let was_visible = self.last_visible.replace(visible);
        self.view.setHidden(!visible);
        self.view.set_right_hairline(app.player.queue_open);

        if increase_contrast() != self.last_increase_contrast.replace(increase_contrast()) {
            self.title_label.setTextColor(Some(&ink()));
            let qual_color = if self.toast_text.borrow().is_some() {
                ink()
            } else {
                ink2()
            };
            self.quality_label.setTextColor(Some(&qual_color));
            self.next_header.setTextColor(Some(&ink2()));
            self.next_empty.setTextColor(Some(&ink2()));
            self.view.setNeedsDisplay(true);
            NSView::setNeedsDisplay(&self.artist_btn, true);
            NSView::setNeedsDisplay(&self.album_btn, true);
            for r in &self.next_rows {
                NSView::setNeedsDisplay(r, true);
            }
        }

        if !visible {
            self.last_track.set(None);
            self.artwork_btn.ivars().slide.cancel_animations();
            if was_visible {
                self.artwork_btn.art().set_represented_url(None);
                self.artwork_btn.art().set_image(None);
                self.last_cov_px.set(0);
            }
            return;
        }

        let old_img = self.artwork_btn.art().image();
        let cur_track = track_snapshot(app);
        let prev_track = self.last_track.replace(cur_track);
        let transition = if was_visible {
            decide_track_transition(prev_track, cur_track)
        } else {
            TrackTransition::None
        };

        let Some(entry) = app.now_playing() else {
            *self.current_song.borrow_mut() = None;
            *self.current_artist_req.borrow_mut() = None;
            *self.current_album_req.borrow_mut() = None;
            *self.last_art_url.borrow_mut() = None;
            self.upcoming_count.set(0);
            return;
        };

        let song = &entry.song;
        *self.current_song.borrow_mut() = Some(song.clone());
        *self.current_artist_req.borrow_mut() = song.artist_request(0);
        *self.current_album_req.borrow_mut() = song.album_request();

        let next_url = song.thumbnail_url.clone();
        if *self.last_art_url.borrow() != next_url {
            *self.last_art_url.borrow_mut() = next_url;
            self.last_cov_px.set(0);
        }

        self.title_label.setStringValue(&NSString::from_str(&song.title));
        self.title_label.setTextColor(Some(&ink()));

        let artist_name = if song.artists.is_empty() {
            "Unknown artist".to_string()
        } else {
            song.artist_names()
        };
        self.artist_btn.set_label_text(&artist_name);
        self.artist_btn.setEnabled(song.artist_request(0).is_some());

        *self.album_text.borrow_mut() = song.album_name().map(ToOwned::to_owned);
        *self.stream_text.borrow_mut() = app.player.stream_label.clone();
        self.apply_meta_line();

        self.add_btn.setHidden(!app.write_enabled);
        self.add_btn.setEnabled(app.can_write_playlists());

        let entries = app.queue.entries();
        let start = app.queue.current_index().map_or(0, |i| i + 1);
        let upcoming: Vec<_> = entries[start..].iter().take(MAX_NEXT_ROWS).collect();
        self.upcoming_count.set(upcoming.len());
        for (i, row_btn) in self.next_rows.iter().enumerate() {
            if let Some(e) = upcoming.get(i) {
                let artists = if e.song.artists.is_empty() {
                    "Unknown artist".to_string()
                } else {
                    e.song.artist_names()
                };
                row_btn.bind(
                    e.id,
                    &e.song.title,
                    &artists,
                    &format_duration(e.song.duration_secs),
                );
            }
        }

        self.layout();

        if transition != TrackTransition::None {
            let scale = self
                .view
                .window()
                .map(|w| w.backingScaleFactor())
                .unwrap_or(2.0);
            self.artwork_btn.ivars().slide.transition(
                old_img.as_deref(),
                transition,
                CoverSlideStyle::Room,
                scale,
            );
            animate_room_title(&self.title_block, transition);
        }
    }
}

fn animate_room_title(title_block: &RoomGroupView, transition: TrackTransition) {
    let Some(layer) = title_block.layer() else {
        return;
    };
    let still = reduce_motion() || matches!(transition, TrackTransition::Fade);
    without_implicit_actions(|| {
        layer.removeAnimationForKey(ns_string!("slide.opacity"));
        layer.removeAnimationForKey(ns_string!("slide.rise"));
        layer.setOpacity(1.0);
        if still {
            add_basic_opacity(
                &layer,
                ns_string!("slide.opacity"),
                0.0,
                1.0,
                REDUCE_MOTION_FADE_DURATION,
                0.0,
                &ease_out_timing(),
            );
        } else {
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
                ns_string!("transform.translation.y"),
                ns_string!("slide.rise"),
                ROOM_TITLE_RISE_PT,
                0.0,
                CONTENT_DURATION,
                0.0,
                &content_timing(),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_metrics_keep_cover_square_at_minimum_window_with_and_without_queue() {
        let wide = compute_room_metrics(1180.0, 676.0, 140.0, 5);
        assert_eq!(wide.cov, 420.0);
        assert!(wide.info_w >= 320.0);

        let small_solo = compute_room_metrics(860.0, 576.0, 140.0, 5);
        assert!(small_solo.cov >= 160.0);
        assert!(small_solo.top_y >= 48.0);
        assert!(small_solo.info_w >= 300.0);

        let small_with_queue = compute_room_metrics(563.0, 576.0, 140.0, 5);
        assert!(small_with_queue.cov >= 160.0);
        assert!(small_with_queue.top_y >= 48.0);
        assert!(small_with_queue.info_x + small_with_queue.info_w <= 563.0);
        assert!(small_with_queue.info_w >= 260.0);
        assert!(small_with_queue.top_y + small_with_queue.block_h <= 576.0 - 24.0 + 0.5);
    }

    #[test]
    fn fitted_art_px_buckets_sizes_cleanly() {
        assert_eq!(fitted_art_px(180.0, 2.0), 420);
        assert_eq!(fitted_art_px(320.0, 2.0), 640);
        assert_eq!(fitted_art_px(420.0, 2.0), 840);
        assert_eq!(fitted_art_px(600.0, 2.0), 1088);
    }
}
