use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSBezierPath, NSButton, NSColor,
    NSCompositingOperation, NSControlSize, NSFocusRingType, NSFont, NSFontWeight,
    NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold, NSImage,
    NSImageSymbolConfiguration, NSLineBreakMode, NSProgressIndicator, NSProgressIndicatorStyle,
    NSResponder, NSTableView, NSTextAlignment, NSTextField, NSTrackingArea, NSTrackingAreaOptions,
    NSView, NSWorkspace,
};
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSFontDescriptorAttributeName, NSFontDescriptorFeatureKey, NSFontFeatureSelectorIdentifierKey,
    NSFontFeatureSettingsAttribute, NSFontFeatureTypeIdentifierKey,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString, ns_string};
use objc2_quartz_core::{
    CAKeyframeAnimation, CALayer, CAMediaTiming, CATransaction, kCAAnimationDiscrete,
};

pub fn inset_rect(r: NSRect, dx: f64, dy: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(r.origin.x + dx, r.origin.y + dy),
        NSSize::new((r.size.width - dx * 2.0).max(0.0), (r.size.height - dy * 2.0).max(0.0)),
    )
}

//install once since InVisibleRect tracks bounds and scrolling automatically
pub fn install_tracking_area(
    view: &NSView,
    slot: &RefCell<Option<Retained<NSTrackingArea>>>,
    opts: NSTrackingAreaOptions,
) {
    if slot.borrow().is_some() {
        return;
    }
    let area = unsafe {
        NSTrackingArea::initWithRect_options_owner_userInfo(
            NSTrackingArea::alloc(),
            NSRect::ZERO,
            opts | NSTrackingAreaOptions::InVisibleRect,
            Some(view),
            None,
        )
    };
    view.addTrackingArea(&area);
    *slot.borrow_mut() = Some(area);
}

pub fn is_pointer_in_view(view: &NSView) -> bool {
    let Some(window) = view.window() else {
        return false;
    };
    if !window.isKeyWindow() || view.isHiddenOrHasHiddenAncestor() || view.alphaValue() <= 0.0 {
        return false;
    }
    let win_pt = window.mouseLocationOutsideOfEventStream();
    if let Some(content) = window.contentView() {
        let hit_pt = unsafe { content.superview() }
            .map(|sv| sv.convertPoint_fromView(win_pt, None))
            .unwrap_or(win_pt);
        let Some(hit) = content.hitTest(hit_pt) else {
            return false;
        };
        if !hit.isDescendantOf(view) {
            return false;
        }
    }
    let pt = view.convertPoint_fromView(win_pt, None);
    let vis = view.visibleRect();
    pt.x >= vis.origin.x
        && pt.x < vis.origin.x + vis.size.width
        && pt.y >= vis.origin.y
        && pt.y < vis.origin.y + vis.size.height
}

pub fn table_hovered_row(table: &NSTableView) -> Option<isize> {
    if !is_pointer_in_view(table) {
        return None;
    }
    let window = table.window()?;
    let pt = table.convertPoint_fromView(window.mouseLocationOutsideOfEventStream(), None);
    let row = table.rowAtPoint(pt);
    (row >= 0).then_some(row)
}

pub fn increase_contrast() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldIncreaseContrast()
}

pub fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

pub fn rgba(r: f64, g: f64, b: f64, a: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a)
}

pub fn hex_color(hex: u32, alpha: f64) -> Retained<NSColor> {
    let r = ((hex >> 16) & 0xFF) as f64 / 255.0;
    let g = ((hex >> 8) & 0xFF) as f64 / 255.0;
    let b = (hex & 0xFF) as f64 / 255.0;
    rgba(r, g, b, alpha)
}

// warm off-white. every translucent overlay is this color at some alpha
pub fn tint(alpha: f64) -> Retained<NSColor> {
    hex_color(0xF4EFE8, alpha)
}

pub fn color_base() -> Retained<NSColor> {
    hex_color(0x0C0B0A, 1.0)
}

pub fn color_surface() -> Retained<NSColor> {
    hex_color(0x161412, 1.0)
}

pub fn color_elevated() -> Retained<NSColor> {
    hex_color(0x201D1A, 1.0)
}

pub fn color_highlight() -> Retained<NSColor> {
    hex_color(0x2B2723, 1.0)
}

pub fn color_dialog_bg() -> Retained<NSColor> {
    hex_color(0x221F1C, 1.0)
}

pub fn color_popover_bg() -> Retained<NSColor> {
    hex_color(0x26231F, 1.0)
}

pub fn color_tile_bg() -> Retained<NSColor> {
    hex_color(0x27231F, 1.0)
}

