pub mod accent;
pub mod art;
pub mod flight;
pub mod highlight;
pub mod home;
pub mod library;
pub mod main_panel;
pub mod motion;
pub mod player_bar;
pub mod queue_column;
pub mod room;
pub mod sheets;
pub mod suggestions;
pub mod theme;
pub mod topbar;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityAnnouncementKey,
    NSAccessibilityAnnouncementRequestedNotification, NSAccessibilityPostNotificationWithUserInfo,
    NSAccessibilityPriorityKey, NSAccessibilityPriorityLevel, NSAppearance,
    NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSApplication, NSAutoresizingMaskOptions,
    NSBackingStoreType, NSBezierPath, NSEventModifierFlags, NSEventType, NSMenu, NSMenuDelegate,
    NSMenuItem, NSMenuItemValidation, NSResponder, NSSplitView, NSSplitViewDelegate, NSText,
    NSView, NSWindow, NSWindowButton, NSWindowDelegate, NSWindowStyleMask, NSWindowTitleVisibility,
    NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
use objc2_foundation::{
    NSDictionary, NSNotification, NSNumber, NSPoint, NSRect, NSRectEdge, NSRunLoop,
    NSRunLoopCommonModes, NSSize, NSString, NSUserDefaults, ns_string,
};
use objc2_quartz_core::CADisplayLink;

use crate::app::{
    AccountState, App, Message, NewPlaylistSource, PlaybackStatus, PlaylistContentState,
    SidebarSelection,
};
use crate::model::{PlaylistId, Song};
use crate::queue::RepeatMode;

use accent::AccentController;
use art::ArtCache;
use flight::{FlightController, FlightTargets};
use crate::macos::now_playing_center::NowPlayingCenter;
use library::LibraryPanel;
use main_panel::{ContinuationHookState, MainPanel};
use player_bar::PlayerBar;
use queue_column::{QUEUE_COL_W, QueueColumn};
use room::RoomPanel;
use sheets::{AddToPlaylistPopover, LocalModalState, MainPanelModalHost, RemoveConfirmState};
use suggestions::SuggestionsOverlay;
use theme::{SurfaceView, color_base, color_divider};
use topbar::{SearchHandlers, TOOLBAR_H, TopBar};

const DEFAULT_WIN_W: f64 = 1180.0;
const DEFAULT_WIN_H: f64 = 740.0;
const MIN_WIN_W: f64 = 860.0;
const MIN_WIN_H: f64 = 640.0;

const DEFAULT_LIB_W: f64 = 208.0;
const MIN_LIB_W: f64 = 180.0;
const MAX_LIB_W: f64 = 320.0;
const RAIL_LIB_W: f64 = 76.0;
const RAIL_SWITCH_W: f64 = 128.0;

static PANEL_LINK_RUNNING: AtomicBool = AtomicBool::new(false);

#[cfg(debug_assertions)]
pub(crate) fn panel_link_running() -> bool {
    PANEL_LINK_RUNNING.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LayoutMode {
    Normal,
    Snap,
    Tick,
}

struct SpringTrack {
    start: motion::SpringState,
    target: f64,
    started_at: Instant,
    active: bool,
}

impl SpringTrack {
    fn settled(value: f64) -> Self {
        Self {
            start: motion::SpringState {
                value,
                velocity: 0.0,
            },
            target: value,
            started_at: Instant::now(),
            active: false,
        }
    }

    fn snap(&mut self, value: f64) {
        self.start = motion::SpringState {
            value,
            velocity: 0.0,
        };
        self.target = value;
        self.active = false;
    }

    fn set_target(&mut self, target: f64, now: Instant, animate: bool) -> bool {
        if (self.target - target).abs() < 0.01 {
            return self.active;
        }
        if !animate {
            self.snap(target);
            return false;
        }
        let cur = if self.active {
            self.sample(now)
        } else {
            self.start
        };
        self.start = cur;
        self.target = target;
        self.started_at = now;
        self.active = (cur.value - target).abs() >= 0.25 || cur.velocity.abs() >= 1.5;
        if !self.active {
            self.snap(target);
        }
        self.active
    }

    fn sample(&self, now: Instant) -> motion::SpringState {
        if !self.active {
            return motion::SpringState {
                value: self.target,
                velocity: 0.0,
            };
        }
        let t = now.saturating_duration_since(self.started_at).as_secs_f64();
        motion::eval_spring(
            self.start,
            self.target,
            t,
            motion::PANEL_SPRING_STIFFNESS,
            motion::PANEL_SPRING_DAMPING,
        )
    }

    fn advance(&mut self, now: Instant) -> (f64, bool) {
        if !self.active {
            return (self.target, false);
        }
        let cur = self.sample(now);
        // stop as soon as a closing panel hits zero so it never sits on an invisible overshoot
        let crossed_zero = self.target <= 0.0 && cur.value <= 0.5;
        if crossed_zero || ((cur.value - self.target).abs() < 0.25 && cur.velocity.abs() < 1.5) {
            self.snap(self.target);
            (self.target, false)
        } else {
            (cur.value, true)
        }
    }
}

fn rail_for_width(cur_w: f64, target_rail: bool, cur_rail: bool, animating: bool) -> bool {
    if !animating || cur_rail == target_rail {
        return target_rail;
    }
    if target_rail {
        cur_w <= RAIL_SWITCH_W
    } else {
        cur_w < RAIL_SWITCH_W
    }
}

struct PanelLinkTargetIvars {
    on_tick: RefCell<Option<Rc<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PanelLinkTargetIvars]
    struct PanelLinkTarget;

    impl PanelLinkTarget {
        #[unsafe(method(tick:))]
        fn tick(&self, _link: &CADisplayLink) {
            let cb = self.ivars().on_tick.borrow().clone();
            if let Some(cb) = cb {
                cb();
            }
        }
    }
);

const MIN_MAIN_W: f64 = 360.0;

const PLAYER_BAR_H: f64 = 64.0;
const DIVIDER_W: f64 = 1.0;
const DIVIDER_DRAG_W: f64 = 8.0;

pub(crate) fn compute_split_widths(
    split_w: f64,
    library_collapsed: bool,
    library_width: f64,
    queue_open: bool,
) -> (f64, f64, f64, bool) {
    let dividers = if queue_open {
        DIVIDER_W * 2.0
    } else {
        DIVIDER_W
    };
    let avail = (split_w - dividers).max(0.0);

    let mut rail = library_collapsed;
    let mut lw = if rail {
        RAIL_LIB_W
    } else {
        library_width.clamp(MIN_LIB_W, MAX_LIB_W)
    };
    let qw = if queue_open { QUEUE_COL_W } else { 0.0 };

    if avail - lw - qw < MIN_MAIN_W && !rail {
        rail = true;
        lw = RAIL_LIB_W;
    }
    let mw = (avail - lw - qw).max(0.0);
    (lw, mw, qw, rail)
}

fn constrain_split_min(split_view: &NSSplitView, proposed: f64, divider_index: isize) -> f64 {
    let total_w = split_view.bounds().size.width;
    let subs = split_view.subviews();
    let queue_vis = subs.count() >= 3 && !subs.objectAtIndex(2).isHidden();
    match divider_index {
        0 => proposed.max(RAIL_LIB_W),
        1 if queue_vis => (total_w - DIVIDER_W - QUEUE_COL_W).max(0.0),
        _ => proposed,
    }
}

fn constrain_split_max(split_view: &NSSplitView, proposed: f64, divider_index: isize) -> f64 {
    let total_w = split_view.bounds().size.width;
    let subs = split_view.subviews();
    let queue_vis = subs.count() >= 3 && !subs.objectAtIndex(2).isHidden();
    match divider_index {
        0 => {
            let queue_reserve = if queue_vis {
                DIVIDER_W + QUEUE_COL_W
            } else {
                0.0
            };
            let max_by_main = total_w - queue_reserve - DIVIDER_W - MIN_MAIN_W;
            proposed.min(MAX_LIB_W.min(max_by_main).max(RAIL_LIB_W))
        }
        1 if queue_vis => (total_w - DIVIDER_W - QUEUE_COL_W).max(0.0),
        _ => proposed,
    }
}

fn progress_key(position_secs: f64, duration_secs: Option<f64>) -> (u64, Option<f64>) {
    let second = if !position_secs.is_finite() || position_secs < 0.0 {
        0
    } else {
        position_secs.floor() as u64
    };
    (second, duration_secs)
}

fn progress_changed(
    last: Option<(u64, Option<f64>)>,
    position_secs: f64,
    duration_secs: Option<f64>,
) -> bool {
    last != Some(progress_key(position_secs, duration_secs))
}

const PREF_LIB_WIDTH: &str = "yt-rust.sidebarWidth";
const PREF_LIB_COLLAPSED: &str = "yt-rust.libraryCollapsed";

fn sanitize_library_width(saved: f64) -> f64 {
    if (MIN_LIB_W..=MAX_LIB_W).contains(&saved) {
        saved
    } else {
        DEFAULT_LIB_W
    }
}

fn position_traffic_lights(window: &NSWindow, rail: bool) {
    if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return;
    }
    let buttons = [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ];
    let Some(first) = window.standardWindowButton(buttons[0]) else {
        return;
    };
    let Some(superview) = (unsafe { first.superview() }) else {
        return;
    };
    let super_h = superview.bounds().size.height;
    let btn_size = first.frame().size;
    let step = 20.0;
    let total_w = step * 2.0 + btn_size.width;
    let start_x = if rail {
        ((RAIL_LIB_W - total_w) * 0.5).round()
    } else {
        20.0
    };
    let target_y = if superview.isFlipped() {
        (TOOLBAR_H * 0.5 - btn_size.height * 0.5)
            .min((super_h - btn_size.height).max(0.0))
            .max(0.0)
    } else {
        (super_h - TOOLBAR_H * 0.5 - btn_size.height * 0.5)
            .max(0.0)
            .min((super_h - btn_size.height).max(0.0))
    };
    for (i, kind) in buttons.into_iter().enumerate() {
        if let Some(btn) = window.standardWindowButton(kind) {
            let next = NSPoint::new(start_x + (i as f64) * step, target_y.round());
            let cur = btn.frame().origin;
            if (cur.x - next.x).abs() > 0.25 || (cur.y - next.y).abs() > 0.25 {
                btn.setFrameOrigin(next);
            }
        }
    }
}

struct LayoutPreferences {
    library_width: f64,
    library_collapsed: bool,
    effective_rail: bool,
    queue_open: bool,
    room_open: bool,
    is_programmatic_layout: bool,
    has_laid_out: bool,
    last_split_w: f64,
    last_split_h: f64,
    lib_spring: SpringTrack,
    queue_spring: SpringTrack,
    link: Option<Retained<CADisplayLink>>,
    link_target: Option<Retained<PanelLinkTarget>>,
}

impl Drop for LayoutPreferences {
    fn drop(&mut self) {
        self.stop_link();
    }
}

impl LayoutPreferences {
    fn load() -> Self {
        let defaults = NSUserDefaults::standardUserDefaults();
        let lw = defaults.doubleForKey(ns_string!(PREF_LIB_WIDTH));
        let collapsed = defaults.boolForKey(ns_string!(PREF_LIB_COLLAPSED));
        let sanitized = sanitize_library_width(lw);
        let init_lib = if collapsed { RAIL_LIB_W } else { sanitized };
        Self {
            library_width: sanitized,
            library_collapsed: collapsed,
            effective_rail: collapsed,
            queue_open: false,
            room_open: false,
            is_programmatic_layout: false,
            has_laid_out: false,
            last_split_w: 0.0,
            last_split_h: 0.0,
            lib_spring: SpringTrack::settled(init_lib),
            queue_spring: SpringTrack::settled(0.0),
            link: None,
            link_target: None,
        }
    }

    fn stop_link(&mut self) {
        if let Some(link) = self.link.take() {
            link.invalidate();
            PANEL_LINK_RUNNING.store(false, Ordering::Relaxed);
        }
        self.link_target = None;
    }

    fn save(&self) {
        let defaults = NSUserDefaults::standardUserDefaults();
        defaults.setDouble_forKey(self.library_width, ns_string!(PREF_LIB_WIDTH));
        defaults.setBool_forKey(self.library_collapsed, ns_string!(PREF_LIB_COLLAPSED));
    }
}

pub struct SplitViewIvars {
    on_resize_subviews: RefCell<Option<Box<dyn Fn(bool)>>>,
}

