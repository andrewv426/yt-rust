use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceNameDarkAqua, NSBezierPath,
    NSColor, NSControl, NSControlSize, NSControlTextEditingDelegate, NSEvent, NSFocusRingType,
    NSFontWeightMedium, NSImageView, NSMenu, NSMenuItem, NSResponder, NSSearchField,
    NSSearchFieldCell, NSSearchFieldDelegate, NSTextField, NSTextFieldDelegate, NSTextView,
    NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{NSNotification, NSPoint, NSRect, NSSize, NSString, ns_string};

use crate::app::{AccountState, App, Message, PremiumAudioState, SidebarSelection};

use super::theme::{
    ActionButton, ButtonStyle, SurfaceView, channel_avatar_color, color_base, color_elevated,
    color_highlight, color_subdued, color_text, font_medium, font_regular, make_label,
    make_spinner, symbol_with_color,
};

pub struct SearchPillIvars {
    hovered: Cell<bool>,
    focused: Cell<bool>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    on_click: RefCell<Option<Box<dyn Fn()>>>,
}

impl Default for SearchPillIvars {
    fn default() -> Self {
        Self {
            hovered: Cell::new(false),
            focused: Cell::new(false),
            tracking_area: RefCell::new(None),
            on_click: RefCell::new(None),
        }
    }
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SearchPillIvars]
    pub struct SearchPillView;

    impl SearchPillView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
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
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hovered.set(false);
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            if let Some(cb) = self.ivars().on_click.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let radius = bounds.size.height * 0.5;
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius);
            let bg = if self.ivars().hovered.get() {
                color_highlight()
            } else {
                color_elevated()
            };
            bg.setFill();
            path.fill();
            if self.ivars().focused.get() {
                NSColor::whiteColor().setStroke();
                let inset = super::theme::inset_rect(bounds, 1.0, 1.0);
                let r = (inset.size.height * 0.5).max(0.0);
                let ring = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inset, r, r);
                ring.setLineWidth(2.0);
                ring.stroke();
            }
        }
    }
);

impl SearchPillView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SearchPillIvars::default());
        let v: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(400.0, 48.0))]
        };
        v.setWantsLayer(true);
        v
    }

    fn set_focused(&self, focused: bool) {
        if self.ivars().focused.get() != focused {
            self.ivars().focused.set(focused);
            self.setNeedsDisplay(true);
        }
    }
}

pub struct SearchFieldIvars {
    on_focus: RefCell<Option<Box<dyn Fn(bool)>>>,
    on_mouse_down: RefCell<Option<Box<dyn Fn()>>>,
    on_text_change: RefCell<Option<Box<dyn Fn(String)>>>,
}

impl Default for SearchFieldIvars {
    fn default() -> Self {
        Self {
            on_focus: RefCell::new(None),
            on_mouse_down: RefCell::new(None),
            on_text_change: RefCell::new(None),
        }
    }
}

define_class!(
    #[unsafe(super(NSSearchField, NSTextField, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SearchFieldIvars]
    pub struct GlobalSearchField;

    impl GlobalSearchField {
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                if let Some(cb) = self.ivars().on_focus.borrow().as_ref() {
                    cb(true);
                }
            }
            ok
        }

        #[unsafe(method(textDidBeginEditing:))]
        fn text_did_begin_editing(&self, notification: &NSNotification) {
            let _: () = unsafe { msg_send![super(self), textDidBeginEditing: notification] };
            if let Some(cb) = self.ivars().on_focus.borrow().as_ref() {
                cb(true);
            }
        }

        #[unsafe(method(textDidChange:))]
        fn text_did_change(&self, notification: Option<&NSNotification>) {
            if let Some(n) = notification {
                let _: () = unsafe { msg_send![super(self), textDidChange: n] };
            }
            if let Some(cb) = self.ivars().on_text_change.borrow().as_ref() {
                cb(self.stringValue().to_string());
            }
        }

        #[unsafe(method(textDidEndEditing:))]
        fn text_did_end_editing(&self, notification: &NSNotification) {
            let _: () = unsafe { msg_send![super(self), textDidEndEditing: notification] };
            if let Some(cb) = self.ivars().on_focus.borrow().as_ref() {
                cb(false);
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if let Some(cb) = self.ivars().on_mouse_down.borrow().as_ref() {
                cb();
            }
            let _: () = unsafe { msg_send![super(self), mouseDown: event] };
        }
    }
);