pub fn color_control_bg() -> Retained<NSColor> {
    hex_color(0x35302A, 1.0)
}

pub fn color_row_hover() -> Retained<NSColor> {
    if increase_contrast() { tint(0.11) } else { tint(0.07) }
}

pub fn color_row_selected() -> Retained<NSColor> {
    if increase_contrast() { tint(0.24) } else { tint(0.18) }
}

pub fn color_text() -> Retained<NSColor> {
    hex_color(0xF4EFE8, 1.0)
}

pub fn color_subdued() -> Retained<NSColor> {
    if increase_contrast() {
        hex_color(0xD6CEC4, 1.0)
    } else {
        hex_color(0xB3AA9F, 1.0)
    }
}

pub fn color_subdued_selected() -> Retained<NSColor> {
    hex_color(0xDCD4CA, 1.0)
}

pub fn color_muted() -> Retained<NSColor> {
    if increase_contrast() {
        hex_color(0xA69C91, 1.0)
    } else {
        hex_color(0x776E65, 1.0)
    }
}

pub fn color_divider() -> Retained<NSColor> {
    if increase_contrast() { tint(0.25) } else { tint(0.10) }
}

pub fn color_accent() -> Retained<NSColor> {
    hex_color(0xD9C29E, 1.0)
}

pub fn color_accent_fill() -> Retained<NSColor> {
    hex_color(0x8B6646, 1.0)
}

pub fn color_accent_fill_hover() -> Retained<NSColor> {
    hex_color(0x9A7352, 1.0)
}

pub fn color_accent_fill_disabled() -> Retained<NSColor> {
    hex_color(0x3E3128, 1.0)
}

pub fn color_on_accent() -> Retained<NSColor> {
    hex_color(0xF4EAD9, 1.0)
}

pub fn color_pill() -> Retained<NSColor> {
    hex_color(0xEEE6DA, 1.0)
}

pub fn color_pill_hover() -> Retained<NSColor> {
    hex_color(0xF8F2EA, 1.0)
}

pub fn color_on_pill() -> Retained<NSColor> {
    hex_color(0x1F1913, 1.0)
}

pub fn color_track() -> Retained<NSColor> {
    hex_color(0x4A443E, 1.0)
}

pub fn color_track_disabled() -> Retained<NSColor> {
    hex_color(0x2E2A26, 1.0)
}

pub fn color_inline_error_bg() -> Retained<NSColor> {
    hex_color(0x301C1A, 1.0)
}

pub fn color_inline_error_border() -> Retained<NSColor> {
    hex_color(0x733D38, 1.0)
}

pub fn color_inline_error_text() -> Retained<NSColor> {
    hex_color(0xFFB4AA, 1.0)
}

pub fn channel_avatar_color(seed: &str) -> Retained<NSColor> {
    const PALETTE: &[u32] = &[
        0x7A5C3E, 0x8A6A4A, 0x6B4E36, 0x5E6B4E, 0x7A4E44, 0x4E5A63, 0x6E5A6E,
    ];
    let mut hasher = DefaultHasher::new();
    seed.hash(&mut hasher);
    let idx = (hasher.finish() as usize) % PALETTE.len();
    hex_color(PALETTE[idx], 1.0)
}

fn bundled_font(postscript_name: &str, size: f64) -> Option<Retained<NSFont>> {
    NSFont::fontWithName_size(&NSString::from_str(postscript_name), size)
}

pub fn font_regular(size: f64) -> Retained<NSFont> {
    bundled_font("Inter-Regular", size).unwrap_or_else(|| NSFont::systemFontOfSize(size))
}

pub fn font_medium(size: f64) -> Retained<NSFont> {
    bundled_font("Inter-Medium", size)
        .unwrap_or_else(|| unsafe { NSFont::systemFontOfSize_weight(size, NSFontWeightMedium) })
}

pub fn font_semibold(size: f64) -> Retained<NSFont> {
    // inter display is drawn for 20 pt and up; the text cut looks loose at title sizes
    let name = if size >= 20.0 { "InterDisplay-SemiBold" } else { "Inter-SemiBold" };
    bundled_font(name, size)
        .unwrap_or_else(|| unsafe { NSFont::systemFontOfSize_weight(size, NSFontWeightSemibold) })
}

