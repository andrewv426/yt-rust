use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::time::Instant;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceNameDarkAqua, NSBezierPath, NSButton,
    NSColor, NSControl, NSControlSize, NSControlTextEditingDelegate, NSEvent,
    NSEventModifierFlags, NSFocusRingType, NSFontWeightRegular,
    NSImageView, NSLineBreakMode, NSMenu,
    NSMenuItem, NSProgressIndicator, NSResponder, NSScrollView, NSTableColumn, NSTableRowView,
    NSTableView, NSTableViewAnimationOptions, NSTableViewColumnAutoresizingStyle, NSTableViewDataSource, NSTableViewDelegate,
    NSTableViewStyle, NSTextAlignment, NSTextField, NSTrackingArea, NSTrackingAreaOptions,
    NSUserInterfaceItemIdentification, NSAutoresizingMaskOptions, NSView, NSViewBoundsDidChangeNotification, NSWorkspace,
};
use objc2_foundation::{
    NSEdgeInsets, NSIndexSet, NSMutableIndexSet, NSRange, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize, NSString, NSTimer,
    NSURL, ns_string,
};

use crate::app::{
    AccountGeneration, App, BannerAction, BannerKind, CatalogContent, CatalogErrorKind,
    CatalogGeneration, ContinuationState, HomeState, Message, NewPlaylistSource, PlaybackStatus,
    PlaylistContentState, PlaylistEntry, PlaylistItemKind, PlaylistLoadError, PlaylistSummary,
    SearchErrorKind, SearchGeneration, SearchState, SidebarSelection, UnavailableReason,
};
use crate::catalog::MAX_SEARCH_MATCHES;
use crate::model::{CatalogKind, CatalogRequest, PlaylistId, PlaylistItemId, Song, VideoId};

use objc2_quartz_core::CAShapeLayer;

use super::accent::current_accent_color;
use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::highlight::RowHighlight;
use super::home::HomeView;
use super::sheets::RemoveConfirmState;
use super::theme::{
    ActionButton, ButtonStyle, EqualizerView, SurfaceView, color_divider,
    color_row_hover, color_row_selected, color_subdued, color_surface, color_text,
    font_medium, font_mono_digits, font_regular, font_semibold, format_accessible_duration,
    format_duration, increase_contrast, inset_rect, install_tracking_area, is_pointer_in_view,
    make_label, make_spinner, make_wrapping_label, reduce_motion, symbol_with_color,
    table_shows_focus_ring, update_focus_ring_layer,
};

mod rows;

use rows::{RowEdits, TrackRowModel, structural_edits, update_playlist_rows};

impl TrackRowModel {
    pub fn ax_description(&self) -> String {
        match &self.kind {
            PlaylistItemKind::Playable(song) => {
                let mut parts = Vec::new();
                if self.is_current_video {
                    parts.push("Now playing".to_string());
                }
                parts.push(song.title.clone());
                if !song.artists.is_empty() {
                    parts.push(song.artist_names());
                }
                if let Some(album) = song.album_name() {
                    parts.push(album.to_string());
                }
                if let Some(dur) = song.duration_secs {
                    parts.push(format_accessible_duration(dur));
                }
                parts.join(", ")
            }
            PlaylistItemKind::Unavailable { reason, .. } => {
                let label = match reason {
                    UnavailableReason::Private => "Private video",
                    UnavailableReason::Deleted => "Deleted video",
                    UnavailableReason::Other => "Unavailable video",
                };
                format!("Unavailable, {label}")
            }
        }
    }
}

const TRACK_ROW_H: f64 = 40.0;
const TRACK_COL_INDEX_W: f64 = 46.0;
const TRACK_COL_DUR_W: f64 = 92.0;
const TRACK_ROW_PAD_X: f64 = 10.0;
// labels draw their text 2 pt in and 1 pt higher than a drawn link
const LINK_X: f64 = 2.0;
const LINK_Y: f64 = -1.0;
const TRACK_GAP: f64 = 12.0;
const TRACK_ART_SZ: f64 = 28.0;
const MAIN_PAD_X: f64 = 24.0;
const HEADER_TOP_PAD: f64 = 8.0;
const HEADER_BOTTOM_GAP: f64 = 24.0;
const SEARCH_MATCH_BOTTOM_GAP: f64 = 20.0;
const COL_HEADER_H: f64 = 32.0;
const COL_HEADER_BOTTOM_GAP: f64 = 4.0;

pub struct LinkButtonIvars {
    hovered: Cell<bool>,
    focused: Cell<bool>,
    focus_layer: RefCell<Option<Retained<CAShapeLayer>>>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    on_click: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = LinkButtonIvars]
    pub struct LinkButton;

    impl LinkButton {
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
                let handled = objc2_app_kit::NSApplication::sharedApplication(mtm)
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
                self.ivars().focused.set(true);
                let weak = Weak::new(self);
                super::theme::register_focus_ring_sync(Some(Box::new(move || {
                    if let Some(btn) = weak.load() {
                        update_focus_ring_layer(
                            &btn,
                            &btn.ivars().focus_layer,
                            btn.ivars().focused.get(),
                            1.0,
                            3.0,
                        );
                    }
                })));
                update_focus_ring_layer(self, &self.ivars().focus_layer, true, 1.0, 3.0);
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok {
                self.ivars().focused.set(false);
                update_focus_ring_layer(self, &self.ivars().focus_layer, false, 1.0, 3.0);
            }
            ok
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, new_size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: new_size] };
            update_focus_ring_layer(self, &self.ivars().focus_layer, self.ivars().focused.get(), 1.0, 3.0);
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            update_focus_ring_layer(self, &self.ivars().focus_layer, self.ivars().focused.get(), 1.0, 3.0);
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let ns_text = self.title();
            if ns_text.length() == 0 {
                return;
            }
            let bounds = self.bounds();
            let hovered = self.ivars().hovered.get() && self.isEnabled();
            let fg = if hovered { color_text() } else { color_subdued() };
            let font = font_regular(13.0);
            let attrs = link_text_attrs(&font, &fg);
            let measured: NSSize = unsafe { msg_send![&*ns_text, sizeWithAttributes: &*attrs] };
            let draw_w = measured.width.ceil().min(bounds.size.width);
            let y = ((bounds.size.height - measured.height) * 0.5).round().max(0.0);
            let rect = NSRect::new(
                NSPoint::new(0.0, y),
                NSSize::new(bounds.size.width, measured.height.ceil()),
            );
            let _: () = unsafe { msg_send![&*ns_text, drawInRect: rect, withAttributes: &*attrs] };
            if hovered && draw_w > 0.0 {
                let baseline = y + font.ascender();
                fg.setFill();
                NSBezierPath::fillRect(NSRect::new(
                    NSPoint::new(0.0, (baseline + 3.0).round()),
                    NSSize::new(draw_w, 1.0),
                ));
            }
        }
    }
);

impl LinkButton {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(LinkButtonIvars {
            hovered: Cell::new(false),
            focused: Cell::new(false),
            focus_layer: RefCell::new(None),
            tracking_area: RefCell::new(None),
            on_click: RefCell::new(None),
        });
        let btn: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(40.0, 18.0))]
        };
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
        let attrs = link_text_attrs(&font_regular(13.0), &color_text());
        let measured: NSSize = unsafe { msg_send![&*text, sizeWithAttributes: &*attrs] };
        measured.width.ceil()
    }

    fn set_on_click(&self, cb: impl Fn() + 'static) {
        *self.ivars().on_click.borrow_mut() = Some(Box::new(cb));
    }
}

fn link_text_attrs(
    font: &objc2_app_kit::NSFont,
    color: &NSColor,
) -> Retained<objc2_foundation::NSDictionary<objc2_foundation::NSAttributedStringKey, objc2::runtime::AnyObject>> {
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{
        NSFontAttributeName, NSForegroundColorAttributeName, NSMutableParagraphStyle,
        NSParagraphStyleAttributeName,
    };
    use objc2_foundation::NSDictionary;
    let para = NSMutableParagraphStyle::new();
    para.setAlignment(NSTextAlignment::Left);
    para.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    unsafe {
        let keys: [&objc2_foundation::NSAttributedStringKey; 3] = [
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSParagraphStyleAttributeName,
        ];
        let font_obj: &AnyObject = &*(font as *const objc2_app_kit::NSFont as *const AnyObject);
        let color_obj: &AnyObject = &*(color as *const NSColor as *const AnyObject);
        let para_obj: &AnyObject = &*(&*para as *const NSMutableParagraphStyle as *const AnyObject);
        NSDictionary::from_slices(&keys, &[font_obj, color_obj, para_obj])
    }
}

pub struct SearchMatchViewIvars {
    hovered: Cell<bool>,
    focused: Cell<bool>,
    focus_layer: RefCell<Option<Retained<CAShapeLayer>>>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    art: Retained<ArtView>,
    title_label: Retained<NSTextField>,
    subtitle_label: Retained<NSTextField>,
    on_click: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SearchMatchViewIvars]
    pub struct SearchMatchView;

    impl SearchMatchView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(handleClick:))]
        fn handle_click(&self, _sender: Option<&NSObject>) {
            if self.isEnabled()
                && let Some(cb) = self.ivars().on_click.borrow().as_ref()
            {
                cb();
            }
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
                self.ivars().focused.set(true);
                let weak = Weak::new(self);
                super::theme::register_focus_ring_sync(Some(Box::new(move || {
                    if let Some(btn) = weak.load() {
                        update_focus_ring_layer(
                            &btn,
                            &btn.ivars().focus_layer,
                            btn.ivars().focused.get(),
                            2.0,
                            6.0,
                        );
                    }
                })));
                update_focus_ring_layer(self, &self.ivars().focus_layer, true, 2.0, 6.0);
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok {
                self.ivars().focused.set(false);
                update_focus_ring_layer(self, &self.ivars().focus_layer, false, 2.0, 6.0);
            }
            ok
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, new_size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: new_size] };
            update_focus_ring_layer(self, &self.ivars().focus_layer, self.ivars().focused.get(), 2.0, 6.0);
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            update_focus_ring_layer(self, &self.ivars().focus_layer, self.ivars().focused.get(), 2.0, 6.0);
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            if self.ivars().hovered.get() && self.isEnabled() {
                color_row_hover().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(self.bounds(), 6.0, 6.0)
                    .fill();
            }
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };
            let w = self.bounds().size.width;
            self.ivars()
                .art
                .setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(48.0, 48.0)));
            let tw = (w - 60.0 - 8.0).max(20.0);
            self.ivars()
                .title_label
                .setFrame(NSRect::new(NSPoint::new(60.0, 7.0), NSSize::new(tw, 17.0)));
            self.ivars()
                .subtitle_label
                .setFrame(NSRect::new(NSPoint::new(60.0, 25.0), NSSize::new(tw, 16.0)));
        }
    }
);

impl SearchMatchView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let art = ArtView::new(mtm, 3.0);
        let title_label = make_label(mtm, "", &font_medium(13.0), &color_text());
        let subtitle_label = make_label(mtm, "", &font_regular(12.0), &color_subdued());
        title_label.setAccessibilityElement(false);
        subtitle_label.setAccessibilityElement(false);
        let this = Self::alloc(mtm).set_ivars(SearchMatchViewIvars {
            hovered: Cell::new(false),
            focused: Cell::new(false),
            focus_layer: RefCell::new(None),
            tracking_area: RefCell::new(None),
            art: art.clone(),
            title_label: title_label.clone(),
            subtitle_label: subtitle_label.clone(),
            on_click: RefCell::new(None),
        });
        let btn: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(160.0, 48.0))]
        };
        btn.setBordered(false);
        btn.setTitle(ns_string!(""));
        btn.setFocusRingType(NSFocusRingType::None);
        btn.addSubview(&art);
        btn.addSubview(&title_label);
        btn.addSubview(&subtitle_label);
        unsafe {
            btn.setTarget(Some(&btn));
            btn.setAction(Some(sel!(handleClick:)));
        }
        btn
    }

    fn bind(&self, target: &crate::model::CatalogTarget, art_cache: &ArtCache) {
        let iv = self.ivars();
        let is_artist = target.kind == CatalogKind::Artist;
        iv.art.set_corner_radius(if is_artist { 24.0 } else { 3.0 });
        let fallback = if is_artist {
            ArtFallbackKind::Song
        } else {
            ArtFallbackKind::Playlist
        };
        art_cache.bind_art_sized(&iv.art, target.thumbnail_url.as_deref(), 120, fallback);
        iv.title_label.setStringValue(&NSString::from_str(&target.title));
        iv.title_label.setTextColor(Some(&color_text()));
        iv.subtitle_label
            .setStringValue(&NSString::from_str(target.kind.label()));
        iv.subtitle_label.setTextColor(Some(&color_subdued()));
        self.setTitle(&NSString::from_str(&target.title));
        let ax = format!(
            "Go to {} {}",
            target.kind.label().to_lowercase(),
            target.title
        );
        self.setAccessibilityLabel(Some(&NSString::from_str(&ax)));
        self.setToolTip(target.subtitle.as_deref().map(NSString::from_str).as_deref());
    }

    fn fitting_width(&self) -> f64 {
        let title_w = self.ivars().title_label.sizeThatFits(NSSize::new(260.0, 20.0)).width.ceil();
        let sub_w = self.ivars().subtitle_label.sizeThatFits(NSSize::new(260.0, 20.0)).width.ceil();
        60.0 + title_w.max(sub_w).clamp(48.0, 240.0) + 8.0
    }

    fn set_on_click(&self, cb: impl Fn() + 'static) {
        *self.ivars().on_click.borrow_mut() = Some(Box::new(cb));
    }
}

pub struct ScrollHeaderViewIvars {
    scroll_target: RefCell<Option<Weak<NSScrollView>>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ScrollHeaderViewIvars]
    pub struct ScrollHeaderView;

    impl ScrollHeaderView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            color_surface().setFill();
            NSBezierPath::bezierPathWithRect(self.bounds()).fill();
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            if let Some(sv) = self.ivars().scroll_target.borrow().as_ref().and_then(|w| w.load())
                && !sv.isHidden()
            {
                sv.scrollWheel(event);
                return;
            }
            let _: () = unsafe { msg_send![super(self), scrollWheel: event] };
        }
    }
);

impl ScrollHeaderView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ScrollHeaderViewIvars {
            scroll_target: RefCell::new(None),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        view.setWantsLayer(true);
        view
    }

    fn set_scroll_target(&self, sv: &NSScrollView) {
        *self.ivars().scroll_target.borrow_mut() = Some(Weak::new(sv));
    }
}

pub struct TrackRowViewIvars {
    removing: Cell<bool>,
}

impl Default for TrackRowViewIvars {
    fn default() -> Self {
        Self {
            removing: Cell::new(false),
        }
    }
}

define_class!(
    #[unsafe(super(NSTableRowView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TrackRowViewIvars]
    pub struct TrackRowView;

    impl TrackRowView {
        #[unsafe(method(setSelected:))]
        fn set_selected(&self, selected: bool) {
            let _: () = unsafe { msg_send![super(self), setSelected: selected] };
            let hovered = self.is_hovered_in_table();
            self.sync_row_visuals(hovered);
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(drawSelectionInRect:))]
        fn draw_selection_in_rect(&self, _dirty_rect: NSRect) {
            let bounds = self.bounds();
            let table = unsafe { self.superview() }.and_then(|sv| sv.downcast::<TrackTableView>().ok());
            let row = table.as_ref().map(|tv| tv.rowForView(self)).unwrap_or(-1);
            let skip_fill = table
                .as_ref()
                .is_some_and(|tv| row >= 0 && tv.ivars().highlight.owns_selection(row));
            if !skip_fill {
                color_row_selected().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 6.0, 6.0).fill();
            }
            if let Some(tv) = table.as_ref()
                && table_shows_focus_ring(tv)
            {
                color_text().setStroke();
                let ring = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    inset_rect(bounds, 1.0, 1.0),
                    5.0,
                    5.0,
                );
                ring.setLineWidth(2.0);
                ring.stroke();
            }
        }

        #[unsafe(method(drawBackgroundInRect:))]
        fn draw_background_in_rect(&self, _dirty_rect: NSRect) {}
    }
);

impl TrackRowView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TrackRowViewIvars::default());
        let rv: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        rv.setSelectionHighlightStyle(objc2_app_kit::NSTableViewSelectionHighlightStyle::Regular);
        rv
    }

    fn is_hovered_in_table(&self) -> bool {
        let Some(tv) = unsafe { self.superview() }.and_then(|sv| sv.downcast::<TrackTableView>().ok())
        else {
            return false;
        };
        let row = tv.rowForView(self);
        row >= 0 && tv.ivars().highlight.hovered_row() == Some(row)
    }

    fn bind(&self, model: &TrackRowModel, hovered: bool) {
        self.setAccessibilityLabel(Some(&NSString::from_str(&model.ax_description())));
        self.setAlphaValue(if model.removing { 0.40 } else { 1.0 });
        self.ivars().removing.set(model.removing);
        self.sync_row_visuals(hovered);
    }

    fn sync_row_visuals(&self, hovered: bool) {
        let selected = self.isSelected();
        let active_hover = !self.ivars().removing.get() && hovered;
        let show_add = !self.ivars().removing.get() && (hovered || selected);
        let subviews = self.subviews();
        for sv in subviews.iter() {
            match sv.downcast::<IndexCellView>() {
                Ok(ic) => ic.set_revealed(active_hover),
                Err(sv) => match sv.downcast::<TitleCellHost>() {
                    Ok(host) => {
                        if let Some(title) = host.title() {
                            title.set_selected(selected);
                        }
                    }
                    Err(sv) => {
                        if let Ok(dc) = sv.downcast::<DurationCellView>() {
                            dc.set_revealed(show_add);
                        }
                    }
                },
            }
        }
    }
}

pub struct IndexCellIvars {
    num_label: Retained<NSTextField>,
    eq: Retained<EqualizerView>,
    play_btn: Retained<ActionButton>,
    is_playable: Cell<bool>,
    is_current: Cell<bool>,
    is_playing: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = IndexCellIvars]
    pub struct IndexCellView;

    impl IndexCellView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };
            let b = self.bounds();
            let cy = (b.size.height - 16.0) * 0.5;
            self.ivars().num_label.setFrame(NSRect::new(
                NSPoint::new(TRACK_ROW_PAD_X, cy.round()),
                NSSize::new(24.0, 16.0),
            ));
            // 16 pt eq has 2 pt inset around its 12 pt bars, so x=20 aligns right with #
            self.ivars().eq.setFrame(NSRect::new(
                NSPoint::new(TRACK_ROW_PAD_X + 10.0, cy),
                NSSize::new(16.0, 16.0),
            ));
            self.ivars().play_btn.setFrame(NSRect::new(
                NSPoint::new(TRACK_ROW_PAD_X + 2.0, (b.size.height - 24.0) * 0.5),
                NSSize::new(24.0, 24.0),
            ));
        }
    }
);

