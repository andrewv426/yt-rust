use std::cell::{Cell, RefCell};
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityAnnouncementKey,
    NSAccessibilityAnnouncementRequestedNotification, NSAccessibilityPostNotificationWithUserInfo,
    NSAccessibilityPriorityKey, NSAccessibilityPriorityLevel, NSAppearance,
    NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSApplication, NSBackingStoreType,
    NSBezierPath, NSColor, NSControl, NSControlTextEditingDelegate, NSEvent, NSEventType,
    NSFocusRingType, NSFontWeightSemibold, NSImageView, NSModalResponse, NSPopover,
    NSPopoverBehavior, NSPopoverDelegate, NSResponder, NSScrollView, NSTableColumn,
    NSTableRowView, NSTableView, NSTableViewDataSource, NSTableViewDelegate, NSText,
    NSTextAlignment, NSTextField, NSTextFieldDelegate, NSTextView,
    NSUserInterfaceItemIdentification, NSView, NSViewController, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    NSDictionary, NSIndexSet, NSNotification, NSNumber, NSPoint, NSRect, NSRectEdge, NSSize,
    NSString, ns_string,
};

use crate::app::{App, Message, NewPlaylistSource, PlaybackStatus, PlaylistSummary};
use crate::model::{PlaylistId, PlaylistItemId, Song};

use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::theme::{
    ActionButton, ButtonStyle, SurfaceView, color_dialog_bg, color_divider, color_inline_error_bg,
    color_inline_error_border, color_inline_error_text, color_popover_bg, color_row_selected,
    color_control_bg, color_muted, color_subdued, color_surface, color_text, font_medium, font_regular, font_semibold, tint,
    inset_rect, make_label, make_wrapping_label, rgba, symbol_with_color,
};

const REMOVE_SHEET_WIDTH: f64 = 340.0;
const KEY_CODE_RETURN: u16 = 36;
const KEY_CODE_ENTER: u16 = 76;
const KEY_CODE_ESCAPE: u16 = 53;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveConfirmState {
    pub playlist_id: PlaylistId,
    pub playlist_title: String,
    pub item_ids: Vec<PlaylistItemId>,
    pub first_song_title: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalModalState {
    None,
    Disconnect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ModalMode {
    None,
    NewPlaylist,
    Remove(RemoveConfirmState),
    Disconnect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PopoverCloseAction {
    None,
    RestoreFocus,
    SuppressRestore,
}

fn is_valid_playlist_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty() && trimmed.chars().count() <= 150
}

fn remove_confirm_title(st: &RemoveConfirmState) -> String {
    if st.item_ids.len() == 1 {
        format!(
            "Remove \"{}\" from \"{}\"?",
            st.first_song_title, st.playlist_title
        )
    } else {
        format!(
            "Remove {} songs from \"{}\"?",
            st.item_ids.len(),
            st.playlist_title
        )
    }
}

fn picker_selection_count_label(count: usize) -> String {
    if count == 1 {
        "1 song selected".to_string()
    } else {
        format!("{count} songs selected")
    }
}

fn filter_writable_playlists(playlists: &[PlaylistSummary], query: &str) -> Vec<PlaylistSummary> {
    let needle = query.trim().to_lowercase();
    playlists
        .iter()
        .filter(|p| p.writable)
        .filter(|p| needle.is_empty() || p.title.to_lowercase().contains(&needle))
        .cloned()
        .collect()
}

fn native_sheet_overlaps_video(win_width: f64, main_panel_max_x_in_win: f64, sheet_width: f64) -> bool {
    // Native sheet is horizontally centered on the host window; the Now Playing video embed sits
    // to the right of the main panel after an 8pt split divider and 16pt embed inset.
    let sheet_right = (win_width + sheet_width) * 0.5;
    let video_left = main_panel_max_x_in_win + 8.0 + 16.0;
    sheet_right > video_left
}

fn current_focus_view(win: &NSWindow) -> Option<Retained<NSView>> {
    let fr = win.firstResponder()?;
    if let Ok(text) = fr.clone().downcast::<NSText>() {
        if let Some(delegate) = unsafe { text.delegate() } {
            if let Ok(obj) = delegate.downcast::<NSObject>() {
                if let Ok(view) = obj.downcast::<NSView>() {
                    return Some(view);
                }
            }
        }
    }
    fr.downcast::<NSView>().ok()
}

fn restore_focus_view(win: &NSWindow, weak_view: Option<&Weak<NSView>>) {
    let Some(weak) = weak_view else {
        return;
    };
    let Some(view) = weak.load() else {
        return;
    };
    let Some(target_win) = view.window() else {
        return;
    };
    if Retained::as_ptr(&target_win) == (win as *const NSWindow) && !view.isHiddenOrHasHiddenAncestor()
    {
        let _ = win.makeFirstResponder(Some(&view));
    }
}

fn view_or_editor_is_focused(view: &NSView) -> bool {
    let Some(win) = view.window() else {
        return false;
    };
    let Some(fr) = win.firstResponder() else {
        return false;
    };
    let fr_ptr = Retained::as_ptr(&fr) as usize;
    if fr_ptr == (view as *const NSView) as usize {
        return true;
    }
    if let Ok(ctrl) = view.retain().downcast::<NSControl>() {
        if let Some(editor) = ctrl.currentEditor() {
            if Retained::as_ptr(&editor) as usize == fr_ptr {
                return true;
            }
        }
    }
    false
}

fn sync_text_field_value(field: &NSTextField, value: &str) {
    if field.stringValue().to_string() != value {
        let ns = NSString::from_str(value);
        field.setStringValue(&ns);
        if let Some(editor) = field.currentEditor() {
            let editor_text: Retained<NSText> = editor;
            if editor_text.string().to_string() != value {
                editor_text.setString(&ns);
            }
        }
    }
}

fn announce_modal_text(mtm: MainThreadMarker, text: &str) {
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
    let app = NSApplication::sharedApplication(mtm);
    unsafe {
        NSAccessibilityPostNotificationWithUserInfo(
            &app,
            NSAccessibilityAnnouncementRequestedNotification,
            Some(info.as_ref()),
        );
    }
}

pub struct ModalScrimIvars {
    on_esc: RefCell<Option<Box<dyn Fn()>>>,
    on_return: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ModalScrimIvars]
    pub struct ModalScrimView;

    impl ModalScrimView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            rgba(0.0, 0.0, 0.0, 0.58).setFill();
            NSBezierPath::bezierPathWithRect(self.bounds()).fill();
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            // Absorb clicks behind modal so background list isn't clicked
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, _event: &NSEvent) {
            // Absorb context clicks behind modal
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, _event: &NSEvent) {}

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, _event: &NSEvent) {}

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_esc.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let code = event.keyCode();
            if code == KEY_CODE_ESCAPE {
                if let Some(cb) = self.ivars().on_esc.borrow().as_ref() {
                    cb();
                    return;
                }
            }
            if code == KEY_CODE_RETURN || code == KEY_CODE_ENTER {
                if let Some(cb) = self.ivars().on_return.borrow().as_ref() {
                    cb();
                    return;
                }
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }
    }
);

impl ModalScrimView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ModalScrimIvars {
            on_esc: RefCell::new(None),
            on_return: RefCell::new(None),
        });
        let v: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        v.setWantsLayer(true);
        v.setAccessibilityIdentifier(Some(ns_string!("sheet.scrim")));
        v
    }
}

pub struct SheetEscContentIvars {
    on_esc: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SheetEscContentIvars]
    pub struct SheetEscContentView;

    impl SheetEscContentView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            color_dialog_bg().setFill();
            NSBezierPath::bezierPathWithRect(self.bounds()).fill();
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_esc.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if event.keyCode() == KEY_CODE_ESCAPE {
                if let Some(cb) = self.ivars().on_esc.borrow().as_ref() {
                    cb();
                    return;
                }
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }
    }
);

impl SheetEscContentView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SheetEscContentIvars {
            on_esc: RefCell::new(None),
        });
        let v: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        v.setWantsLayer(true);
        v
    }
}

pub struct SheetTextFieldIvars {
    on_change: RefCell<Option<Box<dyn Fn(String)>>>,
    on_focus: RefCell<Option<Box<dyn Fn(bool)>>>,
}

define_class!(
    #[unsafe(super(NSTextField, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SheetTextFieldIvars]
    pub struct SheetTextField;

    impl SheetTextField {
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
            if let Some(cb) = self.ivars().on_change.borrow().as_ref() {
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
    }
);

impl SheetTextField {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SheetTextFieldIvars {
            on_change: RefCell::new(None),
            on_focus: RefCell::new(None),
        });
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }
}