pub fn font_mono_digits(size: f64) -> Retained<NSFont> {
    let Some(base) = bundled_font("Inter-Regular", size) else {
        return unsafe { NSFont::monospacedDigitSystemFontOfSize_weight(size, NSFontWeightRegular) };
    };
    // kNumberSpacingType (6) / kMonospacedNumbersSelector (0) turns on tabular figures
    let setting: Retained<NSDictionary<NSFontDescriptorFeatureKey, AnyObject>> = unsafe {
        NSDictionary::from_retained_objects(
            &[NSFontFeatureTypeIdentifierKey, NSFontFeatureSelectorIdentifierKey],
            &[
                NSNumber::new_isize(6).into(),
                NSNumber::new_isize(0).into(),
            ],
        )
    };
    let settings = NSArray::from_retained_slice(&[setting]);
    let attrs: Retained<NSDictionary<NSFontDescriptorAttributeName, AnyObject>> = unsafe {
        NSDictionary::from_retained_objects(
            &[NSFontFeatureSettingsAttribute],
            &[settings.into()],
        )
    };
    let desc = unsafe { base.fontDescriptor().fontDescriptorByAddingAttributes(&attrs) };
    NSFont::fontWithDescriptor_size(&desc, size).unwrap_or(base)
}

pub fn symbol_image(name: &str, point_size: f64, weight: NSFontWeight) -> Option<Retained<NSImage>> {
    let ns_name = NSString::from_str(name);
    let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns_name, None)?;
    let cfg = NSImageSymbolConfiguration::configurationWithPointSize_weight(point_size, weight);
    let configured = img.imageWithSymbolConfiguration(&cfg)?;
    configured.setTemplate(true);
    Some(configured)
}

pub fn symbol_image_semibold(name: &str, point_size: f64) -> Option<Retained<NSImage>> {
    symbol_image(name, point_size, unsafe { NSFontWeightSemibold })
}

pub fn symbol_with_color(
    name: &str,
    point_size: f64,
    weight: NSFontWeight,
    color: &NSColor,
) -> Option<Retained<NSImage>> {
    let ns_name = NSString::from_str(name);
    let raw = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns_name, None)?;
    let cfg_size = NSImageSymbolConfiguration::configurationWithPointSize_weight(point_size, weight);
    let cfg_color = NSImageSymbolConfiguration::configurationWithHierarchicalColor(color);
    let combined = cfg_size.configurationByApplyingConfiguration(&cfg_color);
    raw.imageWithSymbolConfiguration(&combined)
}

pub fn format_duration(secs: Option<u64>) -> String {
    match secs {
        Some(total) => format_time_secs(total),
        None => "—".to_string(),
    }
}

pub fn format_time_f64(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".to_string();
    }
    format_time_secs(secs.floor() as u64)
}

pub fn format_time_secs(total: u64) -> String {
    let hours = total / 3600;
    let mins = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

pub fn format_accessible_duration(secs: u64) -> String {
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(if hours == 1 {
            "1 hour".to_string()
        } else {
            format!("{hours} hours")
        });
    }
    if mins > 0 {
        parts.push(if mins == 1 {
            "1 minute".to_string()
        } else {
            format!("{mins} minutes")
        });
    }
    if rem > 0 || parts.is_empty() {
        parts.push(if rem == 1 {
            "1 second".to_string()
        } else {
            format!("{rem} seconds")
        });
    }
    parts.join(" ")
}

pub fn make_label(
    mtm: MainThreadMarker,
    text: &str,
    font: &NSFont,
    color: &NSColor,
) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    label.setFont(Some(font));
    label.setTextColor(Some(color));
    label.setEditable(false);
    label.setSelectable(false);
    label.setBezeled(false);
    label.setDrawsBackground(false);
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    if let Some(cell) = label.cell() {
        let _: () = unsafe { msg_send![&*cell, setTruncatesLastVisibleLine: true] };
    }
    label
}

pub fn make_wrapping_label(
    mtm: MainThreadMarker,
    text: &str,
    font: &NSFont,
    color: &NSColor,
    alignment: NSTextAlignment,
) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    label.setFont(Some(font));
    label.setTextColor(Some(color));
    label.setEditable(false);
    label.setSelectable(false);
    label.setBezeled(false);
    label.setDrawsBackground(false);
    label.setAlignment(alignment);
    label
}

pub fn make_spinner(mtm: MainThreadMarker, size: NSControlSize) -> Retained<NSProgressIndicator> {
    let spinner = NSProgressIndicator::new(mtm);
    spinner.setStyle(NSProgressIndicatorStyle::Spinning);
    spinner.setControlSize(size);
    spinner.setIndeterminate(true);
    spinner.setDisplayedWhenStopped(false);
    spinner
}

pub struct SurfaceViewIvars {
    bg: RefCell<Option<Retained<NSColor>>>,
    border: RefCell<Option<Retained<NSColor>>>,
    border_width: Cell<f64>,
    radius: Cell<f64>,
    focus_ring: Cell<bool>,
    blocks_drag: Cell<bool>,
    on_mouse_down: RefCell<Option<Box<dyn Fn()>>>,
}

