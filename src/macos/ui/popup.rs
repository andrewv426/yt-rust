use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSBezierPath, NSColor, NSEvent, NSEventMask, NSEventType, NSPanel, NSResponder, NSScreen,
    NSView, NSWindow, NSWindowAnimationBehavior, NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSTimer};
use objc2_quartz_core::CALayer;

use super::accent::is_view_dark;
use super::motion::{HOVER_DURATION, add_slide_fade, presented_opacity, reduce_motion};
use super::theme::{hairline, inset_rect, raised};

pub const POPUP_RADIUS: f64 = 8.0;
pub const POPUP_CLOSE_DURATION: f64 = 0.08;
// room around the surface for its shadow
const SHADOW_PAD: f64 = 40.0;
const ANCHOR_GAP: f64 = 4.0;
const SCREEN_MARGIN: f64 = 8.0;

pub fn draw_popup_background(bounds: NSRect) {
    raised().setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, POPUP_RADIUS, POPUP_RADIUS)
        .fill();
    let border = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        inset_rect(bounds, 0.5, 0.5),
        POPUP_RADIUS - 0.5,
        POPUP_RADIUS - 0.5,
    );
    hairline().setStroke();
    border.setLineWidth(1.0);
    border.stroke();
}

pub fn set_popup_shadow(layer: &CALayer, dark: bool) {
    let black = NSColor::blackColor().CGColor();
    layer.setMasksToBounds(false);
    layer.setShadowColor(Some(&black));
    layer.setShadowRadius(16.0);
    layer.setShadowOffset(NSSize::new(0.0, 8.0));
    layer.setShadowOpacity(if dark { 0.45 } else { 0.13 });
}

/// Where a popup goes, in screen coordinates (y grows upward).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Placement {
    /// Top left corner at the pointer
    At(NSPoint),
    Below(NSRect),
    Above(NSRect),
    /// Next to a parent popup, with its top at `top`
    Beside { parent: NSRect, top: f64 },
}

impl Placement {
    fn anchor(&self) -> NSPoint {
        match *self {
            Placement::At(point) => point,
            Placement::Below(rect) | Placement::Above(rect) => rect.origin,
            Placement::Beside { parent, .. } => parent.origin,
        }
    }
}

/// Fits a popup of `size` inside `screen`, and flips it to the other side of its anchor when
/// the preferred side has no room.
pub fn place(placement: Placement, size: NSSize, screen: NSRect) -> NSRect {
    let min_x = screen.origin.x + SCREEN_MARGIN;
    let max_x = screen.origin.x + screen.size.width - SCREEN_MARGIN;
    let min_y = screen.origin.y + SCREEN_MARGIN;
    let max_y = screen.origin.y + screen.size.height - SCREEN_MARGIN;
    let (w, h) = (size.width, size.height);

    let (x, y) = match placement {
        Placement::At(p) => (
            if p.x + w <= max_x { p.x } else { p.x - w },
            if p.y - h >= min_y { p.y - h } else { p.y },
        ),
        Placement::Below(r) | Placement::Above(r) => {
            let below = r.origin.y - ANCHOR_GAP - h;
            let above = r.origin.y + r.size.height + ANCHOR_GAP;
            let fits_below = below >= min_y;
            let fits_above = above + h <= max_y;
            let go_below = match placement {
                Placement::Below(_) => fits_below || !fits_above,
                _ => fits_below && !fits_above,
            };
            (r.origin.x, if go_below { below } else { above })
        }
        Placement::Beside { parent, top } => {
            let right = parent.origin.x + parent.size.width + ANCHOR_GAP;
            let left = parent.origin.x - ANCHOR_GAP - w;
            (if right + w <= max_x || left < min_x { right } else { left }, top - h)
        }
    };
    NSRect::new(
        NSPoint::new(x.min(max_x - w).max(min_x), y.min(max_y - h).max(min_y)),
        size,
    )
}

pub fn contains(rect: NSRect, point: NSPoint) -> bool {
    point.x >= rect.origin.x
        && point.x < rect.origin.x + rect.size.width
        && point.y >= rect.origin.y
        && point.y < rect.origin.y + rect.size.height
}