pub struct SheetFieldDelegateIvars {
    send: Rc<dyn Fn(Message)>,
    focus_box: Weak<SurfaceView>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SheetFieldDelegateIvars]
    pub struct SheetFieldDelegate;

    unsafe impl NSObjectProtocol for SheetFieldDelegate {}

    unsafe impl NSControlTextEditingDelegate for SheetFieldDelegate {
        #[unsafe(method(controlTextDidBeginEditing:))]
        fn control_text_did_begin_editing(&self, _notification: &NSNotification) {
            if let Some(bx) = self.ivars().focus_box.load() {
                bx.set_focus_ring(true);
            }
        }

        #[unsafe(method(controlTextDidEndEditing:))]
        fn control_text_did_end_editing(&self, _notification: &NSNotification) {
            if let Some(bx) = self.ivars().focus_box.load() {
                bx.set_focus_ring(false);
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

    unsafe impl NSTextFieldDelegate for SheetFieldDelegate {}
);

impl SheetFieldDelegate {
    fn handle_command(&self, command_selector: Sel) -> bool {
        if command_selector == sel!(insertNewline:) {
            (self.ivars().send)(Message::SubmitNewPlaylist);
            return true;
        }
        if command_selector == sel!(cancelOperation:) {
            (self.ivars().send)(Message::CancelNewPlaylistSheet);
            return true;
        }
        false
    }
}

pub struct MainPanelModalHost {
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    pub scrim: Retained<ModalScrimView>,
    dialog: Retained<SurfaceView>,
    title_label: Retained<NSTextField>,
    name_label: Retained<NSTextField>,
    name_box: Retained<SurfaceView>,
    pub name_field: Retained<SheetTextField>,
    _name_delegate: Retained<SheetFieldDelegate>,
    privacy_box: Retained<SurfaceView>,
    privacy_icon: Retained<NSImageView>,
    privacy_title: Retained<NSTextField>,
    privacy_sub: Retained<NSTextField>,
    body_label: Retained<NSTextField>,
    error_box: Retained<SurfaceView>,
    error_label: Retained<NSTextField>,
    pub cancel_btn: Retained<ActionButton>,
    pub primary_btn: Retained<ActionButton>,
    active_mode: RefCell<ModalMode>,
    on_close_local: Rc<dyn Fn()>,
    active_native_sheet: RefCell<Option<Retained<NSWindow>>>,
    return_focus: RefCell<Option<(crate::app::SidebarSelection, Weak<NSView>)>>,
    last_announced_error: RefCell<Option<String>>,
}

impl MainPanelModalHost {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        on_close_local: Rc<dyn Fn()>,
    ) -> Self {
        let scrim = ModalScrimView::new(mtm);
        scrim.setHidden(true);

        let dialog = SurfaceView::new(mtm);
        dialog.set_background(Some(color_dialog_bg()));
        dialog.set_corner_radius(14.0);
        dialog.set_border(Some(tint(0.12)), 1.0);

        let title_label = make_wrapping_label(
            mtm,
            "New playlist",
            &font_semibold(20.0),
            &color_text(),
            NSTextAlignment::Left,
        );
        let name_label = make_label(mtm, "Name", &font_medium(12.5), &color_subdued());

        let name_box = SurfaceView::new(mtm);
        name_box.set_background(Some(color_surface()));
        name_box.set_corner_radius(6.0);
        name_box.set_border(Some(color_muted()), 1.0);

        let name_field = SheetTextField::new(mtm);
        name_field.setBezeled(false);
        name_field.setBordered(false);
        name_field.setDrawsBackground(false);
        name_field.setFocusRingType(NSFocusRingType::None);
        name_field.setFont(Some(&font_regular(14.0)));
        name_field.setTextColor(Some(&color_text()));
        name_field.setPlaceholderString(Some(ns_string!("Name")));
        name_field.setAccessibilityIdentifier(Some(ns_string!("sheet.newPlaylist.name")));
        name_field.setAccessibilityLabel(Some(ns_string!("Playlist name")));
        {
            let send_change = send.clone();
            *name_field.ivars().on_change.borrow_mut() = Some(Box::new(move |txt| {
                send_change(Message::UpdateNewPlaylistName(txt));
            }));
        }
        {
            let box_weak = Weak::from_retained(&name_box);
            *name_field.ivars().on_focus.borrow_mut() = Some(Box::new(move |focused| {
                if let Some(bx) = box_weak.load() {
                    bx.set_focus_ring(focused);
                }
            }));
        }

        let name_delegate: Retained<SheetFieldDelegate> = unsafe {
            msg_send![
                super(SheetFieldDelegate::alloc(mtm).set_ivars(SheetFieldDelegateIvars {
                    send: send.clone(),
                    focus_box: Weak::from_retained(&name_box),
                })),
                init
            ]
        };
        let proto: &ProtocolObject<dyn NSTextFieldDelegate> =
            ProtocolObject::from_ref(&*name_delegate);
        unsafe { name_field.setDelegate(Some(proto)) };
        name_box.addSubview(&name_field);

        let privacy_box = SurfaceView::new(mtm);
        privacy_box.set_background(Some(color_control_bg()));
        privacy_box.set_corner_radius(7.0);
        privacy_box.setAccessibilityElement(true);
        privacy_box.setAccessibilityLabel(Some(ns_string!("Private. Only you can see it.")));

        let privacy_icon = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "lock.fill",
            14.0,
            unsafe { NSFontWeightSemibold },
            &color_subdued(),
        ) {
            privacy_icon.setImage(Some(&img));
        }
        privacy_icon.setAccessibilityElement(false);
        let privacy_title = make_label(mtm, "Private", &font_semibold(12.5), &color_text());
        let privacy_sub = make_label(mtm, "Only you can see it.", &font_regular(12.0), &color_subdued());
        privacy_box.addSubview(&privacy_icon);
        privacy_box.addSubview(&privacy_title);
        privacy_box.addSubview(&privacy_sub);

        let body_label = make_wrapping_label(
            mtm,
            "",
            &font_regular(13.0),
            &color_subdued(),
            NSTextAlignment::Left,
        );
        body_label.setHidden(true);

        let error_box = SurfaceView::new(mtm);
        error_box.set_background(Some(color_inline_error_bg()));
        error_box.set_corner_radius(7.0);
        error_box.set_border(Some(color_inline_error_border()), 1.0);
        error_box.setHidden(true);

        let error_label = make_wrapping_label(
            mtm,
            "",
            &font_regular(12.5),
            &color_inline_error_text(),
            NSTextAlignment::Left,
        );
        error_box.addSubview(&error_label);

        let cancel_btn = ActionButton::new(mtm, ButtonStyle::Text);
        cancel_btn.set_label_text("Cancel");

        let primary_btn = ActionButton::new(mtm, ButtonStyle::SolidPill);
        primary_btn.set_label_text("Create");
        primary_btn.setAccessibilityIdentifier(Some(ns_string!("sheet.newPlaylist.create")));

        dialog.addSubview(&title_label);
        dialog.addSubview(&name_label);
        dialog.addSubview(&name_box);
        dialog.addSubview(&privacy_box);
        dialog.addSubview(&body_label);
        dialog.addSubview(&error_box);
        dialog.addSubview(&cancel_btn);
        dialog.addSubview(&primary_btn);
        scrim.addSubview(&dialog);

        Self {
            mtm,
            send,
            scrim,
            dialog,
            title_label,
            name_label,
            name_box,
            name_field,
            _name_delegate: name_delegate,
            privacy_box,
            privacy_icon,
            privacy_title,
            privacy_sub,
            body_label,
            error_box,
            error_label,
            cancel_btn,
            primary_btn,
            active_mode: RefCell::new(ModalMode::None),
            on_close_local,
            active_native_sheet: RefCell::new(None),
            return_focus: RefCell::new(None),
            last_announced_error: RefCell::new(None),
        }
    }

    pub fn is_open(&self) -> bool {
        *self.active_mode.borrow() != ModalMode::None
    }

    pub fn handle_key(&self, is_escape: bool, is_return: bool) -> bool {
        let mode = self.active_mode.borrow().clone();
        match mode {
            ModalMode::None => false,
            ModalMode::NewPlaylist => {
                if is_escape {
                    (self.send)(Message::CancelNewPlaylistSheet);
                    return true;
                }
                if is_return {
                    (self.send)(Message::SubmitNewPlaylist);
                    return true;
                }
                false
            }
            ModalMode::Remove(_) => {
                if is_escape || is_return {
                    // Cancel is default button on Remove confirmation
                    (self.on_close_local)();
                    return true;
                }
                false
            }
            ModalMode::Disconnect => {
                if is_escape || is_return {
                    // Cancel is default button on Disconnect confirmation
                    (self.on_close_local)();
                    return true;
                }
                false
            }
        }
    }

    pub fn render(
        &self,
        app: &App,
        remove_modal: Option<&RemoveConfirmState>,
        local_modal: LocalModalState,
    ) {
        let next_mode = if app.new_playlist_sheet.is_some() {
            ModalMode::NewPlaylist
        } else if let Some(rem) = remove_modal.filter(|r| !r.item_ids.is_empty() && app.can_write_playlists()) {
            ModalMode::Remove(rem.clone())
        } else if local_modal == LocalModalState::Disconnect {
            ModalMode::Disconnect
        } else {
            ModalMode::None
        };

        let prev_mode = self.active_mode.borrow().clone();
        let mode_changed = prev_mode != next_mode;
        if mode_changed && prev_mode == ModalMode::None {
            let captured = self
                .scrim
                .window()
                .and_then(|win| current_focus_view(&win))
                .map(|v| Weak::from_retained(&v));
            *self.return_focus.borrow_mut() = captured.map(|view| (app.sidebar_selection.clone(), view));
        }
        *self.active_mode.borrow_mut() = next_mode.clone();

        match next_mode {
            ModalMode::None => {
                *self.last_announced_error.borrow_mut() = None;
                self.name_box.set_focus_ring(false);
                self.close_native_sheet();
                self.scrim.setHidden(true);
                if mode_changed {
                    let restore = self.return_focus.borrow_mut().take();
                    if let Some((origin, view)) = restore
                        && origin == app.sidebar_selection
                        && let Some(win) = self.scrim.window()
                    {
                        restore_focus_view(&win, Some(&view));
                    }
                }
                return;
            }
            ModalMode::NewPlaylist => {
                self.close_native_sheet();
                let sheet = app.new_playlist_sheet.as_ref().unwrap();
                self.scrim.setHidden(false);
                self.dialog
                    .setAccessibilityIdentifier(Some(ns_string!("sheet.newPlaylist")));
                self.dialog
                    .setAccessibilityLabel(Some(ns_string!("New playlist")));
                self.title_label.setStringValue(ns_string!("New playlist"));
                self.name_label.setHidden(false);
                self.name_box.setHidden(false);
                self.privacy_box.setHidden(false);
                self.body_label.setHidden(true);

                sync_text_field_value(&self.name_field, &sheet.name);
                self.name_field.setEnabled(!sheet.submitting);

                if let Some(err) = &sheet.error {
                    self.error_box.setHidden(false);
                    self.error_label.setStringValue(&NSString::from_str(err));
                    let changed = self.last_announced_error.borrow().as_ref() != Some(err);
                    if changed {
                        *self.last_announced_error.borrow_mut() = Some(err.clone());
                        announce_modal_text(self.mtm, err);
                    }
                } else {
                    *self.last_announced_error.borrow_mut() = None;
                    self.error_box.setHidden(true);
                }

                let valid = is_valid_playlist_name(&sheet.name);
                self.cancel_btn.setEnabled(!sheet.submitting);
                self.cancel_btn
                    .setAccessibilityIdentifier(Some(ns_string!("sheet.newPlaylist.cancel")));
                self.primary_btn.set_label_text("Create");
                self.primary_btn
                    .setAccessibilityIdentifier(Some(ns_string!("sheet.newPlaylist.create")));
                self.primary_btn.set_loading(sheet.submitting);
                self.primary_btn.setEnabled(valid && !sheet.submitting);
                self.primary_btn.setKeyEquivalent(ns_string!("\r"));
                self.cancel_btn.setKeyEquivalent(ns_string!("\u{1b}"));

                unsafe {
                    self.name_field.setNextKeyView(Some(&self.cancel_btn));
                    self.cancel_btn.setNextKeyView(Some(&self.primary_btn));
                    self.primary_btn.setNextKeyView(Some(&self.name_field));
                }

                let send_cancel = self.send.clone();
                self.cancel_btn
                    .set_on_click(move || send_cancel(Message::CancelNewPlaylistSheet));
                let send_sub = self.send.clone();
                self.primary_btn
                    .set_on_click(move || send_sub(Message::SubmitNewPlaylist));
                let send_esc = self.send.clone();
                *self.scrim.ivars().on_esc.borrow_mut() =
                    Some(Box::new(move || send_esc(Message::CancelNewPlaylistSheet)));
                let send_ret = self.send.clone();
                *self.scrim.ivars().on_return.borrow_mut() =
                    Some(Box::new(move || send_ret(Message::SubmitNewPlaylist)));

                self.layout();

                let needs_focus = mode_changed
                    || (!sheet.submitting
                        && sheet.error.is_some()
                        && !view_or_editor_is_focused(&self.name_field)
                        && !view_or_editor_is_focused(&self.cancel_btn)
                        && !view_or_editor_is_focused(&self.primary_btn));
                if needs_focus {
                    if let Some(win) = self.scrim.window() {
                        let _ = win.makeFirstResponder(Some(&self.name_field));
                        self.name_box.set_focus_ring(true);
                    }
                } else {
                    self.name_box
                        .set_focus_ring(view_or_editor_is_focused(&self.name_field));
                }
                return;
            }
            ModalMode::Remove(st) => {
                *self.last_announced_error.borrow_mut() = None;
                self.name_box.set_focus_ring(false);
                self.scrim.setHidden(true);
                if mode_changed {
                    let should_pause_for_video = app.player.column_visible
                        && matches!(
                            app.player.status,
                            PlaybackStatus::Playing | PlaybackStatus::Buffering
                        )
                        && self.remove_sheet_covers_video();
                    self.present_remove_sheet(st, should_pause_for_video);
                }
                return;
            }
            ModalMode::Disconnect => {
                *self.last_announced_error.borrow_mut() = None;
                self.name_box.set_focus_ring(false);
                self.close_native_sheet();
                self.scrim.setHidden(false);
                self.dialog
                    .setAccessibilityIdentifier(Some(ns_string!("sheet.disconnect")));
                self.dialog
                    .setAccessibilityLabel(Some(ns_string!("Disconnect your Google account?")));
                self.title_label
                    .setStringValue(ns_string!("Disconnect your Google account?"));
                self.name_label.setHidden(true);
                self.name_box.setHidden(true);
                self.privacy_box.setHidden(true);
                self.error_box.setHidden(true);
                self.body_label.setHidden(false);
                self.body_label.setStringValue(ns_string!(
                    "Disconnecting removes your playlists from this Mac. Nothing changes on YouTube."
                ));

                self.cancel_btn.setEnabled(true);
                self.cancel_btn
                    .setAccessibilityIdentifier(Some(ns_string!("sheet.disconnect.cancel")));
                self.primary_btn.set_loading(false);
                self.primary_btn.setEnabled(true);
                self.primary_btn.set_label_text("Disconnect");
                self.primary_btn
                    .setAccessibilityIdentifier(Some(ns_string!("sheet.disconnect.confirm")));
                self.cancel_btn.setKeyEquivalent(ns_string!("\r"));
                self.primary_btn.setKeyEquivalent(ns_string!(""));

                unsafe {
                    self.cancel_btn.setNextKeyView(Some(&self.primary_btn));
                    self.primary_btn.setNextKeyView(Some(&self.cancel_btn));
                }

                let close = self.on_close_local.clone();
                self.cancel_btn.set_on_click(move || close());
                let close2 = self.on_close_local.clone();
                *self.scrim.ivars().on_esc.borrow_mut() = Some(Box::new(move || close2()));
                let close_ret = self.on_close_local.clone();
                *self.scrim.ivars().on_return.borrow_mut() = Some(Box::new(move || close_ret()));

                let send_disc = self.send.clone();
                let close3 = self.on_close_local.clone();
                self.primary_btn.set_on_click(move || {
                    send_disc(Message::Disconnect);
                    close3();
                });

                self.layout();

                if mode_changed {
                    if let Some(win) = self.scrim.window() {
                        let _ = win.makeFirstResponder(Some(&self.cancel_btn));
                    }
                }
                return;
            }
        }
    }

    pub fn layout(&self) {
        let Some(parent) = (unsafe { self.scrim.superview() }) else {
            return;
        };
        let pb = parent.bounds();
        self.scrim.setFrame(pb);
        if self.scrim.isHidden() {
            return;
        }
        let card_w = (pb.size.width - 32.0).clamp(260.0, 410.0);
        let inner_w = card_w - 44.0;
        let mut y = 22.0;

        let tsz = self.title_label.sizeThatFits(NSSize::new(inner_w, 120.0));
        let th = tsz.height.ceil().max(26.0);
        self.title_label
            .setFrame(NSRect::new(NSPoint::new(22.0, y), NSSize::new(inner_w, th)));
        y += th + 12.0;

        if !self.name_box.isHidden() {
            self.name_label
                .setFrame(NSRect::new(NSPoint::new(22.0, y), NSSize::new(inner_w, 17.0)));
            y += 22.0;
            self.name_box
                .setFrame(NSRect::new(NSPoint::new(22.0, y), NSSize::new(inner_w, 40.0)));
            self.name_field.setFrame(NSRect::new(
                NSPoint::new(10.0, 12.0),
                NSSize::new((inner_w - 20.0).max(40.0), 17.0),
            ));
            y += 40.0 + 12.0;
        }

        if !self.privacy_box.isHidden() {
            self.privacy_box
                .setFrame(NSRect::new(NSPoint::new(22.0, y), NSSize::new(inner_w, 48.0)));
            self.privacy_icon
                .setFrame(NSRect::new(NSPoint::new(11.0, 15.0), NSSize::new(18.0, 18.0)));
            self.privacy_title.setFrame(NSRect::new(
                NSPoint::new(36.0, 8.0),
                NSSize::new((inner_w - 48.0).max(40.0), 16.0),
            ));
            self.privacy_sub.setFrame(NSRect::new(
                NSPoint::new(36.0, 25.0),
                NSSize::new((inner_w - 48.0).max(40.0), 16.0),
            ));
            y += 48.0 + 10.0;
        }

        if !self.body_label.isHidden() {
            let bsz = self.body_label.sizeThatFits(NSSize::new(inner_w, 120.0));
            let bh = bsz.height.ceil().max(20.0);
            self.body_label
                .setFrame(NSRect::new(NSPoint::new(22.0, y), NSSize::new(inner_w, bh)));
            y += bh + 12.0;
        }

        if !self.error_box.isHidden() {
            let esz = self.error_label.sizeThatFits(NSSize::new(inner_w - 20.0, 120.0));
            let eh = (esz.height.ceil() + 16.0).max(34.0);
            self.error_box
                .setFrame(NSRect::new(NSPoint::new(22.0, y), NSSize::new(inner_w, eh)));
            self.error_label.setFrame(NSRect::new(
                NSPoint::new(10.0, 8.0),
                NSSize::new((inner_w - 20.0).max(40.0), eh - 16.0),
            ));
            y += eh + 12.0;
        }

        y += 4.0;
        let prim_w = if *self.active_mode.borrow() == ModalMode::Disconnect {
            112.0
        } else {
            98.0
        };
        let canc_w = 72.0;
        self.primary_btn.setFrame(NSRect::new(
            NSPoint::new(card_w - 22.0 - prim_w, y),
            NSSize::new(prim_w, 34.0),
        ));
        self.cancel_btn.setFrame(NSRect::new(
            NSPoint::new(card_w - 22.0 - prim_w - 10.0 - canc_w, y),
            NSSize::new(canc_w, 34.0),
        ));
        y += 34.0 + 20.0;

        let dx = ((pb.size.width - card_w) * 0.5).max(8.0);
        let dy = ((pb.size.height - y) * 0.45).max(16.0);
        self.dialog
            .setFrame(NSRect::new(NSPoint::new(dx, dy), NSSize::new(card_w, y)));
    }

    fn remove_sheet_covers_video(&self) -> bool {
        let Some(host_win) = self.scrim.window() else {
            return false;
        };
        let Some(parent) = (unsafe { self.scrim.superview() }) else {
            return true;
        };
        let win_w = host_win.frame().size.width;
        let main_rect = parent.convertRect_toView(parent.bounds(), None);
        if main_rect.size.width <= 0.5 {
            return true;
        }
        let main_max_x = main_rect.origin.x + main_rect.size.width;
        native_sheet_overlaps_video(win_w, main_max_x, REMOVE_SHEET_WIDTH)
    }

    fn close_native_sheet(&self) {
        if let Some(sheet) = self.active_native_sheet.borrow_mut().take() {
            if let Some(parent) = sheet.sheetParent() {
                parent.endSheet(&sheet);
            } else {
                sheet.orderOut(None);
            }
        }
    }

    fn present_remove_sheet(&self, st: RemoveConfirmState, pause_video_first: bool) {
        self.close_native_sheet();
        let Some(host_win) = self.scrim.window() else {
            return;
        };
        if pause_video_first {
            (self.send)(Message::PlayPause);
        }

        let mtm = self.mtm;
        let sheet_w = REMOVE_SHEET_WIDTH;
        let title_text = remove_confirm_title(&st);

        let title_lbl = make_wrapping_label(
            mtm,
            &title_text,
            &font_semibold(17.0),
            &color_text(),
            NSTextAlignment::Left,
        );
        let inner_w = sheet_w - 40.0;
        let tsz = title_lbl.sizeThatFits(NSSize::new(inner_w, 120.0));
        let th = tsz.height.max(24.0);
        let body_lbl = make_wrapping_label(
            mtm,
            "This changes the playlist on YouTube.",
            &font_regular(13.0),
            &color_subdued(),
            NSTextAlignment::Left,
        );
        let bsz = body_lbl.sizeThatFits(NSSize::new(inner_w, 80.0));
        let bh = bsz.height.max(18.0);
        let sheet_h = 22.0 + th + 10.0 + bh + 20.0 + 34.0 + 20.0;

        let content = SheetEscContentView::new(mtm);
        content.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(sheet_w, sheet_h)));
        content.setAccessibilityIdentifier(Some(ns_string!("sheet.remove")));
        content.setAccessibilityLabel(Some(&NSString::from_str(&title_text)));

        title_lbl.setFrame(NSRect::new(NSPoint::new(20.0, 22.0), NSSize::new(inner_w, th)));
        body_lbl.setFrame(NSRect::new(
            NSPoint::new(20.0, 22.0 + th + 10.0),
            NSSize::new(inner_w, bh),
        ));

        let btn_y = sheet_h - 20.0 - 34.0;
        let remove_btn = ActionButton::new(mtm, ButtonStyle::SolidPill);
        remove_btn.set_label_text("Remove");
        remove_btn.setAccessibilityIdentifier(Some(ns_string!("sheet.remove.confirm")));
        remove_btn.setFrame(NSRect::new(
            NSPoint::new(sheet_w - 20.0 - 92.0, btn_y),
            NSSize::new(92.0, 34.0),
        ));

        let cancel_btn = ActionButton::new(mtm, ButtonStyle::Text);
        cancel_btn.set_label_text("Cancel");
        cancel_btn.setAccessibilityIdentifier(Some(ns_string!("sheet.remove.cancel")));
        cancel_btn.setKeyEquivalent(ns_string!("\r"));
        cancel_btn.setFrame(NSRect::new(
            NSPoint::new(sheet_w - 20.0 - 92.0 - 10.0 - 72.0, btn_y),
            NSSize::new(72.0, 34.0),
        ));

        unsafe {
            cancel_btn.setNextKeyView(Some(&remove_btn));
            remove_btn.setNextKeyView(Some(&cancel_btn));
        }

        content.addSubview(&title_lbl);
        content.addSubview(&body_lbl);
        content.addSubview(&cancel_btn);
        content.addSubview(&remove_btn);

        let sheet_win = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::ZERO, NSSize::new(sheet_w, sheet_h)),
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { sheet_win.setReleasedWhenClosed(false) };
        sheet_win.setBackgroundColor(Some(&color_dialog_bg()));
        if let Some(dark) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
            sheet_win.setAppearance(Some(&dark));
        }
        sheet_win.setContentView(Some(&content));
        sheet_win.setInitialFirstResponder(Some(&cancel_btn));

        let close_esc = self.on_close_local.clone();
        *content.ivars().on_esc.borrow_mut() = Some(Box::new(move || close_esc()));

        let close_cancel = self.on_close_local.clone();
        cancel_btn.set_on_click(move || close_cancel());

        let send_rem = self.send.clone();
        let close_rem = self.on_close_local.clone();
        let pid = st.playlist_id;
        let iids = st.item_ids;
        remove_btn.set_on_click(move || {
            send_rem(Message::RemovePlaylistItems {
                playlist_id: pid.clone(),
                item_ids: iids.clone(),
            });
            close_rem();
        });

        *self.active_native_sheet.borrow_mut() = Some(sheet_win.clone());
        let done_block = RcBlock::new(|_resp: NSModalResponse| {});
        host_win.beginSheet_completionHandler(&sheet_win, Some(&done_block));
        let _ = sheet_win.makeFirstResponder(Some(&cancel_btn));
    }
}