impl Default for SurfaceViewIvars {
    fn default() -> Self {
        Self {
            bg: RefCell::new(None),
            border: RefCell::new(None),
            border_width: Cell::new(0.0),
            radius: Cell::new(0.0),
            focus_ring: Cell::new(false),
            blocks_drag: Cell::new(true),
            on_mouse_down: RefCell::new(None),
        }
    }
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SurfaceViewIvars]
    pub struct SurfaceView;

    impl SurfaceView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            !self.ivars().blocks_drag.get()
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &objc2_app_kit::NSEvent) {
            if let Some(cb) = self.ivars().on_mouse_down.borrow().as_ref() {
                cb();
                return;
            }
            if !self.ivars().blocks_drag.get() {
                if let Some(win) = self.window() {
                    win.performWindowDragWithEvent(event);
                    return;
                }
            }
            let _: () = unsafe { msg_send![super(self), mouseDown: event] };
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let bounds = self.bounds();
            let radius = self.ivars().radius.get();
            let path = if radius > 0.0 {
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius)
            } else {
                NSBezierPath::bezierPathWithRect(bounds)
            };
            if let Some(bg) = self.ivars().bg.borrow().as_ref() {
                bg.setFill();
                path.fill();
            }
            let bw = self.ivars().border_width.get();
            if bw > 0.0 {
                if let Some(border) = self.ivars().border.borrow().as_ref() {
                    border.setStroke();
                    let inset = inset_rect(bounds, bw * 0.5, bw * 0.5);
                    let bpath = if radius > 0.0 {
                        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                            inset,
                            (radius - bw * 0.5).max(0.0),
                            (radius - bw * 0.5).max(0.0),
                        )
                    } else {
                        NSBezierPath::bezierPathWithRect(inset)
                    };
                    bpath.setLineWidth(bw);
                    bpath.stroke();
                }
            }
            if self.ivars().focus_ring.get() {
                color_text().setStroke();
                let inset = inset_rect(bounds, 1.0, 1.0);
                let r = (radius - 1.0).max(0.0);
                let fpath = if r > 0.0 {
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inset, r, r)
                } else {
                    NSBezierPath::bezierPathWithRect(inset)
                };
                fpath.setLineWidth(2.0);
                fpath.stroke();
            }
        }
    }
);