define_class!(
    #[unsafe(super(NSSplitView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SplitViewIvars]
    pub struct AppSplitView;

    impl AppSplitView {
        #[unsafe(method(dividerThickness))]
        fn divider_thickness(&self) -> f64 {
            DIVIDER_W
        }

        #[unsafe(method(drawDividerInRect:))]
        fn draw_divider(&self, rect: NSRect) {
            color_divider().setFill();
            NSBezierPath::fillRect(rect);
        }

        #[unsafe(method(resizeSubviewsWithOldSize:))]
        fn resize_subviews_with_old_size(&self, old_size: NSSize) {
            let cur = self.bounds().size;
            let resized = (cur.width - old_size.width).abs() > 0.5
                || (cur.height - old_size.height).abs() > 0.5;
            if let Some(cb) = self.ivars().on_resize_subviews.borrow().as_ref() {
                cb(resized);
            }
        }
    }
);

impl AppSplitView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SplitViewIvars {
            on_resize_subviews: RefCell::new(None),
        });
        let sv: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        sv.setVertical(true);
        sv.setDividerStyle(objc2_app_kit::NSSplitViewDividerStyle::Thin);
        sv
    }
}

pub struct MainWindowIvars {
    on_layout: RefCell<Option<Box<dyn Fn()>>>,
    on_escape: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MainWindowIvars]
    pub struct MainWindow;

    impl MainWindow {
        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &objc2_app_kit::NSEvent) {
            let changed = theme::note_window_event(event);
            let _: () = unsafe { msg_send![super(self), sendEvent: event] };
            if changed {
                theme::redraw_responder_focus_ring(self.firstResponder().as_deref());
            }
        }

        #[unsafe(method(makeFirstResponder:))]
        fn make_first_responder(&self, responder: Option<&NSResponder>) -> bool {
            let ok: bool = unsafe { msg_send![super(self), makeFirstResponder: responder] };
            if let Some(cb) = self.ivars().on_layout.borrow().as_ref() {
                cb();
            }
            ok
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_escape.borrow().as_ref() {
                cb();
            }
        }
    }
);

pub struct WindowCoordinatorIvars {
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    on_resize: RefCell<Option<Box<dyn Fn()>>>,
    on_fullscreen_change: RefCell<Option<Box<dyn Fn(&NSWindow)>>>,
    on_reposition_lights: RefCell<Option<Box<dyn Fn(&NSWindow)>>>,
    on_split_dragged: RefCell<Option<Box<dyn Fn()>>>,
    on_appearance_changed: RefCell<Option<Box<dyn Fn()>>>,
    on_position_sheet: RefCell<Option<Box<dyn Fn(&NSWindow, NSRect) -> NSRect>>>,
    // Menu actions
    on_focus_search: RefCell<Option<Box<dyn Fn()>>>,
    on_toggle_library: RefCell<Option<Box<dyn Fn()>>>,
    on_disconnect: RefCell<Option<Box<dyn Fn()>>>,
    on_song_play_now: RefCell<Option<Box<dyn Fn()>>>,
    on_song_play_next: RefCell<Option<Box<dyn Fn()>>>,
    on_song_add_queue: RefCell<Option<Box<dyn Fn()>>>,
    on_song_remove_playlist: RefCell<Option<Box<dyn Fn()>>>,
    on_song_remove_queue: RefCell<Option<Box<dyn Fn()>>>,
    on_song_open_yt: RefCell<Option<Box<dyn Fn()>>>,
    on_song_add_to_playlist_idx: RefCell<Option<Box<dyn Fn(usize)>>>,
    on_song_new_playlist: RefCell<Option<Box<dyn Fn()>>>,
    on_validate_menu: RefCell<Option<Box<dyn Fn(&NSMenuItem) -> bool>>>,
    on_populate_add_submenu: RefCell<Option<Box<dyn Fn(&NSMenu)>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = WindowCoordinatorIvars]
    pub struct WindowCoordinator;

    unsafe impl NSObjectProtocol for WindowCoordinator {}

    unsafe impl NSWindowDelegate for WindowCoordinator {
        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _notification: &NSNotification) {
            if let Some(cb) = self.ivars().on_resize.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, notification: &NSNotification) {
            if let Some(win) = notification
                .object()
                .and_then(|o| o.downcast::<NSWindow>().ok())
                && let Some(cb) = self.ivars().on_reposition_lights.borrow().as_ref()
            {
                cb(&win);
            }
        }

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn window_did_enter_full_screen(&self, notification: &NSNotification) {
            if let Some(win) = notification
                .object()
                .and_then(|o| o.downcast::<NSWindow>().ok())
                && let Some(cb) = self.ivars().on_fullscreen_change.borrow().as_ref()
            {
                cb(&win);
            }
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn window_did_exit_full_screen(&self, notification: &NSNotification) {
            if let Some(win) = notification
                .object()
                .and_then(|o| o.downcast::<NSWindow>().ok())
                && let Some(cb) = self.ivars().on_fullscreen_change.borrow().as_ref()
            {
                cb(&win);
            }
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            NSApplication::sharedApplication(self.ivars().mtm).terminate(None);
        }

        #[unsafe(method(window:willPositionSheet:usingRect:))]
        fn window_will_position_sheet_using_rect(
            &self,
            _window: &NSWindow,
            sheet: &NSWindow,
            rect: NSRect,
        ) -> NSRect {
            let guard = self.ivars().on_position_sheet.borrow();
            if let Some(cb) = guard.as_ref() {
                cb(sheet, rect)
            } else {
                rect
            }
        }
    }

    unsafe impl NSSplitViewDelegate for WindowCoordinator {
        #[unsafe(method(splitView:canCollapseSubview:))]
        fn split_view_can_collapse_subview(
            &self,
            _split_view: &NSSplitView,
            _subview: &NSView,
        ) -> bool {
            false
        }

        #[unsafe(method(splitView:constrainMinCoordinate:ofSubviewAt:))]
        fn split_view_constrain_min_coordinate_of_subview_at(
            &self,
            split_view: &NSSplitView,
            proposed_minimum_position: f64,
            divider_index: isize,
        ) -> f64 {
            constrain_split_min(split_view, proposed_minimum_position, divider_index)
        }

        #[unsafe(method(splitView:constrainMaxCoordinate:ofSubviewAt:))]
        fn split_view_constrain_max_coordinate_of_subview_at(
            &self,
            split_view: &NSSplitView,
            proposed_maximum_position: f64,
            divider_index: isize,
        ) -> f64 {
            constrain_split_max(split_view, proposed_maximum_position, divider_index)
        }

        #[unsafe(method(splitView:effectiveRect:forDrawnRect:ofDividerAtIndex:))]
        fn split_view_effective_rect_for_drawn_rect_of_divider_at_index(
            &self,
            _split_view: &NSSplitView,
            proposed_effective_rect: NSRect,
            drawn_rect: NSRect,
            divider_index: isize,
        ) -> NSRect {
            // queue column is fixed width so its divider is not draggable
            if divider_index == 1 {
                return NSRect::ZERO;
            }
            let pad = (DIVIDER_DRAG_W - drawn_rect.size.width).max(0.0) * 0.5;
            let want_x = drawn_rect.origin.x - pad;
            let want_max = drawn_rect.origin.x + drawn_rect.size.width + pad;
            let x = proposed_effective_rect.origin.x.min(want_x);
            let max_x = (proposed_effective_rect.origin.x + proposed_effective_rect.size.width)
                .max(want_max);
            NSRect::new(
                NSPoint::new(x, drawn_rect.origin.y),
                NSSize::new((max_x - x).max(DIVIDER_DRAG_W), drawn_rect.size.height),
            )
        }

        #[unsafe(method(splitViewDidResizeSubviews:))]
        fn split_view_did_resize_subviews(&self, _notification: &NSNotification) {
            if let Some(cb) = self.ivars().on_split_dragged.borrow().as_ref() {
                cb();
            }
        }
    }

    unsafe impl NSMenuDelegate for WindowCoordinator {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            if let Some(cb) = self.ivars().on_populate_add_submenu.borrow().as_ref() {
                cb(menu);
            }
        }
    }

    unsafe impl NSMenuItemValidation for WindowCoordinator {
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, menu_item: &NSMenuItem) -> bool {
            if let Some(cb) = self.ivars().on_validate_menu.borrow().as_ref() {
                cb(menu_item)
            } else {
                true
            }
        }
    }

    impl WindowCoordinator {
        #[unsafe(method(accessibilityChanged:))]
        fn accessibility_changed(&self, _notification: &NSNotification) {
            if let Some(cb) = self.ivars().on_appearance_changed.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(menuConnectOrDisconnect:))]
        fn menu_connect_or_disconnect(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_disconnect.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(menuNewPlaylist:))]
        fn menu_new_playlist(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::OpenNewPlaylistSheet {
                source: NewPlaylistSource::Standalone,
            });
        }

        #[unsafe(method(menuFindSearch:))]
        fn menu_find_search(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_focus_search.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(menuToggleLibrary:))]
        fn menu_toggle_library(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_toggle_library.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(menuToggleQueue:))]
        fn menu_toggle_queue(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::ToggleQueue);
        }

        #[unsafe(method(menuToggleRoom:))]
        fn menu_toggle_room(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::ToggleRoom);
        }

        #[unsafe(method(menuHome:))]
        fn menu_home(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::SelectSidebar(SidebarSelection::Home));
        }

        #[unsafe(method(menuReload:))]
        fn menu_reload(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::Reload);
        }

        #[unsafe(method(menuBack:))]
        fn menu_back(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::CatalogBack);
        }

        #[unsafe(method(menuSongPlayNow:))]
        fn menu_song_play_now(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_song_play_now.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(menuSongPlayNext:))]
        fn menu_song_play_next(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_song_play_next.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(menuSongAddQueue:))]
        fn menu_song_add_queue(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_song_add_queue.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(menuSongRemovePlaylist:))]
        fn menu_song_remove_playlist(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_song_remove_playlist.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(menuSongRemoveQueue:))]
        fn menu_song_remove_queue(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_song_remove_queue.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(menuSongOpenYouTube:))]
        fn menu_song_open_youtube(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_song_open_yt.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(menuSongAddToPlaylistIdx:))]
        fn menu_song_add_to_playlist_idx(&self, sender: Option<&NSMenuItem>) {
            if let Some(item) = sender {
                if let Some(cb) = self.ivars().on_song_add_to_playlist_idx.borrow().as_ref() {
                    cb(item.tag() as usize);
                }
            }
        }

        #[unsafe(method(menuSongNewPlaylistWithSel:))]
        fn menu_song_new_playlist_with_sel(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_song_new_playlist.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(menuPlayPause:))]
        fn menu_play_pause(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::PlayPause);
        }

        #[unsafe(method(menuNext:))]
        fn menu_next(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::Next);
        }

        #[unsafe(method(menuPrevious:))]
        fn menu_previous(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::Previous);
        }

        #[unsafe(method(menuVolUp:))]
        fn menu_vol_up(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::AdjustVolume(0.05));
        }

        #[unsafe(method(menuVolDown:))]
        fn menu_vol_down(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::AdjustVolume(-0.05));
        }

        #[unsafe(method(menuToggleShuffle:))]
        fn menu_toggle_shuffle(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::ToggleShuffle);
        }

        #[unsafe(method(menuRepeatOff:))]
        fn menu_repeat_off(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::SetRepeat(RepeatMode::Off));
        }

        #[unsafe(method(menuRepeatAll:))]
        fn menu_repeat_all(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::SetRepeat(RepeatMode::All));
        }

        #[unsafe(method(menuRepeatOne:))]
        fn menu_repeat_one(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::SetRepeat(RepeatMode::One));
        }

        #[unsafe(method(menuClearQueue:))]
        fn menu_clear_queue(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::ClearQueue);
        }
    }
);

#[derive(Default)]
struct AppSnapshotForUi {
    write_enabled: bool,
    can_write: bool,
    account_connected: bool,
    account_signing_in: bool,
    channel_name: Option<String>,
    sidebar_is_playlist: bool,
    search_reloadable: bool,
    catalog_open: bool,
    playlist_writable: bool,
    queue_empty: bool,
    can_prev: bool,
    can_next: bool,
    shuffle: bool,
    repeat: RepeatMode,
    playing: bool,
    queue_open: bool,
    room_open: bool,
    can_open_room: bool,
    writable_playlists: Vec<(PlaylistId, String)>,
    pending_playlists: HashMap<PlaylistId, (String, bool)>, // title, was_removing
    last_account_gen: u64,
}

struct MenuHandles {
    connect_item: Retained<NSMenuItem>,
    new_playlist_item: Retained<NSMenuItem>,
    toggle_lib_item: Retained<NSMenuItem>,
    toggle_queue_item: Retained<NSMenuItem>,
    toggle_room_item: Retained<NSMenuItem>,
    add_to_playlist_item: Retained<NSMenuItem>,
    #[allow(dead_code)]
    add_to_playlist_submenu: Retained<NSMenu>,
    remove_playlist_item: Retained<NSMenuItem>,
    shuffle_item: Retained<NSMenuItem>,
    repeat_off_item: Retained<NSMenuItem>,
    repeat_all_item: Retained<NSMenuItem>,
    repeat_one_item: Retained<NSMenuItem>,
}