impl IndexCellView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let num_label = make_label(mtm, "", &font_mono_digits(12.0), &color_subdued());
        num_label.setAlignment(NSTextAlignment::Right);
        let eq = EqualizerView::new(mtm);
        eq.setHidden(true);
        let play_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        play_btn.set_symbol("play.fill", 11.0, "Play");
        play_btn.setAlphaValue(0.0);

        let ivars = IndexCellIvars {
            num_label: num_label.clone(),
            eq: eq.clone(),
            play_btn: play_btn.clone(),
            is_playable: Cell::new(true),
            is_current: Cell::new(false),
            is_playing: Cell::new(false),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        let v: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(TRACK_COL_INDEX_W, TRACK_ROW_H))]
        };
        v.addSubview(&num_label);
        v.addSubview(&eq);
        v.addSubview(&play_btn);
        v
    }

    fn set_revealed(&self, revealed: bool) {
        if !self.ivars().is_playable.get() {
            self.ivars().play_btn.clear_hover();
            self.ivars().play_btn.setAlphaValue(0.0);
            self.ivars().eq.set_playing(false);
            self.ivars().eq.setHidden(true);
            self.ivars().num_label.setHidden(false);
            return;
        }
        if revealed && !self.ivars().is_current.get() {
            self.ivars().play_btn.setAlphaValue(1.0);
            self.ivars().num_label.setHidden(true);
            self.ivars().eq.set_playing(false);
            self.ivars().eq.setHidden(true);
        } else {
            self.ivars().play_btn.clear_hover();
            self.ivars().play_btn.setAlphaValue(0.0);
            if self.ivars().is_current.get() {
                self.ivars().num_label.setHidden(true);
                self.ivars().eq.setHidden(false);
                self.ivars().eq.set_playing(self.ivars().is_playing.get());
            } else {
                self.ivars().num_label.setHidden(false);
                self.ivars().eq.set_playing(false);
                self.ivars().eq.setHidden(true);
            }
        }
    }
}

pub struct TitleCellIvars {
    bound_kind: RefCell<Option<PlaylistItemKind>>,
    art: Retained<ArtView>,
    title: Retained<NSTextField>,
    is_current: Cell<bool>,
    is_playing: Cell<bool>,
    is_playable: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TitleCellIvars]
    pub struct TitleCellView;

    impl TitleCellView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };
            let b = self.bounds();
            self.ivars().art.setFrame(NSRect::new(
                NSPoint::new(0.0, (b.size.height - TRACK_ART_SZ) * 0.5),
                NSSize::new(TRACK_ART_SZ, TRACK_ART_SZ),
            ));
            let tx = TRACK_ART_SZ + TRACK_GAP;
            let tw = (b.size.width - tx - TRACK_GAP).max(0.0);
            self.ivars().title.setFrame(NSRect::new(
                NSPoint::new(tx, ((b.size.height - 18.0) * 0.5).round()),
                NSSize::new(tw, 18.0),
            ));
        }
    }
);

impl TitleCellView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let art = ArtView::new(mtm, 3.0);
        let title = make_label(mtm, "", &font_medium(13.0), &color_text());
        let ivars = TitleCellIvars {
            bound_kind: RefCell::new(None),
            art: art.clone(),
            title: title.clone(),
            is_current: Cell::new(false),
            is_playing: Cell::new(false),
            is_playable: Cell::new(true),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        let v: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(240.0, TRACK_ROW_H))]
        };
        v.addSubview(&art);
        v.addSubview(&title);
        v
    }

    fn bind(&self, model: &TrackRowModel, selected: bool, art_cache: &ArtCache) {
        let iv = self.ivars();
        if iv.bound_kind.borrow().as_ref() != Some(&model.kind) {
            match &model.kind {
                PlaylistItemKind::Playable(song) => {
                    iv.title.setFont(Some(&font_medium(13.0)));
                    iv.title.setStringValue(&NSString::from_str(&song.title));
                    iv.art.setAlphaValue(1.0);
                    art_cache.bind_art(
                        &iv.art,
                        song.thumbnail_url.as_deref(),
                        ArtFallbackKind::Song,
                    );
                }
                PlaylistItemKind::Unavailable { reason, .. } => {
                    let title = match reason {
                        UnavailableReason::Private => "Private video",
                        UnavailableReason::Deleted => "Deleted video",
                        UnavailableReason::Other => "Unavailable video",
                    };
                    iv.title.setFont(Some(&font_regular(13.0)));
                    iv.title.setStringValue(&NSString::from_str(title));
                    iv.art.setAlphaValue(0.5);
                    art_cache.bind_art(&iv.art, None, ArtFallbackKind::Unavailable);
                }
            }
            *iv.bound_kind.borrow_mut() = Some(model.kind.clone());
        }
        iv.is_playable.set(model.song().is_some());
        iv.is_current.set(model.is_current_video);
        iv.is_playing.set(model.is_playing);
        self.set_selected(selected);
    }

    fn set_selected(&self, _selected: bool) {
        let color = if !self.ivars().is_playable.get() {
            color_subdued()
        } else if self.ivars().is_current.get() {
            if self.ivars().is_playing.get() {
                current_accent_color()
            } else {
                color_subdued()
            }
        } else {
            color_text()
        };
        self.ivars().title.setTextColor(Some(&color));
    }
}

pub struct ArtistCellIvars {
    credits: RefCell<Vec<Retained<LinkButton>>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ArtistCellIvars]
    pub struct ArtistCellView;

    impl ArtistCellView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };
            let b = self.bounds();
            let mut x = LINK_X;
            let right = (b.size.width - TRACK_GAP).max(0.0);
            let y = ((b.size.height - 18.0) * 0.5).round() + LINK_Y;
            for btn in self.ivars().credits.borrow().iter().filter(|b| !b.isHidden()) {
                let avail = (right - x).max(0.0);
                if avail <= 4.0 {
                    btn.setFrame(NSRect::ZERO);
                    continue;
                }
                let w = btn.fitting_width().min(avail);
                btn.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(w, 18.0)));
                x += w + 4.0;
            }
        }
    }
);

impl ArtistCellView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ArtistCellIvars {
            credits: RefCell::new(Vec::new()),
        });
        let v: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(140.0, TRACK_ROW_H))]
        };
        v
    }

    fn bind(&self, song: Option<&Song>, send: &Rc<dyn Fn(Message)>) {
        let artists = song.map(|s| s.artists.as_slice()).unwrap_or_default();
        let mut pool = self.ivars().credits.borrow_mut();
        while pool.len() < artists.len() {
            let btn = LinkButton::new(self.mtm());
            btn.setAccessibilityIdentifier(Some(ns_string!("track.artist")));
            self.addSubview(&btn);
            pool.push(btn);
        }
        for (i, btn) in pool.iter().enumerate() {
            let (Some(song), Some(credit)) = (song, artists.get(i)) else {
                btn.setHidden(true);
                continue;
            };
            let label = if i + 1 < artists.len() {
                format!("{},", credit.name)
            } else {
                credit.name.clone()
            };
            btn.set_label_text(&label);
            let ax = format!("Go to artist {}", credit.name);
            btn.setAccessibilityLabel(Some(&NSString::from_str(&ax)));
            btn.setToolTip(Some(&NSString::from_str(&ax)));
            btn.setHidden(false);
            let request = song.artist_request(i);
            let send = send.clone();
            btn.set_on_click(move || {
                if let Some(request) = &request {
                    send(Message::OpenCatalog(request.clone()));
                }
            });
        }
        self.setNeedsLayout(true);
    }
}

// AppKit owns the table cell. Its content can outlive reloadData in the playlist cache.
define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    struct TitleCellHost;
);

impl TitleCellHost {
    fn title(&self) -> Option<Retained<TitleCellView>> {
        self.subviews().firstObject()?.downcast().ok()
    }

    fn show(&self, title: &TitleCellView) {
        if let Some(previous) = self.title() {
            if std::ptr::eq(&*previous, title) {
                return;
            }
            previous.removeFromSuperview();
        }
        title.setFrame(self.bounds());
        title.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        self.addSubview(title);
    }
}

pub struct AlbumCellIvars {
    link: Retained<LinkButton>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = AlbumCellIvars]
    pub struct AlbumCellView;

    impl AlbumCellView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };
            let b = self.bounds();
            let link = &self.ivars().link;
            link.setFrame(NSRect::new(
                NSPoint::new(LINK_X, ((b.size.height - 18.0) * 0.5).round() + LINK_Y),
                NSSize::new(
                    link.fitting_width().min((b.size.width - TRACK_GAP - LINK_X).max(0.0)),
                    18.0,
                ),
            ));
        }
    }
);

impl AlbumCellView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let link = LinkButton::new(mtm);
        link.setAccessibilityIdentifier(Some(ns_string!("track.album")));
        let this = Self::alloc(mtm).set_ivars(AlbumCellIvars { link: link.clone() });
        let v: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(140.0, TRACK_ROW_H))]
        };
        v.addSubview(&link);
        v
    }

    fn bind(&self, song: Option<&Song>, send: &Rc<dyn Fn(Message)>) {
        let request = song.and_then(Song::album_request);
        let link = &self.ivars().link;
        link.setHidden(request.is_none());
        if let Some(request) = request {
            let name = request.title().to_string();
            link.set_label_text(&name);
            let ax = format!("Go to album {name}");
            link.setAccessibilityLabel(Some(&NSString::from_str(&ax)));
            link.setToolTip(Some(&NSString::from_str(&ax)));
            let send = send.clone();
            link.set_on_click(move || send(Message::OpenCatalog(request.clone())));
        }
        self.setNeedsLayout(true);
    }
}

pub struct DurationCellIvars {
    add_btn: Retained<ActionButton>,
    duration_label: Retained<NSTextField>,
    spinner: Retained<NSProgressIndicator>,
    removing: Cell<bool>,
    can_add: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DurationCellIvars]
    pub struct DurationCellView;

    impl DurationCellView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };
            let b = self.bounds();
            self.ivars().add_btn.setFrame(NSRect::new(
                NSPoint::new(0.0, (b.size.height - 28.0) * 0.5),
                NSSize::new(28.0, 28.0),
            ));
            self.ivars().duration_label.setFrame(NSRect::new(
                NSPoint::new(38.0, ((b.size.height - 16.0) * 0.5).round()),
                NSSize::new(44.0, 16.0),
            ));
            self.ivars().spinner.setFrame(NSRect::new(
                NSPoint::new(b.size.width - TRACK_ROW_PAD_X - 16.0, (b.size.height - 16.0) * 0.5),
                NSSize::new(16.0, 16.0),
            ));
        }
    }
);

impl DurationCellView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let add_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        add_btn.set_symbol("plus", 14.0, "Add to playlist");
        add_btn.setAlphaValue(0.0);

        let duration_label = make_label(mtm, "—", &font_mono_digits(12.0), &color_subdued());
        duration_label.setAlignment(NSTextAlignment::Right);

        let spinner = make_spinner(mtm, NSControlSize::Small);
        spinner.setHidden(true);

        let ivars = DurationCellIvars {
            add_btn: add_btn.clone(),
            duration_label: duration_label.clone(),
            spinner: spinner.clone(),
            removing: Cell::new(false),
            can_add: Cell::new(false),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        let v: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(TRACK_COL_DUR_W, TRACK_ROW_H))]
        };
        v.addSubview(&add_btn);
        v.addSubview(&duration_label);
        v.addSubview(&spinner);
        v
    }

    fn set_revealed(&self, revealed: bool) {
        if self.ivars().removing.get() || !self.ivars().can_add.get() {
            self.ivars().add_btn.clear_hover();
            self.ivars().add_btn.setAlphaValue(0.0);
        } else {
            if !revealed {
                self.ivars().add_btn.clear_hover();
            }
            self.ivars()
                .add_btn
                .setAlphaValue(if revealed { 1.0 } else { 0.0 });
        }
    }
}

#[derive(PartialEq, Eq)]
enum TableSource {
    Search(SearchGeneration),
    Catalog(CatalogGeneration),
    Playlist(AccountGeneration, PlaylistId),
}

// Only items that have actually appeared in the title column get a native view.
const MAX_PLAYLIST_TITLES: usize = 96;

#[derive(Default)]
struct PlaylistTitles {
    account_gen: Option<AccountGeneration>,
    recent: VecDeque<(PlaylistId, PlaylistItemId, Retained<TitleCellView>)>,
}

impl PlaylistTitles {
    fn title(
        &mut self,
        playlist: &PlaylistId,
        item: &PlaylistItemId,
        mtm: MainThreadMarker,
        host: &TitleCellHost,
        table: &NSTableView,
    ) -> Retained<TitleCellView> {
        let found = self
            .recent
            .iter()
            .position(|(p, i, _)| p == playlist && i == item);
        let record = if let Some(idx) = found {
            let (p, i, view) = self.recent.remove(idx).unwrap();
            // AppKit may keep a second live row during an update. Give it its own content.
            let attached_elsewhere = table.rowForView(&view) >= 0 && !view.isDescendantOf(host);
            (
                p,
                i,
                if attached_elsewhere {
                    TitleCellView::new(mtm)
                } else {
                    view
                },
            )
        } else {
            if self.recent.len() == MAX_PLAYLIST_TITLES {
                self.recent.pop_front();
            }
            (playlist.clone(), item.clone(), TitleCellView::new(mtm))
        };
        let view = record.2.clone();
        self.recent.push_back(record);
        view
    }
}

type AddToPlaylistFn = Rc<dyn Fn(Vec<Song>, &NSView)>;

pub struct TrackTableDelegateIvars {
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    art_cache: ArtCache,
    rows: RefCell<Vec<TrackRowModel>>,
    source: RefCell<Option<TableSource>>,
    playlist_titles: RefCell<PlaylistTitles>,
    on_row_add: RefCell<Option<AddToPlaylistFn>>,
    write_enabled: Cell<bool>,
    can_write: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TrackTableDelegateIvars]
    pub struct TrackTableDelegate;

    unsafe impl NSObjectProtocol for TrackTableDelegate {}

    unsafe impl NSTableViewDataSource for TrackTableDelegate {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows_in_table_view(&self, _table_view: &NSTableView) -> isize {
            self.ivars().rows.borrow().len() as isize
        }
    }

    unsafe impl NSControlTextEditingDelegate for TrackTableDelegate {}

    unsafe impl NSTableViewDelegate for TrackTableDelegate {
        #[unsafe(method_id(tableView:rowViewForRow:))]
        fn table_view_row_view_for_row(
            &self,
            table_view: &NSTableView,
            row: isize,
        ) -> Option<Retained<NSTableRowView>> {
            self.build_row(table_view, row)
        }

        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn table_view_view_for_table_column_row(
            &self,
            table_view: &NSTableView,
            table_column: Option<&NSTableColumn>,
            row: isize,
        ) -> Option<Retained<NSView>> {
            self.build_cell(table_view, table_column, row)
        }

        #[unsafe(method(tableView:didAddRowView:forRow:))]
        fn table_view_did_add_row_view_for_row(
            &self,
            table_view: &NSTableView,
            row_view: &NSTableRowView,
            row: isize,
        ) {
            if let (Some(tv), Some(rv)) = (
                table_view.downcast_ref::<TrackTableView>(),
                row_view.downcast_ref::<TrackRowView>(),
            ) {
                rv.sync_row_visuals(tv.ivars().highlight.hovered_row() == Some(row));
            }
        }

        #[unsafe(method(tableView:didRemoveRowView:forRow:))]
        fn table_view_did_remove_row_view_for_row(
            &self,
            _table_view: &NSTableView,
            row_view: &NSTableRowView,
            _row: isize,
        ) {
            if let Some(rv) = row_view.downcast_ref::<TrackRowView>() {
                rv.sync_row_visuals(false);
            }
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn table_view_selection_did_change(&self, notification: &NSNotification) {
            if let Some(obj) = notification.object()
                && let Ok(tv) = obj.downcast::<TrackTableView>()
            {
                tv.refresh_hover();
            }
        }
    }
);

impl TrackTableDelegate {
    fn build_row(&self, table_view: &NSTableView, row: isize) -> Option<Retained<NSTableRowView>> {
        let id = ns_string!("TrackRowView");
        let rv = if let Some(view) = unsafe { table_view.makeViewWithIdentifier_owner(id, None) } {
            view.downcast::<TrackRowView>().ok()?
        } else {
            let rv = TrackRowView::new(self.ivars().mtm);
            rv.setIdentifier(Some(id));
            rv
        };
        let hovered = table_view
            .downcast_ref::<TrackTableView>()
            .is_some_and(|tv| tv.ivars().highlight.hovered_row() == Some(row));
        rv.bind(
            self.ivars().rows.borrow().get(usize::try_from(row).ok()?)?,
            hovered,
        );
        Some(rv.into_super())
    }

