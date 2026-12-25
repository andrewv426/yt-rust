#![allow(dead_code)]
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, sel};
use objc2_app_kit::*;
use objc2_foundation::*;
use objc2_quartz_core::*;

// light and dark from one token
fn dynamic_color() -> Retained<NSColor> {
    let provider = RcBlock::new(|look: NonNull<NSAppearance>| -> NonNull<NSColor> {
        let (aqua, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
        let names = NSArray::from_slice(&[aqua, dark]);
        let best = unsafe { look.as_ref() }.bestMatchFromAppearancesWithNames(&names);
        let color = if best.is_some_and(|n| &*n == dark) {
            NSColor::whiteColor()
        } else {
            NSColor::blackColor()
        };
        NonNull::new(Retained::autorelease_ptr(color)).unwrap()
    });
    unsafe { NSColor::colorWithName_dynamicProvider(None, &provider) }
}

// interruptible spring that starts from where the layer is on screen
fn spring(layer: &CALayer) {
    let anim = CASpringAnimation::animationWithKeyPath(Some(ns_string!("position")));
    anim.setMass(1.0);
    anim.setStiffness(224.0);
    anim.setDamping(24.5);
    anim.setDuration(anim.settlingDuration());
    let from = unsafe { layer.presentationLayer() }
        .map(|p| p.position())
        .unwrap_or_else(|| layer.position());
    unsafe { anim.setFromValue(Some(&NSValue::valueWithPoint(from))) };
    layer.addAnimation_forKey(&anim, Some(ns_string!("move")));
}

// pixels for the accent sample
fn pixels(img: &NSImage) -> Option<(isize, isize)> {
    let data = img.TIFFRepresentation()?;
    let rep = NSBitmapImageRep::initWithData(NSBitmapImageRep::alloc(), &data)?;
    Some((rep.pixelsWide(), rep.samplesPerPixel()))
}

// queue reorder
fn reorder(table: &NSTableView) {
    let kind = unsafe { NSPasteboardTypeString };
    table.registerForDraggedTypes(&NSArray::from_slice(&[kind]));
    table.setDraggingDestinationFeedbackStyle(NSTableViewDraggingDestinationFeedbackStyle::Gap);
    table.moveRowAtIndex_toIndex(0, 1);
}

// one hover highlight for the whole table
fn glide(table: &NSTableView, bar: &CALayer, row: isize) {
    if let Some(layer) = table.layer() {
        layer.insertSublayer_atIndex(bar, 0);
    }
    bar.setFrame(table.rectOfRow(row));
}

// play to pause glyph
fn morph(shape: &CAShapeLayer) {
    let anim = CABasicAnimation::animationWithKeyPath(Some(ns_string!("path")));
    anim.setDuration(0.16);
    shape.addAnimation_forKey(&anim, None);
}

fn lights(window: &NSWindow) {
    if let Some(close) = window.standardWindowButton(NSWindowButton::CloseButton) {
        close.setFrameOrigin(NSPoint::new(20.0, 18.0));
    }
}

fn link(view: &NSView, target: &AnyObject) -> Retained<CADisplayLink> {
    unsafe { view.displayLinkWithTarget_selector(target, sel!(tick:)) }
}

fn main() {
    let layer = CALayer::new();
    spring(&layer);
    println!("spring attached: {}", unsafe { layer.animationForKey(ns_string!("move")) }.is_some());
    let rgb = NSColorSpace::sRGBColorSpace();
    println!("dynamic color resolves: {}", dynamic_color().colorUsingColorSpace(&rgb).is_some());
}