impl GlobalSearchField {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SearchFieldIvars::default());
        let field: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(300.0, 24.0))]
        };
        field.setBezeled(false);
        field.setBordered(false);
        field.setDrawsBackground(false);
        field.setFocusRingType(NSFocusRingType::None);
        field.setFont(Some(&font_regular(15.0)));
        field.setTextColor(Some(&color_text()));
        field.setPlaceholderString(Some(ns_string!("Search songs")));
        field.setSendsWholeSearchString(true);
        field.setSendsSearchStringImmediately(false);
        field.setAccessibilityIdentifier(Some(ns_string!("search.field")));
        field.setAccessibilityLabel(Some(ns_string!("Search songs")));
        if let Some(cell) = field.cell() {
            if let Ok(sc) = cell.downcast::<NSSearchFieldCell>() {
                sc.setSearchButtonCell(None);
                sc.setCancelButtonCell(None);
            }
        }
        field
    }
}

pub struct SearchDelegateIvars {
    send: Rc<dyn Fn(Message)>,
    search_field: objc2::rc::Weak<GlobalSearchField>,
    pill: objc2::rc::Weak<SearchPillView>,
    on_arrow_down: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SearchDelegateIvars]
    pub struct SearchFieldDelegate;

    unsafe impl NSObjectProtocol for SearchFieldDelegate {}

    unsafe impl NSControlTextEditingDelegate for SearchFieldDelegate {
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, _notification: &NSNotification) {
            if let Some(field) = self.ivars().search_field.load() {
                (self.ivars().send)(Message::UpdateSearchInput(field.stringValue().to_string()));
            }
        }

        #[unsafe(method(controlTextDidEndEditing:))]
        fn control_text_did_end_editing(&self, _notification: &NSNotification) {
            if let Some(pill) = self.ivars().pill.load() {
                pill.set_focused(false);
            }
        }

        #[unsafe(method(control:textView:doCommandBySelector:))]
        unsafe fn control_text_view_do_command_by_selector(
            &self,
            _control: &NSControl,
            _text_view: &NSTextView,
            command_selector: Sel,
        ) -> bool {
            self.handle_command(command_selector)
        }
    }

    unsafe impl NSTextFieldDelegate for SearchFieldDelegate {}
    unsafe impl NSSearchFieldDelegate for SearchFieldDelegate {}

    impl SearchFieldDelegate {
        #[unsafe(method(searchSubmitted:))]
        fn search_submitted(&self, _sender: Option<&NSObject>) {
            if let Some(field) = self.ivars().search_field.load() {
                let query = field.stringValue().to_string();
                (self.ivars().send)(Message::SubmitSearch(query));
            }
        }
    }
);

impl SearchFieldDelegate {
    fn handle_command(&self, command_selector: Sel) -> bool {
        if command_selector == sel!(insertNewline:) {
            if let Some(field) = self.ivars().search_field.load() {
                let query = field.stringValue().to_string();
                (self.ivars().send)(Message::SubmitSearch(query));
            }
            return true;
        }
        if command_selector == sel!(cancelOperation:) {
            if let Some(field) = self.ivars().search_field.load() {
                field.setStringValue(ns_string!(""));
            }
            (self.ivars().send)(Message::ClearSearchInput);
            return true;
        }
        if command_selector == sel!(moveDown:) {
            if let Some(cb) = self.ivars().on_arrow_down.borrow().as_ref() {
                cb();
            }
            return true;
        }
        false
    }
}

pub struct AccountMenuTargetIvars {
    on_disconnect: RefCell<Option<Box<dyn Fn()>>>,
    on_premium: RefCell<Option<Box<dyn Fn()>>>,
    /// read when the menu opens so the item title matches the current session
    premium: Cell<PremiumAudioState>,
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