// --- Add to Playlist destination picker popover ---

pub struct PickerCellIvars {
    art: Retained<ArtView>,
    title: Retained<NSTextField>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PickerCellIvars]
    pub struct PickerCellView;

    impl PickerCellView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };
            let b = self.bounds();
            self.ivars()
                .art
                .setFrame(NSRect::new(NSPoint::new(8.0, 6.0), NSSize::new(28.0, 28.0)));
            self.ivars().title.setFrame(NSRect::new(
                NSPoint::new(44.0, ((b.size.height - 16.0) * 0.5).round()),
                NSSize::new((b.size.width - 52.0).max(40.0), 16.0),
            ));
        }
    }
);

impl PickerCellView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let art = ArtView::new(mtm, 4.0);
        art.setFrame(NSRect::new(NSPoint::new(8.0, 6.0), NSSize::new(28.0, 28.0)));
        let title = make_label(mtm, "", &font_medium(13.0), &color_text());
        title.setFrame(NSRect::new(NSPoint::new(44.0, 12.0), NSSize::new(210.0, 16.0)));
        let this = Self::alloc(mtm).set_ivars(PickerCellIvars {
            art: art.clone(),
            title: title.clone(),
        });
        let v: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(266.0, 40.0))]
        };
        v.addSubview(&art);
        v.addSubview(&title);
        v
    }
}

