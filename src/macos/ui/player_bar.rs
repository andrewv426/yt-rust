use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use objc2::rc::{Retained, Weak};
use objc2::runtime::NSObject;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSBezierPath, NSColor, NSControl, NSControlSize, NSEvent, NSEventMask,
    NSEventType, NSFocusRingType, NSProgressIndicator, NSResponder, NSSlider, NSTextAlignment,
    NSTextField, NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{
    NSDate, NSDefaultRunLoopMode, NSPoint, NSRect, NSSize, NSString, NSTimer, ns_string,
};

use crate::app::{App, Message, PlaybackStatus, PlayerNotice};
use crate::model::Song;
use crate::queue::RepeatMode;

use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::theme::{
    ActionButton, ButtonStyle, SurfaceView, color_accent, color_base, color_muted, color_subdued,
    color_text, font_medium, font_mono_digits, font_regular, format_time_f64, hex_color,
    increase_contrast, inset_rect, make_label, make_spinner,
};

pub struct TrackSliderIvars {
    hovered: Cell<bool>,
    dragging: Cell<bool>,
    focused: Cell<bool>,
    duration_secs: Cell<f64>,
    value_desc: RefCell<String>,
    is_seek: Cell<bool>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    on_begin: RefCell<Option<Box<dyn Fn()>>>,
    on_change: RefCell<Option<Box<dyn Fn(f64)>>>,
    on_end: RefCell<Option<Box<dyn Fn(f64)>>>,
    on_step: RefCell<Option<Box<dyn Fn(f64)>>>,
}

impl Default for TrackSliderIvars {
    fn default() -> Self {
        Self {
            hovered: Cell::new(false),
            dragging: Cell::new(false),
            focused: Cell::new(false),
            duration_secs: Cell::new(0.0),
            value_desc: RefCell::new(String::new()),
            is_seek: Cell::new(false),
            tracking_area: RefCell::new(None),
            on_begin: RefCell::new(None),
            on_change: RefCell::new(None),
            on_end: RefCell::new(None),
            on_step: RefCell::new(None),
        }
    }
}

define_class!(
    #[unsafe(super(NSSlider, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TrackSliderIvars]
    pub struct TrackSlider;

    impl TrackSlider {
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                self.ivars().focused.set(true);
                NSView::setNeedsDisplay(self, true);
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok {
                self.ivars().focused.set(false);
                NSView::setNeedsDisplay(self, true);
            }
            ok
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            if let Some(old) = self.ivars().tracking_area.borrow_mut().take() {
                self.removeTrackingArea(&old);
            }
            let opts = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveInKeyWindow
                | NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    self.bounds(),
                    opts,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *self.ivars().tracking_area.borrow_mut() = Some(area);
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

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if !self.isEnabled() {
                return;
            }
            self.ivars().dragging.set(true);
            if let Some(cb) = self.ivars().on_begin.borrow().as_ref() {
                cb();
            }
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
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if !self.isEnabled() {
                return;
            }
            let code = event.keyCode();
            // 123 = Left, 124 = Right, 125 = Down, 126 = Up
            let delta = match code {
                123 | 125 => Some(-1.0),
                124 | 126 => Some(1.0),
                _ => None,
            };
            if let Some(dir) = delta {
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
            if let Some(cb) = self.ivars().on_begin.borrow().as_ref() {
                cb();
            }
            if let Some(cb) = self.ivars().on_end.borrow().as_ref() {
                cb(self.doubleValue());
            }
        }

        #[unsafe(method_id(accessibilityValueDescription))]
        fn accessibility_value_description(&self) -> Option<Retained<NSString>> {
            if self.ivars().is_seek.get() {
                Some(NSString::from_str(&self.ivars().value_desc.borrow()))
            } else {
                let pct = self.doubleValue().round() as i64;
                Some(NSString::from_str(&format!("{pct}%")))
            }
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
            let track_h = 4.0;
            let track_y = (bounds.size.height - track_h) * 0.5;
            let pad = 5.0;
            let track_w = (bounds.size.width - pad * 2.0).max(8.0);

            let full_rect = NSRect::new(NSPoint::new(pad, track_y), NSSize::new(track_w, track_h));
            let track_bg = if self.isEnabled() {
                hex_color(0x555555, 1.0)
            } else {
                hex_color(0x333333, 1.0)
            };
            track_bg.setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(full_rect, 2.0, 2.0).fill();

            let frac = (self.doubleValue() / 100.0).clamp(0.0, 1.0);
            let fill_w = track_w * frac;
            let active = self.ivars().hovered.get() || self.ivars().dragging.get();
            if self.isEnabled() && fill_w > 0.0 {
                let fill_color = if active {
                    color_accent()
                } else {
                    color_text()
                };
                fill_color.setFill();
                let fill_rect =
                    NSRect::new(NSPoint::new(pad, track_y), NSSize::new(fill_w, track_h));
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(fill_rect, 2.0, 2.0)
                    .fill();
            }

            if self.isEnabled() && active {
                let knob_d = 10.0;
                let kx = pad + fill_w - knob_d * 0.5;
                let ky = (bounds.size.height - knob_d) * 0.5;
                color_text().setFill();
                NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                    NSPoint::new(kx, ky),
                    NSSize::new(knob_d, knob_d),
                ))
                .fill();
            }

            if self.isEnabled() && self.ivars().focused.get() {
                NSColor::whiteColor().setStroke();
                let inset = inset_rect(bounds, 1.0, 1.0);
                let r = (inset.size.height * 0.5).max(0.0);
                let fpath = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inset, r, r);
                fpath.setLineWidth(2.0);
                fpath.stroke();
            }
        }
    }
);