    fn build_cell(
        &self,
        table_view: &NSTableView,
        table_column: Option<&NSTableColumn>,
        row: isize,
    ) -> Option<Retained<NSView>> {
        let col = table_column?;
        let col_id = col.identifier().to_string();
        let row_idx = usize::try_from(row).ok()?;
        let rows = self.ivars().rows.borrow();
        let model = rows.get(row_idx)?;

        match col_id.as_str() {
            "index" => {
                let id = ns_string!("TrackIndexCell");
                let cell = if let Some(reused) =
                    unsafe { table_view.makeViewWithIdentifier_owner(id, None) }
                {
                    reused.downcast::<IndexCellView>().ok()?
                } else {
                    let c = IndexCellView::new(self.ivars().mtm);
                    c.setIdentifier(Some(id));
                    c
                };
                let num_str = model.number.to_string();
                cell.ivars()
                    .num_label
                    .setStringValue(&NSString::from_str(&num_str));
                cell.ivars().num_label.setTextColor(Some(&color_subdued()));

                let playable = model.song().is_some();
                cell.ivars().is_playable.set(playable);
                cell.ivars().is_current.set(model.is_current_video);
                cell.ivars().is_playing.set(model.is_playing);
                cell.ivars().play_btn.setEnabled(playable);
                if let Some(song) = model.song().cloned() {
                    cell.ivars().play_btn.set_symbol(
                        "play.fill",
                        11.0,
                        &format!("Play {}", song.title),
                    );
                    let send = self.ivars().send.clone();
                    cell.ivars()
                        .play_btn
                        .set_on_click(move || send(Message::PlayFromRow(row_idx)));
                } else {
                    cell.ivars().play_btn.set_symbol("play.fill", 11.0, "Unavailable");
                    cell.ivars().play_btn.set_on_click(|| {});
                }

                if model.is_current_video && playable {
                    cell.ivars().num_label.setHidden(true);
                    cell.ivars().eq.setHidden(false);
                    cell.ivars().eq.set_playing(model.is_playing);
                } else {
                    cell.ivars().eq.set_playing(false);
                    cell.ivars().eq.setHidden(true);
                    cell.ivars().num_label.setHidden(false);
                }
                let hovered = !model.removing
                    && table_view
                        .downcast_ref::<TrackTableView>()
                        .is_some_and(|tv| tv.ivars().highlight.hovered_row() == Some(row));
                cell.set_revealed(hovered);
                Some(cell.into_super())
            }
            "title" => {
                let source = self.ivars().source.borrow();
                let playlist_item = match (source.as_ref(), model.playlist_item_id()) {
                    (Some(TableSource::Playlist(_, pid)), Some(item)) => Some((pid, item)),
                    _ => None,
                };
                let id = if playlist_item.is_some() {
                    ns_string!("PlaylistTitleHost")
                } else {
                    ns_string!("SearchTitleHost")
                };
                let host = if let Some(view) =
                    unsafe { table_view.makeViewWithIdentifier_owner(id, None) }
                {
                    view.downcast::<TitleCellHost>().ok()?
                } else {
                    let host: Retained<TitleCellHost> = unsafe {
                        msg_send![TitleCellHost::alloc(self.ivars().mtm), initWithFrame: NSRect::ZERO]
                    };
                    host.setIdentifier(Some(id));
                    host
                };
                let title = if let Some((pid, item)) = playlist_item {
                    self.ivars().playlist_titles.borrow_mut().title(
                        pid,
                        item,
                        self.ivars().mtm,
                        &host,
                        table_view,
                    )
                } else {
                    host.title()
                        .unwrap_or_else(|| TitleCellView::new(self.ivars().mtm))
                };
                host.show(&title);
                title.bind(model, table_view.isRowSelected(row), &self.ivars().art_cache);
                Some(host.into_super())
            }
            "artist" => {
                let id = ns_string!("TrackArtistCell");
                let cell = if let Some(reused) =
                    unsafe { table_view.makeViewWithIdentifier_owner(id, None) }
                {
                    reused.downcast::<ArtistCellView>().ok()?
                } else {
                    let c = ArtistCellView::new(self.ivars().mtm);
                    c.setIdentifier(Some(id));
                    c
                };
                cell.bind(model.song(), &self.ivars().send);
                Some(cell.into_super())
            }
            "album" => {
                let id = ns_string!("TrackAlbumCell");
                let cell = if let Some(reused) =
                    unsafe { table_view.makeViewWithIdentifier_owner(id, None) }
                {
                    reused.downcast::<AlbumCellView>().ok()?
                } else {
                    let c = AlbumCellView::new(self.ivars().mtm);
                    c.setIdentifier(Some(id));
                    c
                };
                cell.bind(model.song(), &self.ivars().send);
                Some(cell.into_super())
            }
            "duration" => {
                let id = ns_string!("TrackDurationCell");
                let cell = if let Some(reused) =
                    unsafe { table_view.makeViewWithIdentifier_owner(id, None) }
                {
                    reused.downcast::<DurationCellView>().ok()?
                } else {
                    let c = DurationCellView::new(self.ivars().mtm);
                    c.setIdentifier(Some(id));
                    c
                };
                let removing = model.removing;
                let write_enabled = self.ivars().write_enabled.get();
                let can_write = self.ivars().can_write.get();
                let can_add = model.song().is_some() && write_enabled && !removing;
                cell.ivars().removing.set(removing);
                cell.ivars().can_add.set(can_add);
                cell.ivars().add_btn.setHidden(!can_add);
                cell.ivars().add_btn.setEnabled(can_add && can_write);
                if removing {
                    cell.ivars().duration_label.setHidden(true);
                    cell.ivars().spinner.setHidden(false);
                    unsafe { cell.ivars().spinner.startAnimation(None) };
                } else {
                    unsafe { cell.ivars().spinner.stopAnimation(None) };
                    cell.ivars().spinner.setHidden(true);
                    cell.ivars().duration_label.setHidden(false);
                    let dur_str = model
                        .song()
                        .map(|s| format_duration(s.duration_secs))
                        .unwrap_or_else(|| "—".to_string());
                    cell.ivars()
                        .duration_label
                        .setStringValue(&NSString::from_str(&dur_str));
                    cell.ivars()
                        .duration_label
                        .setTextColor(Some(&color_subdued()));
                }
                if let Some(song) = model.song().cloned() {
                    let ax_add = format!("Add {} to playlist", song.title);
                    cell.ivars().add_btn.set_symbol("plus", 14.0, &ax_add);
                    let on_add_slot = self.ivars().on_row_add.borrow().clone();
                    let btn_weak = Weak::from_retained(&cell.ivars().add_btn);
                    cell.ivars().add_btn.set_on_click(move || {
                        if let (Some(cb), Some(btn)) = (&on_add_slot, btn_weak.load()) {
                            cb(vec![song.clone()], &btn);
                        }
                    });
                } else {
                    cell.ivars().add_btn.set_on_click(|| {});
                }
                let hovered = table_view
                    .downcast_ref::<TrackTableView>()
                    .is_some_and(|tv| tv.ivars().highlight.hovered_row() == Some(row));
                cell.set_revealed(!removing && (hovered || table_view.isRowSelected(row)));
                Some(cell.into_super())
            }
            _ => None,
        }
    }
}

pub struct TrackTableIvars {
    on_activate: RefCell<Option<Box<dyn Fn()>>>,
    on_delete: RefCell<Option<Box<dyn Fn()>>>,
    on_space: RefCell<Option<Box<dyn Fn()>>>,
    on_context_menu: RefCell<Option<Box<dyn Fn(isize) -> Option<Retained<NSMenu>>>>>,
    highlight: RowHighlight,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
}

impl Default for TrackTableIvars {
    fn default() -> Self {
        Self {
            on_activate: RefCell::new(None),
            on_delete: RefCell::new(None),
            on_space: RefCell::new(None),
            on_context_menu: RefCell::new(None),
            highlight: RowHighlight::new(0.0, 0.0, 6.0),
            tracking_area: RefCell::new(None),
        }
    }
}

define_class!(
    #[unsafe(super(NSTableView, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TrackTableIvars]
    pub struct TrackTableView;

    impl TrackTableView {
        #[unsafe(method(viewDidMoveToSuperview))]
        fn view_did_move_to_superview(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidMoveToSuperview] };
            let nc = NSNotificationCenter::defaultCenter();
            unsafe {
                nc.removeObserver_name_object(
                    self,
                    Some(NSViewBoundsDidChangeNotification),
                    None,
                );
            }
            if let Some(clip) = unsafe { self.superview() } {
                clip.setPostsBoundsChangedNotifications(true);
                unsafe {
                    nc.addObserver_selector_name_object(
                        self,
                        sel!(clipBoundsChanged:),
                        Some(NSViewBoundsDidChangeNotification),
                        Some(&clip),
                    );
                }
            }
            self.refresh_hover();
        }

        #[unsafe(method(clipBoundsChanged:))]
        fn clip_bounds_changed(&self, _note: &NSNotification) {
            self.refresh_hover();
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
            self.refresh_hover();
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            let _: () = unsafe { msg_send![super(self), mouseEntered: event] };
            self.refresh_hover();
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let _: () = unsafe { msg_send![super(self), mouseMoved: event] };
            self.refresh_hover();
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, event: &NSEvent) {
            let _: () = unsafe { msg_send![super(self), mouseExited: event] };
            self.clear_hover();
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.ivars().highlight.update_appearance(self);
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                self.redraw_selected_rows();
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok {
                self.redraw_selected_rows();
            }
            ok
        }

        #[unsafe(method(reloadData))]
        fn reload_data(&self) {
            self.clear_hover();
            let _: () = unsafe { msg_send![super(self), reloadData] };
            self.refresh_hover();
        }

        #[unsafe(method(doubleClickedRow:))]
        fn double_clicked_row(&self, _sender: Option<&NSObject>) {
            if let Some(cb) = self.ivars().on_activate.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let mods = event.modifierFlags();
            let has_cmd_opt_ctrl = mods.intersects(
                NSEventModifierFlags::Command
                    | NSEventModifierFlags::Control
                    | NSEventModifierFlags::Option,
            );
            if !has_cmd_opt_ctrl {
                if let Some(chars) = event.charactersIgnoringModifiers() {
                    let s = chars.to_string();
                    let key_code = event.keyCode();
                    if s == "\r" || s == "\n" || key_code == 36 || key_code == 76 {
                        if let Some(cb) = self.ivars().on_activate.borrow().as_ref() {
                            cb();
                            return;
                        }
                    }
                    if s == "\u{8}" || s == "\u{7f}" || key_code == 51 || key_code == 117 {
                        if let Some(cb) = self.ivars().on_delete.borrow().as_ref() {
                            cb();
                            return;
                        }
                    }
                    if s == " " {
                        if let Some(cb) = self.ivars().on_space.borrow().as_ref() {
                            cb();
                            return;
                        }
                    }
                }
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, event: &NSEvent) -> Option<Retained<NSMenu>> {
            let pt = self.convertPoint_fromView(event.locationInWindow(), None);
            let row = self.rowAtPoint(pt);
            if row >= 0 && !self.isRowSelected(row) {
                let set = NSIndexSet::indexSetWithIndex(row as usize);
                self.selectRowIndexes_byExtendingSelection(&set, false);
            }
            self.ivars()
                .on_context_menu
                .borrow()
                .as_ref()
                .and_then(|cb| cb(row))
        }
    }
);

impl TrackTableView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TrackTableIvars::default());
        let tv: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        tv.setStyle(NSTableViewStyle::Plain);
        tv.setWantsLayer(true);
        tv.setRowHeight(TRACK_ROW_H);
        tv.setHeaderView(None);
        tv.setBackgroundColor(&NSColor::clearColor());
        tv.setIntercellSpacing(NSSize::new(0.0, 0.0));
        tv.setAllowsMultipleSelection(true);
        tv.setAllowsEmptySelection(true);
        tv.setAllowsTypeSelect(false);
        tv.setColumnAutoresizingStyle(
            NSTableViewColumnAutoresizingStyle::UniformColumnAutoresizingStyle,
        );
        tv.setAccessibilityIdentifier(Some(ns_string!("content.table")));
        tv.setAccessibilityLabel(Some(ns_string!("Songs")));
        unsafe {
            tv.setTarget(Some(&tv));
            tv.setDoubleAction(Some(sel!(doubleClickedRow:)));
        }
        tv
    }

    fn refresh_hover(&self) {
        let (prev, next) = self.ivars().highlight.refresh(self);
        if prev != next {
            self.sync_row(prev, false);
            self.sync_row(next, true);
        }
    }

    fn clear_hover(&self) {
        if let Some(prev) = self.ivars().highlight.clear(self) {
            self.sync_row(Some(prev), false);
        }
    }

    fn sync_row(&self, row: Option<isize>, hovered: bool) {
        let Some(r) = row else {
            return;
        };
        if r >= 0
            && r < self.numberOfRows()
            && let Some(rv) = self.rowViewAtRow_makeIfNecessary(r, false)
            && let Ok(trv) = rv.downcast::<TrackRowView>()
        {
            trv.sync_row_visuals(hovered);
        }
    }

    fn redraw_selected_rows(&self) {
        let count = self.numberOfRows();
        for idx in collect_selected_rows(self) {
            let row = idx as isize;
            if row < count
                && let Some(rv) = self.rowViewAtRow_makeIfNecessary(row, false)
            {
                rv.setNeedsDisplay(true);
            }
        }
    }
}

pub struct SongMenuTargetIvars {
    send: Rc<dyn Fn(Message)>,
    write_enabled: Cell<bool>,
    can_write: Cell<bool>,
    writable_playlists: RefCell<Vec<PlaylistSummary>>,
    target_songs: RefCell<Vec<Song>>,
    target_first_video: RefCell<Option<VideoId>>,
    target_playlist: RefCell<Option<(PlaylistId, String, bool)>>,
    target_remove_items: RefCell<Vec<(PlaylistItemId, String)>>,
    target_catalog: RefCell<Vec<CatalogRequest>>,
    on_toast: Rc<dyn Fn(&str)>,
    on_request_remove: Rc<dyn Fn(RemoveConfirmState)>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SongMenuTargetIvars]
    pub struct SongMenuTarget;

    impl SongMenuTarget {
        #[unsafe(method(playNow:))]
        fn play_now(&self, _sender: Option<&NSObject>) {
            let songs = self.ivars().target_songs.borrow().clone();
            if !songs.is_empty() {
                (self.ivars().send)(Message::PlayNow(songs));
            }
        }

        #[unsafe(method(playNext:))]
        fn play_next(&self, _sender: Option<&NSObject>) {
            let songs = self.ivars().target_songs.borrow().clone();
            if !songs.is_empty() {
                (self.ivars().send)(Message::PlayNext(songs));
                (self.ivars().on_toast)("Playing next");
            }
        }

        #[unsafe(method(addToQueue:))]
        fn add_to_queue(&self, _sender: Option<&NSObject>) {
            let songs = self.ivars().target_songs.borrow().clone();
            if !songs.is_empty() {
                (self.ivars().send)(Message::AddToQueue(songs));
                (self.ivars().on_toast)("Added to queue");
            }
        }

        #[unsafe(method(addToSpecificPlaylist:))]
        fn add_to_specific_playlist(&self, sender: Option<&NSMenuItem>) {
            let Some(item) = sender else {
                return;
            };
            let idx = item.tag() as usize;
            let songs = self.ivars().target_songs.borrow().clone();
            if let Some(pl) = self.ivars().writable_playlists.borrow().get(idx).cloned() {
                if !songs.is_empty() {
                    (self.ivars().send)(Message::AddSongsToPlaylist {
                        playlist_id: pl.id,
                        songs,
                    });
                }
            }
        }

        #[unsafe(method(newPlaylistWithSongs:))]
        fn new_playlist_with_songs(&self, _sender: Option<&NSObject>) {
            let songs = self.ivars().target_songs.borrow().clone();
            if !songs.is_empty() {
                (self.ivars().send)(Message::OpenNewPlaylistSheet {
                    source: NewPlaylistSource::AddSongs(songs),
                });
            }
        }

        #[unsafe(method(removeFromPlaylist:))]
        fn remove_from_playlist(&self, _sender: Option<&NSObject>) {
            let Some((pid, ptitle, true)) = self.ivars().target_playlist.borrow().clone() else {
                return;
            };
            let items = self.ivars().target_remove_items.borrow().clone();
            if items.is_empty() {
                return;
            }
            let first_title = items[0].1.clone();
            let item_ids: Vec<PlaylistItemId> = items.into_iter().map(|(id, _)| id).collect();
            (self.ivars().on_request_remove)(RemoveConfirmState {
                playlist_id: pid,
                playlist_title: ptitle,
                item_ids,
                first_song_title: first_title,
            });
        }

        #[unsafe(method(openCatalog:))]
        fn open_catalog(&self, sender: Option<&NSMenuItem>) {
            let Some(item) = sender else {
                return;
            };
            let request = self.ivars().target_catalog.borrow().get(item.tag() as usize).cloned();
            if let Some(request) = request {
                (self.ivars().send)(Message::OpenCatalog(request));
            }
        }

        #[unsafe(method(openOnYouTube:))]
        fn open_on_youtube(&self, _sender: Option<&NSObject>) {
            if let Some(vid) = self.ivars().target_first_video.borrow().clone() {
                (self.ivars().send)(Message::OpenOnYouTube(vid));
            }
        }

        #[unsafe(method(playlistAddAllToQueue:))]
        fn playlist_add_all_to_queue(&self, _sender: Option<&NSObject>) {
            let songs = self.ivars().target_songs.borrow().clone();
            if !songs.is_empty() {
                (self.ivars().send)(Message::AddToQueue(songs));
                (self.ivars().on_toast)("Added to queue");
            }
        }

        #[unsafe(method(playlistReload:))]
        fn playlist_reload(&self, _sender: Option<&NSObject>) {
            (self.ivars().send)(Message::Reload);
        }

        #[unsafe(method(playlistOpenOnYouTube:))]
        fn playlist_open_on_youtube(&self, _sender: Option<&NSObject>) {
            if let Some((pid, _, _)) = self.ivars().target_playlist.borrow().clone() {
                let url_str = format!("https://www.youtube.com/playlist?list={}", pid.0);
                if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url_str)) {
                    NSWorkspace::sharedWorkspace().openURL(&url);
                }
            }
        }
    }
);

pub struct MainPanelObserverIvars {
    on_bounds_changed: RefCell<Option<Box<dyn Fn()>>>,
    on_spinner_timer: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MainPanelObserverIvars]
    pub struct MainPanelObserver;

    impl MainPanelObserver {
        #[unsafe(method(boundsChanged:))]
        fn bounds_changed(&self, _notification: &NSNotification) {
            if let Some(cb) = self.ivars().on_bounds_changed.borrow().as_ref() {
                cb();
            }
        }

        #[unsafe(method(spinnerTimerFired:))]
        fn spinner_timer_fired(&self, _timer: Option<&NSTimer>) {
            if let Some(cb) = self.ivars().on_spinner_timer.borrow().as_ref() {
                cb();
            }
        }
    }
);

#[derive(Clone, Copy, PartialEq, Eq)]
enum SkeletonKind {
    Home,
    Tracks,
}

const SKELETON_WIDTHS: [f64; 10] = [0.46, 0.62, 0.38, 0.55, 0.70, 0.42, 0.58, 0.50, 0.64, 0.40];
const HOME_TWO_COL_MIN_W: f64 = 720.0;
const HOME_COL_GAP: f64 = 40.0;
const HOME_HEADER_H: f64 = 32.0;
const HOME_HEADER_GAP: f64 = 4.0;
const HOME_ROW_H: f64 = 52.0;
const HOME_ART_SZ: f64 = 40.0;
const HOME_ROW_GAP: f64 = 12.0;