pub struct Ui {
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    window: Retained<MainWindow>,
    root_view: Retained<SurfaceView>,
    split_view: Retained<AppSplitView>,
    main_col: Retained<SurfaceView>,
    topbar: Rc<TopBar>,
    library: Rc<LibraryPanel>,
    main_panel: Rc<MainPanel>,
    queue_column: Rc<QueueColumn>,
    room: Rc<RoomPanel>,
    player_bar: Rc<PlayerBar>,
    now_playing_center: NowPlayingCenter,
    modal_host: Rc<MainPanelModalHost>,
    #[allow(dead_code)]
    popover: Rc<AddToPlaylistPopover>,
    suggestions: Rc<SuggestionsOverlay>,
    coordinator: Retained<WindowCoordinator>,
    layout_prefs: Rc<RefCell<LayoutPreferences>>,
    apply_layout: RefCell<Option<Rc<dyn Fn(LayoutMode)>>>,
    cont_hook: Rc<RefCell<ContinuationHookState>>,
    remove_modal: Rc<RefCell<Option<RemoveConfirmState>>>,
    local_modal: Rc<RefCell<LocalModalState>>,
    snapshot: Rc<RefCell<AppSnapshotForUi>>,
    room_return_focus: RefCell<Option<Weak<NSResponder>>>,
    flight: Rc<FlightController>,
    art_cache: ArtCache,
    accent: AccentController,
    last_progress: Cell<Option<(u64, Option<f64>)>>,
    menus: MenuHandles,
}

