use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{ClassType, Message, msg_send};
use objc2_app_kit::{
    NSAppearanceCustomization, NSBezierPath, NSColor, NSColorSpace, NSImage, NSView, NSWorkspace,
};
use objc2_foundation::{
    NSNumber, NSPoint, NSRect, NSString, NSValue, ns_string,
};
use objc2_quartz_core::{
    CABasicAnimation, CACurrentMediaTime, CALayer, CAMediaTiming, CAMediaTimingFunction,
    CAShapeLayer, CASpringAnimation, CATransaction, kCAFillModeBackwards,
    kCAGravityResizeAspectFill, kCAMediaTimingFunctionEaseOut, kCAMediaTimingFunctionLinear,
};

pub const HOVER_DURATION: f64 = 0.12;
pub const CONTENT_DURATION: f64 = 0.22;
pub const REDUCE_MOTION_FADE_DURATION: f64 = 0.12;
pub const ACCENT_DURATION: f64 = 0.60;
pub const PLAY_PAUSE_DURATION: f64 = 0.18;

const SPRING_MASS: f64 = 1.0;
pub const PANEL_SPRING_STIFFNESS: f64 = 224.0;
pub const PANEL_SPRING_DAMPING: f64 = 24.5;
pub const HIGHLIGHT_SPRING_STIFFNESS: f64 = 816.0;
pub const HIGHLIGHT_SPRING_DAMPING: f64 = 47.0;

pub fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

pub fn without_implicit_actions(f: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    f();
    CATransaction::commit();
}

pub fn content_timing() -> Retained<CAMediaTimingFunction> {
    CAMediaTimingFunction::functionWithControlPoints(0.2, 0.8, 0.2, 1.0)
}

pub fn ease_out_timing() -> Retained<CAMediaTimingFunction> {
    CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseOut })
}

pub fn linear_timing() -> Retained<CAMediaTimingFunction> {
    CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionLinear })
}

pub fn panel_spring(key: &NSString) -> Retained<CASpringAnimation> {
    make_spring(key, PANEL_SPRING_STIFFNESS, PANEL_SPRING_DAMPING)
}

pub fn highlight_spring(key: &NSString) -> Retained<CASpringAnimation> {
    make_spring(key, HIGHLIGHT_SPRING_STIFFNESS, HIGHLIGHT_SPRING_DAMPING)
}

fn make_spring(key: &NSString, stiffness: f64, damping: f64) -> Retained<CASpringAnimation> {
    let anim = CASpringAnimation::animationWithKeyPath(Some(key));
    anim.setMass(SPRING_MASS);
    anim.setStiffness(stiffness);
    anim.setDamping(damping);
    anim.setDuration(anim.settlingDuration());
    anim
}

pub fn presented_position(layer: &CALayer) -> NSPoint {
    unsafe { layer.presentationLayer() }
        .map(|p| p.position())
        .unwrap_or_else(|| layer.position())
}

pub fn presented_bounds(layer: &CALayer) -> NSRect {
    unsafe { layer.presentationLayer() }
        .map(|p| p.bounds())
        .unwrap_or_else(|| layer.bounds())
}

pub fn presented_opacity(layer: &CALayer) -> f32 {
    unsafe { layer.presentationLayer() }
        .map(|p| p.opacity())
        .unwrap_or_else(|| layer.opacity())
}

pub fn add_spring_point(layer: &CALayer, key: &NSString, from: NSPoint, to: NSPoint) {
    let anim = highlight_spring(key);
    unsafe {
        anim.setFromValue(Some(&NSValue::valueWithPoint(from)));
        anim.setToValue(Some(&NSValue::valueWithPoint(to)));
    }
    layer.addAnimation_forKey(&anim, Some(key));
}

pub fn add_spring_rect(layer: &CALayer, key: &NSString, from: NSRect, to: NSRect) {
    let anim = highlight_spring(key);
    unsafe {
        anim.setFromValue(Some(&NSValue::valueWithRect(from)));
        anim.setToValue(Some(&NSValue::valueWithRect(to)));
    }
    layer.addAnimation_forKey(&anim, Some(key));
}