/// The usable area of the screen that `placement` is on.
pub fn screen_for(mtm: MainThreadMarker, placement: Placement, host: &NSWindow) -> NSRect {
    let anchor = placement.anchor();
    NSScreen::screens(mtm)
        .iter()
        .find(|screen| contains(screen.frame(), anchor))
        .or_else(|| host.screen())
        .map_or(host.frame(), |screen| screen.visibleFrame())
}

pub struct PopupPanelIvars {
    takes_keys: Cell<bool>,
    on_resign_key: RefCell<Option<Rc<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PopupPanelIvars]
    pub struct PopupPanel;

    impl PopupPanel {
        // borderless windows refuse key status by default
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            self.ivars().takes_keys.get()
        }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key_window(&self) {
            let _: () = unsafe { msg_send![super(self), resignKeyWindow] };
            let cb = self.ivars().on_resign_key.borrow().clone();
            if let Some(cb) = cb {
                cb();
            }
        }
    }
);

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    pub struct PopupSurface;

    impl PopupSurface {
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
            draw_popup_background(self.bounds());
        }
    }
);

impl PopupSurface {
    fn sync_shadow(&self) {
        if let Some(layer) = self.layer() {
            set_popup_shadow(&layer, is_view_dark(self));
        }
    }
}

/// A small window in the app's own colours. It holds menus and the playlist picker, and can
/// reach past the edges of the main window.
pub struct Popup {
    panel: Retained<PopupPanel>,
    surface: Retained<PopupSurface>,
    host: Weak<NSWindow>,
    click_monitor: RefCell<Option<Retained<AnyObject>>>,
}