impl Ui {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        app: Rc<RefCell<App>>,
    ) -> Self {
        let dark = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua });
        if let Some(ref d) = dark {
            NSApplication::sharedApplication(mtm).setAppearance(Some(d));
        }

        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView;
        let rect = NSRect::new(
            NSPoint::new(100.0, 100.0),
            NSSize::new(DEFAULT_WIN_W, DEFAULT_WIN_H),
        );
        let alloc = MainWindow::alloc(mtm).set_ivars(MainWindowIvars {
            on_layout: RefCell::new(None),
            on_escape: RefCell::new(None),
        });
        let window: Retained<MainWindow> = unsafe {
            msg_send![
                super(alloc),
                initWithContentRect: rect,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ]
        };
        window.setMinSize(NSSize::new(MIN_WIN_W, MIN_WIN_H));
        window.setTitlebarAppearsTransparent(true);
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setBackgroundColor(Some(&color_base()));
        unsafe { window.setReleasedWhenClosed(false) };
        if let Some(ref d) = dark {
            window.setAppearance(Some(d));
        }
        window.setFrameAutosaveName(ns_string!("yt-rust.mainWindow"));

        let root_view = SurfaceView::new(mtm);
        root_view.set_background(Some(color_base()));
        root_view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let init_content_bounds = window
            .contentView()
            .map(|v| v.bounds())
            .unwrap_or_else(|| NSRect::new(NSPoint::ZERO, NSSize::new(DEFAULT_WIN_W, DEFAULT_WIN_H)));
        root_view.setFrame(NSRect::new(NSPoint::ZERO, init_content_bounds.size));
        window.setContentView(Some(&root_view));

        let art_cache = ArtCache::new(mtm);
        let accent = AccentController::new(&art_cache);
        let layout_prefs = Rc::new(RefCell::new(LayoutPreferences::load()));
        let cont_hook = Rc::new(RefCell::new(ContinuationHookState::default()));
        let remove_modal: Rc<RefCell<Option<RemoveConfirmState>>> = Rc::new(RefCell::new(None));
        let local_modal: Rc<RefCell<LocalModalState>> =
            Rc::new(RefCell::new(LocalModalState::None));
        let snapshot: Rc<RefCell<AppSnapshotForUi>> =
            Rc::new(RefCell::new(AppSnapshotForUi::default()));

        let coordinator: Retained<WindowCoordinator> = unsafe {
            msg_send![
                super(WindowCoordinator::alloc(mtm).set_ivars(WindowCoordinatorIvars {
                    mtm,
                    send: send.clone(),
                    on_resize: RefCell::new(None),
                    on_fullscreen_change: RefCell::new(None),
                    on_reposition_lights: RefCell::new(None),
                    on_split_dragged: RefCell::new(None),
                    on_appearance_changed: RefCell::new(None),
                    on_position_sheet: RefCell::new(None),
                    on_focus_search: RefCell::new(None),
                    on_toggle_library: RefCell::new(None),
                    on_disconnect: RefCell::new(None),
                    on_song_play_now: RefCell::new(None),
                    on_song_play_next: RefCell::new(None),
                    on_song_add_queue: RefCell::new(None),
                    on_song_remove_playlist: RefCell::new(None),
                    on_song_remove_queue: RefCell::new(None),
                    on_song_open_yt: RefCell::new(None),
                    on_song_add_to_playlist_idx: RefCell::new(None),
                    on_song_new_playlist: RefCell::new(None),
                    on_validate_menu: RefCell::new(None),
                    on_populate_add_submenu: RefCell::new(None),
                })),
                init
            ]
        };
        let win_del: &ProtocolObject<dyn NSWindowDelegate> =
            ProtocolObject::from_ref(&*coordinator);
        window.setDelegate(Some(win_del));

        let popover = Rc::new(AddToPlaylistPopover::new(mtm, send.clone(), art_cache.clone()));
        let suggestions = Rc::new(SuggestionsOverlay::new(mtm, send.clone(), art_cache.clone()));

        let player_bar_holder: Rc<RefCell<Option<Rc<PlayerBar>>>> = Rc::new(RefCell::new(None));
        let room_holder: Rc<RefCell<Option<Rc<RoomPanel>>>> = Rc::new(RefCell::new(None));
        let snap_for_toast = snapshot.clone();
        let on_toast: Rc<dyn Fn(&str)> = {
            let holder = player_bar_holder.clone();
            let r_holder = room_holder.clone();
            Rc::new(move |text: &str| {
                if snap_for_toast.borrow().room_open {
                    if let Some(r) = r_holder.borrow().as_ref() {
                        r.show_toast(text);
                    }
                } else if let Some(pb) = holder.borrow().as_ref() {
                    pb.show_toast(text);
                }
                announce_text(text);
            })
        };

        let modal_host_holder: Rc<RefCell<Option<Rc<MainPanelModalHost>>>> =
            Rc::new(RefCell::new(None));

        let on_request_remove: Rc<dyn Fn(RemoveConfirmState)> = {
            let rem_ref = remove_modal.clone();
            let app_ref = app.clone();
            let mh_holder = modal_host_holder.clone();
            let loc_ref = local_modal.clone();
            Rc::new(move |state| {
                *rem_ref.borrow_mut() = Some(state.clone());
                if let Some(mh) = mh_holder.borrow().as_ref() {
                    mh.render(&app_ref.borrow(), Some(&state), *loc_ref.borrow());
                }
            })
        };

        let on_request_disconnect: Rc<dyn Fn()> = {
            let loc_ref = local_modal.clone();
            let rem_ref = remove_modal.clone();
            let app_ref = app.clone();
            let mh_holder = modal_host_holder.clone();
            Rc::new(move || {
                *loc_ref.borrow_mut() = LocalModalState::Disconnect;
                if let Some(mh) = mh_holder.borrow().as_ref() {
                    mh.render(&app_ref.borrow(), rem_ref.borrow().as_ref(), LocalModalState::Disconnect);
                }
            })
        };

        let on_close_local: Rc<dyn Fn()> = {
            let rem_ref = remove_modal.clone();
            let loc_ref = local_modal.clone();
            let app_ref = app.clone();
            let mh_holder = modal_host_holder.clone();
            Rc::new(move || {
                *rem_ref.borrow_mut() = None;
                *loc_ref.borrow_mut() = LocalModalState::None;
                if let Some(mh) = mh_holder.borrow().as_ref() {
                    mh.render(&app_ref.borrow(), None, LocalModalState::None);
                }
            })
        };

        let main_panel = Rc::new(MainPanel::new(
            mtm,
            send.clone(),
            art_cache.clone(),
            on_toast.clone(),
            on_request_remove.clone(),
        ));
        main_panel.view.set_background(None);
        main_panel.view.set_corner_radius(0.0);
        main_panel.install_scroll_continuation_hook(&cont_hook);

        let modal_host = Rc::new(MainPanelModalHost::new(
            mtm,
            send.clone(),
            on_close_local,
        ));
        main_panel.view.addSubview(&modal_host.scrim);
        *modal_host_holder.borrow_mut() = Some(modal_host.clone());

        let topbar = Rc::new(TopBar::new(
            mtm,
            send.clone(),
            {
                let mp = main_panel.clone();
                move || mp.focus_table_and_select_first()
            },
        ));

        let main_col = SurfaceView::new(mtm);
        main_col.set_background(None);
        main_col.set_corner_radius(0.0);
        main_col.set_blocks_window_drag(true);
        main_col.addSubview(&topbar.view);
        main_col.addSubview(&main_panel.view);

        let on_add_to_playlist: Rc<dyn Fn(Vec<Song>, &NSView)> = {
            let pop = popover.clone();
            let app_ref = app.clone();
            Rc::new(move |songs, anchor| {
                let playlists: Vec<crate::app::PlaylistSummary> = app_ref
                    .borrow()
                    .writable_playlists()
                    .into_iter()
                    .cloned()
                    .collect();
                let edge = if anchor
                    .accessibilityIdentifier()
                    .is_some_and(|s| s.to_string() == "bar.add")
                {
                    NSRectEdge::MaxY
                } else {
                    NSRectEdge::MinX
                };
                pop.show(songs, playlists, anchor, edge, Some(anchor));
            })
        };
        main_panel.set_on_add_to_playlist(on_add_to_playlist.clone());
        main_panel.set_on_announce(announce_text);
        {
            let tb_s = topbar.clone();
            main_panel.set_on_header_scrolled(move |scrolled| tb_s.set_header_scrolled(scrolled));
        }
        {
            let tb_f = topbar.clone();
            main_panel.set_on_focus_search(move || tb_f.focus_search());
        }

        let queue_column = Rc::new(QueueColumn::new(
            mtm,
            send.clone(),
            art_cache.clone(),
            Rc::new(|text: &str| announce_text(text)),
        ));
        let room = Rc::new(RoomPanel::new(
            mtm,
            send.clone(),
            art_cache.clone(),
            on_add_to_playlist.clone(),
        ));
        *room_holder.borrow_mut() = Some(room.clone());

        let player_bar = Rc::new(PlayerBar::new(
            mtm,
            send.clone(),
            art_cache.clone(),
            on_add_to_playlist,
        ));
        *player_bar_holder.borrow_mut() = Some(player_bar.clone());

        let now_playing_center = NowPlayingCenter::new(mtm, send.clone(), art_cache.clone());

        let split_view = AppSplitView::new(mtm);

        // Library toggle callback
        let library_holder: Rc<RefCell<Option<Rc<LibraryPanel>>>> = Rc::new(RefCell::new(None));
        let split_relayout_holder: Rc<RefCell<Option<Rc<dyn Fn(LayoutMode)>>>> =
            Rc::new(RefCell::new(None));

        let on_toggle_collapse: Rc<dyn Fn()> = {
            let lp = layout_prefs.clone();
            let relayout = split_relayout_holder.clone();
            Rc::new(move || {
                {
                    let mut p = lp.borrow_mut();
                    p.library_collapsed = !p.library_collapsed;
                    p.save();
                }
                if let Some(cb) = relayout.borrow().as_ref() {
                    cb(LayoutMode::Normal);
                }
            })
        };

        let library = Rc::new(LibraryPanel::new(
            mtm,
            send.clone(),
            art_cache.clone(),
            {
                let cb = on_toggle_collapse.clone();
                move || cb()
            },
            on_request_disconnect.clone(),
        ));
        *library_holder.borrow_mut() = Some(library.clone());

        split_view.addSubview(&library.view);
        split_view.addSubview(&main_col);
        split_view.addSubview(&queue_column.view);
        queue_column.view.setHidden(true);
        let split_del: &ProtocolObject<dyn NSSplitViewDelegate> =
            ProtocolObject::from_ref(&*coordinator);
        split_view.setDelegate(Some(split_del));

        root_view.addSubview(&split_view);
        root_view.addSubview(&room.view);
        room.view.setHidden(true);
        root_view.addSubview(&player_bar.view);
        root_view.addSubview(&suggestions.view);

        let menus = build_main_menu(mtm, &coordinator);

        let flight = {
            let bar_btn_w = Weak::from_retained(&player_bar.artwork_button);
            let room_btn_w = Weak::from_retained(&room.artwork_btn);
            let bar_set_flying: Rc<dyn Fn(bool)> = Rc::new(move |hidden| {
                if let Some(btn) = bar_btn_w.load() {
                    btn.set_flying_hidden(hidden);
                }
            });
            let room_set_flying: Rc<dyn Fn(bool)> = Rc::new(move |hidden| {
                if let Some(btn) = room_btn_w.load() {
                    btn.set_flying_hidden(hidden);
                }
            });
            let root_ns: &NSView = &root_view;
            let split_ns: &NSView = &split_view;
            let lib_ns: &NSView = &library.view;
            let mc_ns: &NSView = &main_col;
            let room_ns: &NSView = &room.view;
            let info_ns: &NSView = &room.info_view;
            let close_ns: &NSView = &room.close_btn;
            let room_art_btn_ns: &NSView = &room.artwork_btn;
            let bar_art_btn_ns: &NSView = &player_bar.artwork_button;
            Rc::new(FlightController::new(FlightTargets {
                root_view: Weak::new(root_ns),
                split_view: Weak::new(split_ns),
                lib_view: Weak::new(lib_ns),
                main_col: Weak::new(mc_ns),
                room_view: Weak::new(room_ns),
                room_info_view: Weak::new(info_ns),
                room_close_btn: Weak::new(close_ns),
                room_art_btn: Weak::new(room_art_btn_ns),
                room_art: Weak::new(room.artwork_btn.art()),
                bar_art_btn: Weak::new(bar_art_btn_ns),
                bar_art: Weak::new(player_bar.artwork_button.art()),
                set_bar_flying: bar_set_flying,
                set_room_flying: room_set_flying,
            }))
        };
        {
            let fl = flight.clone();
            room.artwork_btn.art().set_on_image(move |img| {
                fl.update_cover_image(img);
            });
        }

        let ui = Self {
            mtm,
            send,
            window,
            root_view,
            split_view,
            main_col,
            topbar,
            library,
            main_panel,
            queue_column,
            room,
            player_bar,
            now_playing_center,
            modal_host,
            popover,
            suggestions,
            coordinator,
            layout_prefs,
            apply_layout: RefCell::new(None),
            cont_hook,
            remove_modal,
            local_modal,
            snapshot,
            room_return_focus: RefCell::new(None),
            flight,
            art_cache,
            accent,
            last_progress: Cell::new(None),
            menus,
        };

        {
            let mp = ui.main_panel.clone();
            let queue = ui.queue_column.clone();
            let room = ui.room.clone();
            let pb = ui.player_bar.clone();
            ui.accent.set_on_change(Rc::new(move || {
                mp.sync_accent();
                queue.sync_accent();
                room.sync_accent();
                pb.sync_accent();
            }));
        }

        ui.wire_layout_and_callbacks(
            app,
            split_relayout_holder,
            on_toggle_collapse,
            on_request_disconnect,
            on_toast,
        );
        ui.setup_tab_order();
        ui.layout_all();
        ui
    }

    fn wire_layout_and_callbacks(
        &self,
        app: Rc<RefCell<App>>,
        split_relayout_holder: Rc<RefCell<Option<Rc<dyn Fn(LayoutMode)>>>>,
        on_toggle_collapse: Rc<dyn Fn()>,
        on_request_disconnect: Rc<dyn Fn()>,
        on_toast: Rc<dyn Fn(&str)>,
    ) {
        let win_w = Weak::from_retained(&self.window);
        let root_w = Weak::from_retained(&self.root_view);
        let sv_w = Weak::from_retained(&self.split_view);
        let mc_w = Weak::from_retained(&self.main_col);
        let tb = self.topbar.clone();
        let lib = self.library.clone();
        let mp = self.main_panel.clone();
        let qc = self.queue_column.clone();
        let rm = self.room.clone();
        let pb = self.player_bar.clone();
        let mh = self.modal_host.clone();
        let sug = self.suggestions.clone();
        let lp = self.layout_prefs.clone();
        let fl = self.flight.clone();
        let mtm = self.mtm;

        let in_layout = Rc::new(Cell::new(false));
        let apply_layout_holder: Rc<RefCell<Option<Rc<dyn Fn(LayoutMode)>>>> =
            Rc::new(RefCell::new(None));
        let apply_layout: Rc<dyn Fn(LayoutMode)> = {
            let win_l = win_w.clone();
            let self_holder = apply_layout_holder.clone();
            Rc::new(move |mode: LayoutMode| {
                if in_layout.get() {
                    return;
                }
                in_layout.set(true);
                let (Some(root), Some(sv), Some(mc)) = (root_w.load(), sv_w.load(), mc_w.load()) else {
                    in_layout.set(false);
                    return;
                };
                let bounds = root.bounds();
                let w = bounds.size.width;
                let h = bounds.size.height;
                if w <= 0.0 || h <= 0.0 {
                    in_layout.set(false);
                    return;
                }
                let split_h = (h - PLAYER_BAR_H).max(0.0);
                let split_w = w;
                let win_opt = win_l.load();
                let full_screen = win_opt
                    .as_ref()
                    .is_some_and(|win| win.styleMask().contains(NSWindowStyleMask::FullScreen));

                let (
                    lib_w,
                    main_w,
                    queue_w,
                    show_queue,
                    rail,
                    r_open,
                    height_changed,
                    need_link,
                ) = {
                    let mut prefs = lp.borrow_mut();
                    prefs.is_programmatic_layout = true;
                    let q_open = prefs.queue_open;
                    let r_open = prefs.room_open;
                    let size_changed = prefs.has_laid_out
                        && (split_w - prefs.last_split_w).abs() > 0.5;
                    let height_changed = !prefs.has_laid_out
                        || (split_h - prefs.last_split_h).abs() > 0.5;
                    let (target_lw, _target_mw, target_qw, target_rail) = compute_split_widths(
                        split_w,
                        prefs.library_collapsed,
                        prefs.library_width,
                        q_open,
                    );
                    let now = Instant::now();
                    let snap = mode == LayoutMode::Snap
                        || size_changed
                        || full_screen
                        || motion::reduce_motion()
                        || !prefs.has_laid_out;
                    let (cur_lw, lib_moving) = if snap {
                        prefs.lib_spring.snap(target_lw);
                        (target_lw, false)
                    } else {
                        if r_open {
                            prefs.lib_spring.snap(target_lw);
                        } else {
                            prefs.lib_spring.set_target(target_lw, now, true);
                        }
                        if mode == LayoutMode::Tick {
                            prefs.lib_spring.advance(now)
                        } else {
                            let s = prefs.lib_spring.sample(now);
                            (s.value, prefs.lib_spring.active)
                        }
                    };
                    let (cur_qw, queue_moving) = if snap {
                        prefs.queue_spring.snap(target_qw);
                        (target_qw, false)
                    } else {
                        prefs.queue_spring.set_target(target_qw, now, true);
                        if mode == LayoutMode::Tick {
                            prefs.queue_spring.advance(now)
                        } else {
                            let s = prefs.queue_spring.sample(now);
                            (s.value, prefs.queue_spring.active)
                        }
                    };
                    prefs.has_laid_out = true;
                    prefs.last_split_w = split_w;
                    prefs.last_split_h = split_h;
                    let animating = lib_moving || queue_moving;
                    if !animating {
                        prefs.stop_link();
                    }
                    let rail = rail_for_width(cur_lw, target_rail, prefs.effective_rail, lib_moving);
                    prefs.effective_rail = rail;
                    // whole pixels keep moving text sharp and make every width change a visible one
                    let scale = win_opt.as_ref().map_or(2.0, |win| win.backingScaleFactor());
                    let to_pixel = |v: f64| (v.max(0.0) * scale).round() / scale;
                    let (draw_lw, draw_qw) = (to_pixel(cur_lw), to_pixel(cur_qw));
                    let show_queue = draw_qw > 0.0;
                    let dividers = if show_queue {
                        DIVIDER_W * 2.0
                    } else {
                        DIVIDER_W
                    };
                    let main_w = (split_w - dividers - draw_lw - draw_qw).max(0.0);
                    (
                        draw_lw,
                        main_w,
                        draw_qw,
                        show_queue,
                        rail,
                        r_open,
                        height_changed,
                        animating && prefs.link.is_none(),
                    )
                };

                if mode != LayoutMode::Tick || height_changed {
                    pb.layout(w);
                    pb.view.setFrame(NSRect::new(
                        NSPoint::new(0.0, split_h),
                        NSSize::new(w, PLAYER_BAR_H),
                    ));
                    sv.setFrame(NSRect::new(
                        NSPoint::ZERO,
                        NSSize::new(split_w, split_h),
                    ));
                }

                let prev_lib_w = lib.view.frame().size.width;
                let prev_main_w = mc.frame().size.width;
                let prev_queue_hidden = qc.view.isHidden();
                // hide the sidebar and main column while the room covers them so nothing beneath takes clicks, focus, or VoiceOver
                lib.view.setHidden(r_open);
                mc.setHidden(r_open);

                lib.set_rail_mode(rail);
                lib.view.setFrame(NSRect::new(
                    NSPoint::ZERO,
                    NSSize::new(lib_w, split_h),
                ));
                mc.setFrame(NSRect::new(
                    NSPoint::new(lib_w + DIVIDER_W, 0.0),
                    NSSize::new(main_w, split_h),
                ));
                if !r_open && (mode != LayoutMode::Tick || prev_main_w != main_w || height_changed) {
                    tb.layout(main_w);
                    mp.view.setFrame(NSRect::new(
                        NSPoint::new(0.0, TOOLBAR_H),
                        NSSize::new(main_w, (split_h - TOOLBAR_H).max(0.0)),
                    ));
                }
                if show_queue {
                    qc.view.setHidden(false);
                    qc.view.setFrame(NSRect::new(
                        NSPoint::new(lib_w + DIVIDER_W + main_w + DIVIDER_W, 0.0),
                        NSSize::new(queue_w, split_h),
                    ));
                } else {
                    qc.view.setHidden(true);
                }
                if prev_lib_w != lib_w
                    || prev_main_w != main_w
                    || prev_queue_hidden == show_queue
                {
                    sv.setNeedsDisplay(true);
                }

                if r_open {
                    let room_w = if show_queue {
                        (split_w - queue_w - DIVIDER_W).max(0.0)
                    } else {
                        split_w
                    };
                    rm.view.setHidden(false);
                    rm.view.set_right_hairline(show_queue);
                    rm.view.setFrame(NSRect::new(
                        NSPoint::ZERO,
                        NSSize::new(room_w, split_h),
                    ));
                    rm.layout();
                } else {
                    rm.view.setHidden(true);
                }

                if !r_open {
                    if mode != LayoutMode::Tick || prev_lib_w != lib_w || height_changed {
                        lib.layout();
                    }
                    if mode != LayoutMode::Tick || prev_main_w != main_w || height_changed {
                        mp.layout();
                        mh.layout();
                        sug.layout_below(tb.search_box_view(), &root);
                    }
                }
                if show_queue && (mode != LayoutMode::Tick || height_changed || prev_queue_hidden) {
                    qc.layout();
                }
                if let Some(win) = win_opt {
                    position_traffic_lights(&win, rail);
                }
                fl.retarget();

                if need_link {
                    let holder = self_holder.clone();
                    let target = PanelLinkTarget::alloc(mtm).set_ivars(PanelLinkTargetIvars {
                        on_tick: RefCell::new(Some(Rc::new(move || {
                            if let Some(cb) = holder.borrow().as_ref() {
                                cb(LayoutMode::Tick);
                            }
                        }))),
                    });
                    let target: Retained<PanelLinkTarget> = unsafe { msg_send![super(target), init] };
                    let target_obj: &AnyObject = unsafe {
                        &*(&*target as *const PanelLinkTarget as *const AnyObject)
                    };
                    let link = unsafe {
                        root.displayLinkWithTarget_selector(target_obj, sel!(tick:))
                    };
                    unsafe {
                        link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes);
                    }
                    PANEL_LINK_RUNNING.store(true, Ordering::Relaxed);
                    let mut prefs = lp.borrow_mut();
                    prefs.link_target = Some(target);
                    prefs.link = Some(link);
                }

                lp.borrow_mut().is_programmatic_layout = false;
                in_layout.set(false);
            })
        };

        *apply_layout_holder.borrow_mut() = Some(apply_layout.clone());
        *self.apply_layout.borrow_mut() = Some(apply_layout.clone());
        *split_relayout_holder.borrow_mut() = Some(apply_layout.clone());
        {
            let cb = apply_layout.clone();
            *self.split_view.ivars().on_resize_subviews.borrow_mut() =
                Some(Box::new(move |resized| {
                    cb(if resized {
                        LayoutMode::Snap
                    } else {
                        LayoutMode::Normal
                    });
                }));
        }
        {
            let cb = apply_layout.clone();
            *self.coordinator.ivars().on_resize.borrow_mut() =
                Some(Box::new(move || cb(LayoutMode::Snap)));
        }
        {
            let cb = apply_layout.clone();
            let lp_f = self.layout_prefs.clone();
            *self.coordinator.ivars().on_fullscreen_change.borrow_mut() =
                Some(Box::new(move |win| {
                    cb(LayoutMode::Snap);
                    position_traffic_lights(win, lp_f.borrow().effective_rail);
                }));
        }
        {
            let lp_l = self.layout_prefs.clone();
            *self.coordinator.ivars().on_reposition_lights.borrow_mut() =
                Some(Box::new(move |win| {
                    position_traffic_lights(win, lp_l.borrow().effective_rail);
                }));
        }
        {
            let mp_pos = self.main_panel.clone();
            *self.coordinator.ivars().on_position_sheet.borrow_mut() =
                Some(Box::new(move |sheet, _rect| {
                    let mp_win = mp_pos.view.convertRect_toView(mp_pos.view.bounds(), None);
                    let sheet_w = sheet.frame().size.width;
                    let right_limit = mp_win.origin.x + mp_win.size.width;
                    let half_w = sheet_w * 0.5;
                    let mut center_x = mp_win.origin.x + mp_win.size.width * 0.5;
                    if center_x + half_w > right_limit {
                        center_x = (right_limit - half_w).max(half_w);
                    }
                    let attach_y = mp_win.origin.y + mp_win.size.height;
                    NSRect::new(
                        NSPoint::new(center_x - mp_win.size.width * 0.5, attach_y),
                        NSSize::new(mp_win.size.width, 0.0),
                    )
                }));
        }
        {
            let tb_w = self.topbar.clone();
            *self.window.ivars().on_layout.borrow_mut() = Some(Box::new(move || {
                tb_w.update_focus_ring();
            }));
        }
        {
            let sug = self.suggestions.clone();
            let app_ref = app.clone();
            let tb_s = self.topbar.clone();
            let mp_s = self.main_panel.clone();
            let send_s = self.send.clone();
            let field_w = Weak::from_retained(&self.topbar.search_field);
            self.topbar.set_suggestion_handlers(SearchHandlers {
                on_text_change: Box::new({
                    let sug = sug.clone();
                    let app_ref = app_ref.clone();
                    let send_c = send_s.clone();
                    move |txt| {
                        send_c(Message::UpdateSearchInput(txt.clone()));
                        sug.update_for_query(&txt, &app_ref.borrow());
                    }
                }),
                on_open: Box::new({
                    let sug = sug.clone();
                    let app_ref = app_ref.clone();
                    let field_w = field_w.clone();
                    move || {
                        if let Some(field) = field_w.load() {
                            let q = field.stringValue().to_string();
                            sug.open_for_query(&q, &app_ref.borrow(), false);
                        }
                    }
                }),
                on_close: Box::new({
                    let sug = sug.clone();
                    move || sug.close()
                }),
                on_escape: Box::new({
                    let sug = sug.clone();
                    move || {
                        if sug.is_open() {
                            sug.close();
                            true
                        } else {
                            false
                        }
                    }
                }),
                on_submit: Box::new({
                    let sug = sug.clone();
                    let send_sub = send_s.clone();
                    move |query| {
                        if !sug.submit_selected() {
                            send_sub(Message::SubmitSearch(query));
                        }
                    }
                }),
                on_arrow_down: Box::new({
                    let sug = sug.clone();
                    let app_ref = app_ref.clone();
                    let mp_d = mp_s.clone();
                    let field_w = field_w.clone();
                    move || {
                        if sug.is_open() {
                            let _ = sug.move_selection(1);
                        } else if let Some(field) = field_w.load() {
                            let q = field.stringValue().to_string();
                            if !sug.open_for_query(&q, &app_ref.borrow(), true) {
                                mp_d.focus_table_and_select_first();
                            }
                        }
                    }
                }),
                on_arrow_up: Box::new({
                    let sug = sug.clone();
                    move || sug.move_selection(-1)
                }),
            });
            let modal_b = self.modal_host.clone();
            let pop_b = self.popover.clone();
            let snap_b = self.snapshot.clone();
            let sug_click = sug.clone();
            let app_click = app_ref.clone();
            let field_click = field_w.clone();
            self.suggestions.install_event_monitor(
                &self.window,
                self.topbar.search_box_view(),
                Rc::new(move || {
                    modal_b.is_open() || pop_b.is_open() || snap_b.borrow().room_open
                }),
                Rc::new(move || {
                    if let Some(field) = field_click.load() {
                        let q = field.stringValue().to_string();
                        sug_click.open_for_query(&q, &app_click.borrow(), false);
                    }
                }),
                Rc::new(move || tb_s.focus_search()),
            );
        }
        {
            let snap_esc = self.snapshot.clone();
            let modal_esc = self.modal_host.clone();
            let pop_esc = self.popover.clone();
            let send_esc = self.send.clone();
            *self.window.ivars().on_escape.borrow_mut() = Some(Box::new(move || {
                if modal_esc.is_open() || pop_esc.is_open() {
                    return;
                }
                if snap_esc.borrow().room_open {
                    send_esc(Message::SetRoomOpen(false));
                }
            }));
        }
        {
            let lp_d = self.layout_prefs.clone();
            let lib_d = self.library.clone();
            let mc_d = Weak::from_retained(&self.main_col);
            let tb_d = self.topbar.clone();
            let mp_d = self.main_panel.clone();
            let qc_d = self.queue_column.clone();
            let mh_d = self.modal_host.clone();
            let sug_d = self.suggestions.clone();
            let root_d = Weak::from_retained(&self.root_view);
            let win_d = win_w.clone();
            let mtm = self.mtm;
            *self.coordinator.ivars().on_split_dragged.borrow_mut() = Some(Box::new(move || {
                if !NSApplication::sharedApplication(mtm).currentEvent().is_some_and(|e|
                    e.r#type() == objc2_app_kit::NSEventType::LeftMouseDragged
                ) {
                    return;
                }
                let mut prefs = lp_d.borrow_mut();
                if prefs.is_programmatic_layout || prefs.room_open {
                    return;
                }
                prefs.stop_link();
                let lw = lib_d.view.frame().size.width;
                if lw < RAIL_SWITCH_W {
                    prefs.library_collapsed = true;
                    prefs.effective_rail = true;
                    prefs.lib_spring.snap(RAIL_LIB_W);
                } else {
                    prefs.library_collapsed = false;
                    prefs.effective_rail = false;
                    let clamped = lw.clamp(MIN_LIB_W, MAX_LIB_W);
                    prefs.library_width = clamped;
                    prefs.lib_spring.snap(clamped);
                }
                let target_qw = if prefs.queue_open { QUEUE_COL_W } else { 0.0 };
                prefs.queue_spring.snap(target_qw);
                prefs.save();
                let rail = prefs.effective_rail;
                drop(prefs);
                lib_d.set_rail_mode(rail);
                lib_d.layout();
                if let Some(mc) = mc_d.load() {
                    let main_w = mc.bounds().size.width;
                    let main_h = mc.bounds().size.height;
                    tb_d.layout(main_w);
                    mp_d.view.setFrame(NSRect::new(
                        NSPoint::new(0.0, TOOLBAR_H),
                        NSSize::new(main_w, (main_h - TOOLBAR_H).max(0.0)),
                    ));
                }
                mp_d.layout();
                qc_d.layout();
                mh_d.layout();
                if let Some(root) = root_d.load() {
                    sug_d.layout_below(tb_d.search_box_view(), &root);
                }
                if let Some(w) = win_d.load() {
                    position_traffic_lights(&w, rail);
                }
            }));
        }

        // Accessibility display options observer (Increase Contrast / Reduce Motion)
        {
            let app_ref = app.clone();
            let sv_a = Weak::from_retained(&self.split_view);
            let tb_a = self.topbar.clone();
            let lib_a = self.library.clone();
            let mp_a = self.main_panel.clone();
            let qc_a = self.queue_column.clone();
            let rm_a = self.room.clone();
            let pb_a = self.player_bar.clone();
            let ch_a = self.cont_hook.clone();
            let cb_a = apply_layout.clone();
            *self.coordinator.ivars().on_appearance_changed.borrow_mut() =
                Some(Box::new(move || {
                    if motion::reduce_motion() {
                        cb_a(LayoutMode::Snap);
                    }
                    let app = app_ref.borrow();
                    if let Some(sv) = sv_a.load() {
                        sv.setNeedsDisplay(true);
                    }
                    tb_a.render(&app);
                    lib_a.render(&app);
                    mp_a.render(&app, &ch_a);
                    qc_a.render(&app);
                    rm_a.render(&app);
                    pb_a.render(&app);
                }));
            unsafe {
                NSWorkspace::sharedWorkspace()
                    .notificationCenter()
                    .addObserver_selector_name_object(
                        &*self.coordinator,
                        sel!(accessibilityChanged:),
                        Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
                        None,
                    );
            }
        }

        // Menu callbacks
        {
            let tb_f = self.topbar.clone();
            *self.coordinator.ivars().on_focus_search.borrow_mut() =
                Some(Box::new(move || tb_f.focus_search()));
        }
        {
            let cb = on_toggle_collapse;
            *self.coordinator.ivars().on_toggle_library.borrow_mut() =
                Some(Box::new(move || cb()));
        }
        {
            let snap = self.snapshot.clone();
            let send = self.send.clone();
            let disc = on_request_disconnect;
            *self.coordinator.ivars().on_disconnect.borrow_mut() = Some(Box::new(move || {
                if snap.borrow().account_connected {
                    disc();
                } else {
                    send(Message::StartSignIn);
                }
            }));
        }

        // Song menu callbacks
        {
            let mp_s = self.main_panel.clone();
            let np_for_focus = self.queue_column.clone();
            let win_s = win_w.clone();
            let send = self.send.clone();
            let is_queue_focused = move || {
                win_s.load().is_some_and(|w| {
                    w.firstResponder().is_some_and(|fr| {
                        Retained::as_ptr(&fr) as usize
                            == Retained::as_ptr(&np_for_focus.queue_table) as usize
                    })
                })
            };

            let iqf = is_queue_focused.clone();
            let mp1 = mp_s.clone();
            let np1 = self.queue_column.clone();
            let send1 = send.clone();
            *self.coordinator.ivars().on_song_play_now.borrow_mut() = Some(Box::new(move || {
                if iqf() {
                    let (ids, _) = np1.selected_queue_entries();
                    if let Some(id) = ids.first().copied() {
                        send1(Message::PlayQueueEntry(id));
                    }
                } else {
                    let songs = mp1.selected_songs();
                    if songs.is_empty() {
                        objc2_app_kit::NSBeep();
                    } else {
                        send1(Message::PlayNow(songs));
                    }
                }
            }));

            let iqf2 = is_queue_focused.clone();
            let mp2 = mp_s.clone();
            let np2 = self.queue_column.clone();
            let send2 = send.clone();
            let toast2 = on_toast.clone();
            *self.coordinator.ivars().on_song_play_next.borrow_mut() = Some(Box::new(move || {
                let songs = if iqf2() {
                    np2.selected_queue_entries().1
                } else {
                    mp2.selected_songs()
                };
                if !songs.is_empty() {
                    send2(Message::PlayNext(songs));
                    toast2("Playing next");
                }
            }));

            let iqf3 = is_queue_focused.clone();
            let mp3 = mp_s.clone();
            let np3 = self.queue_column.clone();
            let send3 = send.clone();
            let toast3 = on_toast;
            *self.coordinator.ivars().on_song_add_queue.borrow_mut() = Some(Box::new(move || {
                let songs = if iqf3() {
                    np3.selected_queue_entries().1
                } else {
                    mp3.selected_songs()
                };
                if !songs.is_empty() {
                    send3(Message::AddToQueue(songs));
                    toast3("Added to queue");
                }
            }));

            let mp4 = mp_s.clone();
            let rem_ref = self.remove_modal.clone();
            let loc_ref = self.local_modal.clone();
            let app_ref = app;
            let mh4 = self.modal_host.clone();
            *self.coordinator.ivars().on_song_remove_playlist.borrow_mut() =
                Some(Box::new(move || {
                    if let Some((pid, ptitle, items)) = mp4.selected_playlist_items() {
                        let first_song_title = items[0].1.clone();
                        let item_ids = items.into_iter().map(|(id, _)| id).collect();
                        let st = RemoveConfirmState {
                            playlist_id: pid,
                            playlist_title: ptitle,
                            item_ids,
                            first_song_title,
                        };
                        *rem_ref.borrow_mut() = Some(st.clone());
                        mh4.render(&app_ref.borrow(), Some(&st), *loc_ref.borrow());
                    }
                }));

            let np5 = self.queue_column.clone();
            let send5 = send.clone();
            *self.coordinator.ivars().on_song_remove_queue.borrow_mut() =
                Some(Box::new(move || {
                    let (ids, _) = np5.selected_queue_entries();
                    if !ids.is_empty() {
                        send5(Message::RemoveFromQueue(ids));
                    }
                }));

            let iqf6 = is_queue_focused.clone();
            let mp6 = self.main_panel.clone();
            let np6 = self.queue_column.clone();
            let send6 = send.clone();
            *self.coordinator.ivars().on_song_open_yt.borrow_mut() = Some(Box::new(move || {
                let vid = if iqf6() {
                    np6.selected_queue_entries()
                        .1
                        .first()
                        .map(|s| s.video_id.clone())
                } else {
                    mp6.selected_first_video()
                };
                if let Some(v) = vid {
                    send6(Message::OpenOnYouTube(v));
                }
            }));

            let iqf7 = is_queue_focused.clone();
            let mp7 = self.main_panel.clone();
            let np7 = self.queue_column.clone();
            let snap7 = self.snapshot.clone();
            let send7 = send.clone();
            *self
                .coordinator
                .ivars()
                .on_song_add_to_playlist_idx
                .borrow_mut() = Some(Box::new(move |idx| {
                let songs = if iqf7() {
                    np7.selected_queue_entries().1
                } else {
                    mp7.selected_songs()
                };
                if songs.is_empty() {
                    return;
                }
                if let Some((pid, _)) = snap7.borrow().writable_playlists.get(idx).cloned() {
                    send7(Message::AddSongsToPlaylist {
                        playlist_id: pid,
                        songs,
                    });
                }
            }));

            let iqf8 = is_queue_focused;
            let mp8 = self.main_panel.clone();
            let np8 = self.queue_column.clone();
            let send8 = send;
            *self.coordinator.ivars().on_song_new_playlist.borrow_mut() =
                Some(Box::new(move || {
                    let songs = if iqf8() {
                        np8.selected_queue_entries().1
                    } else {
                        mp8.selected_songs()
                    };
                    if !songs.is_empty() {
                        send8(Message::OpenNewPlaylistSheet {
                            source: NewPlaylistSource::AddSongs(songs),
                        });
                    }
                }));
        }

        // Populate Add to Playlist submenu dynamically
        {
            let snap = self.snapshot.clone();
            let coord_w = Weak::from_retained(&self.coordinator);
            let mtm = self.mtm;
            *self.coordinator.ivars().on_populate_add_submenu.borrow_mut() =
                Some(Box::new(move |menu| {
                    menu.removeAllItems();
                    let s = snap.borrow();
                    if !s.can_write {
                        return;
                    }
                    let Some(coord) = coord_w.load() else {
                        return;
                    };
                    for (idx, (_, title)) in s.writable_playlists.iter().enumerate() {
                        let item = unsafe {
                            NSMenuItem::initWithTitle_action_keyEquivalent(
                                NSMenuItem::alloc(mtm),
                                &NSString::from_str(title),
                                Some(sel!(menuSongAddToPlaylistIdx:)),
                                ns_string!(""),
                            )
                        };
                        item.setTag(idx as isize);
                        unsafe { item.setTarget(Some(&*coord)) };
                        menu.addItem(&item);
                    }
                    if !s.writable_playlists.is_empty() {
                        menu.addItem(&NSMenuItem::separatorItem(mtm));
                    }
                    let new_item = unsafe {
                        NSMenuItem::initWithTitle_action_keyEquivalent(
                            NSMenuItem::alloc(mtm),
                            ns_string!("New Playlist…"),
                            Some(sel!(menuSongNewPlaylistWithSel:)),
                            ns_string!(""),
                        )
                    };
                    unsafe { new_item.setTarget(Some(&*coord)) };
                    menu.addItem(&new_item);
                }));
        }

        // Menu validation (including Space / Return / Delete safety when text input focused)
        {
            let snap = self.snapshot.clone();
            let mp_v = self.main_panel.clone();
            let qc_v = self.queue_column.clone();
            let win_v = win_w;
            let mtm = self.mtm;
            let modal = self.modal_host.clone();
            let picker = self.popover.clone();
            *self.coordinator.ivars().on_validate_menu.borrow_mut() =
                Some(Box::new(move |item| {
                    if modal.is_open() || picker.is_open() {
                        return false;
                    }
                    let Some(act) = item.action() else {
                        return false;
                    };
                    let s = snap.borrow();
                    let is_key_event = NSApplication::sharedApplication(mtm)
                        .currentEvent()
                        .is_some_and(|e| e.r#type() == NSEventType::KeyDown);
                    let text_focused = win_v.load().is_some_and(|w| {
                        w.firstResponder()
                            .is_some_and(|fr| fr.downcast::<NSText>().is_ok())
                    });
                    let table_focused = win_v.load().is_some_and(|w| {
                        w.firstResponder().is_some_and(|fr| {
                            Retained::as_ptr(&fr) as usize
                                == Retained::as_ptr(&mp_v.table_view) as usize
                        })
                    });
                    let queue_focused = win_v.load().is_some_and(|w| {
                        w.firstResponder().is_some_and(|fr| {
                            Retained::as_ptr(&fr) as usize
                                == Retained::as_ptr(&qc_v.queue_table) as usize
                        })
                    });

                    if act == sel!(menuToggleRoom:) {
                        return s.room_open || s.can_open_room;
                    }
                    if s.room_open
                        && (act == sel!(menuFindSearch:)
                            || act == sel!(menuHome:)
                            || act == sel!(menuBack:)
                            || act == sel!(menuToggleLibrary:)
                            || act == sel!(menuReload:)
                            || act == sel!(menuSongRemovePlaylist:))
                    {
                        return false;
                    }
                    if act == sel!(menuPlayPause:) {
                        if is_key_event && text_focused {
                            return false;
                        }
                        return !s.queue_empty;
                    }
                    if act == sel!(menuSongPlayNow:) {
                        if is_key_event && !table_focused && !queue_focused {
                            return false;
                        }
                        if queue_focused {
                            return !qc_v.selected_queue_entries().0.is_empty();
                        }
                        return !s.room_open && !mp_v.selected_songs().is_empty();
                    }
                    if act == sel!(menuSongPlayNext:) || act == sel!(menuSongAddQueue:) {
                        if queue_focused {
                            return !qc_v.selected_queue_entries().1.is_empty();
                        }
                        return !s.room_open && !mp_v.selected_songs().is_empty();
                    }
                    if act == sel!(menuSongAddToPlaylistIdx:) || act == sel!(menuSongNewPlaylistWithSel:) {
                        return s.can_write && if queue_focused {
                            !qc_v.selected_queue_entries().1.is_empty()
                        } else {
                            !s.room_open && !mp_v.selected_songs().is_empty()
                        };
                    }
                    if act == sel!(menuSongOpenYouTube:) {
                        if queue_focused {
                            return !qc_v.selected_queue_entries().1.is_empty();
                        }
                        return !s.room_open && mp_v.selected_first_video().is_some();
                    }
                    if act == sel!(menuSongRemovePlaylist:) {
                        if is_key_event && !table_focused {
                            return false;
                        }
                        return table_focused
                            && s.can_write
                            && s.playlist_writable
                            && mp_v.selected_playlist_items().is_some();
                    }
                    if act == sel!(menuSongRemoveQueue:) {
                        if is_key_event && !queue_focused {
                            return false;
                        }
                        return queue_focused && !qc_v.selected_queue_entries().0.is_empty();
                    }
                    if act == sel!(menuConnectOrDisconnect:) {
                        return !s.account_signing_in;
                    }
                    if act == sel!(menuNewPlaylist:) {
                        return s.can_write;
                    }
                    if act == sel!(menuBack:) {
                        return s.catalog_open;
                    }
                    if act == sel!(menuReload:) {
                        return if s.catalog_open {
                            true
                        } else if s.sidebar_is_playlist {
                            s.account_connected
                        } else {
                            s.search_reloadable
                        };
                    }
                    if act == sel!(menuNext:) {
                        return s.can_next;
                    }
                    if act == sel!(menuPrevious:) {
                        return s.can_prev;
                    }
                    if act == sel!(menuVolUp:)
                        || act == sel!(menuVolDown:)
                        || act == sel!(menuToggleShuffle:)
                        || act == sel!(menuRepeatOff:)
                        || act == sel!(menuRepeatAll:)
                        || act == sel!(menuRepeatOne:)
                        || act == sel!(menuClearQueue:)
                    {
                        return !s.queue_empty;
                    }
                    true
                }));
        }
    }

    fn setup_tab_order(&self) {
        let home_views = self.main_panel.home.key_views();
        let mut chain: Vec<&NSView> = vec![
            &self.library.toggle_btn,
            &self.library.home_btn,
            &self.library.new_btn,
            &self.library.table_view,
            &self.library.card_button,
            &self.library.account_btn,
            &self.topbar.back_btn,
            &self.topbar.search_field,
            &self.topbar.play_btn,
            &self.main_panel.banner_action_btn,
            &self.main_panel.banner_close_btn,
            &self.main_panel.play_playlist_btn,
            &self.main_panel.shuffle_playlist_btn,
            &self.main_panel.playlist_more_btn,
            &self.main_panel.state_action_btn,
        ];
        chain.extend(home_views.iter().map(|v| &**v));
        for btn in &self.main_panel.match_btns {
            chain.push(btn);
        }
        let after_page: [&NSView; 7] = [
            &self.main_panel.table_view,
            &self.main_panel.footer_retry_btn,
            &self.room.close_btn,
            &self.room.artwork_btn,
            &self.room.artist_btn,
            &self.room.album_btn,
            &self.room.add_btn,
        ];
        chain.extend(after_page);
        for row in &self.room.next_rows {
            chain.push(row);
        }
        let rest: [&NSView; 15] = [
            &self.queue_column.clear_btn,
            &self.queue_column.queue_table,
            &self.player_bar.artwork_button,
            &self.player_bar.add_button,
            &self.player_bar.notice_skip_btn,
            &self.player_bar.notice_yt_btn,
            &self.player_bar.shuffle_btn,
            &self.player_bar.prev_btn,
            &self.player_bar.play_pause_btn,
            &self.player_bar.next_btn,
            &self.player_bar.repeat_btn,
            &self.player_bar.seek_slider,
            &self.player_bar.mute_btn,
            &self.player_bar.volume_slider,
            &self.player_bar.player_toggle_btn,
        ];
        chain.extend(rest);
        for pair in chain.windows(2) {
            unsafe { pair[0].setNextKeyView(Some(pair[1])) };
        }
        unsafe {
            self.player_bar
                .player_toggle_btn
                .setNextKeyView(Some(&self.library.toggle_btn));
        }
        self.window
            .setInitialFirstResponder(Some(&self.topbar.search_field));
    }

    fn layout_all(&self) {
        if let Some(cb) = self.apply_layout.borrow().as_ref() {
            cb(LayoutMode::Normal);
        }
    }

    pub(super) fn render_progress(&self, app: &App) {
        if !progress_changed(
            self.last_progress.get(),
            app.player.position_secs,
            app.player.duration_secs,
        ) {
            self.player_bar.sync_seam(app);
            return;
        }
        self.last_progress.set(Some(progress_key(
            app.player.position_secs,
            app.player.duration_secs,
        )));
        self.player_bar.sync_time(app);
        self.now_playing_center.update(app);
    }

    pub fn render(&self, app: &App) {
        let mut toast_to_show: Option<String> = None;
        let queue_open_changed;
        let room_open_changed;
        {
            let mut s = self.snapshot.borrow_mut();

            // Check playlist mutation completion for toast
            let connected = matches!(app.account, AccountState::Connected { .. });
            let same_account = app.account_gen.0 == s.last_account_gen;
            if connected && same_account && app.banner.is_none() {
                let mut current_pending: HashMap<PlaylistId, (String, bool)> = HashMap::new();
                for pl in app.playlists() {
                    if app.playlist_has_pending_edits(&pl.id) {
                        let removing = match app.playlist_content() {
                            Some(PlaylistContentState::Loaded { entries, .. })
                                if app.sidebar_selection == SidebarSelection::Playlist(pl.id.clone()) =>
                            {
                                entries
                                    .iter()
                                    .any(|e| app.is_playlist_item_removing(&pl.id, &e.item_id))
                            }
                            _ => false,
                        };
                        current_pending.insert(pl.id.clone(), (pl.title.clone(), removing));
                    }
                }
                for (pid, (title, was_rem)) in &s.pending_playlists {
                    if !current_pending.contains_key(pid) {
                        toast_to_show = Some(if *was_rem {
                            format!("Removed from {title}")
                        } else {
                            format!("Added to {title}")
                        });
                        break;
                    }
                }
                s.pending_playlists = current_pending;
            } else {
                s.pending_playlists.clear();
            }

            s.last_account_gen = app.account_gen.0;
            s.write_enabled = app.write_enabled;
            s.can_write = app.can_write_playlists();
            s.account_connected = connected;
            s.account_signing_in = matches!(app.account, AccountState::SigningIn);
            s.channel_name = match &app.account {
                AccountState::Connected { channel_name, .. } => channel_name.clone(),
                _ => None,
            };
            s.sidebar_is_playlist = matches!(app.sidebar_selection, SidebarSelection::Playlist(_));
            s.search_reloadable = app.sidebar_selection == SidebarSelection::Home
                || !matches!(app.search, crate::app::SearchState::Idle);
            s.catalog_open = !app.catalog.is_empty();
            s.playlist_writable = match &app.sidebar_selection {
                SidebarSelection::Playlist(pid) => {
                    app.playlists().iter().any(|p| &p.id == pid && p.writable)
                }
                _ => false,
            };
            s.queue_empty = app.queue.is_empty();
            s.can_prev = app.can_previous();
            s.can_next = app.can_next();
            s.shuffle = app.queue.shuffle();
            s.repeat = app.queue.repeat();
            s.playing = matches!(
                app.player.status,
                PlaybackStatus::Playing | PlaybackStatus::Buffering
            );
            queue_open_changed = s.queue_open != app.player.queue_open;
            s.queue_open = app.player.queue_open;
            room_open_changed = s.room_open != app.player.room_open;
            s.room_open = app.player.room_open;
            s.can_open_room = app.queue.current_entry().is_some()
                && app.player.status != PlaybackStatus::Stopped;
            s.writable_playlists = app
                .writable_playlists()
                .into_iter()
                .map(|p| (p.id.clone(), p.title.clone()))
                .collect();
        }

        // save focus before hiding sidebar/main when entering the room
        if room_open_changed && app.player.room_open {
            let saved = self.window.firstResponder().map(|fr| {
                if let Some(editor) = self.topbar.search_field.currentEditor()
                    && std::ptr::eq(Retained::as_ptr(&fr).cast::<()>(), Retained::as_ptr(&editor).cast::<()>())
                {
                    let sf: &NSResponder = &self.topbar.search_field;
                    Weak::new(sf)
                } else {
                    Weak::from_retained(&fr)
                }
            });
            *self.room_return_focus.borrow_mut() = saved;
            self.suggestions.close();
        }

        if queue_open_changed || room_open_changed {
            let mut prefs = self.layout_prefs.borrow_mut();
            prefs.queue_open = app.player.queue_open;
            prefs.room_open = app.player.room_open;
        }

        // Update menus and cover accent before rendering panels
        self.update_menus(app);
        self.accent.sync(app, &self.art_cache);

        // Render panels
        if room_open_changed {
            self.flight.prepare(app.player.room_open, app.player.queue_open);
        }
        self.topbar.render(app);
        self.library.render(app);
        self.main_panel.render(app, &self.cont_hook);
        if self.main_panel.home.take_key_views_changed() {
            self.setup_tab_order();
        }
        self.queue_column.render(app);
        self.room.render(app);
        self.last_progress.set(Some(progress_key(
            app.player.position_secs,
            app.player.duration_secs,
        )));
        self.player_bar.render(app);
        self.now_playing_center.update(app);
        if self.remove_modal.borrow().as_ref().is_some_and(|remove|
            !app.can_write_playlists() || app.sidebar_selection != SidebarSelection::Playlist(remove.playlist_id.clone())
        ) {
            self.remove_modal.borrow_mut().take();
        }
        if self.popover.is_open() && (!app.can_write_playlists() || app.new_playlist_sheet.is_some()) {
            self.popover.close();
        }
        if self.modal_host.is_open() || self.popover.is_open() {
            self.suggestions.close();
        } else {
            self.suggestions.refresh(app);
        }
        self.modal_host.render(
            app,
            self.remove_modal.borrow().as_ref(),
            *self.local_modal.borrow(),
        );

        if let Some(toast) = toast_to_show {
            if app.player.room_open {
                self.room.show_toast(&toast);
            } else {
                self.player_bar.show_toast(&toast);
            }
            announce_text(&toast);
        }

        self.layout_all();
        if room_open_changed {
            self.flight.commit(app.player.room_open);
            if app.player.room_open {
                let _ = self.window.makeFirstResponder(Some(&self.room.close_btn));
            } else {
                let target = self
                    .room_return_focus
                    .borrow_mut()
                    .take()
                    .and_then(|w| w.load());
                let valid = target.as_ref().is_some_and(|r| {
                    if let Ok(v) = r.clone().downcast::<NSView>() {
                        v.window().is_some() && !v.isHiddenOrHasHiddenAncestor()
                    } else {
                        true
                    }
                });
                if valid {
                    let _ = self.window.makeFirstResponder(target.as_deref());
                } else {
                    let fallback: &NSResponder = &self.player_bar.artwork_button;
                    let _ = self.window.makeFirstResponder(Some(fallback));
                }
                self.topbar.update_focus_ring();
            }
        }
        if queue_open_changed && app.player.queue_open {
            self.queue_column.view.setNeedsDisplay(true);
            for view in self.queue_column.view.subviews().iter() {
                view.setNeedsDisplay(true);
            }
        }
    }

    fn update_menus(&self, app: &App) {
        let connect_title = match &app.account {
            AccountState::Connected { channel_name, .. } => {
                let name = channel_name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Google Account");
                format!("Disconnect “{name}”…")
            }
            AccountState::ReconnectRequired => "Reconnect Google Account…".to_string(),
            _ => "Connect Google Account…".to_string(),
        };
        self.menus
            .connect_item
            .setTitle(&NSString::from_str(&connect_title));

        self.menus.new_playlist_item.setHidden(!app.write_enabled);
        self.menus.add_to_playlist_item.setHidden(!app.write_enabled);
        self.menus.remove_playlist_item.setHidden(!app.write_enabled);

        let rail = self.layout_prefs.borrow().effective_rail;
        self.menus.toggle_lib_item.setTitle(if rail {
            ns_string!("Expand Library")
        } else {
            ns_string!("Collapse Library")
        });
        self.menus.toggle_queue_item.setTitle(if app.player.queue_open {
            ns_string!("Hide Queue")
        } else {
            ns_string!("Show Queue")
        });
        self.menus.toggle_room_item.setTitle(if app.player.room_open {
            ns_string!("Close Listening Room")
        } else {
            ns_string!("Open Listening Room")
        });

        self.menus
            .shuffle_item
            .setState(if app.queue.shuffle() { 1 } else { 0 });
        self.menus
            .repeat_off_item
            .setState(if app.queue.repeat() == RepeatMode::Off { 1 } else { 0 });
        self.menus
            .repeat_all_item
            .setState(if app.queue.repeat() == RepeatMode::All { 1 } else { 0 });
        self.menus
            .repeat_one_item
            .setState(if app.queue.repeat() == RepeatMode::One { 1 } else { 0 });
    }

    pub fn show(&self) {
        self.window.makeKeyAndOrderFront(None);
        self.layout_all();
        let _ = self.window.makeFirstResponder(Some(&self.topbar.search_field));
        self.topbar.update_focus_ring();
        let app = NSApplication::sharedApplication(self.mtm);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }

    pub fn window(&self) -> &NSWindow {
        &self.window
    }
}