pub struct SkeletonViewIvars {
    kind: Cell<SkeletonKind>,
    left_heading: Retained<NSTextField>,
    right_heading: Retained<NSTextField>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SkeletonViewIvars]
    pub struct SkeletonView;

    impl SkeletonView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let bounds = self.bounds();
            let w = bounds.size.width;
            let h = bounds.size.height;
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            match self.ivars().kind.get() {
                SkeletonKind::Home => {
                    let two_col = w >= HOME_TWO_COL_MIN_W;
                    let inner_w = (w - MAIN_PAD_X * 2.0).max(160.0);
                    let col_w = if two_col {
                        (inner_w - HOME_COL_GAP) * 0.5
                    } else {
                        inner_w
                    };
                    let start_y = HEADER_TOP_PAD + HOME_HEADER_H + HOME_HEADER_GAP;
                    let count = (((h - start_y) / HOME_ROW_H).floor() as usize).clamp(1, 10);
                    color_row_selected().setFill();
                    let cols = if two_col { 2 } else { 1 };
                    for c in 0..cols {
                        let cx = MAIN_PAD_X + (c as f64) * (col_w + HOME_COL_GAP);
                        for i in 0..count {
                            let ry = start_y + (i as f64) * HOME_ROW_H;
                            fill_rounded(cx, ry + 6.0, HOME_ART_SZ, HOME_ART_SZ, 3.0);
                            let tx = cx + HOME_ART_SZ + HOME_ROW_GAP;
                            let dur_w = 26.0;
                            let mid_w = (col_w - HOME_ART_SZ - HOME_ROW_GAP * 2.0 - dur_w).max(40.0);
                            let idx = i + c * 3;
                            fill_rounded(
                                tx,
                                ry + 16.0,
                                mid_w * SKELETON_WIDTHS[idx % SKELETON_WIDTHS.len()],
                                9.0,
                                3.0,
                            );
                            fill_rounded(
                                tx,
                                ry + 33.0,
                                mid_w * SKELETON_WIDTHS[(idx + 3) % SKELETON_WIDTHS.len()] * 0.55,
                                7.0,
                                3.0,
                            );
                            fill_rounded(cx + col_w - dur_w, ry + 22.5, dur_w, 7.0, 3.0);
                        }
                    }
                }
                SkeletonKind::Tracks => {
                    let hide_album = w <= 600.0;
                    let scroll_x = (MAIN_PAD_X - TRACK_ROW_PAD_X).max(0.0);
                    let scroll_w = (w - scroll_x * 2.0).max(200.0);
                    let (title_w, artist_w, album_w) =
                        track_flex_column_widths(scroll_w, hide_album);
                    color_divider().setFill();
                    NSBezierPath::fillRect(NSRect::new(
                        NSPoint::new(scroll_x, COL_HEADER_H - 1.0),
                        NSSize::new(scroll_w, 1.0),
                    ));
                    let start_y = COL_HEADER_H + COL_HEADER_BOTTOM_GAP;
                    let count = (((h - start_y) / TRACK_ROW_H).floor() as usize).clamp(1, 14);
                    let title_x = scroll_x + TRACK_COL_INDEX_W + TRACK_ART_SZ + TRACK_GAP;
                    let artist_x = scroll_x + TRACK_COL_INDEX_W + title_w;
                    let album_x = artist_x + artist_w;
                    let title_max = (title_w - TRACK_ART_SZ - TRACK_GAP * 2.0).max(20.0);
                    let artist_max = (artist_w - TRACK_GAP).max(20.0);
                    let album_max = (album_w - TRACK_GAP).max(20.0);
                    let dur_w = 26.0;
                    color_row_selected().setFill();
                    for i in 0..count {
                        let ry = start_y + (i as f64) * TRACK_ROW_H;
                        fill_rounded(
                            scroll_x + TRACK_COL_INDEX_W,
                            ry + 6.0,
                            TRACK_ART_SZ,
                            TRACK_ART_SZ,
                            3.0,
                        );
                        fill_rounded(
                            title_x,
                            ry + 15.5,
                            title_max * SKELETON_WIDTHS[i % SKELETON_WIDTHS.len()],
                            9.0,
                            3.0,
                        );
                        fill_rounded(
                            artist_x,
                            ry + 15.5,
                            artist_max * SKELETON_WIDTHS[(i + 2) % SKELETON_WIDTHS.len()],
                            9.0,
                            3.0,
                        );
                        if !hide_album {
                            fill_rounded(
                                album_x,
                                ry + 15.5,
                                album_max * SKELETON_WIDTHS[(i + 4) % SKELETON_WIDTHS.len()],
                                9.0,
                                3.0,
                            );
                        }
                        fill_rounded(
                            scroll_x + scroll_w - TRACK_ROW_PAD_X - dur_w,
                            ry + 16.5,
                            dur_w,
                            7.0,
                            3.0,
                        );
                    }
                }
            }
        }
    }
);

impl SkeletonView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let left_heading = make_label(mtm, "Quick picks", &font_semibold(15.0), &color_text());
        let right_heading = make_label(mtm, "Trending", &font_semibold(15.0), &color_text());
        let this = Self::alloc(mtm).set_ivars(SkeletonViewIvars {
            kind: Cell::new(SkeletonKind::Home),
            left_heading: left_heading.clone(),
            right_heading: right_heading.clone(),
        });
        let view: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::ZERO]
        };
        view.setAccessibilityIdentifier(Some(ns_string!("content.loading")));
        view.setAccessibilityElement(true);
        view.setHidden(true);
        view.addSubview(&left_heading);
        view.addSubview(&right_heading);
        view
    }

    fn configure(&self, kind: SkeletonKind, label: &str) {
        self.ivars().kind.set(kind);
        self.setAccessibilityLabel(Some(&NSString::from_str(label)));
        self.layout_headings();
        self.setNeedsDisplay(true);
    }

    fn layout_headings(&self) {
        let w = self.bounds().size.width;
        let show_home = self.ivars().kind.get() == SkeletonKind::Home;
        let two_col = w >= HOME_TWO_COL_MIN_W;
        let inner_w = (w - MAIN_PAD_X * 2.0).max(160.0);
        let col_w = if two_col {
            (inner_w - HOME_COL_GAP) * 0.5
        } else {
            inner_w
        };
        let hy = HEADER_TOP_PAD + ((HOME_HEADER_H - 19.0) * 0.5).round();
        self.ivars().left_heading.setHidden(!show_home);
        self.ivars().left_heading.setTextColor(Some(&color_text()));
        self.ivars().left_heading.setFrame(NSRect::new(
            NSPoint::new(MAIN_PAD_X, hy),
            NSSize::new(col_w, 19.0),
        ));
        self.ivars().right_heading.setHidden(!show_home || !two_col);
        self.ivars().right_heading.setTextColor(Some(&color_text()));
        self.ivars().right_heading.setFrame(NSRect::new(
            NSPoint::new(MAIN_PAD_X + col_w + HOME_COL_GAP, hy),
            NSSize::new(col_w, 19.0),
        ));
    }
}

fn fill_rounded(x: f64, y: f64, w: f64, h: f64, r: f64) {
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)),
        r,
        r,
    )
    .fill();
}

type CbSlot<T> = Rc<RefCell<Option<Box<T>>>>;
type StateAction<'a> = (&'a str, ButtonStyle, Box<dyn Fn()>);

pub struct MainPanel {
    send: Rc<dyn Fn(Message)>,
    art_cache: ArtCache,
    pub view: Retained<SurfaceView>,
    home: HomeView,
    // Banner
    banner_view: Retained<SurfaceView>,
    banner_top_line: Retained<SurfaceView>,
    banner_bottom_line: Retained<SurfaceView>,
    banner_icon: Retained<NSImageView>,
    banner_label: Retained<NSTextField>,
    pub(super) banner_action_btn: Retained<ActionButton>,
    pub(super) banner_close_btn: Retained<ActionButton>,
    // Header
    list_clip: Retained<SurfaceView>,
    header_view: Retained<ScrollHeaderView>,
    search_title_label: Retained<NSTextField>,
    search_subtitle_label: Retained<NSTextField>,
    match_btns: Vec<Retained<SearchMatchView>>,
    playlist_cover: Retained<ArtView>,
    playlist_kind_label: Retained<NSTextField>,
    playlist_title_label: Retained<NSTextField>,
    playlist_summary_label: Retained<NSTextField>,
    pub play_playlist_btn: Retained<ActionButton>,
    shuffle_playlist_btn: Retained<ActionButton>,
    pub(super) playlist_more_btn: Retained<ActionButton>,
    // Table column header
    col_header_view: Retained<ScrollHeaderView>,
    col_hdr_num: Retained<NSTextField>,
    col_hdr_title: Retained<NSTextField>,
    col_hdr_artist: Retained<NSTextField>,
    col_hdr_album: Retained<NSTextField>,
    col_hdr_time: Retained<NSTextField>,
    col_hdr_divider: Retained<SurfaceView>,
    // Table & scroll
    scroll_view: Retained<NSScrollView>,
    pub table_view: Retained<TrackTableView>,
    table_delegate: Retained<TrackTableDelegate>,
    // Continuation footer
    footer_view: Retained<SurfaceView>,
    footer_label: Retained<NSTextField>,
    pub(super) footer_retry_btn: Retained<ActionButton>,
    // Loading skeleton and empty/error state
    skeleton_view: Retained<SkeletonView>,
    state_view: Retained<SurfaceView>,
    state_title: Retained<NSTextField>,
    state_subtitle: Retained<NSTextField>,
    pub(super) state_action_btn: Retained<ActionButton>,
    // Loading 250 ms delay
    loading_since: Rc<Cell<Option<Instant>>>,
    loading_label: Rc<RefCell<String>>,
    spinner_timer: RefCell<Option<Retained<NSTimer>>>,
    // Menu target & observer
    menu_target: Retained<SongMenuTarget>,
    observer: Retained<MainPanelObserver>,
    // Callbacks
    on_focus_search: CbSlot<dyn Fn()>,
    on_announce: CbSlot<dyn Fn(&str)>,
    on_header_scrolled: CbSlot<dyn Fn(bool)>,
    // State tracking
    has_banner: Cell<bool>,
    has_banner_action: Cell<bool>,
    banner_text: RefCell<String>,
    banner_is_info: Cell<bool>,
    is_playlist_mode: Rc<Cell<bool>>,
    show_table: Rc<Cell<bool>>,
    is_loading: Cell<bool>,
    show_footer: Cell<bool>,
    footer_failed: Cell<bool>,
    state_action_is_text: Cell<bool>,
    header_scrolled: Rc<Cell<bool>>,
    header_block_h: Rc<Cell<f64>>,
    top_inset: Rc<Cell<f64>>,
    last_announced_state: RefCell<Option<String>>,
    last_write_caps: Cell<(bool, bool)>,
    last_increase_contrast: Cell<bool>,
    last_reduce_motion: Cell<bool>,
}

