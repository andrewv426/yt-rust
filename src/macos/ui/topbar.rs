use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSBezierPath, NSControl, NSControlTextEditingDelegate, NSEvent,
    NSFocusRingType, NSFontAttributeName, NSFontWeightRegular, NSForegroundColorAttributeName,
    NSImageView, NSResponder, NSSearchField, NSSearchFieldCell, NSSearchFieldDelegate, NSTextField,
    NSTextFieldDelegate, NSTextView, NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{
    NSAttributedString, NSAttributedStringKey, NSDictionary, NSNotification, NSPoint, NSRect,
    NSSize, NSString, ns_string,
};

use crate::app::{App, Message, SidebarSelection};

use super::theme::{
    ActionButton, ButtonStyle, SurfaceView, color_row_hover, color_subdued, color_text,
    font_regular, inset_rect, install_tracking_area, is_pointer_in_view, symbol_with_color,
};

pub const TOOLBAR_H: f64 = 48.0;

pub struct SearchBoxIvars {
    hovered: Cell<bool>,
    focused: Cell<bool>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    on_click: RefCell<Option<Box<dyn Fn()>>>,
}

impl Default for SearchBoxIvars {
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
    #[ivars = SearchBoxIvars]
    pub struct SearchBoxView;

    impl SearchBoxView {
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
                    | NSTrackingAreaOptions::ActiveInKeyWindow,
            );
            let now_hovered = is_pointer_in_view(self);
            if self.ivars().hovered.replace(now_hovered) != now_hovered {
                self.setNeedsDisplay(true);
            }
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
            let focused = self.ivars().focused.get();
            let hovered = self.ivars().hovered.get();
            if focused || hovered {
                let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 7.0, 7.0);
                color_row_hover().setFill();
                path.fill();
            }
            if focused {
                let inset = inset_rect(bounds, 0.75, 0.75);
                let ring = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inset, 6.25, 6.25);
                color_text().setStroke();
                ring.setLineWidth(1.5);
                ring.stroke();
            }
        }
    }
);

impl SearchBoxView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SearchBoxIvars::default());
        let v: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(300.0, 32.0))]
        };
        v.setWantsLayer(true);
        v
    }

    fn set_focused(&self, focused: bool) -> bool {
        if self.ivars().focused.get() != focused {
            self.ivars().focused.set(focused);
            self.setNeedsDisplay(true);
            true
        } else {
            false
        }
    }
}

type BoolCallback = RefCell<Option<Box<dyn Fn() -> bool>>>;
type TextCallback = RefCell<Option<Box<dyn Fn(String)>>>;

pub struct SearchHandlers {
    pub on_text_change: Box<dyn Fn(String)>,
    pub on_open: Box<dyn Fn()>,
    pub on_close: Box<dyn Fn()>,
    pub on_escape: Box<dyn Fn() -> bool>,
    pub on_submit: Box<dyn Fn(String)>,
    pub on_arrow_down: Box<dyn Fn()>,
    pub on_arrow_up: Box<dyn Fn() -> bool>,
}

pub struct SearchFieldIvars {
    on_focus: RefCell<Option<Box<dyn Fn(bool)>>>,
    on_mouse_down: RefCell<Option<Box<dyn Fn()>>>,
    on_text_change: TextCallback,
    on_open_suggestions: RefCell<Option<Box<dyn Fn()>>>,
}

impl Default for SearchFieldIvars {
    fn default() -> Self {
        Self {
            on_focus: RefCell::new(None),
            on_mouse_down: RefCell::new(None),
            on_text_change: RefCell::new(None),
            on_open_suggestions: RefCell::new(None),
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
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(300.0, 20.0))]
        };
        field.setBezeled(false);
        field.setBordered(false);
        field.setDrawsBackground(false);
        field.setFocusRingType(NSFocusRingType::None);
        let font = font_regular(13.0);
        field.setFont(Some(&font));
        field.setTextColor(Some(&color_text()));
        let placeholder_color = color_subdued();
        let placeholder_attrs = unsafe {
            let keys: [&NSAttributedStringKey; 2] = [NSFontAttributeName, NSForegroundColorAttributeName];
            let vals: [&objc2::runtime::AnyObject; 2] = [
                &*(&*font as *const objc2_app_kit::NSFont as *const objc2::runtime::AnyObject),
                &*(&*placeholder_color as *const objc2_app_kit::NSColor as *const objc2::runtime::AnyObject),
            ];
            NSDictionary::from_slices(&keys, &vals)
        };
        let placeholder = unsafe {
            NSAttributedString::initWithString_attributes(
                NSAttributedString::alloc(),
                ns_string!("Search songs, artists, albums"),
                Some(&placeholder_attrs),
            )
        };
        field.setPlaceholderAttributedString(Some(&placeholder));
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
    search_field: Weak<GlobalSearchField>,
    search_box: Weak<SearchBoxView>,
    search_icon: Weak<NSImageView>,
    on_arrow_down: RefCell<Option<Box<dyn Fn()>>>,
    on_arrow_up: BoolCallback,
    on_escape: BoolCallback,
    on_submit: TextCallback,
    on_close_suggestions: RefCell<Option<Box<dyn Fn()>>>,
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
            // textDidChange on GlobalSearchField handles typing and selftest updates once
        }

        #[unsafe(method(controlTextDidEndEditing:))]
        fn control_text_did_end_editing(&self, _notification: &NSNotification) {
            if let Some(cb) = self.ivars().on_close_suggestions.borrow().as_ref() {
                cb();
            }
            if let Some(box_view) = self.ivars().search_box.load()
                && box_view.set_focused(false)
                && let Some(icon) = self.ivars().search_icon.load()
            {
                set_search_icon_focused(&icon, false);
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
                if let Some(cb) = self.ivars().on_submit.borrow().as_ref() {
                    cb(query);
                } else {
                    (self.ivars().send)(Message::SubmitSearch(query));
                }
            }
        }
    }
);

