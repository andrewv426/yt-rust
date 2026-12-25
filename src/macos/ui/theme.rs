use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceNameAccessibilityHighContrastAqua,
    NSAppearanceNameAccessibilityHighContrastDarkAqua, NSAppearanceNameAqua,
    NSAppearanceNameDarkAqua, NSBezierPath, NSButton, NSColor,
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

const INK_DARK: u32 = 0xEDECE9;
const INK_LIGHT: u32 = 0x171715;

#[derive(Clone, Copy)]
struct Token {
    dark: (u32, f64),
    light: (u32, f64),
    dark_hc: (u32, f64),
    light_hc: (u32, f64),
}

impl Token {
    const fn pair(dark: (u32, f64), light: (u32, f64)) -> Self {
        Self { dark, light, dark_hc: dark, light_hc: light }
    }

    const fn pick(self, is_dark: bool, is_hc: bool) -> (u32, f64) {
        match (is_dark, is_hc) {
            (true, true) => self.dark_hc,
            (true, false) => self.dark,
            (false, true) => self.light_hc,
            (false, false) => self.light,
        }
    }
}

const CANVAS: Token = Token::pair((0x0F0F0E, 1.0), (0xFBFBF9, 1.0));
const RAISED: Token = Token::pair((0x1B1B19, 1.0), (0xFFFFFF, 1.0));
const INK: Token = Token::pair((INK_DARK, 1.0), (INK_LIGHT, 1.0));
const INK2: Token = Token {
    dark: (0x9B9992, 1.0),
    light: (0x5F5D57, 1.0),
    dark_hc: (INK_DARK, 1.0),
    light_hc: (INK_LIGHT, 1.0),
};
const INK3: Token = Token::pair((0x66645E, 1.0), (0x98968F, 1.0));
const HAIRLINE: Token = Token {
    dark: (INK_DARK, 0.10),
    light: (INK_LIGHT, 0.11),
    dark_hc: (INK_DARK, 0.30),
    light_hc: (INK_LIGHT, 0.30),
};
const HOVER: Token = Token::pair((INK_DARK, 0.055), (INK_LIGHT, 0.045));
const SELECTION: Token = Token::pair((INK_DARK, 0.12), (INK_LIGHT, 0.09));

fn dynamic_token(token: Token) -> Retained<NSColor> {
    let provider = RcBlock::new(move |look: NonNull<NSAppearance>| -> NonNull<NSColor> {
        let (aqua, dark_aqua, hc_aqua, hc_dark_aqua) = unsafe {
            (
                NSAppearanceNameAqua,
                NSAppearanceNameDarkAqua,
                NSAppearanceNameAccessibilityHighContrastAqua,
                NSAppearanceNameAccessibilityHighContrastDarkAqua,
            )
        };
        let names = NSArray::from_slice(&[aqua, dark_aqua, hc_aqua, hc_dark_aqua]);
        let best = unsafe { look.as_ref() }.bestMatchFromAppearancesWithNames(&names);
        let is_dark = best
            .as_deref()
            .is_some_and(|n| n == dark_aqua || n == hc_dark_aqua);
        let is_hc = best
            .as_deref()
            .is_some_and(|n| n == hc_aqua || n == hc_dark_aqua)
            || increase_contrast();
        let (hex, alpha) = token.pick(is_dark, is_hc);
        NonNull::new(Retained::autorelease_ptr(hex_color(hex, alpha))).unwrap()
    });
    unsafe { NSColor::colorWithName_dynamicProvider(None, &provider) }
}

pub fn canvas() -> Retained<NSColor> {
    dynamic_token(CANVAS)
}

pub fn raised() -> Retained<NSColor> {
    dynamic_token(RAISED)
}

pub fn ink() -> Retained<NSColor> {
    dynamic_token(INK)
}

pub fn ink2() -> Retained<NSColor> {
    dynamic_token(INK2)
}

pub fn ink3() -> Retained<NSColor> {
    dynamic_token(INK3)
}

pub fn hairline() -> Retained<NSColor> {
    dynamic_token(HAIRLINE)
}