impl TrackSlider {
    fn new(mtm: MainThreadMarker, is_seek: bool) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TrackSliderIvars::default());
        let s: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(100.0, 18.0))]
        };
        s.ivars().is_seek.set(is_seek);
        s.setMinValue(0.0);
        s.setMaxValue(100.0);
        s.setDoubleValue(0.0);
        s.setContinuous(true);
        s.setFocusRingType(NSFocusRingType::None);
        unsafe {
            s.setTarget(Some(&s));
            s.setAction(Some(sel!(handleAxAction:)));
        }
        s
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
        let pad = 5.0;
        let track_w = (self.bounds().size.width - pad * 2.0).max(1.0);
        let pct = ((loc.x - pad) / track_w).clamp(0.0, 1.0) * 100.0;
        self.setDoubleValue(pct);
        if self.ivars().is_seek.get() {
            let dur = self.ivars().duration_secs.get();
            if dur > 0.0 {
                let pos = (pct / 100.0) * dur;
                *self.ivars().value_desc.borrow_mut() =
                    format!("{} of {}", format_time_f64(pos), format_time_f64(dur));
            }
        }
        NSView::setNeedsDisplay(self, true);
    }
}

#[derive(Default)]
pub struct PlayerBarObserverIvars {
    on_spinner_timer: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PlayerBarObserverIvars]
    pub struct PlayerBarObserver;

    impl PlayerBarObserver {
        #[unsafe(method(spinnerTimerFired:))]
        fn spinner_timer_fired(&self, _timer: Option<&NSTimer>) {
            if let Some(cb) = self.ivars().on_spinner_timer.borrow().as_ref() {
                cb();
            }
        }
    }
);