impl SurfaceView {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SurfaceViewIvars::default());
        let view: Retained<Self> =
            unsafe { msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::ZERO)] };
        view.setWantsLayer(true);
        view
    }

    pub fn set_background(&self, color: Option<Retained<NSColor>>) {
        *self.ivars().bg.borrow_mut() = color;
        self.setNeedsDisplay(true);
    }

    pub fn set_corner_radius(&self, radius: f64) {
        self.ivars().radius.set(radius);
        self.setNeedsDisplay(true);
    }

    pub fn set_border(&self, color: Option<Retained<NSColor>>, width: f64) {
        *self.ivars().border.borrow_mut() = color;
        self.ivars().border_width.set(width);
        self.setNeedsDisplay(true);
    }

    pub fn set_focus_ring(&self, active: bool) {
        if self.ivars().focus_ring.get() != active {
            self.ivars().focus_ring.set(active);
            self.setNeedsDisplay(true);
        }
    }

    pub fn set_blocks_window_drag(&self, blocks: bool) {
        self.ivars().blocks_drag.set(blocks);
    }

    pub fn set_on_mouse_down(&self, cb: Option<Box<dyn Fn()>>) {
        *self.ivars().on_mouse_down.borrow_mut() = cb;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonStyle {
    SolidPill,
    OutlinedPill,
    RoundIcon,
    RoundOutlined,
    AccentCircle,
    SolidCircle,
    Text,
    Avatar,
}

pub struct ActionButtonIvars {
    style: Cell<ButtonStyle>,
    hovered: Cell<bool>,
    has_active_dot: Cell<bool>,
    is_accent_active: Cell<bool>,
    is_loading: Cell<bool>,
    symbol_name: RefCell<Option<String>>,
    symbol_size: Cell<f64>,
    avatar_bg: RefCell<Option<Retained<NSColor>>>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    on_click: RefCell<Option<Box<dyn Fn()>>>,
}

impl Default for ActionButtonIvars {
    fn default() -> Self {
        Self {
            style: Cell::new(ButtonStyle::RoundIcon),
            hovered: Cell::new(false),
            has_active_dot: Cell::new(false),
            is_accent_active: Cell::new(false),
            is_loading: Cell::new(false),
            symbol_name: RefCell::new(None),
            symbol_size: Cell::new(16.0),
            avatar_bg: RefCell::new(None),
            tracking_area: RefCell::new(None),
            on_click: RefCell::new(None),
        }
    }
}

define_class!(
    #[unsafe(super(NSButton, objc2_app_kit::NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ActionButtonIvars]
    pub struct ActionButton;

    impl ActionButton {
        #[unsafe(method(handleClick:))]
        fn handle_click(&self, _sender: Option<&NSObject>) {
            if !self.isEnabled() {
                return;
            }
            if let Some(cb) = self.ivars().on_click.borrow().as_ref() {
                cb();
            }
        }

        // A focused button would otherwise take Space for itself and skip the Play/Pause menu item.
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &objc2_app_kit::NSEvent) {
            let is_space = event
                .charactersIgnoringModifiers()
                .is_some_and(|c| c.to_string() == " ");
            if is_space {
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
        fn mouse_entered(&self, _event: &objc2_app_kit::NSEvent) {
            self.ivars().hovered.set(true);
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &objc2_app_kit::NSEvent) {
            self.ivars().hovered.set(false);
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring_mask(&self) {
            let bounds = self.bounds();
            let radius = match self.ivars().style.get() {
                ButtonStyle::RoundIcon
                | ButtonStyle::RoundOutlined
                | ButtonStyle::AccentCircle
                | ButtonStyle::SolidCircle
                | ButtonStyle::Avatar => bounds.size.height * 0.5,
                ButtonStyle::SolidPill | ButtonStyle::OutlinedPill => bounds.size.height * 0.5,
                ButtonStyle::Text => 6.0,
            };
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius);
            path.fill();
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let bounds = self.bounds();
            let enabled = self.isEnabled();
            let hovered = self.ivars().hovered.get() && enabled;
            let style = self.ivars().style.get();
            let radius = match style {
                ButtonStyle::Text => 6.0,
                _ => bounds.size.height * 0.5,
            };
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius);

            match style {
                ButtonStyle::SolidPill => {
                    let bg = if !enabled {
                        hex_color(0xEEE6DA, 0.35)
                    } else if hovered {
                        color_pill_hover()
                    } else {
                        color_pill()
                    };
                    bg.setFill();
                    path.fill();
                }
                ButtonStyle::OutlinedPill => {
                    if hovered {
                        tint(0.08).setFill();
                        path.fill();
                    }
                    let stroke = if hovered {
                        color_text()
                    } else {
                        color_muted()
                    };
                    stroke.setStroke();
                    let inset = inset_rect(bounds, 0.75, 0.75);
                    let r = (inset.size.height * 0.5).max(0.0);
                    let bpath = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inset, r, r);
                    bpath.setLineWidth(1.5);
                    bpath.stroke();
                }
                ButtonStyle::RoundIcon => {
                    if hovered {
                        color_highlight().setFill();
                        path.fill();
                    }
                }
                ButtonStyle::RoundOutlined => {
                    if hovered {
                        tint(0.12).setFill();
                        path.fill();
                    }
                    let stroke = if !enabled {
                        color_muted()
                    } else if hovered {
                        color_text()
                    } else {
                        color_subdued()
                    };
                    stroke.setStroke();
                    let inset = inset_rect(bounds, 0.75, 0.75);
                    let r = (inset.size.height * 0.5).max(0.0);
                    let bpath = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inset, r, r);
                    bpath.setLineWidth(1.25);
                    bpath.stroke();
                }
                ButtonStyle::AccentCircle => {
                    let bg = if !enabled {
                        color_accent_fill_disabled()
                    } else if hovered {
                        color_accent_fill_hover()
                    } else {
                        color_accent_fill()
                    };
                    bg.setFill();
                    path.fill();
                }
                ButtonStyle::SolidCircle => {
                    let bg = if !enabled {
                        color_muted()
                    } else if hovered {
                        color_pill_hover()
                    } else {
                        color_pill()
                    };
                    bg.setFill();
                    path.fill();
                }
                ButtonStyle::Text => {
                    if hovered {
                        tint(0.08).setFill();
                        path.fill();
                    }
                }
                ButtonStyle::Avatar => {
                    let bg = self
                        .ivars()
                        .avatar_bg
                        .borrow()
                        .clone()
                        .unwrap_or_else(|| hex_color(0x7A5C3E, 1.0));
                    bg.setFill();
                    path.fill();
                    if hovered {
                        tint(0.15).setFill();
                        path.fill();
                    }
                }
            }

            // Content: either symbol or title text
            let fg = match style {
                ButtonStyle::SolidPill | ButtonStyle::SolidCircle => color_on_pill(),
                ButtonStyle::AccentCircle => {
                    if enabled { color_on_accent() } else { color_muted() }
                }
                ButtonStyle::OutlinedPill | ButtonStyle::Text => {
                    if !enabled {
                        color_muted()
                    } else if hovered {
                        color_text()
                    } else {
                        color_subdued()
                    }
                }
                ButtonStyle::RoundIcon | ButtonStyle::RoundOutlined => {
                    if !enabled {
                        color_muted()
                    } else if self.ivars().is_accent_active.get() {
                        color_accent()
                    } else if hovered {
                        color_text()
                    } else {
                        color_subdued()
                    }
                }
                ButtonStyle::Avatar => color_text(),
            };

            if self.ivars().is_loading.get() {
                // Draw subtle ring spinner or dots
                let r = (bounds.size.width.min(bounds.size.height) * 0.24).max(5.0);
                let center = NSPoint::new(bounds.size.width * 0.5, bounds.size.height * 0.5);
                let ring = NSBezierPath::bezierPath();
                ring.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle(
                    center, r, 0.0, 270.0,
                );
                fg.setStroke();
                ring.setLineWidth(2.0);
                ring.stroke();
            } else if let Some(sym) = self.ivars().symbol_name.borrow().as_ref() {
                let pt = self.ivars().symbol_size.get();
                let weight = unsafe { NSFontWeightSemibold };
                if let Some(img) = symbol_with_color(sym, pt, weight, &fg) {
                    let sz = img.size();
                    let optical_x = if sym == "play.fill"
                        && matches!(
                            style,
                            ButtonStyle::SolidCircle
                                | ButtonStyle::AccentCircle
                                | ButtonStyle::RoundIcon
                        ) {
                        (bounds.size.width * 0.03).clamp(0.75, 1.5)
                    } else {
                        0.0
                    };
                    let dx = (bounds.size.width - sz.width) * 0.5 + optical_x;
                    let dy = (bounds.size.height - sz.height) * 0.5;
                    let rect = NSRect::new(NSPoint::new(dx, dy), sz);
                    unsafe {
                        img.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                            rect,
                            NSRect::ZERO,
                            NSCompositingOperation::SourceOver,
                            1.0,
                            true,
                            None,
                        );
                    }
                }
            } else {
                let ns_text = self.title();
                if ns_text.length() != 0 {
                    let font = title_font(style);
                    let attrs = make_text_attrs(&font, &fg);
                    let measured: NSSize =
                        unsafe { msg_send![&*ns_text, sizeWithAttributes: &*attrs] };
                    let y = if style == ButtonStyle::Avatar {
                        (bounds.size.height * 0.5 - font.ascender() + font.capHeight() * 0.5)
                            .round()
                            .max(0.0)
                    } else {
                        ((bounds.size.height - measured.height) * 0.5)
                            .round()
                            .max(0.0)
                    };
                    let inset_x = if style == ButtonStyle::Avatar { 0.0 } else { 4.0 };
                    let draw_rect = NSRect::new(
                        NSPoint::new(inset_x, y),
                        NSSize::new(
                            (bounds.size.width - inset_x * 2.0).max(0.0),
                            measured.height.ceil(),
                        ),
                    );
                    let _: () = unsafe {
                        msg_send![&*ns_text, drawInRect: draw_rect, withAttributes: &*attrs]
                    };
                }
            }

            if self.ivars().has_active_dot.get() {
                color_accent().setFill();
                let dot_rect = NSRect::new(
                    NSPoint::new(
                        (bounds.size.width - 4.0) * 0.5,
                        (bounds.size.height - 5.0).max(0.0),
                    ),
                    NSSize::new(4.0, 4.0),
                );
                NSBezierPath::bezierPathWithOvalInRect(dot_rect).fill();
            }
        }
    }
);