        #[unsafe(method(premiumClicked:))]
        fn premium_clicked(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_premium.borrow().as_ref() {
                cb();
            }
        }
    }
);

pub struct TopBar {
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    pub view: Retained<SurfaceView>,
    search_pill: Retained<SearchPillView>,
    search_icon: Retained<NSImageView>,
    pub search_field: Retained<GlobalSearchField>,
    #[allow(dead_code)]
    search_delegate: Retained<SearchFieldDelegate>,
    pub account_button: Retained<ActionButton>,
    signing_pill: Retained<SurfaceView>,
    signing_spinner: Retained<objc2_app_kit::NSProgressIndicator>,
    signing_label: Retained<NSTextField>,
    cancel_signin_btn: Retained<ActionButton>,
    account_menu_target: Retained<AccountMenuTarget>,
    #[allow(dead_code)]
    on_request_disconnect: Rc<dyn Fn()>,
    last_sidebar_is_search: Cell<bool>,
    last_account_key: RefCell<Option<String>>,
    last_channel_name: RefCell<Option<String>>,
}

impl TopBar {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        on_arrow_down: impl Fn() + 'static,
        on_request_disconnect: Rc<dyn Fn()>,
    ) -> Self {
        let view = SurfaceView::new(mtm);
        view.set_background(Some(color_base()));
        view.set_blocks_window_drag(false);

        let search_pill = SearchPillView::new(mtm);
        let search_icon = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "magnifyingglass",
            17.0,
            unsafe { NSFontWeightMedium },
            &color_subdued(),
        ) {
            search_icon.setImage(Some(&img));
        }
        search_icon.setAccessibilityElement(false);

        let search_field = GlobalSearchField::new(mtm);

        let search_delegate_ivars = SearchDelegateIvars {
            send: send.clone(),
            search_field: Weak::from_retained(&search_field),
            pill: Weak::from_retained(&search_pill),
            on_arrow_down: RefCell::new(Some(Box::new(on_arrow_down))),
        };
        let search_delegate: Retained<SearchFieldDelegate> = unsafe {
            msg_send![super(SearchFieldDelegate::alloc(mtm).set_ivars(search_delegate_ivars)), init]
        };
        let proto: &ProtocolObject<dyn NSSearchFieldDelegate> =
            ProtocolObject::from_ref(&*search_delegate);
        unsafe {
            search_field.setDelegate(Some(proto));
            search_field.setTarget(Some(&search_delegate));
            search_field.setAction(Some(sel!(searchSubmitted:)));
        }
        {
            let send_change = send.clone();
            *search_field.ivars().on_text_change.borrow_mut() = Some(Box::new(move |txt| {
                send_change(Message::UpdateSearchInput(txt));
            }));
        }

        let pill_weak = Weak::from_retained(&search_pill);
        let send_focus = send.clone();
        let last_is_search_flag = Rc::new(Cell::new(true));
        let last_is_search_for_focus = last_is_search_flag.clone();
        *search_field.ivars().on_focus.borrow_mut() = Some(Box::new(move |focused| {
            if let Some(pill) = pill_weak.load() {
                pill.set_focused(focused);
            }
            if focused && !last_is_search_for_focus.get() {
                send_focus(Message::SelectSidebar(SidebarSelection::Search));
            }
        }));

        let send_click = send.clone();
        let field_weak_for_pill = Weak::from_retained(&search_field);
        let last_is_search_for_mouse = last_is_search_flag.clone();
        *search_field.ivars().on_mouse_down.borrow_mut() = Some(Box::new(move || {
            if !last_is_search_for_mouse.get() {
                send_click(Message::SelectSidebar(SidebarSelection::Search));
            }
        }));

        let send_pill_click = send.clone();
        *search_pill.ivars().on_click.borrow_mut() = Some(Box::new(move || {
            if let Some(field) = field_weak_for_pill.load() {
                if let Some(win) = field.window() {
                    let _ = win.makeFirstResponder(Some(&field));
                }
            }
            send_pill_click(Message::SelectSidebar(SidebarSelection::Search));
        }));

        search_pill.addSubview(&search_icon);
        search_pill.addSubview(&search_field);
        view.addSubview(&search_pill);

        let account_button = ActionButton::new(mtm, ButtonStyle::WhitePill);
        account_button.set_label_text("Connect Google Account");
        account_button.setAccessibilityIdentifier(Some(ns_string!("topbar.account")));
        view.addSubview(&account_button);

        let signing_pill = SurfaceView::new(mtm);
        signing_pill.set_background(Some(color_elevated()));
        signing_pill.set_corner_radius(16.0);
        signing_pill.setHidden(true);

        let signing_spinner = make_spinner(mtm, NSControlSize::Small);
        let signing_label =
            make_label(mtm, "Waiting for browser…", &font_medium(12.5), &color_subdued());
        signing_pill.addSubview(&signing_spinner);
        signing_pill.addSubview(&signing_label);
        view.addSubview(&signing_pill);

        let cancel_signin_btn = ActionButton::new(mtm, ButtonStyle::Text);
        cancel_signin_btn.set_label_text("Cancel");
        cancel_signin_btn.setHidden(true);
        let send_cancel = send.clone();
        cancel_signin_btn.set_on_click(move || send_cancel(Message::CancelSignIn));
        view.addSubview(&cancel_signin_btn);

        let disc_cb = on_request_disconnect.clone();
        let send_premium = send.clone();
        let account_menu_target: Retained<AccountMenuTarget> = unsafe {
            msg_send![
                super(AccountMenuTarget::alloc(mtm).set_ivars(AccountMenuTargetIvars {
                    on_disconnect: RefCell::new(Some(Box::new(move || disc_cb()))),
                    on_premium: RefCell::new(Some(Box::new(move || {
                        send_premium(Message::TogglePremiumAudio)
                    }))),
                    premium: Cell::new(PremiumAudioState::SignedOut),
                })),
                init
            ]
        };

        let mut bar = Self {
            mtm,
            send,
            view,
            search_pill,
            search_icon,
            search_field,
            search_delegate,
            account_button,
            signing_pill,
            signing_spinner,
            signing_label,
            cancel_signin_btn,
            account_menu_target,
            on_request_disconnect,
            last_sidebar_is_search: Cell::new(true),
            last_account_key: RefCell::new(None),
            last_channel_name: RefCell::new(None),
        };
        bar.wire_account_button();
        let _ = last_is_search_flag;
        bar
    }

    fn wire_account_button(&mut self) {
        // Click behavior is updated dynamically in render() based on AccountState.
    }

    pub fn focus_search(&self) {
        if let Some(win) = self.view.window() {
            let _ = win.makeFirstResponder(Some(&self.search_field));
        }
        self.search_pill.set_focused(true);
    }

    pub fn update_focus_ring(&self) {
        let is_focused = self.view.window().is_some_and(|w| {
            if let Some(fr) = w.firstResponder() {
                let ptr = Retained::as_ptr(&fr) as usize;
                let sf_ptr = Retained::as_ptr(&self.search_field) as usize;
                if ptr == sf_ptr {
                    return true;
                }
                if let Some(editor) = self.search_field.currentEditor() {
                    if Retained::as_ptr(&editor) as usize == ptr {
                        return true;
                    }
                }
            }
            false
        });
        self.search_pill.set_focused(is_focused);
    }

    pub fn layout(&self, width: f64) {
        let h = 64.0;
        self.view.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(width, h)));

        // Right account controls width
        let right_margin = 16.0;
        let account_w = if !self.signing_pill.isHidden() {
            178.0 + 8.0 + 64.0
        } else {
            match self.last_account_key.borrow().as_deref() {
                Some("connected") => 32.0,
                Some("reconnect") => 104.0,
                _ => 176.0,
            }
        };

        if !self.signing_pill.isHidden() {
            let cancel_w = 64.0;
            let pill_w = 178.0;
            let cancel_x = width - right_margin - cancel_w;
            let pill_x = cancel_x - 8.0 - pill_w;
            self.signing_pill
                .setFrame(NSRect::new(NSPoint::new(pill_x, 16.0), NSSize::new(pill_w, 32.0)));
            self.signing_spinner
                .setFrame(NSRect::new(NSPoint::new(10.0, 8.0), NSSize::new(16.0, 16.0)));
            self.signing_label
                .setFrame(NSRect::new(NSPoint::new(32.0, 7.0), NSSize::new(138.0, 18.0)));
            self.cancel_signin_btn
                .setFrame(NSRect::new(NSPoint::new(cancel_x, 16.0), NSSize::new(cancel_w, 32.0)));
        } else {
            let btn_h = 32.0;
            let btn_x = (width - right_margin - account_w).max(0.0);
            self.account_button
                .setFrame(NSRect::new(NSPoint::new(btn_x, 16.0), NSSize::new(account_w, btn_h)));
        }

        // Centered search pill, staying clear of traffic lights (~88 pt) and account control
        let left_reserve = 92.0;
        let right_reserve = right_margin + account_w + 16.0;
        let max_avail = (width - left_reserve - right_reserve).max(200.0);
        let pill_w = max_avail.min(480.0);
        let ideal_x = (width - pill_w) * 0.5;
        let pill_x = ideal_x
            .max(left_reserve)
            .min((width - right_reserve - pill_w).max(left_reserve));

        self.search_pill
            .setFrame(NSRect::new(NSPoint::new(pill_x, 8.0), NSSize::new(pill_w, 48.0)));
        self.search_icon
            .setFrame(NSRect::new(NSPoint::new(16.0, 14.0), NSSize::new(20.0, 20.0)));
        self.search_field.setFrame(NSRect::new(
            NSPoint::new(44.0, 13.0),
            NSSize::new((pill_w - 58.0).max(80.0), 22.0),
        ));
    }

    pub fn render(&self, app: &App) {
        self.account_menu_target.ivars().premium.set(app.premium_audio);
        let is_search = matches!(app.sidebar_selection, SidebarSelection::Search);
        self.last_sidebar_is_search.set(is_search);

        // Sync search field text without disrupting active typing
        let current_ui = self.search_field.stringValue().to_string();
        if current_ui != app.search_input {
            self.search_field
                .setStringValue(&NSString::from_str(&app.search_input));
        }

        // Refresh focus callback capture via search_field ivars when sidebar changes
        let send_focus = self.send.clone();
        let pill_weak = Weak::from_retained(&self.search_pill);
        *self.search_field.ivars().on_focus.borrow_mut() = Some(Box::new(move |focused| {
            if let Some(pill) = pill_weak.load() {
                pill.set_focused(focused);
            }
            if focused && !is_search {
                send_focus(Message::SelectSidebar(SidebarSelection::Search));
            }
        }));
        let send_md = self.send.clone();
        *self.search_field.ivars().on_mouse_down.borrow_mut() = Some(Box::new(move || {
            if !is_search {
                send_md(Message::SelectSidebar(SidebarSelection::Search));
            }
        }));

        let (key, channel) = match &app.account {
            AccountState::SignedOut | AccountState::TimedOut => ("signed_out", None),
            AccountState::SigningIn => ("signing_in", None),
            AccountState::ReconnectRequired => ("reconnect", None),
            AccountState::Connected { channel_name, .. } => ("connected", channel_name.clone()),
        };

        let changed = self.last_account_key.borrow().as_deref() != Some(key)
            || *self.last_channel_name.borrow() != channel;

        if changed {
            *self.last_account_key.borrow_mut() = Some(key.to_string());
            *self.last_channel_name.borrow_mut() = channel.clone();

            match key {
                "signing_in" => {
                    self.account_button.setHidden(true);
                    self.signing_pill.setHidden(false);
                    self.cancel_signin_btn.setHidden(false);
                    unsafe { self.signing_spinner.startAnimation(None) };
                    // Keep AX ID on cancel or signing pill? Put topbar.account on cancel button while signing in
                    self.cancel_signin_btn
                        .setAccessibilityIdentifier(Some(ns_string!("topbar.account")));
                }
                "reconnect" => {
                    self.signing_pill.setHidden(true);
                    unsafe { self.signing_spinner.stopAnimation(None) };
                    self.cancel_signin_btn.setHidden(true);
                    self.account_button.setHidden(false);
                    self.account_button.set_style(ButtonStyle::WhitePill);
                    self.account_button.set_label_text("Reconnect");
                    self.account_button
                        .setAccessibilityIdentifier(Some(ns_string!("topbar.account")));
                    self.account_button
                        .setToolTip(Some(ns_string!("Reconnect your Google account")));
                    let send = self.send.clone();
                    self.account_button
                        .set_on_click(move || send(Message::StartSignIn));
                }
                "connected" => {
                    self.signing_pill.setHidden(true);
                    unsafe { self.signing_spinner.stopAnimation(None) };
                    self.cancel_signin_btn.setHidden(true);
                    self.account_button.setHidden(false);
                    self.account_button.set_style(ButtonStyle::Avatar);
                    let display_name = channel
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Google Account");
                    let initial = display_name
                        .chars()
                        .next()
                        .map(|c| c.to_uppercase().to_string())
                        .unwrap_or_else(|| "G".to_string());
                    self.account_button.set_label_text(&initial);
                    self.account_button
                        .set_avatar_color(channel_avatar_color(display_name));
                    self.account_button
                        .setAccessibilityIdentifier(Some(ns_string!("topbar.account")));
                    self.account_button
                        .setAccessibilityLabel(Some(&NSString::from_str(display_name)));
                    self.account_button
                        .setToolTip(Some(&NSString::from_str(display_name)));

                    let mtm = self.mtm;
                    let btn_weak = Weak::from_retained(&self.account_button);
                    let target = self.account_menu_target.clone();
                    let ch_name = display_name.to_string();
                    self.account_button.set_on_click(move || {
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
                                &NSString::from_str(&ch_name),
                                None,
                                ns_string!(""),
                            )
                        };
                        name_item.setEnabled(false);
                        menu.addItem(&name_item);
                        menu.addItem(&NSMenuItem::separatorItem(mtm));

                        let premium = target.ivars().premium.get();
                        let premium_title = match premium {
                            PremiumAudioState::SignedOut => "Sign In for Premium Audio…",
                            PremiumAudioState::SigningIn => "Signing In to YouTube Music…",
                            PremiumAudioState::SignedIn => "Sign Out of YouTube Music",
                        };
                        let premium_item = unsafe {
                            NSMenuItem::initWithTitle_action_keyEquivalent(
                                NSMenuItem::alloc(mtm),
                                &NSString::from_str(premium_title),
                                Some(sel!(premiumClicked:)),
                                ns_string!(""),
                            )
                        };
                        premium_item.setEnabled(premium != PremiumAudioState::SigningIn);
                        unsafe {
                            premium_item.setTarget(Some(&target));
                        }
                        menu.addItem(&premium_item);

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

                        let bounds = btn.bounds();
                        let pt = NSPoint::new(0.0, bounds.size.height + 4.0);
                        menu.popUpMenuPositioningItem_atLocation_inView(None, pt, Some(&btn));
                    });
                }
                _ => {
                    self.signing_pill.setHidden(true);
                    unsafe { self.signing_spinner.stopAnimation(None) };
                    self.cancel_signin_btn.setHidden(true);
                    self.account_button.setHidden(false);
                    self.account_button.set_style(ButtonStyle::WhitePill);
                    self.account_button.set_label_text("Connect Google Account");
                    self.account_button
                        .setAccessibilityIdentifier(Some(ns_string!("topbar.account")));
                    self.account_button
                        .setToolTip(Some(ns_string!("Connect Google Account")));
                    let send = self.send.clone();
                    self.account_button
                        .set_on_click(move || send(Message::StartSignIn));
                }
            }
            self.layout(self.view.bounds().size.width);
        }
    }
}