pub struct PlayerBar {
    art_cache: ArtCache,
    pub view: Retained<SurfaceView>,
    track_art: Retained<ArtView>,
    track_title: Retained<NSTextField>,
    track_subtitle: Retained<NSTextField>,
    pub add_button: Retained<ActionButton>,
    pub shuffle_btn: Retained<ActionButton>,
    pub prev_btn: Retained<ActionButton>,
    pub play_pause_btn: Retained<ActionButton>,
    pub next_btn: Retained<ActionButton>,
    pub repeat_btn: Retained<ActionButton>,
    elapsed_label: Retained<NSTextField>,
    elapsed_spinner: Retained<NSProgressIndicator>,
    pub seek_slider: Retained<TrackSlider>,
    remaining_label: Retained<NSTextField>,
    pub player_toggle_btn: Retained<ActionButton>,
    pub mute_btn: Retained<ActionButton>,
    pub volume_slider: Retained<TrackSlider>,
    current_song: Rc<RefCell<Option<Song>>>,
    current_vol: Rc<Cell<f64>>,
    last_nonzero_vol: Rc<Cell<f64>>,
    write_enabled: Cell<bool>,
    last_is_playing: Cell<Option<bool>>,
    last_repeat: Cell<Option<RepeatMode>>,
    last_muted: Cell<Option<bool>>,
    last_column_visible: Cell<Option<bool>>,
    last_increase_contrast: Cell<bool>,
    buffering_since: Cell<Option<Instant>>,
    spinner_timer: RefCell<Option<Retained<NSTimer>>>,
    observer: Retained<PlayerBarObserver>,
}