fn title_font(style: ButtonStyle) -> Retained<NSFont> {
    match style {
        ButtonStyle::SolidPill | ButtonStyle::OutlinedPill => font_semibold(12.5),
        ButtonStyle::Avatar => font_semibold(14.0),
        ButtonStyle::Text => font_medium(12.5),
        _ => font_semibold(13.0),
    }
}

fn make_text_attrs(
    font: &NSFont,
    color: &NSColor,
) -> Retained<objc2_foundation::NSDictionary<objc2_foundation::NSAttributedStringKey, objc2::runtime::AnyObject>> {
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{
        NSFontAttributeName, NSForegroundColorAttributeName, NSMutableParagraphStyle,
        NSParagraphStyleAttributeName,
    };
    use objc2_foundation::NSDictionary;
    let para = NSMutableParagraphStyle::new();
    para.setAlignment(NSTextAlignment::Center);
    para.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    unsafe {
        let keys: [&objc2_foundation::NSAttributedStringKey; 3] = [
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSParagraphStyleAttributeName,
        ];
        let font_obj: &AnyObject = &*(font as *const NSFont as *const AnyObject);
        let color_obj: &AnyObject = &*(color as *const NSColor as *const AnyObject);
        let para_obj: &AnyObject = &*(&*para as *const NSMutableParagraphStyle as *const AnyObject);
        let vals: [&AnyObject; 3] = [font_obj, color_obj, para_obj];
        NSDictionary::from_slices(&keys, &vals)
    }
}

