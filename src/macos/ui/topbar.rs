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
    NSAttributedString, NSAttributedStringKey, NSDictionary, NSNotification, NSNumber, NSPoint,
    NSRect, NSSize, NSString, NSTimer, ns_string,
};
use objc2_quartz_core::{
    CABasicAnimation, CALayer, CAMediaTiming, CAMediaTimingFunction, CATransaction,
    kCAMediaTimingFunctionEaseOut,
};

use crate::app::{App, CatalogContent, Message, PlaylistContentState, PlaylistItemKind, SidebarSelection};
use crate::model::CatalogKind;

use super::theme::{
    ActionButton, ButtonStyle, SurfaceView, apply_field_editor_style, color_row_hover,
    color_subdued, color_text, font_regular, font_semibold, increase_contrast, inset_rect,
    install_tracking_area, is_pointer_in_view, make_label, reduce_motion, set_tinted_symbol,
};

pub const TOOLBAR_H: f64 = 48.0;
const COND_FADE_SECS: f64 = 0.12;
const MIN_SEARCH_W_WITH_TITLE: f64 = 200.0;
const MIN_COND_W: f64 = 94.0;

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

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.setNeedsDisplay(true);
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
                if let Some(editor) = self.currentEditor()
                    && let Ok(tv) = editor.downcast::<NSTextView>()
                {
                    apply_field_editor_style(&tv);
                }
                if let Some(cb) = self.ivars().on_focus.borrow().as_ref() {
                    cb(true);
                }
            }
            ok
        }

        #[unsafe(method(textDidBeginEditing:))]
        fn text_did_begin_editing(&self, notification: &NSNotification) {
            let _: () = unsafe { msg_send![super(self), textDidBeginEditing: notification] };
            if let Some(editor) = self.currentEditor()
                && let Ok(tv) = editor.downcast::<NSTextView>()
            {
                apply_field_editor_style(&tv);
            }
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

fn search_placeholder(font: &objc2_app_kit::NSFont) -> Retained<NSAttributedString> {
    let placeholder_color = color_subdued();
    let placeholder_attrs = unsafe {
        let keys: [&NSAttributedStringKey; 2] = [NSFontAttributeName, NSForegroundColorAttributeName];
        let vals: [&objc2::runtime::AnyObject; 2] = [
            &*(font as *const objc2_app_kit::NSFont as *const objc2::runtime::AnyObject),
            &*(&*placeholder_color as *const objc2_app_kit::NSColor as *const objc2::runtime::AnyObject),
        ];
        NSDictionary::from_slices(&keys, &vals)
    };
    unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            ns_string!("Search songs, artists, albums"),
            Some(&placeholder_attrs),
        )
    }
}

fn set_search_icon_focused(icon: &NSImageView, focused: bool) {
    let color = if focused { color_text() } else { color_subdued() };
    set_tinted_symbol(
        icon,
        "magnifyingglass",
        14.0,
        unsafe { NSFontWeightRegular },
        &color,
    );
}

pub struct TopBar {
    pub view: Retained<SurfaceView>,
    pub back_btn: Retained<ActionButton>,
    search_box: Retained<SearchBoxView>,
    search_icon: Retained<NSImageView>,
    pub search_field: Retained<GlobalSearchField>,
    #[allow(dead_code)]
    search_delegate: Retained<SearchFieldDelegate>,
    cond_view: Retained<SurfaceView>,
    pub play_btn: Retained<ActionButton>,
    title_label: Retained<NSTextField>,
    cond_has_content: Cell<bool>,
    cond_scrolled_past: Cell<bool>,
    cond_fits: Cell<bool>,
    cond_visible: Rc<Cell<bool>>,
    cond_anim_gen: Rc<Cell<u64>>,
    cond_is_catalog: Rc<Cell<bool>>,
    cond_title: RefCell<String>,
    last_increase_contrast: Cell<bool>,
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

        {
            let box_weak = Weak::from_retained(&search_box);
            let icon_weak = Weak::from_retained(&search_icon);
            *search_field.ivars().on_focus.borrow_mut() = Some(Box::new(move |focused| {
                if let Some(b) = box_weak.load() {
                    b.set_focused(focused);
                }
                if let Some(ic) = icon_weak.load() {
                    set_search_icon_focused(&ic, focused);
                }
            }));
        }

        {
            let field_weak = Weak::from_retained(&search_field);
            *search_field.ivars().on_mouse_down.borrow_mut() = Some(Box::new(move || {
                if let Some(field) = field_weak.load()
                    && let Some(cb) = field.ivars().on_open_suggestions.borrow().as_ref()
                {
                    cb();
                }
            }));
        }