pub fn hover() -> Retained<NSColor> {
    dynamic_token(HOVER)
}

pub fn selection() -> Retained<NSColor> {
    dynamic_token(SELECTION)
}

// dynamic ink at the given alpha for translucent overlays
pub fn tint(alpha: f64) -> Retained<NSColor> {
    dynamic_token(Token::pair((INK_DARK, alpha), (INK_LIGHT, alpha)))
}

pub fn color_base() -> Retained<NSColor> {
    canvas()
}

pub fn color_surface() -> Retained<NSColor> {
    canvas()
}

pub fn color_elevated() -> Retained<NSColor> {
    raised()
}

pub fn color_highlight() -> Retained<NSColor> {
    hover()
}

pub fn color_dialog_bg() -> Retained<NSColor> {
    raised()
}

pub fn color_popover_bg() -> Retained<NSColor> {
    raised()
}

pub fn color_tile_bg() -> Retained<NSColor> {
    hover()
}

pub fn color_control_bg() -> Retained<NSColor> {
    hover()
}

pub fn color_row_hover() -> Retained<NSColor> {
    hover()
}

pub fn color_row_selected() -> Retained<NSColor> {
    selection()
}

pub fn color_text() -> Retained<NSColor> {
    ink()
}

pub fn color_subdued() -> Retained<NSColor> {
    ink2()
}

pub fn color_subdued_selected() -> Retained<NSColor> {
    ink2()
}

pub fn color_muted() -> Retained<NSColor> {
    ink3()
}

pub fn color_divider() -> Retained<NSColor> {
    hairline()
}

pub fn color_accent() -> Retained<NSColor> {
    ink()
}

pub fn color_accent_fill() -> Retained<NSColor> {
    ink()
}

pub fn color_accent_fill_hover() -> Retained<NSColor> {
    ink()
}

pub fn color_accent_fill_disabled() -> Retained<NSColor> {
    ink()
}

pub fn color_on_accent() -> Retained<NSColor> {
    canvas()
}

pub fn color_pill() -> Retained<NSColor> {
    ink()
}

pub fn color_pill_hover() -> Retained<NSColor> {
    tint(0.88)
}

pub fn color_on_pill() -> Retained<NSColor> {
    canvas()
}

pub fn color_track() -> Retained<NSColor> {
    hairline()
}

pub fn color_track_disabled() -> Retained<NSColor> {
    hover()
}

pub fn color_inline_error_bg() -> Retained<NSColor> {
    hover()
}

pub fn color_inline_error_border() -> Retained<NSColor> {
    hairline()
}

