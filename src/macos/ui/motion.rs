use std::cell::RefCell;

use objc2::Message;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSAppearanceCustomization, NSBezierPath, NSColor, NSColorSpace, NSView, NSWorkspace,
};
use objc2_foundation::{NSNumber, NSPoint, NSRect, NSString, NSValue, ns_string};
use objc2_quartz_core::{
    CABasicAnimation, CALayer, CAMediaTiming, CAMediaTimingFunction, CAShapeLayer,
    CASpringAnimation, CATransaction, kCAMediaTimingFunctionEaseOut, kCAMediaTimingFunctionLinear,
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