impl SearchFieldDelegate {
    fn handle_command(&self, command_selector: Sel) -> bool {
        if command_selector == sel!(insertNewline:) {
            if let Some(field) = self.ivars().search_field.load() {
                let query = field.stringValue().to_string();
                if let Some(cb) = self.ivars().on_submit.borrow().as_ref() {
                    cb(query);
                } else {
                    (self.ivars().send)(Message::SubmitSearch(query));
                }
            }
            return true;
        }
        if command_selector == sel!(cancelOperation:) {
            if let Some(cb) = self.ivars().on_escape.borrow().as_ref()
                && cb()
            {
                return true;
            }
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
        if command_selector == sel!(moveUp:) {
            if let Some(cb) = self.ivars().on_arrow_up.borrow().as_ref() {
                return cb();
            }
            return false;
        }
        if command_selector == sel!(insertTab:) || command_selector == sel!(insertBacktab:) {
            if let Some(cb) = self.ivars().on_close_suggestions.borrow().as_ref() {
                cb();
            }
            return false;
        }
        false
    }
}

fn set_search_icon_focused(icon: &NSImageView, focused: bool) {
    let color = if focused { color_text() } else { color_subdued() };
    if let Some(img) = symbol_with_color(
        "magnifyingglass",
        14.0,
        unsafe { NSFontWeightRegular },
        &color,
    ) {
        icon.setImage(Some(&img));
    }
}

pub struct TopBar {
    pub view: Retained<SurfaceView>,
    pub back_btn: Retained<ActionButton>,
    search_box: Retained<SearchBoxView>,
    search_icon: Retained<NSImageView>,
    pub search_field: Retained<GlobalSearchField>,
    #[allow(dead_code)]
    search_delegate: Retained<SearchFieldDelegate>,
    last_sidebar_is_search: Rc<Cell<bool>>,
}

impl TopBar {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        on_arrow_down: impl Fn() + 'static,
    ) -> Self {
        let view = SurfaceView::new(mtm);
        view.set_background(None);
        view.set_blocks_window_drag(false);

        let back_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        back_btn.set_symbol("chevron.left", 14.0, "Back");
        back_btn.setAccessibilityIdentifier(Some(ns_string!("content.back")));
        back_btn.setHidden(true);
        {
            let send_back = send.clone();
            back_btn.set_on_click(move || send_back(Message::CatalogBack));
        }
        view.addSubview(&back_btn);

        let search_box = SearchBoxView::new(mtm);
        let search_icon = NSImageView::new(mtm);
        set_search_icon_focused(&search_icon, false);
        search_icon.setAccessibilityElement(false);

        let search_field = GlobalSearchField::new(mtm);

        let search_delegate_ivars = SearchDelegateIvars {
            send: send.clone(),
            search_field: Weak::from_retained(&search_field),
            search_box: Weak::from_retained(&search_box),
            search_icon: Weak::from_retained(&search_icon),
            on_arrow_down: RefCell::new(Some(Box::new(on_arrow_down))),
            on_arrow_up: RefCell::new(None),
            on_escape: RefCell::new(None),
            on_submit: RefCell::new(None),
            on_close_suggestions: RefCell::new(None),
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

        let last_sidebar_is_search = Rc::new(Cell::new(true));
        {
            let box_weak = Weak::from_retained(&search_box);
            let icon_weak = Weak::from_retained(&search_icon);
            let send_focus = send.clone();
            let is_search_flag = last_sidebar_is_search.clone();
            *search_field.ivars().on_focus.borrow_mut() = Some(Box::new(move |focused| {
                if let Some(b) = box_weak.load() {
                    b.set_focused(focused);
                }
                if let Some(ic) = icon_weak.load() {
                    set_search_icon_focused(&ic, focused);
                }
                if focused && !is_search_flag.get() {
                    send_focus(Message::SelectSidebar(SidebarSelection::Search));
                }
            }));
        }

        {
            let send_click = send.clone();
            let is_search_flag = last_sidebar_is_search.clone();
            let field_weak = Weak::from_retained(&search_field);
            *search_field.ivars().on_mouse_down.borrow_mut() = Some(Box::new(move || {
                if let Some(field) = field_weak.load()
                    && let Some(cb) = field.ivars().on_open_suggestions.borrow().as_ref()
                {
                    cb();
                }
                if !is_search_flag.get() {
                    send_click(Message::SelectSidebar(SidebarSelection::Search));
                }
            }));
        }

        {
            let send_box_click = send;
            let field_weak = Weak::from_retained(&search_field);
            let is_search_flag = last_sidebar_is_search.clone();
            *search_box.ivars().on_click.borrow_mut() = Some(Box::new(move || {
                if let Some(field) = field_weak.load() {
                    if let Some(win) = field.window() {
                        let _ = win.makeFirstResponder(Some(&field));
                    }
                    if let Some(cb) = field.ivars().on_open_suggestions.borrow().as_ref() {
                        cb();
                    }
                }
                if !is_search_flag.get() {
                    send_box_click(Message::SelectSidebar(SidebarSelection::Search));
                }
            }));
        }

        search_box.addSubview(&search_icon);
        search_box.addSubview(&search_field);
        view.addSubview(&search_box);

        Self {
            view,
            back_btn,
            search_box,
            search_icon,
            search_field,
            search_delegate,
            last_sidebar_is_search,
        }
    }

    pub fn search_box_view(&self) -> &NSView {
        &self.search_box
    }

    pub fn set_suggestion_handlers(&self, handlers: SearchHandlers) {
        *self.search_field.ivars().on_text_change.borrow_mut() = Some(handlers.on_text_change);
        *self.search_field.ivars().on_open_suggestions.borrow_mut() = Some(handlers.on_open);
        *self.search_delegate.ivars().on_close_suggestions.borrow_mut() = Some(handlers.on_close);
        *self.search_delegate.ivars().on_escape.borrow_mut() = Some(handlers.on_escape);
        *self.search_delegate.ivars().on_submit.borrow_mut() = Some(handlers.on_submit);
        *self.search_delegate.ivars().on_arrow_down.borrow_mut() = Some(handlers.on_arrow_down);
        *self.search_delegate.ivars().on_arrow_up.borrow_mut() = Some(handlers.on_arrow_up);
    }

    pub fn focus_search(&self) {
        if let Some(win) = self.view.window() {
            let _ = win.makeFirstResponder(Some(&self.search_field));
        }
        self.search_box.set_focused(true);
        set_search_icon_focused(&self.search_icon, true);
    }

    fn is_search_focused(&self) -> bool {
        self.view.window().is_some_and(|w| {
            if let Some(fr) = w.firstResponder() {
                let ptr = Retained::as_ptr(&fr) as usize;
                let sf_ptr = Retained::as_ptr(&self.search_field) as usize;
                if ptr == sf_ptr {
                    return true;
                }
                if let Some(editor) = self.search_field.currentEditor()
                    && Retained::as_ptr(&editor) as usize == ptr
                {
                    return true;
                }
            }
            false
        })
    }

    pub fn update_focus_ring(&self) {
        let is_focused = self.is_search_focused();
        self.search_box.set_focused(is_focused);
        set_search_icon_focused(&self.search_icon, is_focused);
    }

    pub fn layout(&self, width: f64) {
        self.view
            .setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(width, TOOLBAR_H)));