        {
            let field_weak = Weak::from_retained(&search_field);
            *search_box.ivars().on_click.borrow_mut() = Some(Box::new(move || {
                if let Some(field) = field_weak.load() {
                    if let Some(win) = field.window() {
                        let _ = win.makeFirstResponder(Some(&field));
                    }
                    if let Some(cb) = field.ivars().on_open_suggestions.borrow().as_ref() {
                        cb();
                    }
                }
            }));
        }

        search_box.addSubview(&search_icon);
        search_box.addSubview(&search_field);
        view.addSubview(&search_box);

        let cond_view = SurfaceView::new(mtm);
        cond_view.set_background(None);
        cond_view.set_blocks_window_drag(false);
        cond_view.setHidden(true);
        if let Some(layer) = cond_view.layer() {
            layer.setOpacity(0.0);
        }

        let cond_is_catalog = Rc::new(Cell::new(false));
        let play_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        play_btn.set_symbol("play.fill", 12.0, "Play playlist");
        play_btn.setAccessibilityIdentifier(Some(ns_string!("toolbar.play")));
        {
            let send_play = send.clone();
            let is_cat = cond_is_catalog.clone();
            play_btn.set_on_click(move || {
                if is_cat.get() {
                    send_play(Message::PlayCatalog);
                } else {
                    send_play(Message::PlayPlaylist);
                }
            });
        }

        let title_label = make_label(mtm, "", &font_semibold(13.0), &color_text());
        title_label.setMaximumNumberOfLines(1);
        title_label.setUsesSingleLineMode(true);
        title_label.setAccessibilityIdentifier(Some(ns_string!("toolbar.title")));

        cond_view.addSubview(&play_btn);
        cond_view.addSubview(&title_label);
        view.addSubview(&cond_view);