impl MainPanel {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        art_cache: ArtCache,
        on_toast: Rc<dyn Fn(&str)>,
        on_request_remove: Rc<dyn Fn(RemoveConfirmState)>,
    ) -> Self {
        let view = SurfaceView::new(mtm);
        view.set_background(Some(color_surface()));
        view.set_corner_radius(8.0);

        // Banner
        let banner_view = SurfaceView::new(mtm);
        banner_view.set_background(None);
        banner_view.set_corner_radius(0.0);
        banner_view.setAccessibilityIdentifier(Some(ns_string!("banner")));
        banner_view.setHidden(true);

        let banner_top_line = SurfaceView::new(mtm);
        banner_top_line.set_background(Some(color_divider()));
        let banner_bottom_line = SurfaceView::new(mtm);
        banner_bottom_line.set_background(Some(color_divider()));

        let banner_icon = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "exclamationmark.triangle",
            14.0,
            unsafe { NSFontWeightRegular },
            &color_text(),
        ) {
            banner_icon.setImage(Some(&img));
        }
        banner_icon.setAccessibilityElement(false);

        let banner_label = make_label(mtm, "", &font_regular(13.0), &color_text());
        banner_label.setMaximumNumberOfLines(1);
        banner_label.setUsesSingleLineMode(true);
        let banner_action_btn = ActionButton::new(mtm, ButtonStyle::Text);
        banner_action_btn.set_primary_text(true);
        banner_action_btn.setAccessibilityIdentifier(Some(ns_string!("banner.action")));
        banner_action_btn.setHidden(true);

        let banner_close_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        banner_close_btn.set_symbol("xmark", 12.0, "Dismiss");
        {
            let send = send.clone();
            banner_close_btn.set_on_click(move || send(Message::DismissBanner));
        }

        banner_view.addSubview(&banner_top_line);
        banner_view.addSubview(&banner_bottom_line);
        banner_view.addSubview(&banner_icon);
        banner_view.addSubview(&banner_label);
        banner_view.addSubview(&banner_action_btn);
        banner_view.addSubview(&banner_close_btn);

        // Header
        let list_clip = SurfaceView::new(mtm);
        list_clip.set_background(None);
        if let Some(layer) = list_clip.layer() {
            layer.setMasksToBounds(true);
        }
        list_clip.setHidden(true);

        let header_view = ScrollHeaderView::new(mtm);
        header_view.setAccessibilityIdentifier(Some(ns_string!("content.header")));
        header_view.setHidden(true);

        let search_title_label = make_label(mtm, "Songs", &font_semibold(22.0), &color_text());
        let search_subtitle_label = make_label(mtm, "", &font_regular(14.0), &color_subdued());

        let playlist_cover = ArtView::new(mtm, 4.0);
        let playlist_kind_label = make_label(mtm, "Playlist", &font_medium(12.0), &color_subdued());
        playlist_kind_label.setHidden(true);
        let playlist_title_label = make_label(mtm, "", &font_semibold(32.0), &color_text());
        let playlist_summary_label = make_label(mtm, "", &font_regular(13.0), &color_subdued());

        let play_playlist_btn = ActionButton::new(mtm, ButtonStyle::SolidPill);
        play_playlist_btn.set_label_text("Play");
        play_playlist_btn.setAccessibilityLabel(Some(ns_string!("Play playlist")));
        play_playlist_btn.setAccessibilityIdentifier(Some(ns_string!("content.play")));
        {
            let send = send.clone();
            play_playlist_btn.set_on_click(move || send(Message::PlayPlaylist));
        }

        let shuffle_playlist_btn = ActionButton::new(mtm, ButtonStyle::Text);
        shuffle_playlist_btn.set_label_text("Shuffle");
        shuffle_playlist_btn.setAccessibilityLabel(Some(ns_string!("Shuffle playlist")));
        shuffle_playlist_btn.setAccessibilityIdentifier(Some(ns_string!("content.shuffle")));
        {
            let send = send.clone();
            shuffle_playlist_btn.set_on_click(move || {
                send(Message::SetShuffle(true));
                send(Message::PlayPlaylist);
            });
        }

        let playlist_more_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        playlist_more_btn.set_symbol("ellipsis", 15.0, "Playlist options");

        let match_btns: Vec<Retained<SearchMatchView>> = (0..MAX_SEARCH_MATCHES.min(2))
            .map(|i| {
                let btn = SearchMatchView::new(mtm);
                btn.setAccessibilityIdentifier(Some(&NSString::from_str(&format!("search.match.{i}"))));
                btn.setHidden(true);
                header_view.addSubview(&btn);
                btn
            })
            .collect();

        header_view.addSubview(&search_title_label);
        header_view.addSubview(&search_subtitle_label);
        header_view.addSubview(&playlist_cover);
        header_view.addSubview(&playlist_kind_label);
        header_view.addSubview(&playlist_title_label);
        header_view.addSubview(&playlist_summary_label);
        header_view.addSubview(&play_playlist_btn);
        header_view.addSubview(&shuffle_playlist_btn);
        header_view.addSubview(&playlist_more_btn);

        // Column header
        let col_header_view = ScrollHeaderView::new(mtm);
        col_header_view.setHidden(true);

        let col_hdr_num = make_label(mtm, "#", &font_regular(11.0), &color_subdued());
        col_hdr_num.setAlignment(NSTextAlignment::Right);
        let col_hdr_title = make_label(mtm, "Title", &font_regular(11.0), &color_subdued());
        let col_hdr_artist = make_label(mtm, "Artist", &font_regular(11.0), &color_subdued());
        let col_hdr_album = make_label(mtm, "Album", &font_regular(11.0), &color_subdued());
        let col_hdr_time = make_label(mtm, "Time", &font_regular(11.0), &color_subdued());
        col_hdr_time.setAlignment(NSTextAlignment::Right);
        let col_hdr_divider = SurfaceView::new(mtm);
        col_hdr_divider.set_background(Some(color_divider()));

        col_header_view.addSubview(&col_hdr_num);
        col_header_view.addSubview(&col_hdr_title);
        col_header_view.addSubview(&col_hdr_artist);
        col_header_view.addSubview(&col_hdr_album);
        col_header_view.addSubview(&col_hdr_time);
        col_header_view.addSubview(&col_hdr_divider);

        // Table
        let table_view = TrackTableView::new(mtm);
        let col_index =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("index"));
        col_index.setWidth(TRACK_COL_INDEX_W);
        col_index.setMinWidth(TRACK_COL_INDEX_W);
        col_index.setMaxWidth(TRACK_COL_INDEX_W);
        col_index.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::NoResizing);

        let col_title =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("title"));
        col_title.setWidth(240.0);
        col_title.setMinWidth(100.0);
        col_title.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::AutoresizingMask);

        let col_artist =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("artist"));
        col_artist.setWidth(160.0);
        col_artist.setMinWidth(60.0);
        col_artist.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::AutoresizingMask);

        let col_album =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("album"));
        col_album.setWidth(150.0);
        col_album.setMinWidth(60.0);
        col_album.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::AutoresizingMask);

        let col_dur =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("duration"));
        col_dur.setWidth(TRACK_COL_DUR_W);
        col_dur.setMinWidth(TRACK_COL_DUR_W);
        col_dur.setMaxWidth(TRACK_COL_DUR_W);
        col_dur.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::NoResizing);

        table_view.addTableColumn(&col_index);
        table_view.addTableColumn(&col_title);
        table_view.addTableColumn(&col_artist);
        table_view.addTableColumn(&col_album);
        table_view.addTableColumn(&col_dur);

        let menu_target: Retained<SongMenuTarget> = unsafe {
            msg_send![
                super(SongMenuTarget::alloc(mtm).set_ivars(SongMenuTargetIvars {
                    send: send.clone(),
                    write_enabled: Cell::new(true),
                    can_write: Cell::new(false),
                    writable_playlists: RefCell::new(Vec::new()),
                    target_songs: RefCell::new(Vec::new()),
                    target_first_video: RefCell::new(None),
                    target_playlist: RefCell::new(None),
                    target_remove_items: RefCell::new(Vec::new()),
                    target_catalog: RefCell::new(Vec::new()),
                    on_toast: on_toast.clone(),
                    on_request_remove: on_request_remove.clone(),
                })),
                init
            ]
        };

        let table_delegate: Retained<TrackTableDelegate> = unsafe {
            msg_send![
                super(TrackTableDelegate::alloc(mtm).set_ivars(TrackTableDelegateIvars {
                    mtm,
                    send: send.clone(),
                    art_cache: art_cache.clone(),
                    rows: RefCell::new(Vec::new()),
                    source: RefCell::new(None),
                    playlist_titles: RefCell::default(),
                    on_row_add: RefCell::new(None),
                    write_enabled: Cell::new(true),
                    can_write: Cell::new(false),
                })),
                init
            ]
        };

        let ds: &ProtocolObject<dyn NSTableViewDataSource> =
            ProtocolObject::from_ref(&*table_delegate);
        let dl: &ProtocolObject<dyn NSTableViewDelegate> =
            ProtocolObject::from_ref(&*table_delegate);
        unsafe {
            table_view.setDataSource(Some(ds));
            table_view.setDelegate(Some(dl));
        }

        // Wire double-click / Return / Delete / Space / context menu on TrackTableView
        {
            let tv_w = Weak::from_retained(&table_view);
            let td_w = Weak::from_retained(&table_delegate);
            let send_act = send.clone();
            *table_view.ivars().on_activate.borrow_mut() = Some(Box::new(move || {
                let (Some(tv), Some(td)) = (tv_w.load(), td_w.load()) else {
                    return;
                };
                let rows = td.ivars().rows.borrow();
                let clicked = tv.clickedRow();
                let mut selected_rows = collect_selected_rows(&tv);
                if selected_rows.is_empty() && clicked >= 0 {
                    selected_rows.push(clicked as usize);
                }
                if selected_rows.is_empty() {
                    return;
                }
                // A single playable row plays the whole visible list from there.
                if let &[idx] = selected_rows.as_slice()
                    && rows.get(idx).is_some_and(|m| m.song().is_some())
                {
                    send_act(Message::PlayFromRow(idx));
                    return;
                }
                let songs: Vec<Song> = selected_rows
                    .iter()
                    .filter_map(|&idx| rows.get(idx).and_then(|m| m.song().cloned()))
                    .collect();
                if songs.is_empty() {
                    objc2_app_kit::NSBeep();
                } else {
                    send_act(Message::PlayNow(songs));
                }
            }));
        }
        {
            let tv_w = Weak::from_retained(&table_view);
            let td_w = Weak::from_retained(&table_delegate);
            let mt_w = Weak::from_retained(&menu_target);
            let req_rem = on_request_remove.clone();
            *table_view.ivars().on_delete.borrow_mut() = Some(Box::new(move || {
                let (Some(tv), Some(td), Some(mt)) = (tv_w.load(), td_w.load(), mt_w.load())
                else {
                    return;
                };
                if !mt.ivars().write_enabled.get() || !mt.ivars().can_write.get() {
                    return;
                }
                let Some((pid, ptitle, true)) = mt.ivars().target_playlist.borrow().clone() else {
                    return;
                };
                let rows = td.ivars().rows.borrow();
                let selected = collect_selected_rows(&tv);
                let mut item_ids = Vec::new();
                let mut first_title = None;
                for idx in selected {
                    if let Some(m) = rows.get(idx) {
                        if let Some(iid) = m.playlist_item_id() {
                            if first_title.is_none() {
                                first_title = Some(
                                    m.song()
                                        .map(|s| s.title.clone())
                                        .unwrap_or_else(|| "Unavailable video".to_string()),
                                );
                            }
                            item_ids.push(iid.clone());
                        }
                    }
                }
                if !item_ids.is_empty() {
                    req_rem(RemoveConfirmState {
                        playlist_id: pid,
                        playlist_title: ptitle,
                        item_ids,
                        first_song_title: first_title.unwrap_or_default(),
                    });
                }
            }));
        }
        {
            let send_sp = send.clone();
            *table_view.ivars().on_space.borrow_mut() = Some(Box::new(move || {
                send_sp(Message::PlayPause);
            }));
        }
        {
            let tv_w = Weak::from_retained(&table_view);
            let td_w = Weak::from_retained(&table_delegate);
            let mt_w = Weak::from_retained(&menu_target);
            *table_view.ivars().on_context_menu.borrow_mut() = Some(Box::new(move |row| {
                let (Some(tv), Some(td), Some(mt)) = (tv_w.load(), td_w.load(), mt_w.load())
                else {
                    return None;
                };
                if row < 0 {
                    return None;
                }
                build_song_menu_for_selection(mtm, &tv, &td, &mt)
            }));
        }

        // Playlist header "..." menu
        {
            let btn_w = Weak::from_retained(&playlist_more_btn);
            let td_w = Weak::from_retained(&table_delegate);
            let mt_w = Weak::from_retained(&menu_target);
            playlist_more_btn.set_on_click(move || {
                let (Some(btn), Some(td), Some(mt)) =
                    (btn_w.load(), td_w.load(), mt_w.load())
                else {
                    return;
                };
                let songs: Vec<Song> = td
                    .ivars()
                    .rows
                    .borrow()
                    .iter()
                    .filter_map(|m| m.song().cloned())
                    .collect();
                *mt.ivars().target_songs.borrow_mut() = songs.clone();

                let menu = NSMenu::new(mtm);
                menu.setAutoenablesItems(false);
                if let Some(dark) =
                    NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua })
                {
                    let _: () = unsafe { msg_send![&*menu, setAppearance: Some(&*dark)] };
                }

                let add_q = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        ns_string!("Add to queue"),
                        Some(sel!(playlistAddAllToQueue:)),
                        ns_string!(""),
                    )
                };
                add_q.setEnabled(!songs.is_empty());
                unsafe { add_q.setTarget(Some(&*mt)) };
                menu.addItem(&add_q);

                let reload = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        ns_string!("Reload"),
                        Some(sel!(playlistReload:)),
                        ns_string!(""),
                    )
                };
                unsafe { reload.setTarget(Some(&*mt)) };
                menu.addItem(&reload);

                menu.addItem(&NSMenuItem::separatorItem(mtm));

                let open_yt = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        ns_string!("Open on YouTube"),
                        Some(sel!(playlistOpenOnYouTube:)),
                        ns_string!(""),
                    )
                };
                unsafe { open_yt.setTarget(Some(&*mt)) };
                menu.addItem(&open_yt);

                let b = btn.bounds();
                menu.popUpMenuPositioningItem_atLocation_inView(
                    None,
                    NSPoint::new(0.0, b.size.height + 4.0),
                    Some(&btn),
                );
            });
        }

        let scroll_view = NSScrollView::new(mtm);
        scroll_view.setDrawsBackground(false);
        scroll_view.setHasVerticalScroller(true);
        scroll_view.setHasHorizontalScroller(false);
        scroll_view.setAutohidesScrollers(true);
        scroll_view.setAutomaticallyAdjustsContentInsets(false);
        scroll_view.setBorderType(objc2_app_kit::NSBorderType::NoBorder);
        scroll_view.setDocumentView(Some(&table_view));
        scroll_view.contentView().setPostsBoundsChangedNotifications(true);
        scroll_view.setHidden(true);
        header_view.set_scroll_target(&scroll_view);
        col_header_view.set_scroll_target(&scroll_view);

        // Continuation footer
        let footer_view = SurfaceView::new(mtm);
        footer_view.set_background(None);
        footer_view.setAccessibilityIdentifier(Some(ns_string!("content.footer")));
        footer_view.setHidden(true);

        let footer_label =
            make_label(mtm, "Couldn't load more.", &font_regular(13.0), &color_subdued());
        footer_label.setMaximumNumberOfLines(1);
        footer_label.setUsesSingleLineMode(true);
        let footer_retry_btn = ActionButton::new(mtm, ButtonStyle::Text);
        footer_retry_btn.set_primary_text(true);
        footer_retry_btn.set_label_text("Try again");
        footer_retry_btn.setHidden(true);

        footer_view.addSubview(&footer_label);
        footer_view.addSubview(&footer_retry_btn);

        // Loading skeleton and left-aligned empty/error state
        let skeleton_view = SkeletonView::new(mtm);

        let state_view = SurfaceView::new(mtm);
        state_view.set_background(None);
        state_view.setAccessibilityIdentifier(Some(ns_string!("content.state")));
        state_view.setHidden(true);

        let state_title = make_wrapping_label(
            mtm,
            "",
            &font_semibold(15.0),
            &color_text(),
            NSTextAlignment::Left,
        );
        state_title.setAccessibilityIdentifier(Some(ns_string!("content.state.title")));

        let state_subtitle = make_wrapping_label(
            mtm,
            "",
            &font_regular(13.0),
            &color_subdued(),
            NSTextAlignment::Left,
        );

        let state_action_btn = ActionButton::new(mtm, ButtonStyle::SolidPill);
        state_action_btn.setAccessibilityIdentifier(Some(ns_string!("content.state.action")));
        state_action_btn.setHidden(true);

        state_view.addSubview(&state_title);
        state_view.addSubview(&state_subtitle);
        state_view.addSubview(&state_action_btn);

        let home = {
            let target = menu_target.clone();
            HomeView::new(
                mtm,
                send.clone(),
                art_cache.clone(),
                Rc::new(move |song: &Song| {
                    Some(build_song_menu(
                        mtm,
                        &target,
                        vec![song.clone()],
                        Some(song.video_id.clone()),
                        Vec::new(),
                    ))
                }),
            )
        };

        list_clip.addSubview(&scroll_view);
        list_clip.addSubview(&header_view);
        list_clip.addSubview(&col_header_view);

        view.addSubview(&banner_view);
        view.addSubview(&list_clip);
        view.addSubview(&footer_view);
        view.addSubview(&home.scroll);
        view.addSubview(&skeleton_view);
        view.addSubview(&state_view);

        let observer: Retained<MainPanelObserver> = unsafe {
            msg_send![
                super(MainPanelObserver::alloc(mtm).set_ivars(MainPanelObserverIvars {
                    on_bounds_changed: RefCell::new(None),
                    on_spinner_timer: RefCell::new(None),
                })),
                init
            ]
        };

        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &observer,
                sel!(boundsChanged:),
                Some(NSViewBoundsDidChangeNotification),
                Some(&scroll_view.contentView()),
            );
        }

        Self {
            send,
            art_cache,
            view,
            home,
            banner_view,
            banner_top_line,
            banner_bottom_line,
            banner_icon,
            banner_label,
            banner_action_btn,
            banner_close_btn,
            list_clip,
            header_view,
            search_title_label,
            search_subtitle_label,
            match_btns,
            playlist_cover,
            playlist_kind_label,
            playlist_title_label,
            playlist_summary_label,
            play_playlist_btn,
            shuffle_playlist_btn,
            playlist_more_btn,
            col_header_view,
            col_hdr_num,
            col_hdr_title,
            col_hdr_artist,
            col_hdr_album,
            col_hdr_time,
            col_hdr_divider,
            scroll_view,
            table_view,
            table_delegate,
            footer_view,
            footer_label,
            footer_retry_btn,
            skeleton_view,
            state_view,
            state_title,
            state_subtitle,
            state_action_btn,
            loading_since: Rc::new(Cell::new(None)),
            loading_label: Rc::new(RefCell::new(String::new())),
            spinner_timer: RefCell::new(None),
            menu_target,
            observer,
            on_focus_search: Rc::new(RefCell::new(None)),
            on_announce: Rc::new(RefCell::new(None)),
            on_header_scrolled: Rc::new(RefCell::new(None)),
            has_banner: Cell::new(false),
            has_banner_action: Cell::new(false),
            banner_text: RefCell::new(String::new()),
            banner_is_info: Cell::new(false),
            is_playlist_mode: Rc::new(Cell::new(false)),
            show_table: Rc::new(Cell::new(false)),
            is_loading: Cell::new(false),
            show_footer: Cell::new(false),
            footer_failed: Cell::new(false),
            state_action_is_text: Cell::new(false),
            header_scrolled: Rc::new(Cell::new(false)),
            header_block_h: Rc::new(Cell::new(0.0)),
            top_inset: Rc::new(Cell::new(0.0)),
            last_announced_state: RefCell::new(None),
            last_write_caps: Cell::new((true, false)),
            last_increase_contrast: Cell::new(increase_contrast()),
            last_reduce_motion: Cell::new(reduce_motion()),
        }
    }

    pub fn set_on_add_to_playlist(&self, cb: AddToPlaylistFn) {
        *self.table_delegate.ivars().on_row_add.borrow_mut() = Some(cb);
    }

    pub fn set_on_focus_search(&self, cb: impl Fn() + 'static) {
        *self.on_focus_search.borrow_mut() = Some(Box::new(cb));
    }

    pub fn set_on_announce(&self, cb: impl Fn(&str) + 'static) {
        *self.on_announce.borrow_mut() = Some(Box::new(cb));
    }

    pub fn set_on_header_scrolled(&self, cb: impl Fn(bool) + 'static) {
        *self.on_header_scrolled.borrow_mut() = Some(Box::new(cb));
    }

    fn set_header_scrolled(&self, scrolled: bool) {
        if self.header_scrolled.replace(scrolled) != scrolled
            && let Some(cb) = self.on_header_scrolled.borrow().as_ref()
        {
            cb(scrolled);
        }
    }

    fn announce(&self, text: &str) {
        if let Some(cb) = self.on_announce.borrow().as_ref() {
            cb(text);
        }
    }

    pub fn install_scroll_continuation_hook(&self, shared: &Rc<RefCell<ContinuationHookState>>) {
        let sv_w = Weak::from_retained(&self.scroll_view);
        let tv_w = Weak::from_retained(&self.table_view);
        let clip_w = Weak::from_retained(&self.list_clip);
        let hdr_w = Weak::from_retained(&self.header_view);
        let col_hdr_w = Weak::from_retained(&self.col_header_view);
        let show_table_ref = self.show_table.clone();
        let is_playlist_ref = self.is_playlist_mode.clone();
        let header_scrolled_ref = self.header_scrolled.clone();
        let on_header_scrolled_ref = self.on_header_scrolled.clone();
        let hdr_block_h_ref = self.header_block_h.clone();
        let top_inset_ref = self.top_inset.clone();
        let send = self.send.clone();
        let st = shared.clone();
        *self.observer.ivars().on_bounds_changed.borrow_mut() = Some(Box::new(move || {
            let (Some(sv), Some(tv)) = (sv_w.load(), tv_w.load()) else {
                return;
            };
            if show_table_ref.get()
                && let (Some(clip), Some(hdr), Some(col_hdr)) =
                    (clip_w.load(), hdr_w.load(), col_hdr_w.load())
            {
                let scrolled = position_scroll_headers(
                    &sv,
                    &clip,
                    &hdr,
                    &col_hdr,
                    is_playlist_ref.get(),
                    hdr_block_h_ref.get(),
                    top_inset_ref.get(),
                );
                if header_scrolled_ref.replace(scrolled) != scrolled
                    && let Some(cb) = on_header_scrolled_ref.borrow().as_ref()
                {
                    cb(scrolled);
                }
            }
            let mut guard = st.borrow_mut();
            if guard.updating_table {
                guard.bounds_changed_during_update = true;
                return;
            }
            let Some(is_search) = guard.eligible_is_search else {
                return;
            };
            let Some(key) = guard.current_key.clone() else {
                return;
            };
            if guard.last_requested_key.as_deref() == Some(key.as_str()) {
                return;
            }
            let vis = sv.contentView().bounds();
            let doc_h = tv.bounds().size.height;
            if doc_h > 0.0 && vis.origin.y + vis.size.height >= doc_h - 80.0 {
                guard.last_requested_key = Some(key);
                drop(guard);
                if is_search {
                    send(Message::RequestSearchContinuation);
                } else {
                    send(Message::RequestPlaylistContinuation);
                }
            }
        }));

        let sk_w = Weak::from_retained(&self.skeleton_view);
        let loading_since_ref = self.loading_since.clone();
        let loading_label_ref = self.loading_label.clone();
        let on_announce_ref = self.on_announce.clone();
        *self.observer.ivars().on_spinner_timer.borrow_mut() = Some(Box::new(move || {
            // guard against a stale timer firing after the page already finished loading
            if loading_since_ref.get().is_none() {
                return;
            }
            if let Some(sk) = sk_w.load() {
                sk.setHidden(false);
            }
            let label = loading_label_ref.borrow();
            if !label.is_empty()
                && let Some(cb) = on_announce_ref.borrow().as_ref()
            {
                cb(&label);
            }
        }));
    }

    pub fn sync_accent(&self) {
        self.home.sync_accent();
        for r in 0..self.table_view.numberOfRows() {
            if let Some(rv) = self.table_view.rowViewAtRow_makeIfNecessary(r, false)
                && let Some(view) = rv.downcast_ref::<TrackRowView>()
            {
                let selected = view.isSelected();
                for sv in view.subviews().iter() {
                    match sv.downcast::<IndexCellView>() {
                        Ok(ic) => ic.ivars().eq.sync_accent(),
                        Err(sv) => {
                            if let Ok(host) = sv.downcast::<TitleCellHost>()
                                && let Some(title) = host.title()
                            {
                                title.set_selected(selected);
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn focus_table_and_select_first(&self) {
        let count = self.table_delegate.ivars().rows.borrow().len();
        if count > 0 {
            let iset = NSIndexSet::indexSetWithIndex(0);
            self.table_view.selectRowIndexes_byExtendingSelection(&iset, false);
            self.table_view.scrollRowToVisible(0);
            if let Some(win) = self.view.window() {
                let _ = win.makeFirstResponder(Some(&self.table_view));
            }
        }
    }

    pub fn selected_songs(&self) -> Vec<Song> {
        let rows = self.table_delegate.ivars().rows.borrow();
        collect_selected_rows(&self.table_view)
            .into_iter()
            .filter_map(|idx| rows.get(idx).and_then(|m| m.song().cloned()))
            .collect()
    }

    pub fn selected_playlist_items(&self) -> Option<(PlaylistId, String, Vec<(PlaylistItemId, String)>)> {
        let (pid, ptitle, writable) = self.menu_target.ivars().target_playlist.borrow().clone()?;
        if !writable {
            return None;
        }
        let rows = self.table_delegate.ivars().rows.borrow();
        let items: Vec<(PlaylistItemId, String)> = collect_selected_rows(&self.table_view)
            .into_iter()
            .filter_map(|idx| {
                let m = rows.get(idx)?;
                let iid = m.playlist_item_id()?.clone();
                let title = m
                    .song()
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| "Unavailable video".to_string());
                Some((iid, title))
            })
            .collect();
        if items.is_empty() {
            None
        } else {
            Some((pid, ptitle, items))
        }
    }

    pub fn selected_first_video(&self) -> Option<VideoId> {
        let rows = self.table_delegate.ivars().rows.borrow();
        collect_selected_rows(&self.table_view)
            .into_iter()
            .find_map(|idx| rows.get(idx).and_then(|m| m.video_id().cloned()))
    }

    pub fn layout(&self) {
        let bounds = self.view.bounds();
        let w = bounds.size.width;
        let h = bounds.size.height;
        if w <= 0.0 || h <= 0.0 {
            return;
        }

        let narrow = w <= 600.0;
        let hide_album = w <= 600.0;

        for col in self.table_view.tableColumns().iter() {
            if col.identifier().to_string() == "album" {
                col.setHidden(hide_album);
            }
        }
        self.col_hdr_album.setHidden(hide_album);

        let pad_x = MAIN_PAD_X;
        let inner_w = (w - pad_x * 2.0).max(200.0);
        let mut y = 0.0;

        // Banner
        if self.has_banner.get() {
            let bh = 40.0;
            let action_w = if self.has_banner_action.get() {
                (self.banner_action_btn.fitting_width() + 12.0).max(48.0)
            } else {
                0.0
            };
            let close_sz = 28.0;
            let icon_sz = 14.0;
            let gap = 8.0;
            let text_x = icon_sz + gap;
            let trailing_w = close_sz + if self.has_banner_action.get() { action_w + 4.0 } else { 0.0 };
            let text_w = (inner_w - text_x - gap - trailing_w).max(60.0);

            self.banner_view.setFrame(NSRect::new(
                NSPoint::new(pad_x, y),
                NSSize::new(inner_w, bh),
            ));
            self.banner_top_line.setFrame(NSRect::new(
                NSPoint::ZERO,
                NSSize::new(inner_w, 1.0),
            ));
            self.banner_bottom_line.setFrame(NSRect::new(
                NSPoint::new(0.0, bh - 1.0),
                NSSize::new(inner_w, 1.0),
            ));
            self.banner_icon.setFrame(NSRect::new(
                NSPoint::new(0.0, ((bh - icon_sz) * 0.5).round()),
                NSSize::new(icon_sz, icon_sz),
            ));
            self.banner_label.setFrame(NSRect::new(
                NSPoint::new(text_x, ((bh - 17.0) * 0.5).round()),
                NSSize::new(text_w, 17.0),
            ));
            let msg = self.banner_text.borrow();
            let measured = self.banner_label.sizeThatFits(NSSize::new(10000.0, 24.0));
            if measured.width > text_w {
                self.banner_label.setToolTip(Some(&NSString::from_str(&msg)));
            } else {
                self.banner_label.setToolTip(None);
            }
            if self.has_banner_action.get() {
                self.banner_action_btn.setFrame(NSRect::new(
                    NSPoint::new(inner_w - close_sz - 4.0 - action_w, (bh - 28.0) * 0.5),
                    NSSize::new(action_w, 28.0),
                ));
            }
            self.banner_close_btn.setFrame(NSRect::new(
                NSPoint::new(inner_w - close_sz, (bh - close_sz) * 0.5),
                NSSize::new(close_sz, close_sz),
            ));
            y += bh + 8.0;
        }

        // Header geometry (laid out inside list_clip so it scrolls with the table)
        let hdr_block_h = if !self.header_view.isHidden() {
            if self.is_playlist_mode.get() {
                let art_sz = if narrow { 96.0 } else { 128.0 };
                let title_font_sz = if narrow { 26.0 } else { 32.0 };
                let title_h = if narrow { 29.0 } else { 36.0 };
                let summary_gap = if narrow { 6.0 } else { 8.0 };
                let acts_gap = if narrow { 12.0 } else { 16.0 };
                self.playlist_title_label.setFont(Some(&font_semibold(title_font_sz)));

                let cover_y = HEADER_TOP_PAD;
                let total_hdr_h = cover_y + art_sz + HEADER_BOTTOM_GAP;

                self.playlist_cover.setFrame(NSRect::new(
                    NSPoint::new(pad_x, cover_y),
                    NSSize::new(art_sz, art_sz),
                ));
                let meta_x = pad_x + art_sz + 20.0;
                let meta_w = (w - pad_x - meta_x).max(100.0);
                let bottom_y = cover_y + art_sz;
                let acts_y = bottom_y - 30.0;
                let summary_y = acts_y - acts_gap - 17.0;
                let title_y = summary_y - summary_gap - title_h;

                self.playlist_title_label.setFrame(NSRect::new(
                    NSPoint::new(meta_x, title_y),
                    NSSize::new(meta_w, title_h),
                ));
                self.playlist_summary_label.setFrame(NSRect::new(
                    NSPoint::new(meta_x, summary_y),
                    NSSize::new(meta_w, 17.0),
                ));

                let play_w = (self.play_playlist_btn.fitting_width() + 20.0).max(58.0);
                self.play_playlist_btn.setFrame(NSRect::new(
                    NSPoint::new(meta_x, acts_y),
                    NSSize::new(play_w, 30.0),
                ));
                let shuf_w = self.shuffle_playlist_btn.fitting_width() + 12.0;
                self.shuffle_playlist_btn.setFrame(NSRect::new(
                    NSPoint::new(meta_x + play_w + 4.0, acts_y),
                    NSSize::new(shuf_w, 30.0),
                ));
                self.playlist_more_btn.setFrame(NSRect::new(
                    NSPoint::new(meta_x + play_w + 4.0 + shuf_w + 2.0, acts_y + 1.0),
                    NSSize::new(28.0, 28.0),
                ));
                total_hdr_h
            } else {
                let mut x = pad_x;
                let mut match_y = HEADER_TOP_PAD;
                let mut hdr_h = 0.0;
                for btn in self.match_btns.iter().filter(|b| !b.isHidden()) {
                    let bw = btn.fitting_width().min(inner_w);
                    if x > pad_x && x + bw > pad_x + inner_w {
                        x = pad_x;
                        match_y += 60.0;
                    }
                    btn.setFrame(NSRect::new(NSPoint::new(x, match_y), NSSize::new(bw, 48.0)));
                    x += bw + 32.0;
                    hdr_h = match_y + 48.0 + SEARCH_MATCH_BOTTOM_GAP;
                }
                hdr_h
            }
        } else {
            0.0
        };
        self.header_block_h.set(hdr_block_h);

        if !self.home.scroll.isHidden() {
            self.home.scroll.setFrame(NSRect::new(
                NSPoint::new(0.0, y),
                NSSize::new(w, (h - y).max(0.0)),
            ));
            self.home.layout();
        }

        // Table vs loading skeleton vs left-aligned state
        if self.show_table.get() {
            let footer_h = if self.show_footer.get() { 48.0 } else { 0.0 };
            let clip_h = (h - y - footer_h).max(0.0);
            self.list_clip.setHidden(false);
            self.list_clip.setFrame(NSRect::new(
                NSPoint::new(0.0, y),
                NSSize::new(w, clip_h),
            ));

            let scroll_x = (pad_x - TRACK_ROW_PAD_X).max(0.0);
            let scroll_w = (w - scroll_x * 2.0).max(200.0);
            let prev_inset = self.top_inset.get();
            let new_inset = hdr_block_h + COL_HEADER_H + COL_HEADER_BOTTOM_GAP;
            let was_at_top =
                self.scroll_view.contentView().bounds().origin.y + prev_inset <= 1.0;

            self.scroll_view.setFrame(NSRect::new(
                NSPoint::new(scroll_x, 0.0),
                NSSize::new(scroll_w, clip_h),
            ));
            self.scroll_view.setContentInsets(NSEdgeInsets {
                top: new_inset,
                left: 0.0,
                bottom: 0.0,
                right: 0.0,
            });
            self.top_inset.set(new_inset);
            if (new_inset - prev_inset).abs() > 0.5 && was_at_top {
                self.scroll_view
                    .contentView()
                    .scrollToPoint(NSPoint::new(0.0, -new_inset));
                self.scroll_view
                    .reflectScrolledClipView(&self.scroll_view.contentView());
            }

            self.size_table_columns(scroll_w, hide_album);
            let (title_w, artist_w, album_w) = track_flex_column_widths(scroll_w, hide_album);
            let hdr_y = ((COL_HEADER_H - 14.0) * 0.5).round();
            let title_x = TRACK_COL_INDEX_W + TRACK_ART_SZ + TRACK_GAP;
            let artist_x = TRACK_COL_INDEX_W + title_w;
            let album_x = artist_x + artist_w;
            self.col_hdr_num.setFrame(NSRect::new(
                NSPoint::new(TRACK_ROW_PAD_X, hdr_y),
                NSSize::new(24.0, 14.0),
            ));
            self.col_hdr_title.setFrame(NSRect::new(
                NSPoint::new(title_x, hdr_y),
                NSSize::new((title_w - TRACK_ART_SZ - TRACK_GAP * 2.0).max(20.0), 14.0),
            ));
            self.col_hdr_artist.setFrame(NSRect::new(
                NSPoint::new(artist_x, hdr_y),
                NSSize::new((artist_w - TRACK_GAP).max(20.0), 14.0),
            ));
            if !hide_album {
                self.col_hdr_album.setFrame(NSRect::new(
                    NSPoint::new(album_x, hdr_y),
                    NSSize::new((album_w - TRACK_GAP).max(20.0), 14.0),
                ));
            }
            self.col_hdr_time.setFrame(NSRect::new(
                NSPoint::new(scroll_w - TRACK_ROW_PAD_X - 44.0, hdr_y),
                NSSize::new(44.0, 14.0),
            ));
            self.col_hdr_divider.setFrame(NSRect::new(
                NSPoint::new(0.0, COL_HEADER_H - 1.0),
                NSSize::new(scroll_w, 1.0),
            ));
            let scrolled = position_scroll_headers(
                &self.scroll_view,
                &self.list_clip,
                &self.header_view,
                &self.col_header_view,
                self.is_playlist_mode.get(),
                hdr_block_h,
                new_inset,
            );
            self.set_header_scrolled(scrolled);
            self.table_view.refresh_hover();

            if self.show_footer.get() {
                let fy = y + clip_h;
                self.footer_view.setFrame(NSRect::new(
                    NSPoint::new(pad_x, fy),
                    NSSize::new(inner_w, footer_h),
                ));
                let lbl_max = if self.footer_failed.get() {
                    (inner_w - 96.0).max(80.0)
                } else {
                    inner_w
                };
                let lbl_w = self
                    .footer_label
                    .sizeThatFits(NSSize::new(lbl_max, 24.0))
                    .width
                    .ceil()
                    .clamp(40.0, lbl_max);
                self.footer_label.setFrame(NSRect::new(
                    NSPoint::new(0.0, ((footer_h - 17.0) * 0.5).round()),
                    NSSize::new(lbl_w, 17.0),
                ));
                if self.footer_failed.get() {
                    let btn_w = (self.footer_retry_btn.fitting_width() + 8.0).max(48.0);
                    self.footer_retry_btn.setFrame(NSRect::new(
                        NSPoint::new(lbl_w + 8.0, (footer_h - 28.0) * 0.5),
                        NSSize::new(btn_w, 28.0),
                    ));
                }
            }
        } else {
            self.set_header_scrolled(false);
            if !self.header_view.isHidden() {
                self.list_clip.setHidden(false);
                self.list_clip.setFrame(NSRect::new(
                    NSPoint::new(0.0, y),
                    NSSize::new(w, hdr_block_h),
                ));
                self.header_view.setFrame(NSRect::new(
                    NSPoint::new(0.0, 0.0),
                    NSSize::new(w, hdr_block_h),
                ));
                y += hdr_block_h;
            } else {
                self.list_clip.setHidden(true);
            }
            if self.is_loading.get() {
                self.skeleton_view.setFrame(NSRect::new(
                    NSPoint::new(0.0, y),
                    NSSize::new(w, (h - y).max(0.0)),
                ));
                self.skeleton_view.layout_headings();
                self.skeleton_view.setNeedsDisplay(true);
            } else {
                let state_h = (h - y - 12.0).max(120.0);
                self.state_view.setFrame(NSRect::new(
                    NSPoint::new(pad_x, y),
                    NSSize::new(inner_w, state_h),
                ));
                let max_tw = inner_w.min(380.0);
                let top_gap = if self.header_view.isHidden() { 72.0 } else { 0.0 };
                let th = self
                    .state_title
                    .sizeThatFits(NSSize::new(max_tw, 100.0))
                    .height
                    .ceil()
                    .max(20.0);
                let sh = self
                    .state_subtitle
                    .sizeThatFits(NSSize::new(max_tw, 120.0))
                    .height
                    .ceil()
                    .max(18.0);
                let mut cy = top_gap;
                self.state_title.setFrame(NSRect::new(
                    NSPoint::new(0.0, cy),
                    NSSize::new(max_tw, th),
                ));
                cy += th + 6.0;
                self.state_subtitle.setFrame(NSRect::new(
                    NSPoint::new(0.0, cy),
                    NSSize::new(max_tw, sh),
                ));
                cy += sh + 16.0;
                if !self.state_action_btn.isHidden() {
                    let is_text = self.state_action_is_text.get();
                    let pad = if is_text { 0.0 } else { 20.0 };
                    let min_w = if is_text { 40.0 } else { 64.0 };
                    let bw = (self.state_action_btn.fitting_width() + pad).clamp(min_w, max_tw);
                    let bx = if is_text { -4.0 } else { 0.0 };
                    self.state_action_btn.setFrame(NSRect::new(
                        NSPoint::new(bx, cy),
                        NSSize::new(bw, 30.0),
                    ));
                }
            }
        }
    }

    fn size_table_columns(&self, avail_w: f64, hide_album: bool) {
        let cols = self.table_view.tableColumns();
        let (title_w, artist_w, album_w) = track_flex_column_widths(avail_w, hide_album);
        for col in cols.iter() {
            match col.identifier().to_string().as_str() {
                "title" => col.setWidth(title_w),
                "artist" => col.setWidth(artist_w),
                "album" if !hide_album => col.setWidth(album_w),
                _ => {}
            }
        }
    }

    pub fn render(&self, app: &App, cont_hook: &Rc<RefCell<ContinuationHookState>>) {
        cont_hook.borrow_mut().updating_table = true;
        let cur_contrast = increase_contrast();
        let cur_reduce_motion = reduce_motion();
        let ax_changed = self.last_increase_contrast.get() != cur_contrast
            || self.last_reduce_motion.get() != cur_reduce_motion;
        if self.last_increase_contrast.get() != cur_contrast {
            self.col_hdr_num.setTextColor(Some(&color_subdued()));
            self.col_hdr_title.setTextColor(Some(&color_subdued()));
            self.col_hdr_artist.setTextColor(Some(&color_subdued()));
            self.col_hdr_album.setTextColor(Some(&color_subdued()));
            self.col_hdr_time.setTextColor(Some(&color_subdued()));
            self.col_hdr_divider.set_background(Some(color_divider()));
            self.banner_top_line.set_background(Some(color_divider()));
            self.banner_bottom_line.set_background(Some(color_divider()));
            self.playlist_kind_label.setTextColor(Some(&color_subdued()));
            self.footer_label.setTextColor(Some(&color_subdued()));
            self.playlist_cover.setNeedsDisplay(true);
            self.skeleton_view.layout_headings();
            self.skeleton_view.setNeedsDisplay(true);
            self.table_view.ivars().highlight.update_appearance(&self.table_view);
        }
        self.last_increase_contrast.set(cur_contrast);
        self.last_reduce_motion.set(cur_reduce_motion);

        // Menu target capabilities
        let write_caps = (app.write_enabled, app.can_write_playlists());
        let write_caps_changed = self.last_write_caps.replace(write_caps) != write_caps;
        {
            let mt = self.menu_target.ivars();
            mt.write_enabled.set(write_caps.0);
            mt.can_write.set(write_caps.1);
            *mt.writable_playlists.borrow_mut() = app
                .writable_playlists()
                .into_iter()
                .cloned()
                .collect();
            let td = self.table_delegate.ivars();
            td.write_enabled.set(write_caps.0);
            td.can_write.set(write_caps.1);
        }

        // 1. Banner
        if let Some(b) = &app.banner {
            self.has_banner.set(true);
            self.banner_view.setHidden(false);
            let is_info = matches!(b.kind, BannerKind::Info);
            if self.banner_is_info.replace(is_info) != is_info || ax_changed {
                let sym = if is_info {
                    "info.circle"
                } else {
                    "exclamationmark.triangle"
                };
                let color = if is_info { color_subdued() } else { color_text() };
                if let Some(img) = symbol_with_color(
                    sym,
                    14.0,
                    unsafe { NSFontWeightRegular },
                    &color,
                ) {
                    self.banner_icon.setImage(Some(&img));
                }
            }
            self.banner_top_line.set_background(Some(color_divider()));
            self.banner_bottom_line.set_background(Some(color_divider()));
            *self.banner_text.borrow_mut() = b.message.clone();
            self.banner_label
                .setStringValue(&NSString::from_str(&b.message));
            self.banner_label.setTextColor(Some(&color_text()));

            if let Some(act) = &b.action {
                self.has_banner_action.set(true);
                self.banner_action_btn.setHidden(false);
                match act {
                    BannerAction::ReconnectAccount => {
                        self.banner_action_btn.set_label_text("Reconnect");
                        let send = self.send.clone();
                        self.banner_action_btn
                            .set_on_click(move || send(Message::StartSignIn));
                    }
                    BannerAction::RetryPlaylistMutation { playlist_id } => {
                        self.banner_action_btn.set_label_text("Try again");
                        let pid = playlist_id.clone();
                        let send = self.send.clone();
                        self.banner_action_btn.set_on_click(move || {
                            send(Message::RetryTimedOutPlaylistMutation {
                                playlist_id: pid.clone(),
                            });
                        });
                    }
                }
            } else {
                self.has_banner_action.set(false);
                self.banner_action_btn.setHidden(true);
            }
        } else {
            self.has_banner.set(false);
            self.has_banner_action.set(false);
            self.banner_text.borrow_mut().clear();
            self.banner_view.setHidden(true);
        }

        // 2. Main content based on sidebar_selection
        let current_vid = app.now_playing().map(|e| e.song.video_id.clone());
        let is_playing = matches!(
            app.player.status,
            PlaybackStatus::Playing | PlaybackStatus::Buffering
        );

        let mut new_rows: Vec<TrackRowModel> = Vec::new();
        let mut is_loading = false;
        let mut loading_kind = SkeletonKind::Tracks;
        let mut loading_ax = String::new();
        let mut state_announce: Option<(String, String)> = None;
        let mut source = None;
        let mut show_home = false;

        if app.catalog.is_empty() {
            self.playlist_kind_label.setStringValue(ns_string!("Playlist"));
            self.play_playlist_btn.set_label_text("Play");
            self.play_playlist_btn
                .setAccessibilityLabel(Some(ns_string!("Play playlist")));
            self.play_playlist_btn.setToolTip(Some(ns_string!("Play playlist")));
            let send = self.send.clone();
            self.play_playlist_btn.set_on_click(move || send(Message::PlayPlaylist));
            self.shuffle_playlist_btn
                .setAccessibilityLabel(Some(ns_string!("Shuffle playlist")));
            self.shuffle_playlist_btn
                .setToolTip(Some(ns_string!("Shuffle playlist")));
            let send = self.send.clone();
            self.shuffle_playlist_btn.set_on_click(move || {
                send(Message::SetShuffle(true));
                send(Message::PlayPlaylist);
            });
        }

        match (app.catalog.last(), &app.sidebar_selection) {
            (Some(view), _) => {
                self.is_playlist_mode.set(true);
                self.set_search_header_widgets(false);
                self.set_playlist_header_widgets(true);
                self.playlist_more_btn.setHidden(true);
                self.header_view.setHidden(false);
                *self.menu_target.ivars().target_playlist.borrow_mut() = None;

                let kind = view.request.kind();
                let page = match &view.content {
                    CatalogContent::Loaded(page) => Some(page),
                    _ => None,
                };
                let thumbnail = match (page, &view.request) {
                    (Some(page), _) => page.target.thumbnail_url.as_deref(),
                    (None, CatalogRequest::Browse(target)) => target.thumbnail_url.as_deref(),
                    (None, CatalogRequest::Lookup { .. }) => None,
                };
                self.art_cache.bind_art_sized(&self.playlist_cover, thumbnail, 544, ArtFallbackKind::Playlist);
                self.playlist_kind_label.setStringValue(&NSString::from_str(kind.label()));
                self.playlist_title_label.setStringValue(&NSString::from_str(view.title()));
                self.playlist_title_label.setTextColor(Some(&color_text()));
                let summary = page.map(format_catalog_facts);
                self.playlist_summary_label
                    .setStringValue(&NSString::from_str(summary.as_deref().unwrap_or("")));
                self.playlist_summary_label.setTextColor(Some(&color_subdued()));
                let (play_label, shuffle_label) = match kind {
                    CatalogKind::Artist => ("Play artist", "Shuffle artist"),
                    CatalogKind::Album => ("Play album", "Shuffle album"),
                };
                self.play_playlist_btn.set_label_text("Play");
                self.play_playlist_btn
                    .setAccessibilityLabel(Some(&NSString::from_str(play_label)));
                self.play_playlist_btn
                    .setToolTip(Some(&NSString::from_str(play_label)));
                let send = self.send.clone();
                self.play_playlist_btn.set_on_click(move || send(Message::PlayCatalog));
                self.shuffle_playlist_btn
                    .setAccessibilityLabel(Some(&NSString::from_str(shuffle_label)));
                self.shuffle_playlist_btn
                    .setToolTip(Some(&NSString::from_str(shuffle_label)));
                let send = self.send.clone();
                self.shuffle_playlist_btn.set_on_click(move || {
                    send(Message::SetShuffle(true));
                    send(Message::PlayCatalog);
                });
                self.play_playlist_btn.set_loading(false);
                let has_songs = page.is_some_and(|page| !page.songs.is_empty());
                self.play_playlist_btn.setEnabled(has_songs);
                self.shuffle_playlist_btn.setEnabled(has_songs);
                self.show_footer.set(false);
                self.footer_view.setHidden(true);
                cont_hook.borrow_mut().eligible_is_search = None;

                match &view.content {
                    CatalogContent::Loading => {
                        is_loading = true;
                        loading_kind = SkeletonKind::Tracks;
                        loading_ax = format!("Loading {}", view.title());
                        self.show_table.set(false);
                        self.state_view.setHidden(true);
                    }
                    CatalogContent::Error(error) => {
                        self.show_table.set(false);
                        let not_found = format!("Couldn't find \"{}\"", view.title());
                        let (title, sub, action): (&str, &str, Option<StateAction<'_>>) = match error {
                            CatalogErrorKind::Network => {
                                let send = self.send.clone();
                                (
                                    "Can't reach YouTube Music",
                                    "Check your connection and try again. Anything already playing will keep going.",
                                    Some(("Try again", ButtonStyle::SolidPill, Box::new(move || send(Message::RetryCatalog)))),
                                )
                            }
                            CatalogErrorKind::UnreadableResponse => {
                                let send = self.send.clone();
                                (
                                    "This page isn't working right now",
                                    "YouTube Music sent a page this version can't read.",
                                    Some(("Try again", ButtonStyle::SolidPill, Box::new(move || send(Message::RetryCatalog)))),
                                )
                            }
                            CatalogErrorKind::NotFound => (
                                not_found.as_str(),
                                "YouTube Music has no page that matches this name.",
                                None,
                            ),
                        };
                        state_announce = Some((
                            format!("catalog_err:{}:{error:?}", view.generation.0),
                            format!("{title}. {sub}"),
                        ));
                        self.show_state_view(title, sub, action);
                    }
                    CatalogContent::Loaded(page) if page.songs.is_empty() => {
                        self.show_table.set(false);
                        self.show_state_view(
                            "No songs here",
                            "YouTube Music doesn't list any songs on this page.",
                            None,
                        );
                    }
                    CatalogContent::Loaded(page) => {
                        self.show_table.set(true);
                        source = Some(TableSource::Catalog(view.generation));
                        self.state_view.setHidden(true);
                        self.col_header_view.setHidden(false);
                        self.scroll_view.setHidden(false);
                        for (idx, song) in page.songs.iter().enumerate() {
                            let cur = current_vid.as_ref() == Some(&song.video_id);
                            new_rows.push(TrackRowModel {
                                kind: PlaylistItemKind::Playable(song.clone()),
                                item_id: None,
                                number: idx + 1,
                                removing: false,
                                is_current_video: cur,
                                is_playing: cur && is_playing,
                            });
                        }
                    }
                }
            }
            (None, SidebarSelection::Home) => {
                self.is_playlist_mode.set(false);
                *self.menu_target.ivars().target_playlist.borrow_mut() = None;
                self.set_search_header_widgets(false);
                self.header_view.setHidden(true);
                self.show_table.set(false);
                self.show_footer.set(false);
                cont_hook.borrow_mut().eligible_is_search = None;

                match &app.home {
                    HomeState::Idle | HomeState::Loading => {
                        is_loading = true;
                        loading_kind = SkeletonKind::Home;
                        loading_ax = "Loading Home".to_string();
                        self.state_view.setHidden(true);
                    }
                    HomeState::Error(kind) => {
                        let (title, sub) = match kind {
                            SearchErrorKind::Network => (
                                "Can't reach YouTube Music",
                                "Check your connection and try again. Anything already playing will keep going.",
                            ),
                            SearchErrorKind::UnreadableResponse => (
                                "Home isn't working right now",
                                "YouTube Music sent a page this version can't read.",
                            ),
                        };
                        let send = self.send.clone();
                        self.show_state_view(
                            title,
                            sub,
                            Some(("Try again", ButtonStyle::SolidPill, Box::new(move || send(Message::LoadHome)))),
                        );
                    }
                    HomeState::Loaded(_) => {
                        self.state_view.setHidden(true);
                        show_home = true;
                        self.home.set_visible(true);
                        if let Some(feed) = app.home_feed() {
                            self.home
                                .render(&feed, &app.home_expanded, current_vid.as_ref(), is_playing);
                        }
                    }
                }
            }
            (None, SidebarSelection::Search) => {
                self.is_playlist_mode.set(false);
                *self.menu_target.ivars().target_playlist.borrow_mut() = None;
                let has_matches = !app.search_matches.is_empty();
                self.set_search_header_widgets(has_matches);
                self.header_view.setHidden(!has_matches);
                for (i, btn) in self.match_btns.iter().enumerate() {
                    let Some(target) = app.search_matches.get(i) else {
                        btn.setHidden(true);
                        continue;
                    };
                    btn.bind(target, &self.art_cache);
                    btn.setHidden(false);
                    let request = CatalogRequest::Browse(target.clone());
                    let send = self.send.clone();
                    btn.set_on_click(move || send(Message::OpenCatalog(request.clone())));
                }


                match &app.search {
                    SearchState::Idle => {
                        self.show_table.set(false);
                        self.show_footer.set(false);
                        self.state_view.setHidden(true);
                        cont_hook.borrow_mut().eligible_is_search = None;
                    }
                    SearchState::Loading { query } => {
                        is_loading = true;
                        loading_kind = SkeletonKind::Tracks;
                        loading_ax = format!("Searching for \"{query}\"");
                        self.show_table.set(false);
                        self.show_footer.set(false);
                        self.state_view.setHidden(true);
                        cont_hook.borrow_mut().eligible_is_search = None;
                    }
                    SearchState::Error { kind, .. } => {
                        self.show_table.set(false);
                        self.show_footer.set(false);
                        let (title, sub) = match kind {
                            SearchErrorKind::Network => (
                                "Can't reach YouTube Music",
                                "Check your connection and try again. Anything already playing will keep going.",
                            ),
                            SearchErrorKind::UnreadableResponse => (
                                "Search isn't working right now",
                                "YouTube Music sent results this version can't read.",
                            ),
                        };
                        let send = self.send.clone();
                        self.show_state_view(
                            title,
                            sub,
                            Some(("Try again", ButtonStyle::SolidPill, Box::new(move || send(Message::RetrySearch)))),
                        );
                        cont_hook.borrow_mut().eligible_is_search = None;
                    }
                    SearchState::Loaded {
                        query,
                        results,
                        next_page_token,
                        continuation,
                    } => {
                        if results.is_empty() {
                            self.show_table.set(false);
                            self.show_footer.set(false);
                            self.show_state_view(
                                "No songs found",
                                &format!("Nothing matched \"{query}\". Check the spelling or try fewer words."),
                                None,
                            );
                            cont_hook.borrow_mut().eligible_is_search = None;
                        } else {
                            self.show_table.set(true);
                            source = Some(TableSource::Search(app.search_gen));
                            self.state_view.setHidden(true);
                            self.col_header_view.setHidden(false);
                            self.scroll_view.setHidden(false);

                            for (idx, song) in results.iter().enumerate() {
                                let cur = current_vid.as_ref() == Some(&song.video_id);
                                new_rows.push(TrackRowModel {
                                    kind: PlaylistItemKind::Playable(song.clone()),
                                    number: idx + 1,
                                    item_id: None,
                                    removing: false,
                                    is_current_video: cur,
                                    is_playing: cur && is_playing,
                                });
                            }

                            self.update_continuation_footer(
                                true,
                                next_page_token.as_deref(),
                                continuation,
                                &format!("search:{}:", app.search_gen.0),
                                cont_hook,
                            );
                        }
                    }
                }
            }
            (None, SidebarSelection::Playlist(pid)) => {
                self.is_playlist_mode.set(true);
                self.set_search_header_widgets(false);
                self.set_playlist_header_widgets(true);
                self.header_view.setHidden(false);

                let summary = app.playlists().iter().find(|p| &p.id == pid);
                let (title, fallback_sub) = app.window_title_and_subtitle();
                let writable = summary.is_some_and(|s| s.writable) && app.can_write_playlists();
                *self.menu_target.ivars().target_playlist.borrow_mut() =
                    Some((pid.clone(), title.clone(), writable));

                self.art_cache.bind_art_sized(
                    &self.playlist_cover,
                    summary.and_then(|s| s.thumbnail_url.as_deref()),
                    544,
                    ArtFallbackKind::Playlist,
                );
                self.playlist_title_label
                    .setStringValue(&NSString::from_str(&title));
                self.playlist_title_label.setTextColor(Some(&color_text()));
                let facts = summary
                    .map(|s| format_playlist_facts(s, app.playlist_content()))
                    .or(fallback_sub);
                self.playlist_summary_label
                    .setStringValue(&NSString::from_str(facts.as_deref().unwrap_or("")));
                self.playlist_summary_label.setTextColor(Some(&color_subdued()));

                match app.playlist_content() {
                    None | Some(PlaylistContentState::Loading) => {
                        is_loading = true;
                        loading_kind = SkeletonKind::Tracks;
                        loading_ax = format!("Loading {title}");
                        self.play_playlist_btn.setEnabled(false);
                        self.shuffle_playlist_btn.setEnabled(false);
                        self.play_playlist_btn.set_loading(false);
                        self.show_table.set(false);
                        self.show_footer.set(false);
                        self.state_view.setHidden(true);
                        cont_hook.borrow_mut().eligible_is_search = None;
                    }
                    Some(PlaylistContentState::Error(err)) => {
                        self.play_playlist_btn.setEnabled(false);
                        self.shuffle_playlist_btn.setEnabled(false);
                        self.play_playlist_btn.set_loading(false);
                        self.show_table.set(false);
                        self.show_footer.set(false);
                        let (et, es, action): (&str, &str, Option<StateAction<'_>>) = match err {
                            PlaylistLoadError::Network => {
                                let send = self.send.clone();
                                (
                                    "Couldn't load this playlist",
                                    "Check your connection and try again. Anything already playing will keep going.",
                                    Some(("Try again", ButtonStyle::SolidPill, Box::new(move || send(Message::Reload)))),
                                )
                            }
                            PlaylistLoadError::AuthExpired => {
                                let send = self.send.clone();
                                (
                                    "Reconnect your Google account",
                                    "Your access expired or was removed.",
                                    Some(("Reconnect", ButtonStyle::SolidPill, Box::new(move || send(Message::StartSignIn)))),
                                )
                            }
                            PlaylistLoadError::QuotaExceeded => {
                                let send = self.send.clone();
                                (
                                    "YouTube request limit reached",
                                    "Try again later.",
                                    Some(("Try again", ButtonStyle::SolidPill, Box::new(move || send(Message::Reload)))),
                                )
                            }
                            PlaylistLoadError::NotFound => (
                                "Playlist not found",
                                "It may have been deleted on YouTube.",
                                None,
                            ),
                            PlaylistLoadError::Other(msg) => {
                                let send = self.send.clone();
                                (
                                    "Couldn't load this playlist",
                                    msg.as_str(),
                                    Some(("Try again", ButtonStyle::SolidPill, Box::new(move || send(Message::Reload)))),
                                )
                            }
                        };
                        state_announce = Some((
                            format!("pl_err:{}:{}:{err:?}", app.playlist_view_gen.0, pid.0),
                            format!("{et}. {es}"),
                        ));
                        self.show_state_view(et, es, action);
                        cont_hook.borrow_mut().eligible_is_search = None;
                    }
                    Some(PlaylistContentState::Loaded {
                        entries,
                        next_page_token,
                        continuation,
                    }) => {
                        let has_playable = entries
                            .iter()
                            .any(|e| matches!(e.kind, PlaylistItemKind::Playable(_)));
                        self.play_playlist_btn.setEnabled(has_playable);
                        self.shuffle_playlist_btn.setEnabled(has_playable);
                        self.play_playlist_btn.set_loading(false);

                        if entries.is_empty() {
                            self.show_table.set(false);
                            self.show_footer.set(false);
                            let focus = self.on_focus_search.clone();
                            let title_txt = "This playlist is empty";
                            let sub_txt = "Find songs with search, then use Add to playlist.";
                            state_announce = Some((
                                format!("pl_empty:{}:{}", app.playlist_view_gen.0, pid.0),
                                format!("{title_txt}. {sub_txt}"),
                            ));
                            self.show_state_view(
                                title_txt,
                                sub_txt,
                                Some((
                                    "Search",
                                    ButtonStyle::Text,
                                    Box::new(move || {
                                        if let Some(cb) = focus.borrow().as_ref() {
                                            cb();
                                        }
                                    }),
                                )),
                            );
                            cont_hook.borrow_mut().eligible_is_search = None;
                        } else {
                            self.show_table.set(true);
                            source = Some(TableSource::Playlist(app.account_gen, pid.clone()));
                            self.state_view.setHidden(true);
                            self.col_header_view.setHidden(false);
                            self.scroll_view.setHidden(false);

                            self.update_continuation_footer(
                                false,
                                next_page_token.as_deref(),
                                continuation,
                                &format!("pl:{}:{}:", app.playlist_view_gen.0, pid.0),
                                cont_hook,
                            );
                        }
                    }
                }
            }
        }

        self.home.set_visible(show_home);
        self.is_loading.set(is_loading);

        // announce page-replacing states that app.rs does not already announce, once per transition
        if let Some((key, announcement)) = state_announce {
            if self.last_announced_state.borrow().as_deref() != Some(key.as_str()) {
                *self.last_announced_state.borrow_mut() = Some(key);
                self.announce(&announcement);
            }
        } else if !is_loading {
            self.last_announced_state.borrow_mut().take();
        }

        // 250 ms loading skeleton delay so fast pages never flash
        if is_loading {
            self.skeleton_view.configure(loading_kind, &loading_ax);
            *self.loading_label.borrow_mut() = loading_ax;
            if self.loading_since.get().is_none() {
                self.loading_since.set(Some(Instant::now()));
                self.skeleton_view.setHidden(true);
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
            } else if self
                .loading_since
                .get()
                .is_some_and(|t| t.elapsed().as_millis() >= 250)
            {
                self.skeleton_view.setHidden(false);
            }
        } else {
            self.loading_since.set(None);
            self.loading_label.borrow_mut().clear();
            if let Some(old) = self.spinner_timer.borrow_mut().take() {
                old.invalidate();
            }
            self.skeleton_view.setHidden(true);
        }

        let delegate = self.table_delegate.ivars();
        {
            let mut cache = delegate.playlist_titles.borrow_mut();
            if cache.account_gen != Some(app.account_gen) {
                cache.recent.clear();
                cache.account_gen = Some(app.account_gen);
            }
        }
        let mut reset_scroll = false;
        let same_view = *delegate.source.borrow() == source;
        *delegate.source.borrow_mut() = source;
        if !self.show_table.get() {
            self.col_header_view.setHidden(true);
            self.scroll_view.setHidden(true);
            self.footer_view.setHidden(true);
            if !delegate.rows.borrow().is_empty() {
                delegate.rows.borrow_mut().clear();
                self.table_view.reloadData();
            }
        } else if app.catalog.is_empty()
            && let (
                SidebarSelection::Playlist(pid),
                Some(PlaylistContentState::Loaded { entries, .. }),
            ) = (&app.sidebar_selection, app.playlist_content())
        {
            reset_scroll = !same_view;
            self.render_playlist_rows(
                entries,
                pid,
                app,
                same_view,
                ax_changed || write_caps_changed,
                current_vid.as_ref(),
                is_playing,
            );
        } else if !same_view || ax_changed || write_caps_changed || *delegate.rows.borrow() != new_rows {
            reset_scroll = !same_view;
            let selected = same_view.then(|| collect_selected_rows(&self.table_view));
            *delegate.rows.borrow_mut() = new_rows;
            self.table_view.reloadData();
            if let Some(selected) = selected {
                let count = self.table_view.numberOfRows() as usize;
                let valid = selected
                    .into_iter()
                    .filter(|&idx| idx < count)
                    .collect::<Vec<_>>();
                self.table_view
                    .selectRowIndexes_byExtendingSelection(&index_set(&valid), false);
            } else {
                unsafe { self.table_view.deselectAll(None) };
            }
        }

        self.layout();
        if reset_scroll {
            let inset = self.top_inset.get();
            self.scroll_view
                .contentView()
                .scrollToPoint(NSPoint::new(0.0, -inset));
            self.scroll_view
                .reflectScrolledClipView(&self.scroll_view.contentView());
            let scrolled = position_scroll_headers(
                &self.scroll_view,
                &self.list_clip,
                &self.header_view,
                &self.col_header_view,
                self.is_playlist_mode.get(),
                self.header_block_h.get(),
                inset,
            );
            self.set_header_scrolled(scrolled);
        }
        // Batch updates and restoring the scroll anchor can expose a temporary
        // bottom row. Check continuation against the final viewport.
        let check_bounds = {
            let mut hook = cont_hook.borrow_mut();
            hook.updating_table = false;
            std::mem::take(&mut hook.bounds_changed_during_update)
        };
        if check_bounds && let Some(cb) = self.observer.ivars().on_bounds_changed.borrow().as_ref()
        {
            cb();
        }
    }

    fn render_playlist_rows(
        &self,
        entries: &[PlaylistEntry],
        pid: &PlaylistId,
        app: &App,
        same_view: bool,
        ax_changed: bool,
        current: Option<&VideoId>,
        playing: bool,
    ) {
        let tv = &self.table_view;
        let delegate = self.table_delegate.ivars();
        if !same_view {
            delegate.rows.borrow_mut().clear();
        }
        let edits = structural_edits(&delegate.rows.borrow(), entries);
        let structural = edits.structural();
        let mut selection = HashSet::new();
        let mut anchor = None;
        if same_view && structural {
            let rows = delegate.rows.borrow();
            for idx in collect_selected_rows(tv) {
                if let Some(item) = rows.get(idx).and_then(TrackRowModel::playlist_item_id) {
                    selection.insert(item.clone());
                }
            }
            let origin = self.scroll_view.contentView().bounds().origin;
            let sample_y = (origin.y + COL_HEADER_H).max(0.0);
            let top = tv.rowAtPoint(NSPoint::new(origin.x, sample_y));
            if let Some(item) = usize::try_from(top)
                .ok()
                .and_then(|idx| rows.get(idx))
                .and_then(TrackRowModel::playlist_item_id)
            {
                anchor = Some((item.clone(), origin.y - tv.rectOfRow(top).origin.y));
            }
            tv.clear_hover();
        }
        let edits = update_playlist_rows(
            &mut delegate.rows.borrow_mut(),
            entries,
            app,
            pid,
            current,
            playing,
            edits,
        );
        if !same_view {
            tv.reloadData();
            unsafe { tv.deselectAll(None) };
            return;
        }

        if structural {
            tv.beginUpdates();
            if !edits.removed.is_empty() {
                tv.removeRowsAtIndexes_withAnimation(
                    &index_set(&edits.removed),
                    NSTableViewAnimationOptions::empty(),
                );
            }
            if !edits.inserted.is_empty() {
                tv.insertRowsAtIndexes_withAnimation(
                    &index_set(&edits.inserted),
                    NSTableViewAnimationOptions::empty(),
                );
            }
            tv.endUpdates();
            let selected = NSMutableIndexSet::indexSet();
            for (idx, entry) in entries.iter().enumerate() {
                if selection.contains(&entry.item_id) {
                    selected.addIndex(idx);
                }
                if let Some((id, offset)) = &anchor
                    && *id == entry.item_id
                {
                    tv.scrollPoint(NSPoint::new(
                        0.0,
                        tv.rectOfRow(idx as isize).origin.y + offset,
                    ));
                }
            }
            tv.selectRowIndexes_byExtendingSelection(&selected, false);
        }
        if ax_changed {
            let all_rows = NSIndexSet::indexSetWithIndexesInRange(NSRange::new(0, entries.len()));
            tv.reloadDataForRowIndexes_columnIndexes(&all_rows, &self.all_track_columns());
        }
        self.reload_changed_rows(&edits, ax_changed);
        if structural {
            tv.refresh_hover();
        }
    }

    fn all_track_columns(&self) -> Retained<NSIndexSet> {
        NSIndexSet::indexSetWithIndexesInRange(NSRange::new(
            0,
            self.table_view.numberOfColumns() as usize,
        ))
    }

    fn reload_changed_rows(&self, edits: &RowEdits, all_reloaded: bool) {
        let tv = &self.table_view;
        if !all_reloaded && !edits.renumbered.is_empty() {
            tv.reloadDataForRowIndexes_columnIndexes(
                &index_set(&edits.renumbered),
                &NSIndexSet::indexSetWithIndex(0),
            );
        }
        if !edits.changed.is_empty() {
            if !all_reloaded {
                tv.reloadDataForRowIndexes_columnIndexes(
                    &index_set(&edits.changed),
                    &self.all_track_columns(),
                );
            }
            let rows = self.table_delegate.ivars().rows.borrow();
            let hovered_row = tv.ivars().highlight.hovered_row();
            for &idx in &edits.changed {
                if let Some(rv) = tv.rowViewAtRow_makeIfNecessary(idx as isize, false)
                    && let Some(view) = rv.downcast_ref::<TrackRowView>()
                {
                    view.bind(&rows[idx], hovered_row == Some(idx as isize));
                }
            }
        }
    }

    fn set_search_header_widgets(&self, show: bool) {
        self.search_title_label.setHidden(true);
        self.search_subtitle_label.setHidden(true);
        if !show {
            for btn in &self.match_btns {
                btn.setHidden(true);
            }
        }
        if show {
            self.set_playlist_header_widgets(false);
        }
    }

    fn set_playlist_header_widgets(&self, show: bool) {
        self.playlist_cover.setHidden(!show);
        self.playlist_kind_label.setHidden(true);
        self.playlist_title_label.setHidden(!show);
        self.playlist_summary_label.setHidden(!show);
        self.play_playlist_btn.setHidden(!show);
        self.shuffle_playlist_btn.setHidden(!show);
        self.playlist_more_btn.setHidden(!show);
    }

    fn show_state_view(
        &self,
        title: &str,
        subtitle: &str,
        action: Option<StateAction<'_>>,
    ) {
        self.state_view.setHidden(false);
        self.state_title.setStringValue(&NSString::from_str(title));
        self.state_title.setTextColor(Some(&color_text()));
        self.state_subtitle
            .setStringValue(&NSString::from_str(subtitle));
        self.state_subtitle.setTextColor(Some(&color_subdued()));

        if let Some((btn_label, style, cb)) = action {
            self.state_action_is_text.set(style == ButtonStyle::Text);
            self.state_action_btn.setHidden(false);
            self.state_action_btn.set_style(style);
            self.state_action_btn.set_primary_text(style == ButtonStyle::Text);
            self.state_action_btn.set_label_text(btn_label);
            self.state_action_btn.set_on_click(cb);
        } else {
            self.state_action_is_text.set(false);
            self.state_action_btn.setHidden(true);
        }
    }

    fn update_continuation_footer(
        &self,
        is_search: bool,
        next_token: Option<&str>,
        cont: &ContinuationState,
        key_prefix: &str,
        cont_hook: &Rc<RefCell<ContinuationHookState>>,
    ) {
        match (next_token, cont) {
            (Some(tok), ContinuationState::Idle) => {
                self.show_footer.set(false);
                self.footer_failed.set(false);
                self.footer_view.setHidden(true);
                let mut g = cont_hook.borrow_mut();
                g.eligible_is_search = Some(is_search);
                g.current_key = Some(format!("{key_prefix}{tok}"));
            }
            (_, ContinuationState::Loading { .. }) => {
                self.show_footer.set(true);
                self.footer_failed.set(false);
                self.footer_view.setHidden(false);
                self.footer_label.setStringValue(ns_string!("Loading more..."));
                self.footer_label.setTextColor(Some(&color_subdued()));
                self.footer_retry_btn.setHidden(true);
                cont_hook.borrow_mut().eligible_is_search = None;
            }
            (_, ContinuationState::Failed) => {
                let was_failed = self.footer_failed.replace(true);
                self.show_footer.set(true);
                self.footer_view.setHidden(false);
                self.footer_label.setStringValue(ns_string!("Couldn't load more."));
                self.footer_label.setTextColor(Some(&color_subdued()));
                self.footer_retry_btn.setHidden(false);
                let send = self.send.clone();
                self.footer_retry_btn.set_on_click(move || {
                    if is_search {
                        send(Message::RetrySearchContinuation);
                    } else {
                        send(Message::RetryPlaylistContinuation);
                    }
                });
                cont_hook.borrow_mut().eligible_is_search = None;
                if !was_failed {
                    self.announce("Couldn't load more.");
                }
            }
            (None, ContinuationState::Idle) => {
                self.show_footer.set(false);
                self.footer_failed.set(false);
                self.footer_view.setHidden(true);
                cont_hook.borrow_mut().eligible_is_search = None;
            }
        }
    }
}

#[derive(Default)]
pub struct ContinuationHookState {
    updating_table: bool,
    bounds_changed_during_update: bool,
    pub eligible_is_search: Option<bool>,
    pub current_key: Option<String>,
    pub last_requested_key: Option<String>,
}

fn index_set(indexes: &[usize]) -> Retained<NSMutableIndexSet> {
    let result = NSMutableIndexSet::indexSet();
    for &idx in indexes {
        result.addIndex(idx);
    }
    result
}

fn collect_selected_rows(tv: &NSTableView) -> Vec<usize> {
    let indices = tv.selectedRowIndexes();
    let mut out = Vec::new();
    let mut cur = indices.firstIndex();
    while cur != objc2_foundation::NSNotFound as usize {
        out.push(cur);
        cur = indices.indexGreaterThanIndex(cur);
    }
    out
}

fn build_song_menu_for_selection(
    mtm: MainThreadMarker,
    tv: &TrackTableView,
    td: &TrackTableDelegate,
    target: &SongMenuTarget,
) -> Option<Retained<NSMenu>> {
    let selected = collect_selected_rows(tv);
    if selected.is_empty() {
        return None;
    }
    let rows = td.ivars().rows.borrow();
    let mut songs = Vec::new();
    let mut first_vid = None;
    let mut rem_items = Vec::new();
    for idx in selected {
        let Some(m) = rows.get(idx) else {
            continue;
        };
        if let Some(s) = m.song() {
            songs.push(s.clone());
        }
        if first_vid.is_none() {
            first_vid = m.video_id().cloned();
        }
        if let Some(iid) = m.playlist_item_id() {
            let title = m
                .song()
                .map(|s| s.title.clone())
                .unwrap_or_else(|| "Unavailable video".to_string());
            rem_items.push((iid.clone(), title));
        }
    }

    Some(build_song_menu(mtm, target, songs, first_vid, rem_items))
}

fn build_song_menu(
    mtm: MainThreadMarker,
    target: &SongMenuTarget,
    songs: Vec<Song>,
    first_vid: Option<VideoId>,
    rem_items: Vec<(PlaylistItemId, String)>,
) -> Retained<NSMenu> {
    *target.ivars().target_songs.borrow_mut() = songs.clone();
    *target.ivars().target_first_video.borrow_mut() = first_vid.clone();
    *target.ivars().target_remove_items.borrow_mut() = rem_items.clone();

    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    if let Some(dark) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
        let _: () = unsafe { msg_send![&*menu, setAppearance: Some(&*dark)] };
    }

    let has_playable = !songs.is_empty();

    let play_now = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Play now"),
            Some(sel!(playNow:)),
            ns_string!(""),
        )
    };
    play_now.setEnabled(has_playable);
    unsafe { play_now.setTarget(Some(target)) };
    menu.addItem(&play_now);

    let play_next = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Play next"),
            Some(sel!(playNext:)),
            ns_string!(""),
        )
    };
    play_next.setEnabled(has_playable);
    unsafe { play_next.setTarget(Some(target)) };
    menu.addItem(&play_next);

    let add_q = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Add to queue"),
            Some(sel!(addToQueue:)),
            ns_string!(""),
        )
    };
    add_q.setEnabled(has_playable);
    unsafe { add_q.setTarget(Some(target)) };
    menu.addItem(&add_q);

    if target.ivars().write_enabled.get() {
        let add_pl = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                ns_string!("Add to playlist"),
                None,
                ns_string!(""),
            )
        };
        let can_add = has_playable && target.ivars().can_write.get();
        add_pl.setEnabled(can_add);
        if can_add {
            let sub = NSMenu::new(mtm);
            sub.setAutoenablesItems(false);
            if let Some(dark) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
                let _: () = unsafe { msg_send![&*sub, setAppearance: Some(&*dark)] };
            }
            let playlists = target.ivars().writable_playlists.borrow();
            for (idx, pl) in playlists.iter().enumerate() {
                let pitem = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(&pl.title),
                        Some(sel!(addToSpecificPlaylist:)),
                        ns_string!(""),
                    )
                };
                pitem.setTag(idx as isize);
                unsafe { pitem.setTarget(Some(target)) };
                sub.addItem(&pitem);
            }
            if !playlists.is_empty() {
                sub.addItem(&NSMenuItem::separatorItem(mtm));
            }
            let new_item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    ns_string!("New playlist…"),
                    Some(sel!(newPlaylistWithSongs:)),
                    ns_string!(""),
                )
            };
            unsafe { new_item.setTarget(Some(target)) };
            sub.addItem(&new_item);
            add_pl.setSubmenu(Some(&sub));
        }
        menu.addItem(&add_pl);
    }

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    let mut requests = Vec::new();
    if let [song] = songs.as_slice() {
        let artist_requests: Vec<CatalogRequest> =
            (0..song.artists.len()).filter_map(|i| song.artist_request(i)).collect();
        let direct = (artist_requests.len() == 1).then_some(0);
        let go_artist = catalog_menu_item(mtm, target, "Go to artist", direct);
        go_artist.setEnabled(!artist_requests.is_empty());
        if artist_requests.len() > 1 {
            let sub = NSMenu::new(mtm);
            sub.setAutoenablesItems(false);
            for (i, request) in artist_requests.iter().enumerate() {
                sub.addItem(&catalog_menu_item(mtm, target, request.title(), Some(i)));
            }
            go_artist.setSubmenu(Some(&sub));
        }
        requests.extend(artist_requests);
        menu.addItem(&go_artist);

        let album_request = song.album_request();
        let go_album = catalog_menu_item(
            mtm,
            target,
            "Go to album",
            album_request.as_ref().map(|_| requests.len()),
        );
        go_album.setEnabled(album_request.is_some());
        requests.extend(album_request);
        menu.addItem(&go_album);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
    }
    *target.ivars().target_catalog.borrow_mut() = requests;

    if target.ivars().write_enabled.get()
        && target
            .ivars()
            .target_playlist
            .borrow()
            .as_ref()
            .is_some_and(|(_, _, w)| *w)
    {
        let rem = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                ns_string!("Remove from playlist"),
                Some(sel!(removeFromPlaylist:)),
                ns_string!(""),
            )
        };
        rem.setEnabled(!rem_items.is_empty());
        unsafe { rem.setTarget(Some(target)) };
        menu.addItem(&rem);
    }

    let yt = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Open on YouTube"),
            Some(sel!(openOnYouTube:)),
            ns_string!(""),
        )
    };
    yt.setEnabled(first_vid.is_some());
    unsafe { yt.setTarget(Some(target)) };
    menu.addItem(&yt);

    menu
}