        let pad_x = 24.0;
        let search_x = if self.back_btn.isHidden() {
            // align the magnifying glass flush with the 24 pt content margin
            pad_x - 10.0
        } else {
            self.back_btn.setFrame(NSRect::new(
                NSPoint::new(pad_x - 6.0, (TOOLBAR_H - 28.0) * 0.5),
                NSSize::new(28.0, 28.0),
            ));
            pad_x - 6.0 + 28.0 + 4.0
        };

        let box_w = (width - search_x - pad_x).clamp(120.0, 420.0);
        self.search_box.setFrame(NSRect::new(
            NSPoint::new(search_x, (TOOLBAR_H - 32.0) * 0.5),
            NSSize::new(box_w, 32.0),
        ));
        self.search_icon
            .setFrame(NSRect::new(NSPoint::new(10.0, 8.0), NSSize::new(16.0, 16.0)));
        self.search_field.setFrame(NSRect::new(
            NSPoint::new(34.0, 7.0),
            NSSize::new((box_w - 44.0).max(60.0), 18.0),
        ));
    }

    pub fn render(&self, app: &App) {
        let is_search = matches!(app.sidebar_selection, SidebarSelection::Search);
        self.last_sidebar_is_search.set(is_search);

        // Sync search field text without disrupting active typing
        let current_ui = self.search_field.stringValue().to_string();
        if current_ui != app.search_input {
            self.search_field
                .setStringValue(&NSString::from_str(&app.search_input));
        }

        let show_back = !app.catalog.is_empty();
        if self.back_btn.isHidden() == show_back {
            self.back_btn.setHidden(!show_back);
            self.layout(self.view.bounds().size.width);
        }
        set_search_icon_focused(&self.search_icon, self.is_search_focused());
        self.search_box.setNeedsDisplay(true);
    }
}