        Self {
            view,
            back_btn,
            search_box,
            search_icon,
            search_field,
            search_delegate,
            cond_view,
            play_btn,
            title_label,
            cond_has_content: Cell::new(false),
            cond_scrolled_past: Cell::new(false),
            cond_fits: Cell::new(false),
            cond_visible: Rc::new(Cell::new(false)),
            cond_anim_gen: Rc::new(Cell::new(0)),
            cond_is_catalog,
            cond_title: RefCell::new(String::new()),
            last_increase_contrast: Cell::new(increase_contrast()),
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

    pub fn set_header_scrolled(&self, scrolled: bool) {
        if self.cond_scrolled_past.replace(scrolled) != scrolled {
            self.layout(self.view.bounds().size.width);
        }
    }

    fn sync_cond_visibility(&self) {
        let want = self.cond_has_content.get() && self.cond_scrolled_past.get() && self.cond_fits.get();
        if self.cond_visible.replace(want) == want {
            return;
        }
        let next_gen = self.cond_anim_gen.get().wrapping_add(1);
        self.cond_anim_gen.set(next_gen);

        let Some(layer) = self.cond_view.layer() else {
            self.cond_view.setHidden(!want);
            return;
        };
        let from_opacity = unsafe {
            layer
                .presentationLayer()
                .map(|p| p.opacity())
                .unwrap_or_else(|| layer.opacity())
        };
        let key = ns_string!("opacity");
        if reduce_motion() {
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            layer.removeAnimationForKey(key);
            layer.setOpacity(if want { 1.0 } else { 0.0 });
            CATransaction::commit();
            self.cond_view.setHidden(!want);
            return;
        }

        let target = if want { 1.0 } else { 0.0 };
        if want {
            self.cond_view.setHidden(false);
        }
        add_opacity_fade(&layer, from_opacity, target);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        layer.setOpacity(target);
        CATransaction::commit();
        if !want {
            let cv_w = Weak::from_retained(&self.cond_view);
            let vis_flag = self.cond_visible.clone();
            let gen_flag = self.cond_anim_gen.clone();
            let block = block2::RcBlock::new(move |_timer: std::ptr::NonNull<NSTimer>| {
                if gen_flag.get() == next_gen && !vis_flag.get()
                    && let Some(cv) = cv_w.load()
                {
                    cv.setHidden(true);
                }
            });
            unsafe {
                let _ = NSTimer::scheduledTimerWithTimeInterval_repeats_block(
                    COND_FADE_SECS,
                    false,
                    &block,
                );
            }
        }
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

        let box_w = if self.cond_has_content.get() && self.cond_scrolled_past.get() {
            let gap = 16.0;
            let title_w = self.title_label.sizeThatFits(NSSize::new(width, 24.0)).width;
            let desired = (28.0 + 6.0 + title_w.ceil() + 2.0).min((width * 0.45).floor());
            let avail_for_cond = width - search_x - pad_x - gap - MIN_SEARCH_W_WITH_TITLE;
            let cond_w = desired.min(avail_for_cond);
            if cond_w >= MIN_COND_W {
                self.cond_fits.set(true);
                self.cond_view.setFrame(NSRect::new(
                    NSPoint::new(width - pad_x - cond_w, (TOOLBAR_H - 28.0) * 0.5),
                    NSSize::new(cond_w, 28.0),
                ));
                self.play_btn.setFrame(NSRect::new(
                    NSPoint::ZERO,
                    NSSize::new(28.0, 28.0),
                ));
                self.title_label.setFrame(NSRect::new(
                    NSPoint::new(34.0, 5.0),
                    NSSize::new((cond_w - 34.0).max(0.0), 18.0),
                ));
                (width - search_x - pad_x - gap - cond_w).clamp(MIN_SEARCH_W_WITH_TITLE, 420.0)
            } else {
                self.cond_fits.set(false);
                (width - search_x - pad_x).clamp(120.0, 420.0)
            }
        } else {
            self.cond_fits.set(false);
            (width - search_x - pad_x).clamp(120.0, 420.0)
        };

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
        self.sync_cond_visibility();
    }

    pub fn render(&self, app: &App) {
        let cur_contrast = increase_contrast();
        if cur_contrast != self.last_increase_contrast.replace(cur_contrast) {
            self.search_box.setNeedsDisplay(true);
            set_search_icon_focused(&self.search_icon, self.is_search_focused());
            self.search_field
                .setPlaceholderAttributedString(Some(&search_placeholder(&font_regular(13.0))));
            self.title_label.setTextColor(Some(&color_text()));
            NSView::setNeedsDisplay(&self.back_btn, true);
            NSView::setNeedsDisplay(&self.play_btn, true);
        }

        // Sync search field text without disrupting active typing
        let current_ui = self.search_field.stringValue().to_string();
        if current_ui != app.search_input {
            self.search_field
                .setStringValue(&NSString::from_str(&app.search_input));
        }

        let cond_changed = if let Some(view) = app.catalog.last() {
            let title = view.title().to_string();
            let can_play = matches!(&view.content, CatalogContent::Loaded(p) if !p.songs.is_empty());
            let label = match view.request.kind() {
                CatalogKind::Artist => "Play artist",
                CatalogKind::Album => "Play album",
            };
            self.cond_is_catalog.set(true);
            let changed = !self.cond_has_content.replace(true)
                || *self.cond_title.borrow() != title;
            *self.cond_title.borrow_mut() = title.clone();
            self.title_label.setStringValue(&NSString::from_str(&title));
            self.title_label.setTextColor(Some(&color_text()));
            self.play_btn.set_symbol("play.fill", 12.0, label);
            self.play_btn.setEnabled(can_play);
            changed
        } else if matches!(app.sidebar_selection, SidebarSelection::Playlist(_)) {
            let (title, _) = app.window_title_and_subtitle();
            let can_play = matches!(
                app.playlist_content(),
                Some(PlaylistContentState::Loaded { entries, .. })
                    if entries.iter().any(|e| matches!(e.kind, PlaylistItemKind::Playable(_)))
            );
            self.cond_is_catalog.set(false);
            let changed = !self.cond_has_content.replace(true)
                || *self.cond_title.borrow() != title;
            *self.cond_title.borrow_mut() = title.clone();
            self.title_label.setStringValue(&NSString::from_str(&title));
            self.title_label.setTextColor(Some(&color_text()));
            self.play_btn.set_symbol("play.fill", 12.0, "Play playlist");
            self.play_btn.setEnabled(can_play);
            changed
        } else {
            let changed = self.cond_has_content.replace(false);
            if changed {
                self.cond_title.borrow_mut().clear();
            }
            changed
        };

        let show_back = !app.catalog.is_empty();
        let back_changed = self.back_btn.isHidden() == show_back;
        if back_changed {
            self.back_btn.setHidden(!show_back);
        }
        if back_changed || cond_changed {
            self.layout(self.view.bounds().size.width);
        } else {
            self.sync_cond_visibility();
        }
        set_search_icon_focused(&self.search_icon, self.is_search_focused());
        self.search_box.setNeedsDisplay(true);
    }
}

fn add_opacity_fade(layer: &CALayer, from: f32, to: f32) {
    let key = ns_string!("opacity");
    let anim = CABasicAnimation::animationWithKeyPath(Some(key));
    anim.setDuration(COND_FADE_SECS);
    let curve = CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseOut });
    anim.setTimingFunction(Some(&curve));
    unsafe {
        anim.setFromValue(Some(&NSNumber::new_f32(from)));
        anim.setToValue(Some(&NSNumber::new_f32(to)));
    }
    layer.addAnimation_forKey(&anim, Some(key));
}