impl Popup {
    /// Shows `content` at `frame` (screen coordinates) above `host`.
    pub fn show(
        mtm: MainThreadMarker,
        host: &NSWindow,
        content: &NSView,
        frame: NSRect,
        takes_keys: bool,
    ) -> Self {
        let outer = inset_rect(frame, -SHADOW_PAD, -SHADOW_PAD);
        let this = PopupPanel::alloc(mtm).set_ivars(PopupPanelIvars {
            takes_keys: Cell::new(takes_keys),
            on_resign_key: RefCell::new(None),
        });
        let panel: Retained<PopupPanel> = unsafe {
            msg_send![
                super(this),
                initWithContentRect: outer,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        unsafe {
            panel.setReleasedWhenClosed(false);
            panel.setAppearanceSource(Some(host));
        }
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        panel.setHidesOnDeactivate(false);
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None);

        let surface: Retained<PopupSurface> = unsafe {
            let this = PopupSurface::alloc(mtm).set_ivars(());
            msg_send![super(this), initWithFrame: NSRect::new(
                NSPoint::new(SHADOW_PAD, SHADOW_PAD),
                frame.size,
            )]
        };
        surface.setWantsLayer(true);
        content.setFrame(NSRect::new(NSPoint::ZERO, frame.size));
        surface.addSubview(content);
        if let Some(root) = panel.contentView() {
            root.setWantsLayer(true);
            root.addSubview(&surface);
        }
        surface.sync_shadow();

        unsafe { host.addChildWindow_ordered(&panel, NSWindowOrderingMode::Above) };
        if takes_keys {
            panel.makeKeyAndOrderFront(None);
        }
        if let Some(layer) = surface.layer() {
            // window coordinates grow upward here, so a positive offset starts above
            let from_dy = if reduce_motion() { 0.0 } else { 4.0 };
            add_slide_fade(&layer, 0.0, 1.0, from_dy, HOVER_DURATION);
        }
        Self {
            panel,
            surface,
            host: Weak::from_retained(&host.retain()),
            click_monitor: RefCell::new(None),
        }
    }

    pub fn window(&self) -> &NSWindow {
        &self.panel
    }

    pub fn frame(&self) -> NSRect {
        inset_rect(self.panel.frame(), SHADOW_PAD, SHADOW_PAD)
    }

    pub fn is_visible(&self) -> bool {
        self.panel.isVisible()
    }

    pub fn set_on_resign_key(&self, cb: impl Fn() + 'static) {
        *self.panel.ivars().on_resign_key.borrow_mut() = Some(Rc::new(cb));
    }

    /// Runs `cb` on a click elsewhere in the app. A left click it handles goes no further, so
    /// clicking the button that opened the popup closes it.
    pub fn set_on_click_outside(&self, cb: impl Fn() -> bool + 'static) {
        let mtm = MainThreadMarker::from(&*self.panel);
        let panel = Weak::from_retained(&self.panel);
        let block = RcBlock::new(move |event_ptr: NonNull<NSEvent>| -> *mut NSEvent {
            let event = unsafe { event_ptr.as_ref() };
            let inside = match (panel.load(), event.window(mtm)) {
                (Some(panel), Some(window)) => {
                    std::ptr::eq(&*window, &***panel)
                        && contains(
                            inset_rect(panel.frame(), SHADOW_PAD, SHADOW_PAD),
                            window.convertPointToScreen(event.locationInWindow()),
                        )
                }
                _ => false,
            };
            if !inside && cb() && event.r#type() == NSEventType::LeftMouseDown {
                std::ptr::null_mut()
            } else {
                event_ptr.as_ptr()
            }
        });
        let mask = NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown;
        *self.click_monitor.borrow_mut() =
            unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) };
    }

    /// Fades out and gives key status back to the window that opened the popup.
    pub fn dismiss(&self) {
        let panel = self.panel.clone();
        *panel.ivars().on_resign_key.borrow_mut() = None;
        if let Some(monitor) = self.click_monitor.borrow_mut().take() {
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
        panel.setIgnoresMouseEvents(true);
        if let Some(host) = self.host.load() {
            host.removeChildWindow(&panel);
            let app_active = NSApplication::sharedApplication(MainThreadMarker::from(&*panel)).isActive();
            if panel.isKeyWindow() && app_active {
                host.makeKeyWindow();
            }
        }
        panel.ivars().takes_keys.set(false);
        if let Some(layer) = self.surface.layer() {
            add_slide_fade(&layer, presented_opacity(&layer), 0.0, 0.0, POPUP_CLOSE_DURATION);
        }
        let done = RcBlock::new(move |_: NonNull<NSTimer>| panel.orderOut(None));
        unsafe {
            NSTimer::scheduledTimerWithTimeInterval_repeats_block(POPUP_CLOSE_DURATION, false, &done);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: NSRect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1000.0, 800.0));
    const SIZE: NSSize = NSSize::new(200.0, 300.0);

    fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    #[test]
    fn menu_opens_down_and_right_of_the_pointer() {
        let at = place(Placement::At(NSPoint::new(100.0, 700.0)), SIZE, SCREEN);
        assert_eq!(at, rect(100.0, 400.0, 200.0, 300.0));
    }

    #[test]
    fn menu_flips_away_from_the_bottom_right_corner() {
        let at = place(Placement::At(NSPoint::new(950.0, 100.0)), SIZE, SCREEN);
        assert_eq!(at, rect(750.0, 100.0, 200.0, 300.0));
    }

    #[test]
    fn dropdowns_flip_when_their_side_is_full() {
        let low_button = rect(20.0, 40.0, 80.0, 30.0);
        assert_eq!(place(Placement::Below(low_button), SIZE, SCREEN).origin.y, 74.0);
        let high_button = rect(20.0, 740.0, 80.0, 30.0);
        assert_eq!(place(Placement::Above(high_button), SIZE, SCREEN).origin.y, 436.0);
    }

    #[test]
    fn submenu_flips_to_the_left_at_the_screen_edge() {
        let parent = rect(300.0, 300.0, 200.0, 200.0);
        let beside = place(Placement::Beside { parent, top: 480.0 }, SIZE, SCREEN);
        assert_eq!(beside, rect(504.0, 180.0, 200.0, 300.0));
        let parent = rect(780.0, 300.0, 200.0, 200.0);
        let beside = place(Placement::Beside { parent, top: 480.0 }, SIZE, SCREEN);
        assert_eq!(beside.origin.x, 576.0);
    }

    #[test]
    fn popups_never_leave_the_screen() {
        let tall = NSSize::new(200.0, 700.0);
        let r = place(Placement::At(NSPoint::new(-20.0, 400.0)), tall, SCREEN);
        assert_eq!(r.origin, NSPoint::new(8.0, 92.0));
    }
}