impl ActionButton {
    pub fn new(mtm: MainThreadMarker, style: ButtonStyle) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ActionButtonIvars::default());
        let btn: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(32.0, 32.0))]
        };
        btn.ivars().style.set(style);
        btn.setBordered(false);
        btn.setTitle(objc2_foundation::ns_string!(""));
        btn.setFocusRingType(NSFocusRingType::Exterior);
        unsafe {
            btn.setTarget(Some(&btn));
            btn.setAction(Some(sel!(handleClick:)));
        }
        btn
    }

    pub fn set_style(&self, style: ButtonStyle) {
        self.ivars().style.set(style);
        NSView::setNeedsDisplay(self, true);
    }

    pub fn set_label_text(&self, text: &str) {
        let title = NSString::from_str(text);
        self.setTitle(&title);
        *self.ivars().symbol_name.borrow_mut() = None;
        self.setAccessibilityLabel(Some(&title));
        NSView::setNeedsDisplay(self, true);
    }

    /// width of the title text plus the 4 pt inset on each side
    pub fn fitting_width(&self) -> f64 {
        let text = self.title();
        let attrs = make_text_attrs(&title_font(self.ivars().style.get()), &color_text());
        let measured: NSSize = unsafe { msg_send![&*text, sizeWithAttributes: &*attrs] };
        measured.width.ceil() + 8.0
    }

    pub fn set_symbol(&self, symbol: &str, point_size: f64, ax_label: &str) {
        *self.ivars().symbol_name.borrow_mut() = Some(symbol.to_string());
        self.ivars().symbol_size.set(point_size);
        self.setTitle(objc2_foundation::ns_string!(""));
        self.setAccessibilityLabel(Some(&NSString::from_str(ax_label)));
        self.setToolTip(Some(&NSString::from_str(ax_label)));
        NSView::setNeedsDisplay(self, true);
    }

    pub fn set_active_accent(&self, active: bool, show_dot: bool) {
        self.ivars().is_accent_active.set(active);
        self.ivars().has_active_dot.set(show_dot);
        NSView::setNeedsDisplay(self, true);
    }

    pub fn set_loading(&self, loading: bool) {
        if self.ivars().is_loading.get() != loading {
            self.ivars().is_loading.set(loading);
            NSView::setNeedsDisplay(self, true);
        }
    }

    pub fn set_avatar_color(&self, color: Retained<NSColor>) {
        *self.ivars().avatar_bg.borrow_mut() = Some(color);
        NSView::setNeedsDisplay(self, true);
    }

    pub fn set_on_click(&self, cb: impl Fn() + 'static) {
        *self.ivars().on_click.borrow_mut() = Some(Box::new(cb));
    }

    pub fn clear_hover(&self) {
        if self.ivars().hovered.replace(false) {
            NSView::setNeedsDisplay(self, true);
        }
    }
}

const EQ_SIZE: f64 = 16.0;
const EQ_BAR_WIDTH: f64 = 2.5;
const EQ_BAR_GAP: f64 = 2.0;
const EQ_BAR_INSET: f64 = 2.0;
const EQ_BAR_OFFSETS: [f64; 3] = [0.0, 2.1, 4.2];
const EQ_PAUSED: [f64; 3] = [0.45, 0.85, 0.60];
const EQ_STEPS: usize = 18;
const EQ_STEP_SECS: f64 = 0.12;

/// Bar height as a fraction of the tallest bar, sampled over one full cycle.
fn eq_heights(offset: f64) -> [f64; EQ_STEPS] {
    std::array::from_fn(|i| {
        let phase = std::f64::consts::TAU * i as f64 / EQ_STEPS as f64;
        0.35 + 0.65 * ((phase + offset).sin() * 0.5 + 0.5)
    })
}