fn catalog_menu_item(
    mtm: MainThreadMarker,
    target: &SongMenuTarget,
    title: &str,
    tag: Option<usize>,
) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            tag.map(|_| sel!(openCatalog:)),
            ns_string!(""),
        )
    };
    if let Some(tag) = tag {
        item.setTag(tag as isize);
    }
    unsafe { item.setTarget(Some(target)) };
    item
}

fn track_flex_column_widths(avail_w: f64, hide_album: bool) -> (f64, f64, f64) {
    let fixed = TRACK_COL_INDEX_W + TRACK_COL_DUR_W;
    let text_flex = (avail_w - fixed - TRACK_ART_SZ - TRACK_GAP).max(120.0);
    if hide_album {
        let title_w = TRACK_ART_SZ + TRACK_GAP + text_flex * (5.0 / 9.0);
        let artist_w = text_flex * (4.0 / 9.0);
        (title_w, artist_w, 0.0)
    } else {
        let title_w = TRACK_ART_SZ + TRACK_GAP + text_flex * (5.0 / 13.0);
        let artist_w = text_flex * (4.0 / 13.0);
        let album_w = text_flex * (4.0 / 13.0);
        (title_w, artist_w, album_w)
    }
}

fn position_scroll_headers(
    scroll_view: &NSScrollView,
    list_clip: &SurfaceView,
    header_view: &ScrollHeaderView,
    col_header_view: &ScrollHeaderView,
    is_playlist_mode: bool,
    hdr_block_h: f64,
    top_inset: f64,
) -> bool {
    let w = list_clip.bounds().size.width;
    let scroll_x = (MAIN_PAD_X - TRACK_ROW_PAD_X).max(0.0);
    let scroll_w = (w - scroll_x * 2.0).max(200.0);
    let scroll_y = scroll_view.contentView().bounds().origin.y + top_inset;
    if !header_view.isHidden() && hdr_block_h > 0.0 {
        header_view.setFrame(NSRect::new(
            NSPoint::new(0.0, -scroll_y),
            NSSize::new(w, hdr_block_h),
        ));
    }
    let col_y = (hdr_block_h - scroll_y).max(0.0);
    col_header_view.setFrame(NSRect::new(
        NSPoint::new(scroll_x, col_y),
        NSSize::new(scroll_w, COL_HEADER_H),
    ));
    is_playlist_mode && hdr_block_h > 0.0 && scroll_y > hdr_block_h - 24.0
}