define_class!(
    #[unsafe(super(NSTableRowView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    pub struct PickerRowView;

    impl PickerRowView {
        #[unsafe(method(drawSelectionInRect:))]
        fn draw_selection_in_rect(&self, _dirty_rect: NSRect) {
            let bounds = inset_rect(self.bounds(), 2.0, 1.0);
            color_row_selected().setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 5.0, 5.0).fill();
        }
    }
);

impl PickerRowView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        let rv: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        rv.setSelectionHighlightStyle(objc2_app_kit::NSTableViewSelectionHighlightStyle::Regular);
        rv
    }
}

pub struct PickerDelegateIvars {
    mtm: MainThreadMarker,
    art_cache: ArtCache,
    filtered: RefCell<Vec<PlaylistSummary>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PickerDelegateIvars]
    pub struct PickerTableDelegate;

    unsafe impl NSObjectProtocol for PickerTableDelegate {}

    unsafe impl NSTableViewDataSource for PickerTableDelegate {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows_in_table_view(&self, _table_view: &NSTableView) -> isize {
            self.ivars().filtered.borrow().len() as isize
        }
    }

    unsafe impl NSControlTextEditingDelegate for PickerTableDelegate {}

    unsafe impl NSTableViewDelegate for PickerTableDelegate {
        #[unsafe(method_id(tableView:rowViewForRow:))]
        fn table_view_row_view_for_row(
            &self,
            _table_view: &NSTableView,
            _row: isize,
        ) -> Option<Retained<NSTableRowView>> {
            Some(PickerRowView::new(self.ivars().mtm).into_super())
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
            40.0
        }
    }
);