pub fn add_fade(layer: &CALayer, from: f32, to: f32) {
    let key = ns_string!("opacity");
    let anim = CABasicAnimation::animationWithKeyPath(Some(key));
    anim.setDuration(HOVER_DURATION);
    anim.setTimingFunction(Some(&ease_out_timing()));
    unsafe {
        anim.setFromValue(Some(&NSNumber::new_f32(from)));
        anim.setToValue(Some(&NSNumber::new_f32(to)));
    }
    layer.addAnimation_forKey(&anim, Some(key));
}

// layers don't follow the appearance, so a dynamic color is resolved for the view that owns them
pub fn resolved_color(view: &NSView, color: &NSColor) -> Retained<NSColor> {
    let fixed = RefCell::new(None);
    let block = block2::StackBlock::new(|| {
        *fixed.borrow_mut() = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace());
    });
    view.effectiveAppearance()
        .performAsCurrentDrawingAppearance(&block);
    fixed.into_inner().unwrap_or_else(|| color.retain())
}

// cross-fades from the color on screen
pub fn set_layer_background_color(
    layer: &CALayer,
    view: &NSView,
    color: &NSColor,
    animate: bool,
) {
    let to_cg = resolved_color(view, color).CGColor();
    let key = ns_string!("backgroundColor");
    let from_cg = if animate && !reduce_motion() {
        unsafe { layer.presentationLayer() }
            .and_then(|p| p.backgroundColor())
            .or_else(|| layer.backgroundColor())
    } else {
        None
    };
    without_implicit_actions(|| {
        layer.setBackgroundColor(Some(&to_cg));
    });
    if let Some(from) = from_cg {
        let anim = CABasicAnimation::animationWithKeyPath(Some(key));
        anim.setDuration(ACCENT_DURATION);
        anim.setTimingFunction(Some(&linear_timing()));
        unsafe {
            let from_obj: &AnyObject = &*(&*from as *const _ as *const AnyObject);
            let to_obj: &AnyObject = &*(&*to_cg as *const _ as *const AnyObject);
            anim.setFromValue(Some(from_obj));
            anim.setToValue(Some(to_obj));
        }
        layer.addAnimation_forKey(&anim, Some(key));
    } else {
        layer.removeAnimationForKey(key);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringState {
    pub value: f64,
    pub velocity: f64,
}

// exact damped spring (mass 1) so retargeting preserves position and speed
pub fn eval_spring(
    from: SpringState,
    target: f64,
    t: f64,
    stiffness: f64,
    damping: f64,
) -> SpringState {
    if t <= 0.0 {
        return from;
    }
    let w0 = stiffness.sqrt();
    let zeta = damping / (2.0 * w0);
    let x0 = from.value - target;
    let v0 = from.velocity;
    let (x, v) = if zeta < 1.0 {
        let wd = w0 * (1.0 - zeta * zeta).sqrt();
        let a = x0;
        let b = (v0 + zeta * w0 * x0) / wd;
        let decay = (-zeta * w0 * t).exp();
        let (sin, cos) = (wd * t).sin_cos();
        (
            decay * (a * cos + b * sin),
            decay * ((wd * b - zeta * w0 * a) * cos - (wd * a + zeta * w0 * b) * sin),
        )
    } else {
        let decay = (-w0 * t).exp();
        let b = v0 + w0 * x0;
        let x = decay * (x0 + b * t);
        let v = decay * (b - w0 * (x0 + b * t));
        (x, v)
    };
    SpringState {
        value: target + x,
        velocity: v,
    }
}

pub fn add_content_enter(layer: &CALayer) {
    let rise = ns_string!("transform.translation.y");
    let still = reduce_motion();
    let (duration, timing) = if still {
        (REDUCE_MOTION_FADE_DURATION, ease_out_timing())
    } else {
        (CONTENT_DURATION, content_timing())
    };
    layer.removeAnimationForKey(rise);
    add_basic_opacity(layer, ns_string!("opacity"), 0.0, 1.0, duration, 0.0, &timing);
    if !still {
        add_basic_f64(layer, rise, rise, 6.0, 0.0, duration, 0.0, &timing);
    }
}

pub fn add_slide_fade(layer: &CALayer, from_opacity: f32, to_opacity: f32, from_dy: f64, duration: f64) {
    let slide = ns_string!("transform.translation.y");
    let timing = ease_out_timing();
    without_implicit_actions(|| layer.setOpacity(to_opacity));
    layer.removeAnimationForKey(slide);
    add_basic_opacity(layer, ns_string!("opacity"), from_opacity, to_opacity, duration, 0.0, &timing);
    if !reduce_motion() && from_dy != 0.0 {
        add_basic_f64(layer, slide, slide, from_dy, 0.0, duration, 0.0, &timing);
    }
}

pub fn set_shape_path(layer: &CAShapeLayer, target: &NSBezierPath, duration: f64, animate: bool) {
    let to_cg = target.CGPath();
    let key = ns_string!("path");
    let from_cg = if animate && !reduce_motion() && duration > 0.0 {
        unsafe { layer.presentationLayer() }
            .and_then(|p| p.downcast::<CAShapeLayer>().ok())
            .and_then(|p| p.path())
            .or_else(|| layer.path())
    } else {
        None
    };
    without_implicit_actions(|| {
        layer.setPath(Some(&to_cg));
    });
    if let Some(from) = from_cg {
        let anim = CABasicAnimation::animationWithKeyPath(Some(key));
        anim.setDuration(duration);
        anim.setTimingFunction(Some(&ease_out_timing()));
        unsafe {
            let from_obj: &AnyObject = &*(&*from as *const _ as *const AnyObject);
            let to_obj: &AnyObject = &*(&*to_cg as *const _ as *const AnyObject);
            anim.setFromValue(Some(from_obj));
            anim.setToValue(Some(to_obj));
        }
        layer.addAnimation_forKey(&anim, Some(key));
    } else {
        layer.removeAnimationForKey(key);
    }
}

pub const COVER_SLIDE_STRIP_PT: f64 = 40.0;
pub const COVER_SLIDE_ROOM_PT: f64 = 28.0;
pub const LEAVING_FADE_DURATION: f64 = 0.10;
pub const ROOM_FILL_FADE_DURATION: f64 = 0.20;
pub const ROOM_INFO_DURATION: f64 = 0.26;
pub const ROOM_INFO_DELAY: f64 = 0.13;
pub const ROOM_INFO_RISE_PT: f64 = 10.0;
pub const ROOM_TITLE_RISE_PT: f64 = 6.0;
pub const STRIP_META_SHIFT_PT: f64 = 8.0;

pub fn presented_corner_radius(layer: &CALayer) -> f64 {
    unsafe { layer.presentationLayer() }
        .map(|p| p.cornerRadius())
        .unwrap_or_else(|| layer.cornerRadius())
}

pub fn presented_translation_y(layer: &CALayer) -> f64 {
    let key = ns_string!("transform.translation.y");
    let obj: Option<Retained<AnyObject>> = unsafe {
        if let Some(p) = layer.presentationLayer() {
            msg_send![&*p, valueForKeyPath: key]
        } else {
            msg_send![layer, valueForKeyPath: key]
        }
    };
    obj.and_then(|o| o.downcast::<NSNumber>().ok())
        .map(|n| n.doubleValue())
        .unwrap_or(0.0)
}

pub fn add_panel_spring_point(layer: &CALayer, key: &NSString, from: NSPoint, to: NSPoint) {
    let anim = panel_spring(key);
    unsafe {
        anim.setFromValue(Some(&NSValue::valueWithPoint(from)));
        anim.setToValue(Some(&NSValue::valueWithPoint(to)));
    }
    layer.addAnimation_forKey(&anim, Some(key));
}

pub fn add_panel_spring_rect(layer: &CALayer, key: &NSString, from: NSRect, to: NSRect) {
    let anim = panel_spring(key);
    unsafe {
        anim.setFromValue(Some(&NSValue::valueWithRect(from)));
        anim.setToValue(Some(&NSValue::valueWithRect(to)));
    }
    layer.addAnimation_forKey(&anim, Some(key));
}

pub fn add_panel_spring_f64(layer: &CALayer, key: &NSString, from: f64, to: f64) {
    let anim = panel_spring(key);
    unsafe {
        anim.setFromValue(Some(&NSNumber::new_f64(from)));
        anim.setToValue(Some(&NSNumber::new_f64(to)));
    }
    layer.addAnimation_forKey(&anim, Some(key));
}

#[allow(clippy::too_many_arguments)]
pub fn add_basic_f64(
    layer: &CALayer,
    key_path: &NSString,
    anim_key: &NSString,
    from: f64,
    to: f64,
    duration: f64,
    delay: f64,
    timing: &CAMediaTimingFunction,
) {
    let anim = CABasicAnimation::animationWithKeyPath(Some(key_path));
    anim.setDuration(duration);
    anim.setTimingFunction(Some(timing));
    if delay > 0.0 {
        let now = layer.convertTime_fromLayer(CACurrentMediaTime(), None);
        anim.setBeginTime(now + delay);
        anim.setFillMode(unsafe { kCAFillModeBackwards });
    }
    unsafe {
        anim.setFromValue(Some(&NSNumber::new_f64(from)));
        anim.setToValue(Some(&NSNumber::new_f64(to)));
    }
    layer.addAnimation_forKey(&anim, Some(anim_key));
}

pub fn add_basic_opacity(
    layer: &CALayer,
    anim_key: &NSString,
    from: f32,
    to: f32,
    duration: f64,
    delay: f64,
    timing: &CAMediaTimingFunction,
) {
    let anim = CABasicAnimation::animationWithKeyPath(Some(ns_string!("opacity")));
    anim.setDuration(duration);
    anim.setTimingFunction(Some(timing));
    if delay > 0.0 {
        let now = layer.convertTime_fromLayer(CACurrentMediaTime(), None);
        anim.setBeginTime(now + delay);
        anim.setFillMode(unsafe { kCAFillModeBackwards });
    }
    unsafe {
        anim.setFromValue(Some(&NSNumber::new_f32(from)));
        anim.setToValue(Some(&NSNumber::new_f32(to)));
    }
    layer.addAnimation_forKey(&anim, Some(anim_key));
}

pub fn image_to_layer_contents(img: &NSImage) -> Option<Retained<AnyObject>> {
    let cg = unsafe { img.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None) }?;
    Some(unsafe { Retained::cast_unchecked(cg) })
}

pub fn snapshot_view_contents(view: &NSView, rect: NSRect) -> Option<Retained<AnyObject>> {
    if rect.size.width <= 0.0 || rect.size.height <= 0.0 {
        return None;
    }
    let rep = view.bitmapImageRepForCachingDisplayInRect(rect)?;
    view.cacheDisplayInRect_toBitmapImageRep(rect, &rep);
    let cg = rep.CGImage()?;
    Some(unsafe { Retained::cast_unchecked(cg) })
}

pub fn set_layer_cover_contents(layer: &CALayer, contents: Option<&AnyObject>, scale: f64) {
    without_implicit_actions(|| {
        unsafe { layer.setContents(contents) };
        layer.setContentsGravity(unsafe { kCAGravityResizeAspectFill });
        layer.setContentsScale(scale.max(1.0));
    });
}

pub fn set_transaction_completion(block: &block2::DynBlock<dyn Fn()>) {
    unsafe {
        let _: () = msg_send![CATransaction::class(), setCompletionBlock: block];
    }
}