impl PlayerBar {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        art_cache: ArtCache,
        on_add_to_playlist: Rc<dyn Fn(Vec<Song>, &NSView)>,
    ) -> Self {
        let view = SurfaceView::new(mtm);
        view.set_background(Some(color_base()));

        let track_art = ArtView::new(mtm, 4.0);
        track_art.setHidden(true);

        let track_title = make_label(mtm, "", &font_medium(14.0), &color_text());
        track_title.setAccessibilityIdentifier(Some(ns_string!("bar.title")));
        track_title.setHidden(true);

        let track_subtitle = make_label(mtm, "", &font_regular(12.0), &color_subdued());
        track_subtitle.setAccessibilityIdentifier(Some(ns_string!("bar.subtitle")));
        track_subtitle.setHidden(true);

        let add_button = ActionButton::new(mtm, ButtonStyle::RoundOutlined);
        add_button.set_symbol("plus", 13.0, "Add to Playlist");
        add_button.setAccessibilityIdentifier(Some(ns_string!("bar.add")));
        add_button.setHidden(true);

        let current_song: Rc<RefCell<Option<Song>>> = Rc::new(RefCell::new(None));
        let song_ref = current_song.clone();
        let add_weak = Weak::from_retained(&add_button);
        add_button.set_on_click(move || {
            if let (Some(song), Some(btn)) = (song_ref.borrow().clone(), add_weak.load()) {
                on_add_to_playlist(vec![song], &btn);
            }
        });

        let shuffle_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        shuffle_btn.set_symbol("shuffle", 15.0, "Shuffle");
        shuffle_btn.setAccessibilityIdentifier(Some(ns_string!("transport.shuffle")));
        unsafe { shuffle_btn.setAccessibilityValue(Some(ns_string!("off"))) };
        {
            let send = send.clone();
            shuffle_btn.set_on_click(move || send(Message::ToggleShuffle));
        }

        let prev_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        prev_btn.set_symbol("backward.end.fill", 15.0, "Previous");
        prev_btn.setAccessibilityIdentifier(Some(ns_string!("transport.previous")));
        {
            let send = send.clone();
            prev_btn.set_on_click(move || send(Message::Previous));
        }

        let play_pause_btn = ActionButton::new(mtm, ButtonStyle::WhiteCircle);
        play_pause_btn.set_symbol("play.fill", 14.0, "Play");
        play_pause_btn.setAccessibilityIdentifier(Some(ns_string!("transport.playPause")));
        {
            let send = send.clone();
            play_pause_btn.set_on_click(move || send(Message::PlayPause));
        }

        let next_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        next_btn.set_symbol("forward.end.fill", 15.0, "Next");
        next_btn.setAccessibilityIdentifier(Some(ns_string!("transport.next")));
        {
            let send = send.clone();
            next_btn.set_on_click(move || send(Message::Next));
        }

        let repeat_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        repeat_btn.set_symbol("repeat", 15.0, "Repeat");
        repeat_btn.setAccessibilityIdentifier(Some(ns_string!("transport.repeat")));
        unsafe { repeat_btn.setAccessibilityValue(Some(ns_string!("Off"))) };
        {
            let send = send.clone();
            repeat_btn.set_on_click(move || send(Message::CycleRepeat));
        }

        let elapsed_label = make_label(mtm, "0:00", &font_mono_digits(11.0), &color_subdued());
        elapsed_label.setAlignment(NSTextAlignment::Right);
        elapsed_label.setAccessibilityIdentifier(Some(ns_string!("transport.elapsed")));

        let elapsed_spinner = make_spinner(mtm, NSControlSize::Mini);
        elapsed_spinner.setHidden(true);

        let seek_slider = TrackSlider::new(mtm, true);
        seek_slider.setAccessibilityIdentifier(Some(ns_string!("transport.seek")));
        seek_slider.setAccessibilityLabel(Some(ns_string!("Playback position")));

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
                if dur > 0.0 {
                    send(Message::EndSeek((pct / 100.0) * dur));
                } else {
                    send(Message::EndSeek(0.0));
                }
            }));
        }
        {
            let send = send.clone();
            *seek_slider.ivars().on_step.borrow_mut() = Some(Box::new(move |dir| {
                send(Message::SeekBy(dir * 5.0));
            }));
        }

        let remaining_label = make_label(mtm, "—:—", &font_mono_digits(11.0), &color_subdued());
        remaining_label.setAlignment(NSTextAlignment::Left);
        remaining_label.setAccessibilityIdentifier(Some(ns_string!("transport.remaining")));

        let player_toggle_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        player_toggle_btn.set_symbol("sidebar.right", 15.0, "Show Now Playing");
        player_toggle_btn.setAccessibilityIdentifier(Some(ns_string!("bar.playerToggle")));
        {
            let send = send.clone();
            player_toggle_btn.set_on_click(move || send(Message::TogglePlayerColumn));
        }

        let current_vol = Rc::new(Cell::new(1.0));
        let last_nonzero_vol = Rc::new(Cell::new(1.0));

        let mute_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        mute_btn.set_symbol("speaker.wave.2.fill", 14.0, "Mute");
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

        let volume_slider = TrackSlider::new(mtm, false);
        volume_slider.setAccessibilityIdentifier(Some(ns_string!("transport.volume")));
        volume_slider.setAccessibilityLabel(Some(ns_string!("Volume")));
        volume_slider.setDoubleValue(100.0);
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
            let send = send;
            *volume_slider.ivars().on_step.borrow_mut() = Some(Box::new(move |dir| {
                send(Message::AdjustVolume(dir * 0.05));
            }));
        }

        let observer: Retained<PlayerBarObserver> = unsafe {
            msg_send![
                super(PlayerBarObserver::alloc(mtm).set_ivars(PlayerBarObserverIvars::default())),
                init
            ]
        };
        {
            let el_w = Weak::from_retained(&elapsed_label);
            let sp_w = Weak::from_retained(&elapsed_spinner);
            *observer.ivars().on_spinner_timer.borrow_mut() = Some(Box::new(move || {
                if let (Some(el), Some(sp)) = (el_w.load(), sp_w.load()) {
                    el.setHidden(true);
                    sp.setHidden(false);
                    unsafe { sp.startAnimation(None) };
                }
            }));
        }

        view.addSubview(&track_art);
        view.addSubview(&track_title);
        view.addSubview(&track_subtitle);
        view.addSubview(&add_button);

        view.addSubview(&shuffle_btn);
        view.addSubview(&prev_btn);
        view.addSubview(&play_pause_btn);
        view.addSubview(&next_btn);
        view.addSubview(&repeat_btn);
        view.addSubview(&elapsed_label);
        view.addSubview(&elapsed_spinner);
        view.addSubview(&seek_slider);
        view.addSubview(&remaining_label);

        view.addSubview(&player_toggle_btn);
        view.addSubview(&mute_btn);
        view.addSubview(&volume_slider);

        Self {
            art_cache,
            view,
            track_art,
            track_title,
            track_subtitle,
            add_button,
            shuffle_btn,
            prev_btn,
            play_pause_btn,
            next_btn,
            repeat_btn,
            elapsed_label,
            elapsed_spinner,
            seek_slider,
            remaining_label,
            player_toggle_btn,
            mute_btn,
            volume_slider,
            current_song,
            current_vol,
            last_nonzero_vol,
            write_enabled: Cell::new(true),
            last_is_playing: Cell::new(None),
            last_repeat: Cell::new(None),
            last_muted: Cell::new(None),
            last_column_visible: Cell::new(None),
            last_increase_contrast: Cell::new(increase_contrast()),
            buffering_since: Cell::new(None),
            spinner_timer: RefCell::new(None),
            observer,
        }
    }

    pub fn layout(&self, width: f64) {
        let h = 72.0;
        let view_rect = NSRect::new(self.view.frame().origin, NSSize::new(width, h));
        if self.view.frame() != view_rect {
            self.view.setFrame(view_rect);
        }

        let right_zone_w = 16.0 + 96.0 + 6.0 + 28.0 + 8.0 + 30.0; // 184.0
        let right_start = (width - right_zone_w).max(0.0);
        let add_space = if self.write_enabled.get() { 36.0 } else { 0.0 };
        let copy_x = 82.0;
        let left_min_end = copy_x + 40.0 + add_space + 12.0;

        let left_w = (width * 0.30).max(200.0);
        let right_w = (width * 0.30).max(170.0);
        let max_center_w = (right_start - left_min_end - 16.0).clamp(200.0, 720.0);
        let center_w = (width - left_w - right_w - 24.0).clamp(200.0, max_center_w);
        let center_x = ((width - center_w) * 0.5)
            .clamp(left_min_end + 8.0, (right_start - center_w - 8.0).max(left_min_end + 8.0));

        // Left zone
        self.track_art
            .setFrame(NSRect::new(NSPoint::new(16.0, 8.0), NSSize::new(56.0, 56.0)));
        let max_copy_w = (center_x - copy_x - add_space - 14.0).max(40.0);
        let title_need = self
            .track_title
            .sizeThatFits(NSSize::new(max_copy_w, 22.0))
            .width
            .ceil();
        let sub_need = self
            .track_subtitle
            .sizeThatFits(NSSize::new(max_copy_w, 20.0))
            .width
            .ceil();
        let copy_w = if self.write_enabled.get() {
            title_need.max(sub_need).clamp(40.0, max_copy_w)
        } else {
            max_copy_w
        };
        self.track_title
            .setFrame(NSRect::new(NSPoint::new(copy_x, 18.0), NSSize::new(copy_w, 18.0)));
        self.track_subtitle
            .setFrame(NSRect::new(NSPoint::new(copy_x, 38.0), NSSize::new(copy_w, 16.0)));
        self.add_button.setFrame(NSRect::new(
            NSPoint::new(copy_x + copy_w + 8.0, 22.0),
            NSSize::new(28.0, 28.0),
        ));

        // Center zone: buttons + seek row
        let btn_y = 8.0;
        let mid_x = center_x + center_w * 0.5;
        self.play_pause_btn.setFrame(NSRect::new(
            NSPoint::new(mid_x - 16.0, btn_y),
            NSSize::new(32.0, 32.0),
        ));
        self.prev_btn.setFrame(NSRect::new(
            NSPoint::new(mid_x - 16.0 - 12.0 - 30.0, btn_y + 1.0),
            NSSize::new(30.0, 30.0),
        ));
        self.shuffle_btn.setFrame(NSRect::new(
            NSPoint::new(mid_x - 16.0 - 12.0 - 30.0 - 10.0 - 30.0, btn_y + 1.0),
            NSSize::new(30.0, 30.0),
        ));
        self.next_btn.setFrame(NSRect::new(
            NSPoint::new(mid_x + 16.0 + 12.0, btn_y + 1.0),
            NSSize::new(30.0, 30.0),
        ));
        self.repeat_btn.setFrame(NSRect::new(
            NSPoint::new(mid_x + 16.0 + 12.0 + 30.0 + 10.0, btn_y + 1.0),
            NSSize::new(30.0, 30.0),
        ));

        let seek_w = center_w.min(460.0);
        let seek_x = center_x + (center_w - seek_w) * 0.5;
        let time_w = 48.0;
        self.elapsed_label.setFrame(NSRect::new(
            NSPoint::new(seek_x, 47.0),
            NSSize::new(time_w, 15.0),
        ));
        self.elapsed_spinner.setFrame(NSRect::new(
            NSPoint::new(seek_x + time_w - 14.0, 48.5),
            NSSize::new(12.0, 12.0),
        ));
        self.seek_slider.setFrame(NSRect::new(
            NSPoint::new(seek_x + time_w + 6.0, 45.0),
            NSSize::new((seek_w - time_w * 2.0 - 12.0).max(50.0), 18.0),
        ));
        self.remaining_label.setFrame(NSRect::new(
            NSPoint::new(seek_x + seek_w - time_w, 47.0),
            NSSize::new(time_w, 15.0),
        ));

        // Right zone
        let vol_x = width - 16.0 - 96.0;
        self.volume_slider.setFrame(NSRect::new(
            NSPoint::new(vol_x, 27.0),
            NSSize::new(96.0, 18.0),
        ));
        self.mute_btn.setFrame(NSRect::new(
            NSPoint::new(vol_x - 34.0, 22.0),
            NSSize::new(28.0, 28.0),
        ));
        self.player_toggle_btn.setFrame(NSRect::new(
            NSPoint::new(vol_x - 34.0 - 38.0, 21.0),
            NSSize::new(30.0, 30.0),
        ));
    }

    pub fn render(&self, app: &App) {
        self.write_enabled.set(app.write_enabled);
        let contrast_changed =
            increase_contrast() != self.last_increase_contrast.replace(increase_contrast());
        let now = app.now_playing();
        let has_current = now.is_some();

        if let Some(entry) = now {
            *self.current_song.borrow_mut() = Some(entry.song.clone());
            self.track_art.setHidden(false);
            self.track_title.setHidden(false);
            self.track_subtitle.setHidden(false);
            self.add_button.setHidden(!app.write_enabled);
            self.add_button.setEnabled(app.can_write_playlists());

            self.art_cache.bind_art(
                &self.track_art,
                entry.song.thumbnail_url.as_deref(),
                ArtFallbackKind::Song,
            );
            self.track_title
                .setStringValue(&NSString::from_str(&entry.song.title));
            self.track_title.setTextColor(Some(&color_text()));
            let artists = if entry.song.artists.is_empty() {
                "Unknown artist".to_string()
            } else {
                entry.song.artists.join(", ")
            };
            self.track_subtitle
                .setStringValue(&NSString::from_str(&artists));
            self.track_subtitle.setTextColor(Some(&color_subdued()));
        } else {
            *self.current_song.borrow_mut() = None;
            self.track_art.setHidden(true);
            self.track_title.setHidden(true);
            self.track_subtitle.setHidden(true);
            self.add_button.setHidden(true);
        }

        // Transport controls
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

        let is_playing = matches!(
            app.player.status,
            PlaybackStatus::Playing | PlaybackStatus::Buffering
        );
        if self.last_is_playing.get() != Some(is_playing) {
            self.last_is_playing.set(Some(is_playing));
            if is_playing {
                self.play_pause_btn.set_symbol("pause.fill", 14.0, "Pause");
            } else {
                self.play_pause_btn.set_symbol("play.fill", 14.0, "Play");
            }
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
            self.repeat_btn.set_symbol(rep_sym, 15.0, "Repeat");
            unsafe {
                self.repeat_btn
                    .setAccessibilityValue(Some(&NSString::from_str(rep_val)));
            }
        }
        let rep_active = repeat != RepeatMode::Off;
        self.repeat_btn
            .set_active_accent(has_current && rep_active, has_current && rep_active);

        // Seek & times
        let dur_opt = app
            .player
            .duration_secs
            .or_else(|| now.and_then(|e| e.song.duration_secs.map(|d| d as f64)));
        let dur = dur_opt.unwrap_or(0.0);
        let pos = app.player.position_secs.max(0.0);
        let pct = if dur > 0.0 {
            (pos / dur * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };

        let buffering = has_current && app.player.status == PlaybackStatus::Buffering;
        let show_spinner = if buffering {
            if self.buffering_since.get().is_none() {
                self.buffering_since.set(Some(Instant::now()));
                if let Some(old) = self.spinner_timer.borrow_mut().take() {
                    old.invalidate();
                }
                let timer = unsafe {
                    NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                        0.25,
                        &*self.observer,
                        sel!(spinnerTimerFired:),
                        None,
                        false,
                    )
                };
                *self.spinner_timer.borrow_mut() = Some(timer);
                false
            } else {
                self.buffering_since
                    .get()
                    .is_some_and(|t| t.elapsed().as_millis() >= 250)
            }
        } else {
            self.buffering_since.set(None);
            if let Some(old) = self.spinner_timer.borrow_mut().take() {
                old.invalidate();
            }
            false
        };

        if show_spinner {
            self.elapsed_label.setHidden(true);
            self.elapsed_spinner.setHidden(false);
            unsafe { self.elapsed_spinner.startAnimation(None) };
        } else {
            unsafe { self.elapsed_spinner.stopAnimation(None) };
            self.elapsed_spinner.setHidden(true);
            self.elapsed_label.setHidden(false);
            let el_text = if has_current {
                format_time_f64(pos)
            } else {
                "0:00".to_string()
            };
            self.elapsed_label
                .setStringValue(&NSString::from_str(&el_text));
            let el_col = if has_current {
                color_subdued()
            } else {
                color_muted()
            };
            self.elapsed_label.setTextColor(Some(&el_col));
        }

        let dur_text = if has_current && dur > 0.0 {
            format_time_f64(dur)
        } else {
            "—:—".to_string()
        };
        self.remaining_label
            .setStringValue(&NSString::from_str(&dur_text));
        let rem_col = if has_current {
            color_subdued()
        } else {
            color_muted()
        };
        self.remaining_label.setTextColor(Some(&rem_col));

        let seek_enabled = has_current
            && app.player.webkit_started
            && dur > 0.0
            && !matches!(app.player.notice, Some(PlayerNotice::BlockedEmbed { .. }));
        self.seek_slider.setEnabled(seek_enabled);
        self.seek_slider.ivars().duration_secs.set(dur);
        if !self.seek_slider.ivars().dragging.get() {
            self.seek_slider.setDoubleValue(pct);
            NSView::setNeedsDisplay(&self.seek_slider, true);
        }
        let val_desc = format!("{} of {}", format_time_f64(pos), dur_text);
        *self.seek_slider.ivars().value_desc.borrow_mut() = val_desc;

        // Right zone
        if self.last_column_visible.get() != Some(app.player.column_visible) {
            self.last_column_visible.set(Some(app.player.column_visible));
            let label = if app.player.column_visible {
                "Hide Now Playing"
            } else {
                "Show Now Playing"
            };
            self.player_toggle_btn
                .set_symbol("sidebar.right", 15.0, label);
        }
        self.player_toggle_btn
            .set_active_accent(app.player.column_visible, app.player.column_visible);

        let vol = app.player.volume.clamp(0.0, 1.0);
        self.current_vol.set(vol);
        if vol > 0.01 {
            self.last_nonzero_vol.set(vol);
        }
        self.mute_btn.setEnabled(has_current);
        self.volume_slider.setEnabled(has_current);
        let muted = vol <= 0.001;
        if self.last_muted.get() != Some(muted) {
            self.last_muted.set(Some(muted));
            if muted {
                self.mute_btn.set_symbol("speaker.slash.fill", 14.0, "Unmute");
            } else {
                self.mute_btn.set_symbol("speaker.wave.2.fill", 14.0, "Mute");
            }
        }
        if !self.volume_slider.ivars().dragging.get() {
            self.volume_slider.setDoubleValue(vol * 100.0);
            NSView::setNeedsDisplay(&self.volume_slider, true);
        }

        if contrast_changed {
            for btn in [
                &self.add_button,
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

        self.layout(self.view.bounds().size.width);
    }
}