impl PickerTableDelegate {
    fn build_cell(&self, table_view: &NSTableView, row: isize) -> Option<Retained<NSView>> {
        let id = ns_string!("PickerCell");
        let cell =
            if let Some(reused) = unsafe { table_view.makeViewWithIdentifier_owner(id, None) } {
                reused.downcast::<PickerCellView>().ok()?
            } else {
                let c = PickerCellView::new(self.ivars().mtm);
                c.setIdentifier(Some(id));
                c
            };
        if let Some(pl) = self.ivars().filtered.borrow().get(row as usize) {
            self.ivars().art_cache.bind_art(
                &cell.ivars().art,
                pl.thumbnail_url.as_deref(),
                ArtFallbackKind::Playlist,
            );
            cell.ivars()
                .title
                .setStringValue(&NSString::from_str(&pl.title));
            cell.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                "popover.addToPlaylist.playlist.{}",
                pl.id.0
            ))));
            cell.setAccessibilityLabel(Some(&NSString::from_str(&pl.title)));
        }
        Some(cell.into_super())
    }
}

pub struct PickerFieldDelegateIvars {
    on_filter: RefCell<Option<Box<dyn Fn(String)>>>,
    on_move: RefCell<Option<Box<dyn Fn(isize)>>>,
    on_commit: RefCell<Option<Box<dyn Fn()>>>,
    on_cancel: RefCell<Option<Box<dyn Fn()>>>,
    on_focus: RefCell<Option<Box<dyn Fn(bool)>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PickerFieldDelegateIvars]
    pub struct PickerFieldDelegate;

    unsafe impl NSObjectProtocol for PickerFieldDelegate {}

    unsafe impl NSControlTextEditingDelegate for PickerFieldDelegate {
        #[unsafe(method(controlTextDidBeginEditing:))]
        fn control_text_did_begin_editing(&self, _notification: &NSNotification) {
            if let Some(cb) = self.ivars().on_focus.borrow().as_ref() {
                cb(true);
            }
        }

        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, notification: &NSNotification) {
            if let Some(obj) = notification.object() {
                if let Ok(tf) = obj.downcast::<NSTextField>() {
                    if let Some(cb) = self.ivars().on_filter.borrow().as_ref() {
                        cb(tf.stringValue().to_string());
                    }
                }
            }
        }

        #[unsafe(method(controlTextDidEndEditing:))]
        fn control_text_did_end_editing(&self, _notification: &NSNotification) {
            if let Some(cb) = self.ivars().on_focus.borrow().as_ref() {
                cb(false);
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

    unsafe impl NSTextFieldDelegate for PickerFieldDelegate {}
);

impl PickerFieldDelegate {
    fn handle_command(&self, command_selector: Sel) -> bool {
        if command_selector == sel!(moveDown:) {
            if let Some(cb) = self.ivars().on_move.borrow().as_ref() {
                cb(1);
            }
            return true;
        }
        if command_selector == sel!(moveUp:) {
            if let Some(cb) = self.ivars().on_move.borrow().as_ref() {
                cb(-1);
            }
            return true;
        }
        if command_selector == sel!(insertNewline:) {
            if let Some(cb) = self.ivars().on_commit.borrow().as_ref() {
                cb();
            }
            return true;
        }
        if command_selector == sel!(cancelOperation:) {
            if let Some(cb) = self.ivars().on_cancel.borrow().as_ref() {
                cb();
            }
            return true;
        }
        false
    }
}

pub struct PickerTableIvars {
    on_click_row: RefCell<Option<Box<dyn Fn(isize)>>>,
    on_cancel: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSTableView, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PickerTableIvars]
    pub struct PickerTableView;

    impl PickerTableView {
        #[unsafe(method(clickedPickerRow:))]
        fn clicked_picker_row(&self, _sender: Option<&NSObject>) {
            let r = self.clickedRow();
            let target = if r >= 0 { r } else { self.selectedRow() };
            if target >= 0 {
                if let Some(cb) = self.ivars().on_click_row.borrow().as_ref() {
                    cb(target);
                }
            }
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_cancel.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let code = event.keyCode();
            if code == KEY_CODE_RETURN || code == KEY_CODE_ENTER {
                let row = self.selectedRow();
                if row >= 0 {
                    if let Some(cb) = self.ivars().on_click_row.borrow().as_ref() {
                        cb(row);
                    }
                    return;
                }
            }
            if code == KEY_CODE_ESCAPE {
                if let Some(cb) = self.ivars().on_cancel.borrow().as_ref() {
                    cb();
                    return;
                }
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }
    }
);

pub struct PickerContainerIvars {
    on_cancel: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PickerContainerIvars]
    pub struct PickerContainerView;

    impl PickerContainerView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            color_popover_bg().setFill();
            NSBezierPath::bezierPathWithRect(self.bounds()).fill();
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_cancel.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if event.keyCode() == KEY_CODE_ESCAPE {
                if let Some(cb) = self.ivars().on_cancel.borrow().as_ref() {
                    cb();
                    return;
                }
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }
    }
);

impl PickerContainerView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PickerContainerIvars {
            on_cancel: RefCell::new(None),
        });
        let v: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        v.setWantsLayer(true);
        v
    }
}

pub struct PickerPopoverDelegateIvars {
    on_closed: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PickerPopoverDelegateIvars]
    pub struct PickerPopoverDelegate;

    unsafe impl NSObjectProtocol for PickerPopoverDelegate {}

    unsafe impl NSPopoverDelegate for PickerPopoverDelegate {
        #[unsafe(method(popoverDidClose:))]
        fn popover_did_close(&self, _notification: &NSNotification) {
            if let Some(cb) = self.ivars().on_closed.borrow().as_ref() {
                cb();
            }
        }
    }
);

pub struct AddToPlaylistPopover {
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    art_cache: ArtCache,
    active_popover: Rc<RefCell<Option<Retained<NSPopover>>>>,
    active_delegate: Rc<RefCell<Option<Retained<PickerTableDelegate>>>>,
    active_field_delegate: Rc<RefCell<Option<Retained<PickerFieldDelegate>>>>,
    active_popover_delegate: Rc<RefCell<Option<Retained<PickerPopoverDelegate>>>>,
    return_focus: Rc<RefCell<Option<Weak<NSView>>>>,
    close_action: Rc<Cell<PopoverCloseAction>>,
}