fn eq_bar_height(frac: f64) -> f64 {
    (EQ_SIZE - 2.0 * EQ_BAR_INSET) * frac
}

fn eq_animation(offset: f64) -> Retained<CAKeyframeAnimation> {
    let values: Vec<Retained<AnyObject>> = eq_heights(offset)
        .iter()
        .map(|frac| NSNumber::new_f64(eq_bar_height(*frac)).into())
        .collect();
    let anim = CAKeyframeAnimation::animationWithKeyPath(Some(ns_string!("bounds.size.height")));
    unsafe { anim.setValues(Some(&NSArray::from_retained_slice(&values))) };
    // Discrete steps let WindowServer composite about 8 times a second instead of every frame.
    anim.setCalculationMode(unsafe { kCAAnimationDiscrete });
    anim.setDuration(EQ_STEP_SECS * EQ_STEPS as f64);
    anim.setRepeatCount(f32::INFINITY);
    anim
}

fn without_implicit_actions(f: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    f();
    CATransaction::commit();
}

pub struct EqualizerViewIvars {
    playing: Cell<bool>,
    bars: [Retained<CALayer>; 3],
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = EqualizerViewIvars]
    pub struct EqualizerView;

    impl EqualizerView {
        // Core Animation drops animations from layers that leave the window.
        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
            self.sync();
        }

        #[unsafe(method(viewDidHide))]
        fn view_did_hide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidHide] };
            self.sync();
        }

        #[unsafe(method(viewDidUnhide))]
        fn view_did_unhide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidUnhide] };
            self.sync();
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            if !reduce_motion() {
                return;
            }
            let bounds = self.bounds();
            if let Some(img) = symbol_with_color(
                "speaker.wave.2.fill",
                11.0,
                unsafe { NSFontWeightSemibold },
                &color_accent(),
            ) {
                let sz = img.size();
                let dx = (bounds.size.width - sz.width) * 0.5;
                let dy = (bounds.size.height - sz.height) * 0.5;
                img.drawInRect(NSRect::new(NSPoint::new(dx, dy), sz));
            }
        }
    }
);

impl EqualizerView {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let accent = color_accent().CGColor();
        let left = (EQ_SIZE - EQ_BAR_WIDTH * 3.0 - EQ_BAR_GAP * 2.0) * 0.5;
        let bars = std::array::from_fn(|i| {
            let bar = CALayer::new();
            bar.setAnchorPoint(NSPoint::ZERO);
            bar.setPosition(NSPoint::new(left + i as f64 * (EQ_BAR_WIDTH + EQ_BAR_GAP), EQ_BAR_INSET));
            bar.setBounds(NSRect::new(
                NSPoint::ZERO,
                NSSize::new(EQ_BAR_WIDTH, eq_bar_height(EQ_PAUSED[i])),
            ));
            bar.setCornerRadius(1.0);
            bar.setBackgroundColor(Some(&accent));
            bar
        });
        let this = Self::alloc(mtm).set_ivars(EqualizerViewIvars { playing: Cell::new(false), bars });
        let view: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(EQ_SIZE, EQ_SIZE))]
        };
        view.setAccessibilityElement(false);
        view.setWantsLayer(true);
        if let Some(root) = view.layer() {
            for bar in &view.ivars().bars {
                root.addSublayer(bar);
            }
        }
        view
    }

    pub fn set_playing(&self, playing: bool) {
        self.ivars().playing.set(playing);
        self.sync();
    }

    fn sync(&self) {
        let still = reduce_motion();
        let animate = self.ivars().playing.get()
            && !still
            && !self.isHiddenOrHasHiddenAncestor()
            && self.window().is_some();
        let key = ns_string!("height");
        without_implicit_actions(|| {
            for (bar, offset) in self.ivars().bars.iter().zip(EQ_BAR_OFFSETS) {
                bar.setHidden(still);
                if !animate {
                    bar.removeAnimationForKey(key);
                } else if unsafe { bar.animationForKey(key) }.is_none() {
                    bar.addAnimation_forKey(&eq_animation(offset), Some(key));
                }
            }
        });
        self.setNeedsDisplay(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equalizer_heights_stay_in_range_and_wrap_without_a_jump() {
        // The steepest the sine can move in one step.
        let max_step = 0.325 * std::f64::consts::TAU / EQ_STEPS as f64;
        for offset in EQ_BAR_OFFSETS {
            let heights = eq_heights(offset);
            for (i, height) in heights.iter().enumerate() {
                let next = heights[(i + 1) % EQ_STEPS];
                assert!((0.35..=1.0).contains(height));
                assert!((next - height).abs() <= max_step);
            }
        }
    }
}