pub(super) fn announce_text(text: &str) {
    let key = unsafe { NSAccessibilityAnnouncementKey };
    let prio_key = unsafe { NSAccessibilityPriorityKey };
    let msg = NSString::from_str(text);
    let prio = NSNumber::new_isize(NSAccessibilityPriorityLevel::High.0);
    let keys: [&NSString; 2] = [key, prio_key];
    let vals: [&AnyObject; 2] = [
        unsafe { &*(&*msg as *const NSString as *const AnyObject) },
        unsafe { &*(&*prio as *const NSNumber as *const AnyObject) },
    ];
    let info = NSDictionary::from_slices(&keys, &vals);
    if let Some(app) = NSApplication::shared_application_if_available() {
        unsafe {
            NSAccessibilityPostNotificationWithUserInfo(
                &app,
                NSAccessibilityAnnouncementRequestedNotification,
                Some(info.as_ref()),
            );
        }
    }
}

trait SharedAppAvail {
    fn shared_application_if_available() -> Option<Retained<NSApplication>>;
}

impl SharedAppAvail for NSApplication {
    fn shared_application_if_available() -> Option<Retained<NSApplication>> {
        MainThreadMarker::new().map(NSApplication::sharedApplication)
    }
}

fn build_main_menu(mtm: MainThreadMarker, coord: &WindowCoordinator) -> MenuHandles {
    let main_menu = NSMenu::new(mtm);
    let app = NSApplication::sharedApplication(mtm);

    // 1. App menu
    let app_menu_item = NSMenuItem::new(mtm);
    let app_menu = NSMenu::new(mtm);
    let about = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("About yt-rust"),
            Some(sel!(orderFrontStandardAboutPanel:)),
            ns_string!(""),
        )
    };
    app_menu.addItem(&about);
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));

    let connect_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Connect Google Account…"),
            Some(sel!(menuConnectOrDisconnect:)),
            ns_string!(""),
        )
    };
    unsafe { connect_item.setTarget(Some(coord)) };
    app_menu.addItem(&connect_item);
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));

    let hide = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Hide yt-rust"),
            Some(sel!(hide:)),
            ns_string!("h"),
        )
    };
    app_menu.addItem(&hide);
    let quit = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Quit yt-rust"),
            Some(sel!(terminate:)),
            ns_string!("q"),
        )
    };
    app_menu.addItem(&quit);
    app_menu_item.setSubmenu(Some(&app_menu));
    main_menu.addItem(&app_menu_item);

    // 2. File menu
    let file_menu_item = NSMenuItem::new(mtm);
    let file_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("File"));
    let new_playlist_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("New Playlist…"),
            Some(sel!(menuNewPlaylist:)),
            ns_string!("n"),
        )
    };
    unsafe { new_playlist_item.setTarget(Some(coord)) };
    file_menu.addItem(&new_playlist_item);
    let close_win = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Close Window"),
            Some(sel!(performClose:)),
            ns_string!("w"),
        )
    };
    file_menu.addItem(&close_win);
    file_menu_item.setSubmenu(Some(&file_menu));
    main_menu.addItem(&file_menu_item);

    // 3. Edit menu
    let edit_menu_item = NSMenuItem::new(mtm);
    let edit_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Edit"));
    for (title, action, key) in [
        ("Undo", sel!(undo:), "z"),
        ("Redo", sel!(redo:), "Z"),
    ] {
        let mi = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            )
        };
        edit_menu.addItem(&mi);
    }
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    for (title, action, key) in [
        ("Cut", sel!(cut:), "x"),
        ("Copy", sel!(copy:), "c"),
        ("Paste", sel!(paste:), "v"),
        ("Select All", sel!(selectAll:), "a"),
    ] {
        let mi = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            )
        };
        edit_menu.addItem(&mi);
    }
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    let find_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Find"),
            None,
            ns_string!(""),
        )
    };
    let find_sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Find"));
    let search_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Search"),
            Some(sel!(menuFindSearch:)),
            ns_string!("f"),
        )
    };
    unsafe { search_item.setTarget(Some(coord)) };
    find_sub.addItem(&search_item);
    find_item.setSubmenu(Some(&find_sub));
    edit_menu.addItem(&find_item);
    edit_menu_item.setSubmenu(Some(&edit_menu));
    main_menu.addItem(&edit_menu_item);

    // 4. View menu
    let view_menu_item = NSMenuItem::new(mtm);
    let view_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("View"));
    let home_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Home"),
            Some(sel!(menuHome:)),
            ns_string!("h"),
        )
    };
    home_item
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Shift | NSEventModifierFlags::Command);
    unsafe { home_item.setTarget(Some(coord)) };
    view_menu.addItem(&home_item);
    view_menu.addItem(&NSMenuItem::separatorItem(mtm));
    let toggle_lib_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Collapse Library"),
            Some(sel!(menuToggleLibrary:)),
            ns_string!("s"),
        )
    };
    toggle_lib_item
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Control | NSEventModifierFlags::Command);
    unsafe { toggle_lib_item.setTarget(Some(coord)) };
    view_menu.addItem(&toggle_lib_item);

    let toggle_queue_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Show Queue"),
            Some(sel!(menuToggleQueue:)),
            ns_string!("u"),
        )
    };
    toggle_queue_item
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Option | NSEventModifierFlags::Command);
    unsafe { toggle_queue_item.setTarget(Some(coord)) };
    view_menu.addItem(&toggle_queue_item);

    let toggle_room_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Open Listening Room"),
            Some(sel!(menuToggleRoom:)),
            ns_string!("p"),
        )
    };
    toggle_room_item
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Option | NSEventModifierFlags::Command);
    unsafe { toggle_room_item.setTarget(Some(coord)) };
    view_menu.addItem(&toggle_room_item);

    let reload_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Reload"),
            Some(sel!(menuReload:)),
            ns_string!("r"),
        )
    };
    unsafe { reload_item.setTarget(Some(coord)) };
    view_menu.addItem(&reload_item);

    let back_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Back"),
            Some(sel!(menuBack:)),
            ns_string!("["),
        )
    };
    unsafe { back_item.setTarget(Some(coord)) };
    view_menu.addItem(&back_item);
    view_menu.addItem(&NSMenuItem::separatorItem(mtm));

    let fs_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Enter Full Screen"),
            Some(sel!(toggleFullScreen:)),
            ns_string!("f"),
        )
    };
    fs_item
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Control | NSEventModifierFlags::Command);
    view_menu.addItem(&fs_item);
    view_menu_item.setSubmenu(Some(&view_menu));
    main_menu.addItem(&view_menu_item);

    // 5. Song menu
    let song_menu_item = NSMenuItem::new(mtm);
    let song_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Song"));

    let play_now = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Play Now"),
            Some(sel!(menuSongPlayNow:)),
            ns_string!("\r"),
        )
    };
    play_now.setKeyEquivalentModifierMask(NSEventModifierFlags::empty());
    unsafe { play_now.setTarget(Some(coord)) };
    song_menu.addItem(&play_now);

    let play_next = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Play Next"),
            Some(sel!(menuSongPlayNext:)),
            ns_string!(""),
        )
    };
    unsafe { play_next.setTarget(Some(coord)) };
    song_menu.addItem(&play_next);

    let add_queue = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Add to Queue"),
            Some(sel!(menuSongAddQueue:)),
            ns_string!(""),
        )
    };
    unsafe { add_queue.setTarget(Some(coord)) };
    song_menu.addItem(&add_queue);

    let add_to_playlist_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Add to Playlist"),
            None,
            ns_string!(""),
        )
    };
    let add_to_playlist_submenu =
        NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Add to Playlist"));
    let menu_del: &ProtocolObject<dyn NSMenuDelegate> = ProtocolObject::from_ref(coord);
    add_to_playlist_submenu.setDelegate(Some(menu_del));
    add_to_playlist_item.setSubmenu(Some(&add_to_playlist_submenu));
    song_menu.addItem(&add_to_playlist_item);

    let remove_playlist_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Remove from Playlist"),
            Some(sel!(menuSongRemovePlaylist:)),
            ns_string!("\u{8}"),
        )
    };
    remove_playlist_item.setKeyEquivalentModifierMask(NSEventModifierFlags::empty());
    unsafe { remove_playlist_item.setTarget(Some(coord)) };
    song_menu.addItem(&remove_playlist_item);

    let remove_queue_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Remove from Queue"),
            Some(sel!(menuSongRemoveQueue:)),
            ns_string!("\u{8}"),
        )
    };
    remove_queue_item.setKeyEquivalentModifierMask(NSEventModifierFlags::empty());
    unsafe { remove_queue_item.setTarget(Some(coord)) };
    song_menu.addItem(&remove_queue_item);

    song_menu.addItem(&NSMenuItem::separatorItem(mtm));

    let open_yt = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Open on YouTube"),
            Some(sel!(menuSongOpenYouTube:)),
            ns_string!(""),
        )
    };
    unsafe { open_yt.setTarget(Some(coord)) };
    song_menu.addItem(&open_yt);
    song_menu_item.setSubmenu(Some(&song_menu));
    main_menu.addItem(&song_menu_item);

    // 6. Controls menu
    let ctrl_menu_item = NSMenuItem::new(mtm);
    let ctrl_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Controls"));

    let play_pause = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Play/Pause"),
            Some(sel!(menuPlayPause:)),
            ns_string!(" "),
        )
    };
    play_pause.setKeyEquivalentModifierMask(NSEventModifierFlags::empty());
    unsafe { play_pause.setTarget(Some(coord)) };
    ctrl_menu.addItem(&play_pause);

    let next_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Next"),
            Some(sel!(menuNext:)),
            ns_string!("\u{F703}"),
        )
    };
    unsafe { next_item.setTarget(Some(coord)) };
    ctrl_menu.addItem(&next_item);

    let prev_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Previous"),
            Some(sel!(menuPrevious:)),
            ns_string!("\u{F702}"),
        )
    };
    unsafe { prev_item.setTarget(Some(coord)) };
    ctrl_menu.addItem(&prev_item);

    let vol_up = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Increase Volume"),
            Some(sel!(menuVolUp:)),
            ns_string!("\u{F700}"),
        )
    };
    unsafe { vol_up.setTarget(Some(coord)) };
    ctrl_menu.addItem(&vol_up);

    let vol_down = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Decrease Volume"),
            Some(sel!(menuVolDown:)),
            ns_string!("\u{F701}"),
        )
    };
    unsafe { vol_down.setTarget(Some(coord)) };
    ctrl_menu.addItem(&vol_down);

    ctrl_menu.addItem(&NSMenuItem::separatorItem(mtm));

    let shuffle_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Shuffle"),
            Some(sel!(menuToggleShuffle:)),
            ns_string!(""),
        )
    };
    unsafe { shuffle_item.setTarget(Some(coord)) };
    ctrl_menu.addItem(&shuffle_item);

    let repeat_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Repeat"),
            None,
            ns_string!(""),
        )
    };
    let repeat_sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Repeat"));
    let repeat_off_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Off"),
            Some(sel!(menuRepeatOff:)),
            ns_string!(""),
        )
    };
    unsafe { repeat_off_item.setTarget(Some(coord)) };
    let repeat_all_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("All"),
            Some(sel!(menuRepeatAll:)),
            ns_string!(""),
        )
    };
    unsafe { repeat_all_item.setTarget(Some(coord)) };
    let repeat_one_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("One"),
            Some(sel!(menuRepeatOne:)),
            ns_string!(""),
        )
    };
    unsafe { repeat_one_item.setTarget(Some(coord)) };
    repeat_sub.addItem(&repeat_off_item);
    repeat_sub.addItem(&repeat_all_item);
    repeat_sub.addItem(&repeat_one_item);
    repeat_item.setSubmenu(Some(&repeat_sub));
    ctrl_menu.addItem(&repeat_item);

    ctrl_menu.addItem(&NSMenuItem::separatorItem(mtm));

    let clear_q = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Clear Queue"),
            Some(sel!(menuClearQueue:)),
            ns_string!(""),
        )
    };
    unsafe { clear_q.setTarget(Some(coord)) };
    ctrl_menu.addItem(&clear_q);

    ctrl_menu_item.setSubmenu(Some(&ctrl_menu));
    main_menu.addItem(&ctrl_menu_item);

    app.setMainMenu(Some(&main_menu));

    MenuHandles {
        connect_item,
        new_playlist_item,
        toggle_lib_item,
        toggle_queue_item,
        toggle_room_item,
        add_to_playlist_item,
        add_to_playlist_submenu,
        remove_playlist_item,
        shuffle_item,
        repeat_off_item,
        repeat_all_item,
        repeat_one_item,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_widths_default_without_queue_preserves_library_and_expands_main() {
        let split_w = 1180.0;
        let (lw, mw, qw, rail) = compute_split_widths(split_w, false, 208.0, false);
        assert!(!rail);
        assert_eq!(lw, 208.0);
        assert_eq!(qw, 0.0);
        assert_eq!(mw, split_w - DIVIDER_W - 208.0);
    }

    #[test]
    fn split_widths_default_with_queue_shows_all_three_panes() {
        let split_w = 1180.0;
        let (lw, mw, qw, rail) = compute_split_widths(split_w, false, 208.0, true);
        assert!(!rail);
        assert_eq!(lw, 208.0);
        assert_eq!(qw, 296.0);
        assert!(mw >= MIN_MAIN_W);
        assert_eq!(mw, split_w - DIVIDER_W * 2.0 - 208.0 - 296.0);
    }

    #[test]
    fn split_widths_min_window_with_queue_auto_collapses_library_to_rail() {
        let split_w = 860.0;
        let (lw, mw, qw, rail) = compute_split_widths(split_w, false, 208.0, true);
        assert!(rail);
        assert_eq!(lw, 76.0);
        assert!(mw >= MIN_MAIN_W);
        assert_eq!(qw, 296.0);
    }

    #[test]
    fn split_widths_respects_user_collapsed_rail() {
        let split_w = 1180.0;
        let (lw, mw, qw, rail) = compute_split_widths(split_w, true, 208.0, false);
        assert!(rail);
        assert_eq!(lw, 76.0);
        assert_eq!(qw, 0.0);
        assert_eq!(mw, split_w - DIVIDER_W - 76.0);
    }

    #[test]
    fn sanitize_library_width_rejects_old_and_invalid_values() {
        assert_eq!(sanitize_library_width(0.0), DEFAULT_LIB_W);
        assert_eq!(sanitize_library_width(100.0), DEFAULT_LIB_W);
        assert_eq!(sanitize_library_width(400.0), DEFAULT_LIB_W);
        assert_eq!(sanitize_library_width(f64::NAN), DEFAULT_LIB_W);
        assert_eq!(sanitize_library_width(240.0), 240.0);
        assert_eq!(sanitize_library_width(180.0), 180.0);
        assert_eq!(sanitize_library_width(320.0), 320.0);
        assert_ne!(PREF_LIB_WIDTH, "yt-rust.libraryWidth");
    }

    #[test]
    fn progress_changed_tracks_whole_second_and_duration() {
        let prev = Some(progress_key(10.1, Some(180.0)));
        assert!(progress_changed(None, 10.1, Some(180.0)));
        assert!(!progress_changed(prev, 10.8, Some(180.0)));
        assert!(progress_changed(prev, 11.0, Some(180.0)));
        assert!(progress_changed(prev, 9.9, Some(180.0)));
        assert!(progress_changed(prev, 10.5, Some(200.0)));
        assert!(progress_changed(prev, 10.5, Some(180.5)));

        let no_dur = Some(progress_key(10.1, None));
        assert!(progress_changed(no_dur, 10.5, Some(180.0)));
    }

    #[test]
    fn panel_spring_starts_settles_and_turns_around_keeping_speed() {
        let start = motion::SpringState {
            value: 0.0,
            velocity: 0.0,
        };
        let at_zero = motion::eval_spring(
            start,
            296.0,
            0.0,
            motion::PANEL_SPRING_STIFFNESS,
            motion::PANEL_SPRING_DAMPING,
        );
        assert_eq!(at_zero, start);

        let mid = motion::eval_spring(
            start,
            296.0,
            0.10,
            motion::PANEL_SPRING_STIFFNESS,
            motion::PANEL_SPRING_DAMPING,
        );
        assert!(mid.value > 0.0 && mid.value < 296.0, "mid={mid:?}");
        assert!(mid.velocity > 0.0, "expected positive speed mid-open: {mid:?}");

        let end = motion::eval_spring(
            start,
            296.0,
            1.0,
            motion::PANEL_SPRING_STIFFNESS,
            motion::PANEL_SPRING_DAMPING,
        );
        assert!((end.value - 296.0).abs() < 0.25, "end={end:?}");
        assert!(end.velocity.abs() < 1.0, "end={end:?}");

        // reversing target at mid-move keeps the exact position and velocity at the turn
        let turn_zero = motion::eval_spring(
            mid,
            0.0,
            0.0,
            motion::PANEL_SPRING_STIFFNESS,
            motion::PANEL_SPRING_DAMPING,
        );
        assert_eq!(turn_zero.value, mid.value);
        assert_eq!(turn_zero.velocity, mid.velocity);

        let just_after = motion::eval_spring(
            mid,
            0.0,
            0.01,
            motion::PANEL_SPRING_STIFFNESS,
            motion::PANEL_SPRING_DAMPING,
        );
        assert!(
            just_after.value > mid.value,
            "positive velocity should carry slightly past turnaround: mid={mid:?}, after={just_after:?}"
        );
        let turn_end = motion::eval_spring(
            mid,
            0.0,
            1.0,
            motion::PANEL_SPRING_STIFFNESS,
            motion::PANEL_SPRING_DAMPING,
        );
        assert!(turn_end.value.abs() < 0.25, "turn_end={turn_end:?}");
    }

    #[test]
    fn rail_switches_once_at_collapse_threshold() {
        assert!(!rail_for_width(180.0, true, false, true));
        assert!(rail_for_width(128.0, true, false, true));
        assert!(rail_for_width(120.0, true, true, true));

        assert!(rail_for_width(100.0, false, true, true));
        assert!(!rail_for_width(128.0, false, true, true));
        assert!(!rail_for_width(160.0, false, false, true));

        assert!(rail_for_width(208.0, true, false, false));
        assert!(!rail_for_width(76.0, false, true, false));
    }
}