fn format_span(total_secs: u64) -> String {
    let mins = (total_secs as f64 / 60.0).round() as u64;
    if mins > 59 {
        let hrs = mins / 60;
        let rem = mins % 60;
        if rem == 0 {
            format!("{hrs} hr")
        } else {
            format!("{hrs} hr {rem} min")
        }
    } else if mins == 0 {
        "< 1 min".to_string()
    } else {
        format!("{mins} min")
    }
}

fn format_song_count(count: u64) -> String {
    if count == 1 {
        "1 song".to_string()
    } else {
        format!("{count} songs")
    }
}

fn format_playlist_facts(summary: &PlaylistSummary, content: Option<&PlaylistContentState>) -> String {
    let mut parts = vec![summary.privacy.label().to_string()];
    let (count, total_secs) = match content {
        Some(PlaylistContentState::Loaded {
            entries,
            next_page_token: None,
            ..
        }) => {
            let secs: u64 = entries
                .iter()
                .filter_map(|e| match &e.kind {
                    PlaylistItemKind::Playable(song) => song.duration_secs,
                    PlaylistItemKind::Unavailable { .. } => None,
                })
                .sum();
            (Some(entries.len() as u64), (secs > 0).then_some(secs))
        }
        // an error page must not also claim the playlist has no songs
        Some(PlaylistContentState::Error(_)) => (summary.item_count.filter(|n| *n > 0), None),
        _ => (summary.item_count, None),
    };
    if let Some(n) = count {
        if n == 0 {
            parts.push("no songs yet".to_string());
        } else {
            parts.push(format_song_count(n));
        }
    }
    if let Some(secs) = total_secs {
        parts.push(format_span(secs));
    }
    if !summary.writable {
        parts.push("Read-only".to_string());
    }
    parts.join(", ")
}