impl AddToPlaylistPopover {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        art_cache: ArtCache,
    ) -> Self {
        Self {
            mtm,
            send,
            art_cache,
            active_popover: Rc::new(RefCell::new(None)),
            active_delegate: Rc::new(RefCell::new(None)),
            active_field_delegate: Rc::new(RefCell::new(None)),
            active_popover_delegate: Rc::new(RefCell::new(None)),
            return_focus: Rc::new(RefCell::new(None)),
            close_action: Rc::new(Cell::new(PopoverCloseAction::None)),
        }
    }

    pub fn is_open(&self) -> bool {
        self.active_popover
            .borrow()
            .as_ref()
            .is_some_and(|p| p.isShown())
    }

    pub fn close(&self) {
        if self.active_popover.borrow().is_some() {
            self.close_action.set(PopoverCloseAction::RestoreFocus);
        }
        if let Some(pop) = self.active_popover.borrow_mut().take() {
            pop.close();
        }
        *self.active_delegate.borrow_mut() = None;
        *self.active_field_delegate.borrow_mut() = None;
        *self.active_popover_delegate.borrow_mut() = None;
        if let Some(weak) = self.return_focus.borrow_mut().take() {
            if let Some(v) = weak.load() {
                if let Some(win) = v.window() {
                    restore_focus_view(&win, Some(&weak));
                }
            }
        }
        self.close_action.set(PopoverCloseAction::None);
    }

    pub fn show(
        &self,
        songs: Vec<Song>,
        playlists: Vec<PlaylistSummary>,
        anchor: &NSView,
        preferred_edge: NSRectEdge,
        restore_focus_to: Option<&NSView>,
    ) {
        self.close();
        if songs.is_empty() || anchor.window().is_none() {
            return;
        }

        let writable_playlists = filter_writable_playlists(&playlists, "");
        *self.return_focus.borrow_mut() = restore_focus_to
            .or(Some(anchor))
            .map(Weak::new);
        self.close_action.set(PopoverCloseAction::None);

        let mtm = self.mtm;
        let pop_w = 290.0;
        let list_h = ((writable_playlists.len().clamp(1, 5) as f64) * 42.0).min(210.0);
        let pop_h = 152.0 + list_h;

        let container = PickerContainerView::new(mtm);
        container.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(pop_w, pop_h)));
        container.setAccessibilityIdentifier(Some(ns_string!("popover.addToPlaylist")));
        container.setAccessibilityLabel(Some(ns_string!("Add to playlist")));

        let title = make_label(mtm, "Add to playlist", &font_semibold(13.5), &color_text());
        title.setFrame(NSRect::new(NSPoint::new(14.0, 12.0), NSSize::new(pop_w - 28.0, 18.0)));

        let count_text = picker_selection_count_label(songs.len());
        let subtitle = make_label(mtm, &count_text, &font_regular(11.5), &color_subdued());
        subtitle.setFrame(NSRect::new(
            NSPoint::new(14.0, 32.0),
            NSSize::new(pop_w - 28.0, 15.0),
        ));

        let search_box = SurfaceView::new(mtm);
        search_box.set_background(Some(color_control_bg()));
        search_box.set_corner_radius(5.0);
        search_box.setFrame(NSRect::new(
            NSPoint::new(12.0, 54.0),
            NSSize::new(pop_w - 24.0, 32.0),
        ));

        let mag = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "magnifyingglass",
            13.0,
            unsafe { NSFontWeightSemibold },
            &color_subdued(),
        ) {
            mag.setImage(Some(&img));
        }
        mag.setAccessibilityElement(false);
        mag.setFrame(NSRect::new(NSPoint::new(8.0, 8.0), NSSize::new(16.0, 16.0)));

        let filter_field = SheetTextField::new(mtm);
        filter_field.setBezeled(false);
        filter_field.setBordered(false);
        filter_field.setDrawsBackground(false);
        filter_field.setFocusRingType(NSFocusRingType::None);
        filter_field.setFont(Some(&font_regular(12.5)));
        filter_field.setTextColor(Some(&color_text()));
        filter_field.setPlaceholderString(Some(ns_string!("Find a playlist")));
        filter_field.setAccessibilityIdentifier(Some(ns_string!("popover.addToPlaylist.search")));
        filter_field.setAccessibilityLabel(Some(ns_string!("Find a playlist")));
        filter_field.setFrame(NSRect::new(
            NSPoint::new(28.0, 8.0),
            NSSize::new(pop_w - 60.0, 16.0),
        ));
        {
            let sb_weak = Weak::from_retained(&search_box);
            *filter_field.ivars().on_focus.borrow_mut() = Some(Box::new(move |focused| {
                if let Some(sb) = sb_weak.load() {
                    sb.set_focus_ring(focused);
                }
            }));
        }
        search_box.addSubview(&mag);
        search_box.addSubview(&filter_field);

        let table: Retained<PickerTableView> = unsafe {
            msg_send![
                super(PickerTableView::alloc(mtm).set_ivars(PickerTableIvars {
                    on_click_row: RefCell::new(None),
                    on_cancel: RefCell::new(None),
                })),
                initWithFrame: NSRect::ZERO
            ]
        };
        table.setHeaderView(None);
        table.setBackgroundColor(&NSColor::clearColor());
        table.setAllowsMultipleSelection(false);
        table.setAccessibilityIdentifier(Some(ns_string!("popover.addToPlaylist.table")));
        table.setAccessibilityLabel(Some(ns_string!("Playlists")));
        let col = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("Dest"));
        col.setWidth(pop_w - 28.0);
        table.addTableColumn(&col);
        unsafe {
            table.setTarget(Some(&table));
            table.setAction(Some(sel!(clickedPickerRow:)));
        }

        let td: Retained<PickerTableDelegate> = unsafe {
            msg_send![
                super(PickerTableDelegate::alloc(mtm).set_ivars(PickerDelegateIvars {
                    mtm,
                    art_cache: self.art_cache.clone(),
                    filtered: RefCell::new(writable_playlists.clone()),
                })),
                init
            ]
        };
        let ds: &ProtocolObject<dyn NSTableViewDataSource> = ProtocolObject::from_ref(&*td);
        let dl: &ProtocolObject<dyn NSTableViewDelegate> = ProtocolObject::from_ref(&*td);
        unsafe {
            table.setDataSource(Some(ds));
            table.setDelegate(Some(dl));
        }
        if !writable_playlists.is_empty() {
            let iset = NSIndexSet::indexSetWithIndex(0);
            table.selectRowIndexes_byExtendingSelection(&iset, false);
        }

        let scroll = NSScrollView::new(mtm);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setBorderType(objc2_app_kit::NSBorderType::NoBorder);
        scroll.setDocumentView(Some(&table));
        scroll.setFrame(NSRect::new(
            NSPoint::new(10.0, 92.0),
            NSSize::new(pop_w - 20.0, list_h),
        ));

        let empty_label = make_label(
            mtm,
            if writable_playlists.is_empty() {
                "You have no playlists yet."
            } else {
                "No playlists match."
            },
            &font_regular(12.5),
            &color_subdued(),
        );
        empty_label.setAlignment(NSTextAlignment::Center);
        empty_label.setFrame(NSRect::new(
            NSPoint::new(14.0, 92.0 + ((list_h - 16.0) * 0.5).round()),
            NSSize::new(pop_w - 28.0, 16.0),
        ));
        empty_label.setHidden(!writable_playlists.is_empty());

        let sep = SurfaceView::new(mtm);
        sep.set_background(Some(color_divider()));
        sep.setFrame(NSRect::new(
            NSPoint::new(12.0, 92.0 + list_h + 6.0),
            NSSize::new(pop_w - 24.0, 1.0),
        ));

        let new_btn = ActionButton::new(mtm, ButtonStyle::Text);
        new_btn.set_label_text("+ New playlist…");
        new_btn.setAccessibilityIdentifier(Some(ns_string!("popover.addToPlaylist.newPlaylist")));
        new_btn.setAccessibilityLabel(Some(ns_string!("New playlist…")));
        new_btn.setFrame(NSRect::new(
            NSPoint::new(10.0, 92.0 + list_h + 12.0),
            NSSize::new(pop_w - 20.0, 34.0),
        ));

        unsafe {
            filter_field.setNextKeyView(Some(&table));
            table.setNextKeyView(Some(&new_btn));
            new_btn.setNextKeyView(Some(&filter_field));
        }

        container.addSubview(&title);
        container.addSubview(&subtitle);
        container.addSubview(&search_box);
        container.addSubview(&scroll);
        container.addSubview(&empty_label);
        container.addSubview(&sep);
        container.addSubview(&new_btn);

        let popover = NSPopover::new(mtm);
        popover.setBehavior(NSPopoverBehavior::Transient);
        if let Some(dark) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
            popover.setAppearance(Some(&dark));
        }
        let vc = NSViewController::new(mtm);
        vc.setView(&container);
        popover.setContentViewController(Some(&vc));
        popover.setContentSize(NSSize::new(pop_w, pop_h));

        let pop_weak = Weak::from_retained(&popover);
        let send_choose = self.send.clone();
        let songs_choose = songs.clone();
        let td_weak = Weak::from_retained(&td);
        let table_weak = Weak::from_retained(&table);
        let empty_weak = Weak::from_retained(&empty_label);
        let sb_weak = Weak::from_retained(&search_box);

        let pop_del: Retained<PickerPopoverDelegate> = unsafe {
            let active_pop_r = self.active_popover.clone();
            let active_del_r = self.active_delegate.clone();
            let active_fd_r = self.active_field_delegate.clone();
            let active_pd_r = self.active_popover_delegate.clone();
            let rf_r = self.return_focus.clone();
            let ca_r = self.close_action.clone();
            msg_send![
                super(PickerPopoverDelegate::alloc(mtm).set_ivars(PickerPopoverDelegateIvars {
                    on_closed: RefCell::new(Some(Box::new(move || {
                        let action = ca_r.replace(PopoverCloseAction::None);
                        let is_esc_event = NSApplication::sharedApplication(mtm)
                            .currentEvent()
                            .is_some_and(|e| {
                                e.r#type() == NSEventType::KeyDown && e.keyCode() == KEY_CODE_ESCAPE
                            });
                        let weak_focus = rf_r.borrow_mut().take();
                        *active_pop_r.borrow_mut() = None;
                        *active_del_r.borrow_mut() = None;
                        *active_fd_r.borrow_mut() = None;
                        *active_pd_r.borrow_mut() = None;

                        if action == PopoverCloseAction::RestoreFocus
                            || (action == PopoverCloseAction::None && is_esc_event)
                        {
                            if let Some(w) = weak_focus {
                                if let Some(v) = w.load() {
                                    if let Some(win) = v.window() {
                                        restore_focus_view(&win, Some(&w));
                                    }
                                }
                            }
                        }
                    }))),
                })),
                init
            ]
        };
        let pd_proto: &ProtocolObject<dyn NSPopoverDelegate> = ProtocolObject::from_ref(&*pop_del);
        popover.setDelegate(Some(pd_proto));

        let commit_row = {
            let pop_w = pop_weak.clone();
            let td_w = td_weak.clone();
            let send_c = send_choose.clone();
            let s_c = songs_choose.clone();
            let ca_c = self.close_action.clone();
            Rc::new(move |idx: isize| {
                if let Some(td_ref) = td_w.load() {
                    if let Some(pl) = td_ref.ivars().filtered.borrow().get(idx as usize).cloned() {
                        send_c(Message::AddSongsToPlaylist {
                            playlist_id: pl.id,
                            songs: s_c.clone(),
                        });
                        ca_c.set(PopoverCloseAction::RestoreFocus);
                        if let Some(p) = pop_w.load() {
                            p.close();
                        }
                    }
                }
            })
        };

        let cancel_popover: Rc<dyn Fn()> = {
            let pop_w = pop_weak.clone();
            let ca_c = self.close_action.clone();
            Rc::new(move || {
                ca_c.set(PopoverCloseAction::RestoreFocus);
                if let Some(p) = pop_w.load() {
                    p.close();
                }
            })
        };

        {
            let cr = commit_row.clone();
            *table.ivars().on_click_row.borrow_mut() = Some(Box::new(move |idx| cr(idx)));
            let cp = cancel_popover.clone();
            *table.ivars().on_cancel.borrow_mut() = Some(Box::new(move || cp()));
        }
        {
            let cp = cancel_popover.clone();
            *container.ivars().on_cancel.borrow_mut() = Some(Box::new(move || cp()));
        }
        {
            let pop_w = pop_weak.clone();
            let send_new = self.send.clone();
            let s_new = songs;
            let ca_n = self.close_action.clone();
            let rf_n = self.return_focus.clone();
            new_btn.set_on_click(move || {
                ca_n.set(PopoverCloseAction::SuppressRestore);
                let weak_focus = rf_n.borrow_mut().take();
                if let Some(p) = pop_w.load() {
                    p.close();
                }
                if let Some(w) = weak_focus {
                    if let Some(v) = w.load() {
                        if let Some(win) = v.window() {
                            restore_focus_view(&win, Some(&w));
                        }
                    }
                }
                send_new(Message::OpenNewPlaylistSheet {
                    source: NewPlaylistSource::AddSongs(s_new.clone()),
                });
            });
        }

        let all_playlists = writable_playlists;
        let apply_filter = {
            let td_w = td_weak.clone();
            let tbl_w = table_weak.clone();
            let emp_w = empty_weak;
            let all = all_playlists.clone();
            Rc::new(move |q: String| {
                let filtered = filter_writable_playlists(&all, &q);
                if let (Some(td_r), Some(tbl_r)) = (td_w.load(), tbl_w.load()) {
                    let has = !filtered.is_empty();
                    *td_r.ivars().filtered.borrow_mut() = filtered;
                    tbl_r.reloadData();
                    if has {
                        let iset = NSIndexSet::indexSetWithIndex(0);
                        tbl_r.selectRowIndexes_byExtendingSelection(&iset, false);
                    }
                    if let Some(emp) = emp_w.load() {
                        emp.setStringValue(&NSString::from_str(if all.is_empty() {
                            "You have no playlists yet."
                        } else {
                            "No playlists match."
                        }));
                        emp.setHidden(has);
                    }
                }
            })
        };

        {
            let af = apply_filter.clone();
            *filter_field.ivars().on_change.borrow_mut() = Some(Box::new(move |q| af(q)));
        }

        let fd: Retained<PickerFieldDelegate> = unsafe {
            msg_send![
                super(PickerFieldDelegate::alloc(mtm).set_ivars(PickerFieldDelegateIvars {
                    on_filter: RefCell::new(Some(Box::new(move |q: String| apply_filter(q)))),
                    on_move: RefCell::new(Some(Box::new({
                        let td_w = td_weak;
                        let tbl_w = table_weak.clone();
                        move |delta: isize| {
                            let (Some(td_r), Some(tbl_r)) = (td_w.load(), tbl_w.load()) else {
                                return;
                            };
                            let count = td_r.ivars().filtered.borrow().len() as isize;
                            if count <= 0 {
                                return;
                            }
                            let cur = tbl_r.selectedRow();
                            let next = if cur < 0 {
                                0
                            } else {
                                (cur + delta).clamp(0, count - 1)
                            };
                            let iset = NSIndexSet::indexSetWithIndex(next as usize);
                            tbl_r.selectRowIndexes_byExtendingSelection(&iset, false);
                            tbl_r.scrollRowToVisible(next);
                        }
                    }))),
                    on_commit: RefCell::new(Some(Box::new({
                        let tbl_w = table_weak;
                        let cr = commit_row;
                        move || {
                            if let Some(tbl_r) = tbl_w.load() {
                                let row = tbl_r.selectedRow();
                                if row >= 0 {
                                    cr(row);
                                }
                            }
                        }
                    }))),
                    on_cancel: RefCell::new(Some(Box::new(move || cancel_popover()))),
                    on_focus: RefCell::new(Some(Box::new(move |focused| {
                        if let Some(sb) = sb_weak.load() {
                            sb.set_focus_ring(focused);
                        }
                    }))),
                })),
                init
            ]
        };
        let fd_proto: &ProtocolObject<dyn NSTextFieldDelegate> = ProtocolObject::from_ref(&*fd);
        unsafe { filter_field.setDelegate(Some(fd_proto)) };

        *self.active_delegate.borrow_mut() = Some(td);
        *self.active_field_delegate.borrow_mut() = Some(fd);
        *self.active_popover_delegate.borrow_mut() = Some(pop_del);
        *self.active_popover.borrow_mut() = Some(popover.clone());

        popover.showRelativeToRect_ofView_preferredEdge(anchor.bounds(), anchor, preferred_edge);
        if let Some(win) = container.window() {
            let _ = win.makeFirstResponder(Some(&filter_field));
            search_box.set_focus_ring(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        AccountGeneration, AccountState, PlaylistContentState, PlaylistEntry, PlaylistItemKind,
        PlaylistPrivacy, PlaylistsLoadState, SidebarSelection,
    };
    use crate::model::{Credit, Page, VideoId};

    fn sample_song(id: &str, title: &str) -> Song {
        Song {
            video_id: VideoId(id.to_string()),
            title: title.to_string(),
            artists: vec![Credit::unlinked("Daft Punk")],
            album: Some(Credit::unlinked("Discovery")),
            duration_secs: Some(320),
            thumbnail_url: Some(format!("https://img.example/{id}.jpg")),
        }
    }

    fn sample_playlist(id: &str, title: &str, writable: bool) -> PlaylistSummary {
        PlaylistSummary {
            id: PlaylistId(id.to_string()),
            title: title.to_string(),
            privacy: PlaylistPrivacy::Private,
            thumbnail_url: Some(format!("https://img.example/{id}.jpg")),
            item_count: Some(2),
            writable,
        }
    }

    #[test]
    fn playlist_name_validation_matches_reducer_rules() {
        assert!(!is_valid_playlist_name(""));
        assert!(!is_valid_playlist_name("   \t\n  "));
        assert!(is_valid_playlist_name("  Night Drive  "));
        let exact_150 = "a".repeat(150);
        assert!(is_valid_playlist_name(&exact_150));
        let over_150 = "a".repeat(151);
        assert!(!is_valid_playlist_name(&over_150));
        assert!(is_valid_playlist_name(&format!("  {exact_150}  ")));
    }

    #[test]
    fn destination_picker_filters_writable_playlists_in_library_order() {
        let playlists = vec![
            sample_playlist("PL1", "Night Drive", true),
            sample_playlist("PL2", "Read-Only Mix", false),
            sample_playlist("PL3", "Late Night Focus", true),
            sample_playlist("PL4", "Archive", false),
            sample_playlist("PL5", "Road Trip", true),
        ];

        let all_writable = filter_writable_playlists(&playlists, "");
        assert_eq!(
            all_writable.iter().map(|p| p.id.0.as_str()).collect::<Vec<_>>(),
            vec!["PL1", "PL3", "PL5"]
        );

        let night = filter_writable_playlists(&playlists, "  night ");
        assert_eq!(
            night.iter().map(|p| p.id.0.as_str()).collect::<Vec<_>>(),
            vec!["PL1", "PL3"]
        );

        let read_only = filter_writable_playlists(&playlists, "Read-Only");
        assert!(read_only.is_empty());
    }

    #[test]
    fn remove_confirmation_handles_single_and_duplicate_occurrences() {
        let single_dup = RemoveConfirmState {
            playlist_id: PlaylistId("PL_DRIVE".to_string()),
            playlist_title: "Drive".to_string(),
            item_ids: vec![PlaylistItemId("ITEM_OCC_2".to_string())],
            first_song_title: "One More Time".to_string(),
        };
        assert_eq!(
            remove_confirm_title(&single_dup),
            "Remove \"One More Time\" from \"Drive\"?"
        );

        let multi_dup = RemoveConfirmState {
            playlist_id: PlaylistId("PL_DRIVE".to_string()),
            playlist_title: "Drive".to_string(),
            item_ids: vec![
                PlaylistItemId("ITEM_OCC_1".to_string()),
                PlaylistItemId("ITEM_OCC_2".to_string()),
            ],
            first_song_title: "One More Time".to_string(),
        };
        assert_eq!(
            remove_confirm_title(&multi_dup),
            "Remove 2 songs from \"Drive\"?"
        );
        assert_eq!(picker_selection_count_label(1), "1 song selected");
        assert_eq!(picker_selection_count_label(2), "2 songs selected");
    }

    #[test]
    fn native_sheet_overlap_geometry_detects_compact_and_wide_player_overlap() {
        // Default 1180x740 with 280 lib + 420 player => main_max_x = 8 + 280 + 8 + 448 = 744;
        // video_left = 744 + 24 = 768; sheet_right = (1180 + 340) / 2 = 760 => clear.
        assert!(!native_sheet_overlaps_video(1180.0, 744.0, REMOVE_SHEET_WIDTH));
        // Compact 860x640 with 72 rail + 392 player => main_max_x = 8 + 72 + 8 + 364 = 452;
        // video_left = 476; sheet_right = (860 + 340) / 2 = 600 => overlaps video.
        assert!(native_sheet_overlaps_video(860.0, 452.0, REMOVE_SHEET_WIDTH));
        // Wide player 560pt at 1180 => main_max_x = 8 + 280 + 8 + 308 = 604;
        // video_left = 628; sheet_right = 760 => overlaps video.
        assert!(native_sheet_overlaps_video(1180.0, 604.0, REMOVE_SHEET_WIDTH));
    }

    #[test]
    fn reducer_roundtrip_creates_adds_duplicate_and_removes_specific_occurrence() {
        let mut app = App::new(true);
        app.update(Message::RestoreSession {
            channel_name: Some("Tester".to_string()),
        });
        let acct_gen = AccountGeneration(1);
        app.update(Message::PlaylistsPageLoaded {
            generation: acct_gen,
            page: Page {
                items: vec![sample_playlist("PL_DRIVE", "Drive", true)],
                next_page_token: None,
            },
        });
        assert!(matches!(
            app.account,
            AccountState::Connected {
                playlists: PlaylistsLoadState::Loaded(_),
                ..
            }
        ));

        // Open New Playlist sheet from AddSongs source, validate, and submit.
        let song = sample_song("vid_1", "One More Time");
        app.update(Message::OpenNewPlaylistSheet {
            source: NewPlaylistSource::AddSongs(vec![song.clone()]),
        });
        assert!(app.new_playlist_sheet.is_some());
        app.update(Message::UpdateNewPlaylistName("  Road Trip  ".to_string()));
        let create_eff = app.update(Message::SubmitNewPlaylist);
        assert!(create_eff.iter().any(|e| {
            matches!(e, crate::app::Effect::CreatePlaylist { title, .. } if title == "Road Trip")
        }));

        // Creating from AddSongs enqueues adding the song without changing selection.
        let add_eff = app.update(Message::CreatePlaylistSucceeded {
            account_gen: acct_gen,
            playlist: sample_playlist("PL_ROAD", "Road Trip", true),
        });
        assert!(app.new_playlist_sheet.is_none());
        assert_eq!(app.sidebar_selection, SidebarSelection::Home);
        let add_mutation_id = add_eff
            .iter()
            .find_map(|e| match e {
                crate::app::Effect::AddVideosToPlaylist {
                    mutation_id,
                    playlist_id,
                    video_ids,
                    ..
                } if playlist_id == &PlaylistId("PL_ROAD".to_string())
                    && video_ids == &vec![song.video_id.clone()] =>
                {
                    Some(*mutation_id)
                }
                _ => None,
            })
            .expect("expected AddVideosToPlaylist effect");

        // Finish the initial add mutation before testing duplicate-occurrence removal.
        app.update(Message::PlaylistMutationSucceeded {
            added_entries: vec![],
            account_gen: acct_gen,
            mutation_id: add_mutation_id,
            playlist_id: PlaylistId("PL_ROAD".to_string()),
        });

        // Load duplicate occurrences of the same VideoId with distinct PlaylistItemIds.
        app.update(Message::SelectSidebar(SidebarSelection::Playlist(
            PlaylistId("PL_ROAD".to_string()),
        )));
        let view_gen = app.playlist_view_gen;
        let occ_1 = PlaylistItemId("ITEM_1".to_string());
        let occ_2 = PlaylistItemId("ITEM_2".to_string());
        app.update(Message::PlaylistEntriesLoaded {
            account_gen: acct_gen,
            view_gen,
            playlist_id: PlaylistId("PL_ROAD".to_string()),
            page: Page {
                items: vec![
                    PlaylistEntry {
                        item_id: occ_1.clone(),
                        position: 1,
                        kind: PlaylistItemKind::Playable(song.clone()),
                    },
                    PlaylistEntry {
                        item_id: occ_2.clone(),
                        position: 2,
                        kind: PlaylistItemKind::Playable(song),
                    },
                ],
                next_page_token: None,
            },
        });

        // Remove only the second occurrence (ITEM_2).
        let rem_state = RemoveConfirmState {
            playlist_id: PlaylistId("PL_ROAD".to_string()),
            playlist_title: "Road Trip".to_string(),
            item_ids: vec![occ_2.clone()],
            first_song_title: "One More Time".to_string(),
        };
        let rem_eff = app.update(Message::RemovePlaylistItems {
            playlist_id: rem_state.playlist_id,
            item_ids: rem_state.item_ids,
        });
        let mutation_id = rem_eff
            .iter()
            .find_map(|e| match e {
                crate::app::Effect::RemovePlaylistItems {
                    mutation_id,
                    item_ids,
                    ..
                } => {
                    assert_eq!(item_ids, &vec![occ_2.clone()]);
                    Some(*mutation_id)
                }
                _ => None,
            })
            .expect("expected RemovePlaylistItems effect");

        assert!(app.is_playlist_item_removing(&PlaylistId("PL_ROAD".to_string()), &occ_2));
        assert!(!app.is_playlist_item_removing(&PlaylistId("PL_ROAD".to_string()), &occ_1));

        app.update(Message::PlaylistMutationSucceeded {
            added_entries: vec![],
            account_gen: acct_gen,
            mutation_id,
            playlist_id: PlaylistId("PL_ROAD".to_string()),
        });

        match app.playlist_content() {
            Some(PlaylistContentState::Loaded { entries, .. }) => {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].item_id, occ_1);
            }
            other => panic!("unexpected playlist content state: {other:?}"),
        }
    }
}