pub fn color_inline_error_text() -> Retained<NSColor> {
    ink()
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
    primary_text: Cell<bool>,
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
            primary_text: Cell::new(false),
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
            let pressed = enabled && self.cell().is_some_and(|c| c.isHighlighted());
            let style = self.ivars().style.get();
            let radius = match style {
                ButtonStyle::Text => 6.0,
                _ => bounds.size.height * 0.5,
            };
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius);

            match style {
                ButtonStyle::SolidPill | ButtonStyle::SolidCircle | ButtonStyle::AccentCircle => {
                    let bg = if !enabled {
                        selection()
                    } else if pressed {
                        tint(0.78)
                    } else if hovered {
                        color_pill_hover()
                    } else {
                        ink()
                    };
                    bg.setFill();
                    path.fill();
                }
                ButtonStyle::OutlinedPill => {
                    if hovered {
                        hover().setFill();
                        path.fill();
                    }
                    let stroke = if hovered { ink() } else { ink3() };
                    stroke.setStroke();
                    let inset = inset_rect(bounds, 0.75, 0.75);
                    let r = (inset.size.height * 0.5).max(0.0);
                    let bpath = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inset, r, r);
                    bpath.setLineWidth(1.5);
                    bpath.stroke();
                }
                ButtonStyle::RoundIcon => {
                    if hovered {
                        hover().setFill();
                        path.fill();
                    }
                }
                ButtonStyle::RoundOutlined => {
                    if hovered {
                        selection().setFill();
                        path.fill();
                    }
                    let stroke = if !enabled {
                        ink3()
                    } else if hovered {
                        ink()
                    } else {
                        ink2()
                    };
                    stroke.setStroke();
                    let inset = inset_rect(bounds, 0.75, 0.75);
                    let r = (inset.size.height * 0.5).max(0.0);
                    let bpath = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inset, r, r);
                    bpath.setLineWidth(1.25);
                    bpath.stroke();
                }
                ButtonStyle::Text => {
                    if hovered {
                        hover().setFill();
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
                        hex_color(INK_DARK, 0.15).setFill();
                        path.fill();
                    }
                }
            }

            // Content: either symbol or title text
            let fg = match style {
                ButtonStyle::SolidPill | ButtonStyle::SolidCircle | ButtonStyle::AccentCircle => {
                    if enabled { canvas() } else { ink2() }
                }
                ButtonStyle::Text => {
                    if !enabled {
                        ink3()
                    } else if hovered || self.ivars().primary_text.get() {
                        ink()
                    } else {
                        ink2()
                    }
                }
                ButtonStyle::OutlinedPill => {
                    if !enabled {
                        ink3()
                    } else if hovered {
                        ink()
                    } else {
                        ink2()
                    }
                }
                ButtonStyle::RoundIcon | ButtonStyle::RoundOutlined => {
                    if !enabled {
                        ink3()
                    } else if self.ivars().is_accent_active.get() {
                        color_accent()
                    } else if hovered {
                        ink()
                    } else {
                        ink2()
                    }
                }
                //avatars stay dark in both appearances
                ButtonStyle::Avatar => hex_color(INK_DARK, 1.0),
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

    pub fn set_primary_text(&self, primary: bool) {
        if self.ivars().primary_text.replace(primary) != primary {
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
    use objc2_app_kit::{NSAppearanceName, NSColorSpace};

    fn resolve_srgb(color: &NSColor, name: &NSAppearanceName) -> (f64, f64, f64, f64) {
        let appearance = NSAppearance::appearanceNamed(name).expect("named appearance");
        let resolved: RefCell<Option<Retained<NSColor>>> = RefCell::new(None);
        let block = block2::StackBlock::new(|| {
            *resolved.borrow_mut() = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace());
        });
        appearance.performAsCurrentDrawingAppearance(&block);
        let srgb = resolved.into_inner().expect("srgb conversion");
        (
            srgb.redComponent(),
            srgb.greenComponent(),
            srgb.blueComponent(),
            srgb.alphaComponent(),
        )
    }

    fn assert_hex_alpha(got: (f64, f64, f64, f64), hex: u32, alpha: f64, label: &str) {
        let r = ((hex >> 16) & 0xFF) as f64 / 255.0;
        let g = ((hex >> 8) & 0xFF) as f64 / 255.0;
        let b = (hex & 0xFF) as f64 / 255.0;
        let eps = 1e-4;
        assert!(
            (got.0 - r).abs() < eps
                && (got.1 - g).abs() < eps
                && (got.2 - b).abs() < eps
                && (got.3 - alpha).abs() < eps,
            "{label}: expected ({r:.4}, {g:.4}, {b:.4}, {alpha:.4}), got {got:?}"
        );
    }

    #[test]
    fn tokens_resolve_for_dark_and_light() {
        let dark = unsafe { NSAppearanceNameDarkAqua };
        let light = unsafe { NSAppearanceNameAqua };
        let cases = [
            ("canvas", canvas(), (0x0F0F0E, 1.0), (0xFBFBF9, 1.0)),
            ("raised", raised(), (0x1B1B19, 1.0), (0xFFFFFF, 1.0)),
            ("ink", ink(), (0xEDECE9, 1.0), (0x171715, 1.0)),
            ("ink2", ink2(), (0x9B9992, 1.0), (0x5F5D57, 1.0)),
            ("ink3", ink3(), (0x66645E, 1.0), (0x98968F, 1.0)),
            ("hairline", hairline(), (0xEDECE9, 0.10), (0x171715, 0.11)),
            ("hover", hover(), (0xEDECE9, 0.055), (0x171715, 0.045)),
            ("selection", selection(), (0xEDECE9, 0.12), (0x171715, 0.09)),
        ];
        for (name, color, d, l) in cases {
            assert_hex_alpha(resolve_srgb(&color, dark), d.0, d.1, &format!("{name} dark"));
            assert_hex_alpha(resolve_srgb(&color, light), l.0, l.1, &format!("{name} light"));
        }
    }

    #[test]
    fn tokens_respect_increase_contrast() {
        // appearanceNamed maps the high-contrast names back to aqua/darkaqua when the os setting is off
        assert_eq!(INK2.pick(true, true), (0xEDECE9, 1.0));
        assert_eq!(INK2.pick(false, true), (0x171715, 1.0));
        assert_eq!(HAIRLINE.pick(true, true), (0xEDECE9, 0.30));
        assert_eq!(HAIRLINE.pick(false, true), (0x171715, 0.30));
        for token in [CANVAS, RAISED, INK, INK3, HOVER, SELECTION] {
            assert_eq!(token.pick(true, true), token.pick(true, false));
            assert_eq!(token.pick(false, true), token.pick(false, false));
        }
    }

    #[test]
    fn legacy_aliases_map_to_expected_tokens() {
        for look in unsafe { [NSAppearanceNameDarkAqua, NSAppearanceNameAqua] } {
            let c = resolve_srgb(&canvas(), look);
            let r = resolve_srgb(&raised(), look);
            let i = resolve_srgb(&ink(), look);
            let i2 = resolve_srgb(&ink2(), look);
            let i3 = resolve_srgb(&ink3(), look);
            let h = resolve_srgb(&hairline(), look);
            let hv = resolve_srgb(&hover(), look);
            let s = resolve_srgb(&selection(), look);

            assert_eq!(resolve_srgb(&color_base(), look), c);
            assert_eq!(resolve_srgb(&color_surface(), look), c);
            assert_eq!(resolve_srgb(&color_elevated(), look), r);
            assert_eq!(resolve_srgb(&color_dialog_bg(), look), r);
            assert_eq!(resolve_srgb(&color_popover_bg(), look), r);
            assert_eq!(resolve_srgb(&color_highlight(), look), hv);
            assert_eq!(resolve_srgb(&color_tile_bg(), look), hv);
            assert_eq!(resolve_srgb(&color_control_bg(), look), hv);
            assert_eq!(resolve_srgb(&color_row_hover(), look), hv);
            assert_eq!(resolve_srgb(&color_row_selected(), look), s);
            assert_eq!(resolve_srgb(&color_text(), look), i);
            assert_eq!(resolve_srgb(&color_subdued(), look), i2);
            assert_eq!(resolve_srgb(&color_subdued_selected(), look), i2);
            assert_eq!(resolve_srgb(&color_muted(), look), i3);
            assert_eq!(resolve_srgb(&color_divider(), look), h);
            assert_eq!(resolve_srgb(&color_accent(), look), i);
            assert_eq!(resolve_srgb(&color_accent_fill(), look), i);
            assert_eq!(resolve_srgb(&color_accent_fill_hover(), look), i);
            assert_eq!(resolve_srgb(&color_accent_fill_disabled(), look), i);
            assert_eq!(resolve_srgb(&color_on_accent(), look), c);
            assert_eq!(resolve_srgb(&color_pill(), look), i);
            assert_eq!(resolve_srgb(&color_on_pill(), look), c);
            assert_eq!(resolve_srgb(&color_track(), look), h);
            assert_eq!(resolve_srgb(&color_track_disabled(), look), hv);
            assert_eq!(resolve_srgb(&color_inline_error_bg(), look), hv);
            assert_eq!(resolve_srgb(&color_inline_error_border(), look), h);
            assert_eq!(resolve_srgb(&color_inline_error_text(), look), i);
            assert_ne!(resolve_srgb(&color_on_accent(), look), resolve_srgb(&color_accent_fill(), look));
        }
    }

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