fn format_catalog_facts(page: &crate::model::CatalogPage) -> String {
    let mut parts = Vec::new();
    if let Some(sub) = &page.target.subtitle {
        for piece in sub.split(" • ") {
            let trimmed = piece.trim();
            if !trimmed.is_empty() && trimmed != page.target.kind.label() {
                parts.push(trimmed.to_string());
            }
        }
    }
    parts.push(format_song_count(page.songs.len() as u64));
    let secs: u64 = page.songs.iter().filter_map(|s| s.duration_secs).sum();
    if secs > 0 && page.target.kind == CatalogKind::Album {
        parts.push(format_span(secs));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{ContinuationState, PlaylistLoadError, PlaylistPrivacy};
    use crate::model::PlaylistId;

    #[test]
    fn empty_count_shows_only_when_the_playlist_loaded() {
        let summary = PlaylistSummary {
            id: PlaylistId("PL1".to_string()),
            title: "Focus".to_string(),
            privacy: PlaylistPrivacy::Private,
            thumbnail_url: None,
            item_count: Some(0),
            writable: true,
        };
        let failed = PlaylistContentState::Error(PlaylistLoadError::NotFound);
        assert_eq!(format_playlist_facts(&summary, Some(&failed)), "Private");

        let loaded = PlaylistContentState::Loaded {
            entries: Vec::new(),
            next_page_token: None,
            continuation: ContinuationState::Idle,
        };
        assert_eq!(
            format_playlist_facts(&summary, Some(&loaded)),
            "Private, no songs yet"
        );
    }
}
