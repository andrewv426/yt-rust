use std::path::Path;
use std::fs;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol};
use objc2::{MainThreadMarker, Message as _, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSAppearanceCustomization, NSApplication, NSBitmapImageRep, NSButton,
    NSColorSpace, NSControl, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSMenu, NSMenuDelegate,
    NSResponder, NSScreen, NSScrollView, NSSlider, NSTableView, NSText, NSTextField, NSView,
    NSWindow,
};
use objc2_foundation::{
    NSDefaultRunLoopMode, NSIntersectionRect, NSData, NSDate, NSIndexSet, NSPoint, NSProcessInfo, NSRect, NSRunLoop, NSSize, NSString,
};

/// Pump the main AppKit run loop for `secs` without blocking UI, WebKit, or timers.
pub fn pump_run_loop(secs: f64) {
    let run_loop = NSRunLoop::mainRunLoop();
    let deadline = Instant::now() + Duration::from_secs_f64(secs.max(0.01));
    while Instant::now() < deadline {
        let step = deadline
            .saturating_duration_since(Instant::now())
            .as_secs_f64()
            .min(0.05);
        run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(step.max(0.005)));
    }
}

/// Poll `predicate` while pumping the main run loop until it returns `true` or `timeout` elapses.
pub fn wait_until(
    label: &str,
    timeout: Duration,
    mut predicate: impl FnMut() -> bool,
) -> Result<(), String> {
    let run_loop = NSRunLoop::mainRunLoop();
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {label}"));
        }
        run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05));
    }
}

/// Collect all candidate roots (`window`, attached sheet, and any visible app windows/popovers).
fn candidate_roots(mtm: MainThreadMarker, window: &NSWindow) -> Vec<Retained<NSView>> {
    let mut roots = Vec::new();
    if let Some(sheet) = window.attachedSheet() {
        if let Some(view) = sheet.contentView() {
            roots.push(view);
        }
    }
    if let Some(view) = window.contentView() {
        roots.push(view);
    }
    let app = NSApplication::sharedApplication(mtm);
    for win in app.windows().iter() {
        if Retained::as_ptr(&win) == (window as *const NSWindow) {
            continue;
        }
        if win.isVisible() {
            if let Some(view) = win.contentView() {
                roots.push(view);
            }
        }
    }
    roots
}

fn collect_views_matching(
    root: &NSView,
    pred: &impl Fn(&NSView) -> bool,
    out: &mut Vec<Retained<NSView>>,
) {
    if pred(root) {
        out.push(root.retain());
    }
    for sub in root.subviews().iter() {
        collect_views_matching(&sub, pred, out);
    }
}

pub fn view_identifier(view: &NSView) -> Option<String> {
    NSAccessibility::accessibilityIdentifier(view).map(|s| s.to_string())
}

/// Find the first view matching `accessibilityIdentifier == id` across the window, sheets, and popovers.
pub fn find_view_by_id(
    mtm: MainThreadMarker,
    window: &NSWindow,
    id: &str,
) -> Option<Retained<NSView>> {
    find_views_by_id(mtm, window, id).into_iter().next()
}

/// Find all views matching `accessibilityIdentifier == id`.
pub fn find_views_by_id(
    mtm: MainThreadMarker,
    window: &NSWindow,
    id: &str,
) -> Vec<Retained<NSView>> {
    let mut matches = Vec::new();
    for root in candidate_roots(mtm, window) {
        collect_views_matching(
            &root,
            &|view| view_identifier(view).as_deref() == Some(id),
            &mut matches,
        );
    }
    matches
}

/// Find any view whose `accessibilityIdentifier` starts with `prefix`.
pub fn find_views_with_prefix(
    mtm: MainThreadMarker,
    window: &NSWindow,
    prefix: &str,
) -> Vec<Retained<NSView>> {
    let mut matches = Vec::new();
    for root in candidate_roots(mtm, window) {
        collect_views_matching(
            &root,
            &|view| {
                view_identifier(view)
                    .as_deref()
                    .is_some_and(|s| s.starts_with(prefix))
            },
            &mut matches,
        );
    }
    matches
}

pub fn find_visible_view_by_id(
    mtm: MainThreadMarker,
    window: &NSWindow,
    id: &str,
) -> Option<Retained<NSView>> {
    find_views_by_id(mtm, window, id)
        .into_iter()
        .find(|v| is_view_effectively_visible(v))
}

pub fn is_view_effectively_visible(view: &NSView) -> bool {
    if view.window().is_none() || view.isHiddenOrHasHiddenAncestor() {
        return false;
    }
    let frame = view.frame();
    frame.size.width > 0.5 && frame.size.height > 0.5
}

pub fn find_webkit_views(mtm: MainThreadMarker, window: &NSWindow) -> Vec<Retained<NSView>> {
    let mut out = Vec::new();
    for root in candidate_roots(mtm, window) {
        let mut views = Vec::new();
        collect_views_matching(&root, &|_| true, &mut views);
        for v in views {
            if v.class().name().to_str() == Ok("WKWebView") {
                out.push(v);
            }
        }
    }
    out
}

pub fn is_view_focused(window: &NSWindow, view: &NSView) -> bool {
    let Some(responder) = window.firstResponder() else {
        return false;
    };
    let resp_ptr = Retained::as_ptr(&responder) as *const AnyObject;
    let view_ptr = (view as *const NSView) as *const AnyObject;
    if resp_ptr == view_ptr {
        return true;
    }
    if let Ok(control) = view.retain().downcast::<NSControl>() {
        if let Some(editor) = control.currentEditor() {
            let editor_ptr = Retained::as_ptr(&editor) as *const AnyObject;
            if resp_ptr == editor_ptr {
                return true;
            }
        }
    }
    if let Ok(resp_view) = responder.downcast::<NSView>() {
        let mut cursor = Some(resp_view);
        while let Some(v) = cursor {
            if (Retained::as_ptr(&v) as *const AnyObject) == view_ptr {
                return true;
            }
            cursor = unsafe { v.superview() };
        }
    }
    false
}

/// Extract readable text from a control, label, button, or container view's visible text descendants.
pub fn extract_text(view: &NSView) -> String {
    if let Ok(tf) = view.retain().downcast::<NSTextField>() {
        let s = tf.stringValue().to_string();
        if !s.trim().is_empty() {
            return s;
        }
    }
    if let Ok(btn) = view.retain().downcast::<NSButton>() {
        let t = btn.title().to_string();
        if !t.trim().is_empty() {
            return t;
        }
    }
    if let Some(label) = NSAccessibility::accessibilityLabel(view) {
        let s = label.to_string();
        if !s.trim().is_empty() {
            return s;
        }
    }
    let mut parts = Vec::new();
    collect_descendant_text(view, &mut parts);
    parts.join(" ")
}

fn collect_descendant_text(view: &NSView, out: &mut Vec<String>) {
    if view.isHidden() {
        return;
    }
    if let Ok(tf) = view.retain().downcast::<NSTextField>() {
        let s = tf.stringValue().to_string();
        if !s.trim().is_empty() {
            out.push(s);
        }
    } else if let Ok(btn) = view.retain().downcast::<NSButton>() {
        let t = btn.title().to_string();
        if !t.trim().is_empty() {
            out.push(t);
        }
    }
    for sub in view.subviews().iter() {
        collect_descendant_text(&sub, out);
    }
}

pub fn control_is_enabled(view: &NSView) -> Result<bool, String> {
    let control = view
        .retain()
        .downcast::<NSControl>()
        .map_err(|_| "view is not an NSControl".to_string())?;
    Ok(control.isEnabled())
}

pub fn click_control(view: &NSView) -> Result<(), String> {
    let control = view
        .retain()
        .downcast::<NSControl>()
        .map_err(|_| "view is not an NSControl".to_string())?;
    if !control.isEnabled() {
        return Err("control is disabled".to_string());
    }
    check_mouse_reaches(view)?;
    unsafe { control.performClick(None) };
    pump_run_loop(0.08);
    Ok(())
}

/// `performClick` works on a control that something else covers, so look for the cover first.
fn check_mouse_reaches(view: &NSView) -> Result<(), String> {
    let Some(content) = view.window().and_then(|w| w.contentView()) else {
        return Ok(());
    };
    // visibleRect can be larger than a view that does not clip
    let shown = NSIntersectionRect(view.visibleRect(), view.bounds());
    if shown.size.width <= 0.0 || shown.size.height <= 0.0 {
        return Ok(());
    }
    let center = NSPoint::new(
        shown.origin.x + shown.size.width * 0.5,
        shown.origin.y + shown.size.height * 0.5,
    );
    let in_window = view.convertPoint_toView(center, None);
    let point = unsafe { content.superview() }
        .map_or(in_window, |frame| frame.convertPoint_fromView(in_window, None));
    match content.hitTest(point) {
        Some(hit) if hit.isDescendantOf(view) => Ok(()),
        hit => Err(format!(
            "a mouse click on {} would land on {}",
            view_identifier(view).unwrap_or_default(),
            hit.map_or("nothing".to_string(), |h| format!(
                "{} '{}'",
                h.class().name().to_string_lossy(),
                view_identifier(&h).unwrap_or_default()
            ))
        )),
    }
}

pub fn press_view(view: &NSView) -> Result<(), String> {
    if !NSAccessibility::accessibilityPerformPress(view) {
        return Err("view did not accept an accessibility press".to_string());
    }
    pump_run_loop(0.08);
    Ok(())
}

pub fn focus_view(window: &NSWindow, view: &NSView) -> bool {
    let responder: &NSResponder = view;
    let ok = window.makeFirstResponder(Some(responder));
    pump_run_loop(0.05);
    ok
}

/// Sends a key press through `NSApplication`, like a real keystroke, so menu shortcuts fire.
/// `send_key_event` goes straight to the window and skips them.
pub fn send_app_key_event(
    mtm: MainThreadMarker,
    window: &NSWindow,
    chars: &str,
    key_code: u16,
    flags: NSEventModifierFlags,
) -> Result<(), String> {
    let app = NSApplication::sharedApplication(mtm);
    let uptime = NSProcessInfo::processInfo().systemUptime();
    let chars_ns = NSString::from_str(chars);
    for (event_type, offset) in [(NSEventType::KeyDown, 0.0), (NSEventType::KeyUp, 0.01)] {
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            event_type,
            NSPoint::new(0.0, 0.0),
            flags,
            uptime + offset,
            window.windowNumber(),
            None,
            &chars_ns,
            &chars_ns,
            false,
            key_code,
        )
        .ok_or("failed to create key NSEvent")?;
        app.sendEvent(&event);
    }
    pump_run_loop(0.15);
    Ok(())
}

pub fn send_key_event(
    window: &NSWindow,
    chars: &str,
    key_code: u16,
    flags: NSEventModifierFlags,
) -> Result<(), String> {
    let uptime = NSProcessInfo::processInfo().systemUptime();
    let chars_ns = NSString::from_str(chars);
    let down = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::new(0.0, 0.0),
        flags,
        uptime,
        window.windowNumber(),
        None,
        &chars_ns,
        &chars_ns,
        false,
        key_code,
    )
    .ok_or("failed to create KeyDown NSEvent")?;
    window.sendEvent(&down);

    let up = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyUp,
        NSPoint::new(0.0, 0.0),
        flags,
        uptime + 0.01,
        window.windowNumber(),
        None,
        &chars_ns,
        &chars_ns,
        false,
        key_code,
    )
    .ok_or("failed to create KeyUp NSEvent")?;
    window.sendEvent(&up);
    pump_run_loop(0.08);
    Ok(())
}

pub fn set_text_field_value(window: &NSWindow, view: &NSView, text: &str) -> Result<(), String> {
    let control = view
        .retain()
        .downcast::<NSControl>()
        .map_err(|_| "target view is not an NSControl".to_string())?;
    focus_view(window, view);
    let ns_text = NSString::from_str(text);
    control.setStringValue(&ns_text);
    if let Some(editor) = control.currentEditor() {
        let editor_view: Retained<NSText> = editor;
        editor_view.setString(&ns_text);
    }
    // Notify NSTextField/NSSearchField delegates if they listen to controlTextDidChange or action.
    unsafe {
        let _: () = msg_send![&control, textDidChange: Option::<&AnyObject>::None];
    }
    pump_run_loop(0.05);
    Ok(())
}

pub fn submit_search_field(window: &NSWindow, view: &NSView, query: &str) -> Result<(), String> {
    set_text_field_value(window, view, query)?;
    send_key_event(window, "\r", 36, NSEventModifierFlags::empty())?;
    pump_run_loop(0.12);
    Ok(())
}

pub fn resolve_table_view(view: &NSView) -> Option<Retained<NSTableView>> {
    if let Ok(table) = view.retain().downcast::<NSTableView>() {
        return Some(table);
    }
    if let Ok(scroll) = view.retain().downcast::<NSScrollView>() {
        if let Some(doc) = scroll.documentView() {
            if let Ok(table) = doc.downcast::<NSTableView>() {
                return Some(table);
            }
        }
    }
    let mut stack = vec![view.retain()];
    while let Some(v) = stack.pop() {
        if let Ok(table) = v.retain().downcast::<NSTableView>() {
            return Some(table);
        }
        for sub in v.subviews().iter() {
            stack.push(sub);
        }
    }
    None
}

pub fn table_row_count(table: &NSTableView) -> usize {
    table.numberOfRows().max(0) as usize
}

pub fn table_row_text(table: &NSTableView, row: usize) -> String {
    let mut parts = Vec::new();
    let cols = table.numberOfColumns();
    for col in 0..cols {
        if let Some(cell) = table.viewAtColumn_row_makeIfNecessary(col, row as isize, false) {
            let txt = extract_text(&cell);
            if !txt.trim().is_empty() {
                parts.push(txt);
            }
        }
    }
    if parts.is_empty() {
        if let Some(row_view) = table.rowViewAtRow_makeIfNecessary(row as isize, false) {
            return extract_text(&row_view);
        }
    }
    parts.join(" | ")
}

pub fn select_table_row(table: &NSTableView, row: usize) -> Result<(), String> {
    let count = table_row_count(table);
    if row >= count {
        return Err(format!("row {row} out of range (rows={count})"));
    }
    let idx = NSIndexSet::indexSetWithIndex(row);
    table.selectRowIndexes_byExtendingSelection(&idx, false);
    table.scrollRowToVisible(row as isize);
    pump_run_loop(0.08);
    Ok(())
}

pub fn double_click_table_row(table: &NSTableView, row: usize) -> Result<(), String> {
    select_table_row(table, row)?;
    let action = table
        .doubleAction()
        .ok_or("NSTableView has no doubleAction configured")?;
    let target = table.target();
    let ok = unsafe { table.sendAction_to(Some(action), target.as_deref()) };
    if !ok {
        return Err("table doubleAction returned false".to_string());
    }
    pump_run_loop(0.12);
    Ok(())
}

pub fn scroll_table_to_last_row(table: &NSTableView) -> Result<(), String> {
    let count = table_row_count(table);
    if count == 0 {
        return Err("table has 0 rows".to_string());
    }
    table.scrollRowToVisible((count - 1) as isize);
    pump_run_loop(0.15);
    Ok(())
}

pub fn select_table_row_by_cell_id(
    mtm: MainThreadMarker,
    window: &NSWindow,
    container_id: &str,
    cell_id: &str,
) -> Result<(), String> {
    let container = find_visible_view_by_id(mtm, window, container_id)
        .ok_or_else(|| format!("missing visible {container_id}"))?;
    let table = resolve_table_view(&container)
        .ok_or_else(|| format!("{container_id} has no NSTableView"))?;
    let cell = find_visible_view_by_id(mtm, window, cell_id)
        .ok_or_else(|| format!("missing visible {cell_id}"))?;
    let row = table.rowForView(&cell);
    if row < 0 {
        return Err(format!("{cell_id} is not inside {container_id} table rows"));
    }
    focus_view(window, &table);
    select_table_row(&table, row as usize)
}

pub fn set_slider_fraction(view: &NSView, fraction: f64) -> Result<(), String> {
    let slider = view
        .retain()
        .downcast::<NSSlider>()
        .map_err(|_| "view is not an NSSlider".to_string())?;
    if !slider.isEnabled() {
        return Err("slider is disabled".to_string());
    }
    let min = slider.minValue();
    let max = slider.maxValue();
    let val = min + (max - min) * fraction.clamp(0.0, 1.0);
    slider.setDoubleValue(val);
    if let Some(action) = slider.action() {
        let target = slider.target();
        unsafe {
            let _ = slider.sendAction_to(Some(action), target.as_deref());
        }
    }
    pump_run_loop(0.1);
    Ok(())
}

pub fn slider_value(view: &NSView) -> Result<f64, String> {
    let slider = view
        .retain()
        .downcast::<NSSlider>()
        .map_err(|_| "view is not an NSSlider".to_string())?;
    Ok(slider.doubleValue())
}

pub fn point_in_window_at_fraction(view: &NSView, fx: f64, fy: f64) -> NSPoint {
    let rect = view_frame_in_window(view);
    NSPoint::new(
        rect.origin.x + rect.size.width * fx,
        rect.origin.y + rect.size.height * fy,
    )
}

/// Send a synthetic click at `(fx, fy)` inside `view`.
/// Posts `LeftMouseUp` before `LeftMouseDown` so AppKit drag loops never block.
pub fn click_view_at_fraction(
    mtm: MainThreadMarker,
    window: &NSWindow,
    view: &NSView,
    fx: f64,
    fy: f64,
) -> Result<(), String> {
    let pt = point_in_window_at_fraction(view, fx, fy);
    let uptime = NSProcessInfo::processInfo().systemUptime();
    let win_num = window.windowNumber();
    let up = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseUp,
        pt,
        NSEventModifierFlags::empty(),
        uptime + 0.01,
        win_num,
        None,
        1,
        1,
        0.0,
    )
    .ok_or("failed to create LeftMouseUp NSEvent")?;
    let down = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDown,
        pt,
        NSEventModifierFlags::empty(),
        uptime,
        win_num,
        None,
        1,
        1,
        1.0,
    )
    .ok_or("failed to create LeftMouseDown NSEvent")?;

    let app = NSApplication::sharedApplication(mtm);
    app.postEvent_atStart(&up, false);
    window.sendEvent(&down);
    pump_run_loop(0.15);
    Ok(())
}

/// Deliver a synthetic `mouseMoved:` event to the hit-tested view at `(fx, fy)`.
pub fn hover_view_at_fraction(window: &NSWindow, view: &NSView, fx: f64, fy: f64) -> Result<(), String> {
    let pt = point_in_window_at_fraction(view, fx, fy);
    let uptime = NSProcessInfo::processInfo().systemUptime();
    let ev = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::MouseMoved,
        pt,
        NSEventModifierFlags::empty(),
        uptime,
        window.windowNumber(),
        None,
        0,
        0,
        0.0,
    )
    .ok_or("failed to create MouseMoved NSEvent")?;
    let content = window.contentView().ok_or("window has no contentView")?;
    let target = content
        .hitTest(pt)
        .ok_or_else(|| format!("hitTest returned None at ({:.1}, {:.1})", pt.x, pt.y))?;
    let _: () = unsafe { msg_send![&*target, mouseMoved: &*ev] };
    pump_run_loop(0.08);
    Ok(())
}

/// Sends one mouse event through the app's queue, so windows and event monitors treat it like a real one.
pub fn send_app_mouse_event(
    mtm: MainThreadMarker,
    window: &NSWindow,
    kind: NSEventType,
    pt: NSPoint,
    flags: NSEventModifierFlags,
) -> Result<(), String> {
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        pt,
        flags,
        NSProcessInfo::processInfo().systemUptime(),
        window.windowNumber(),
        None,
        1,
        1,
        1.0,
    )
    .ok_or("failed to create mouse NSEvent")?;
    let app = NSApplication::sharedApplication(mtm);
    // a window ignores a right click that did not come from the event queue
    app.postEvent_atStart(&event, true);
    let queued = app.nextEventMatchingMask_untilDate_inMode_dequeue(
        NSEventMask::from_type(kind),
        None,
        unsafe { NSDefaultRunLoopMode },
        true,
    );
    app.sendEvent(&*queued.ok_or("the mouse event never reached the queue")?);
    pump_run_loop(0.05);
    Ok(())
}

pub fn right_click(mtm: MainThreadMarker, window: &NSWindow, pt: NSPoint) -> Result<(), String> {
    for kind in [NSEventType::RightMouseDown, NSEventType::RightMouseUp] {
        send_app_mouse_event(mtm, window, kind, pt, NSEventModifierFlags::empty())?;
    }
    Ok(())
}

pub fn table_row_point(table: &NSTableView, row: usize) -> NSPoint {
    let rect = table.convertRect_toView(table.rectOfRow(row as isize), None);
    NSPoint::new(rect.origin.x + 120.0, rect.origin.y + rect.size.height * 0.5)
}

/// Titles of the items in an open menu, from top to bottom. `id` is "menu" or "menu.submenu".
pub fn menu_titles(mtm: MainThreadMarker, window: &NSWindow, id: &str) -> Vec<String> {
    let Some(root) = find_visible_view_by_id(mtm, window, id) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    collect_views_matching(
        &root,
        &|view| view_identifier(view).is_some_and(|s| s.starts_with("menu.item.")),
        &mut items,
    );
    items.sort_by(|a, b| view_frame_in_window(b).origin.y.total_cmp(&view_frame_in_window(a).origin.y));
    items
        .iter()
        .filter_map(|v| view_identifier(v)?.strip_prefix("menu.item.").map(str::to_string))
        .collect()
}

/// Deliver a synthetic `mouseMoved:` event at `pt` straight to `view`.
pub fn move_mouse_over(window: &NSWindow, view: &NSView, pt: NSPoint) -> Result<(), String> {
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::MouseMoved,
        pt,
        NSEventModifierFlags::empty(),
        NSProcessInfo::processInfo().systemUptime(),
        window.windowNumber(),
        None,
        0,
        0,
        0.0,
    )
    .ok_or("failed to create MouseMoved NSEvent")?;
    let _: () = unsafe { msg_send![view, mouseMoved: &*event] };
    pump_run_loop(0.05);
    Ok(())
}

/// Deliver a synthetic `mouseExited:` event directly to `view`.
pub fn exit_view(window: &NSWindow, view: &NSView) -> Result<(), String> {
    let pt = point_in_window_at_fraction(view, -0.5, -0.5);
    let uptime = NSProcessInfo::processInfo().systemUptime();
    let ev = unsafe {
        NSEvent::enterExitEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_trackingNumber_userData(
            NSEventType::MouseExited,
            pt,
            NSEventModifierFlags::empty(),
            uptime,
            window.windowNumber(),
            None,
            0,
            0,
            std::ptr::null_mut(),
        )
    }
    .ok_or("failed to create MouseExited NSEvent")?;
    let _: () = unsafe { msg_send![view, mouseExited: &*ev] };
    pump_run_loop(0.08);
    Ok(())
}

#[repr(C)]
struct __CGEvent {
    _private: [u8; 0],
}

unsafe impl objc2::encode::RefEncode for __CGEvent {
    const ENCODING_REF: objc2::encode::Encoding = objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct(
        "__CGEvent",
        &[],
    ));
}

unsafe extern "C" {
    fn CGEventCreateScrollWheelEvent2(
        source: *const std::ffi::c_void,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> *mut __CGEvent;
    fn CGEventSetLocation(event: *mut __CGEvent, location: NSPoint);
    fn CFRelease(cf: *const std::ffi::c_void);
}

fn make_scroll_event(mtm: MainThreadMarker, win_pt: NSPoint, lines_y: i32) -> Result<Retained<NSEvent>, String> {
    let primary_h = NSScreen::screens(mtm)
        .firstObject()
        .map(|s| s.frame().size.height)
        .unwrap_or(900.0);
    let build = |cg_pt: NSPoint| -> Result<Retained<NSEvent>, String> {
        let cg = unsafe { CGEventCreateScrollWheelEvent2(std::ptr::null(), 1, 1, lines_y, 0, 0) };
        if cg.is_null() {
            return Err("CGEventCreateScrollWheelEvent2 returned null".to_string());
        }
        unsafe { CGEventSetLocation(cg, cg_pt) };
        let ev: Option<Retained<NSEvent>> =
            unsafe { msg_send![objc2::class!(NSEvent), eventWithCGEvent: cg] };
        unsafe { CFRelease(cg.cast()) };
        ev.ok_or_else(|| "NSEvent eventWithCGEvent: returned nil".to_string())
    };
    let ev = build(NSPoint::new(win_pt.x, primary_h - win_pt.y))?;
    let loc = ev.locationInWindow();
    if (loc.x - win_pt.x).abs() <= 1.0 && (loc.y - win_pt.y).abs() <= 1.0 {
        return Ok(ev);
    }
    let dx = win_pt.x - loc.x;
    let dy = loc.y - win_pt.y;
    build(NSPoint::new(win_pt.x + dx, primary_h - win_pt.y + dy))
}

/// Deliver a synthetic line-unit scroll wheel event at the center of `view`.
pub fn scroll_wheel_at_view(
    mtm: MainThreadMarker,
    window: &NSWindow,
    view: &NSView,
    lines_y: i32,
) -> Result<(), String> {
    let pt = point_in_window_at_fraction(view, 0.5, 0.5);
    let ev = make_scroll_event(mtm, pt, lines_y)?;
    let content = window.contentView().ok_or("window has no contentView")?;
    let target = content
        .hitTest(pt)
        .ok_or_else(|| format!("hitTest returned None at ({:.1}, {:.1})", pt.x, pt.y))?;
    let _: () = unsafe { msg_send![&*target, scrollWheel: &*ev] };
    pump_run_loop(0.1);
    Ok(())
}

/// Find a menu item in the application's main menu by path or leaf title and invoke it.
pub fn invoke_menu_item_by_title(mtm: MainThreadMarker, title_candidates: &[&str]) -> Result<(), String> {
    let app = NSApplication::sharedApplication(mtm);
    let main_menu = app
        .mainMenu()
        .ok_or("NSApplication has no mainMenu")?;
    main_menu.update();
    if let Some((menu, idx)) = find_menu_item_recursive(&main_menu, title_candidates) {
        let item = menu
            .itemAtIndex(idx)
            .ok_or("menu item vanished before invocation")?;
        if !item.isEnabled() {
            return Err(format!("menu item '{}' is disabled", item.title()));
        }
        menu.performActionForItemAtIndex(idx);
        pump_run_loop(0.1);
        return Ok(());
    }
    Err(format!("menu item not found: {title_candidates:?}"))
}

fn find_menu_item_recursive(
    menu: &NSMenu,
    title_candidates: &[&str],
) -> Option<(Retained<NSMenu>, isize)> {
    if let Some(delegate) = menu.delegate()
        && delegate.respondsToSelector(objc2::sel!(menuNeedsUpdate:))
    {
        delegate.menuNeedsUpdate(menu);
    }
    menu.update();
    let items = menu.itemArray();
    for (idx, item) in items.iter().enumerate() {
        let title = item.title().to_string();
        if title_candidates.iter().any(|cand| title == *cand) {
            return Some((menu.retain(), idx as isize));
        }
        if let Some(sub) = item.submenu() {
            if let Some(found) = find_menu_item_recursive(&sub, title_candidates) {
                return Some(found);
            }
        }
    }
    None
}

pub fn resize_window(window: &NSWindow, width: f64, height: f64) -> NSSize {
    let mut frame = window.frame();
    frame.size = NSSize::new(width, height);
    window.setFrame_display(frame, true);
    window.layoutIfNeeded();
    pump_run_loop(0.2);
    window.frame().size
}

pub fn window_frame_in_screen(window: &NSWindow) -> NSRect {
    window.frame()
}

pub fn view_frame_in_window(view: &NSView) -> NSRect {
    view.convertRect_toView(view.bounds(), None)
}

pub fn is_dark_appearance(window: &NSWindow) -> bool {
    let name = window.effectiveAppearance().name().to_string();
    name.contains("Dark")
}

pub fn layer_bg_srgb(layer: &objc2_quartz_core::CALayer) -> Option<(f64, f64, f64, f64)> {
    let cg = layer.backgroundColor()?;
    let ns = objc2_app_kit::NSColor::colorWithCGColor(&cg)?;
    let rgb = ns.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    Some((
        rgb.redComponent(),
        rgb.greenComponent(),
        rgb.blueComponent(),
        rgb.alphaComponent(),
    ))
}

/// Capture the window via macOS `screencapture` and verify PNG decoding, dimensions, and dark content.
pub fn capture_and_verify_screenshot(
    window: &NSWindow,
    out_dir: &Path,
    filename: &str,
) -> Result<String, String> {
    check_tab_order(window)?;
    capture_and_verify_window(window, out_dir, filename, 400, 300, true)
}

/// Every visible button and slider outside a table must be in the window's Tab loop.
/// Dialogs have a loop of their own, so nothing is checked while one is open.
fn check_tab_order(window: &NSWindow) -> Result<(), String> {
    let content = window.contentView().ok_or("window has no content view")?;
    let mut views = Vec::new();
    collect_views_matching(&content, &|_| true, &mut views);
    if views
        .iter()
        .any(|v| view_identifier(v).as_deref() == Some("sheet.scrim") && is_view_effectively_visible(v))
    {
        return Ok(());
    }
    let first = window.initialFirstResponder().ok_or("no initial first responder")?;
    let mut reached = vec![Retained::as_ptr(&first)];
    let mut next = unsafe { first.nextKeyView() };
    while let Some(view) = next.take() {
        let ptr = Retained::as_ptr(&view);
        if !reached.contains(&ptr) {
            reached.push(ptr);
            next = unsafe { view.nextKeyView() };
        } else if ptr != reached[0] {
            return Err("the Tab loop never returns to the search field".to_string());
        }
    }
    for view in views {
        let is_button = view.retain().downcast::<NSButton>().is_ok()
            || view.accessibilityRole().is_some_and(|r| &*r == unsafe { NSAccessibilityButtonRole });
        let is_slider = view.retain().downcast::<NSSlider>().is_ok();
        if !(is_button || is_slider)
            || !view.acceptsFirstResponder()
            || !is_view_effectively_visible(&view)
            || is_inside_table(&view)
            || reached.contains(&Retained::as_ptr(&view))
        {
            continue;
        }
        let id = view_identifier(&view).unwrap_or_else(|| "<unidentified>".to_string());
        let label = NSAccessibility::accessibilityLabel(&*view).map(|s| s.to_string());
        return Err(format!("Tab never reaches {id} ({})", label.unwrap_or_default()));
    }
    Ok(())
}

fn is_inside_table(view: &NSView) -> bool {
    let mut parent = unsafe { view.superview() };
    while let Some(v) = parent {
        if v.retain().downcast::<NSTableView>().is_ok() {
            return true;
        }
        parent = unsafe { v.superview() };
    }
    false
}

/// Capture the window without the pre-capture settle delay, for mid-flight checks.
pub fn capture_and_verify_screenshot_now(
    window: &NSWindow,
    out_dir: &Path,
    filename: &str,
) -> Result<String, String> {
    capture_and_verify_window(window, out_dir, filename, 400, 300, false)
}

/// Capture a sheet or popover window with smaller minimum dimensions.
pub fn capture_and_verify_overlay_screenshot(
    window: &NSWindow,
    out_dir: &Path,
    filename: &str,
) -> Result<String, String> {
    capture_and_verify_window(window, out_dir, filename, 180, 100, true)
}

fn capture_and_verify_window(
    window: &NSWindow,
    out_dir: &Path,
    filename: &str,
    min_w: isize,
    min_h: isize,
    settle: bool,
) -> Result<String, String> {
    if settle {
        pump_run_loop(0.2);
    }
    let path = out_dir.join(filename);
    let win_id = window.windowNumber();
    if win_id <= 0 {
        return Err(format!("window has invalid windowNumber ({win_id}) for {filename}"));
    }

    let request = out_dir.join("capture.tmp");
    fs::write(&request, format!("{win_id} {filename}\n")).map_err(|e| e.to_string())?;
    fs::rename(request, out_dir.join("capture.request")).map_err(|e| e.to_string())?;
    wait_until("guest window screenshot", Duration::from_secs(6), || path.is_file())?;

    let path_str = path.to_string_lossy();
    let data = NSData::dataWithContentsOfFile(&NSString::from_str(&path_str))
        .ok_or_else(|| format!("could not read screenshot file {}", path.display()))?;
    let rep = NSBitmapImageRep::imageRepWithData(&data)
        .ok_or_else(|| format!("invalid PNG data in {}", path.display()))?;
    let w = rep.pixelsWide();
    let h = rep.pixelsHigh();
    if w < min_w || h < min_h {
        return Err(format!(
            "screenshot {} unexpectedly small: {w}x{h}",
            path.display()
        ));
    }

    let srgb = NSColorSpace::sRGBColorSpace();
    let mut min_lum = 1.0_f64;
    let mut max_lum = 0.0_f64;
    let mut sum_lum = 0.0_f64;
    let mut samples = 0usize;
    let step_x = (w / 16).max(1);
    let step_y = (h / 12).max(1);

    let mut y = step_y / 2;
    while y < h {
        let mut x = step_x / 2;
        while x < w {
            if let Some(color) = rep.colorAtX_y(x, y) {
                if let Some(rgb) = color.colorUsingColorSpace(&srgb) {
                    let lum = 0.2126 * rgb.redComponent()
                        + 0.7152 * rgb.greenComponent()
                        + 0.0722 * rgb.blueComponent();
                    min_lum = min_lum.min(lum);
                    max_lum = max_lum.max(lum);
                    sum_lum += lum;
                    samples += 1;
                }
            }
            x += step_x;
        }
        y += step_y;
    }

    if samples == 0 {
        return Err(format!("could not sample pixels from {}", path.display()));
    }
    let avg_lum = sum_lum / samples as f64;
    if is_dark_appearance(window) {
        if avg_lum > 0.45 {
            return Err(format!(
                "screenshot {} appears too bright for dark UI (avg_lum={avg_lum:.3})",
                path.display()
            ));
        }
    } else if avg_lum < 0.50 {
        return Err(format!(
            "screenshot {} appears too dark for light UI (avg_lum={avg_lum:.3})",
            path.display()
        ));
    }
    if (max_lum - min_lum) < 0.05 {
        return Err(format!(
            "screenshot {} appears visually uniform/blank (min={min_lum:.3}, max={max_lum:.3})",
            path.display()
        ));
    }

    Ok(format!(
        "{filename} ({w}x{h}, bytes={}, avg_lum={avg_lum:.3}, contrast={:.3})",
        data.len(),
        max_lum - min_lum
    ))
}

/// Audit visible interactive controls (`NSButton`, `NSSlider`) for non-empty accessible labels.
pub fn audit_accessibility(mtm: MainThreadMarker, window: &NSWindow) -> Result<usize, String> {
    let mut checked = 0usize;
    for root in candidate_roots(mtm, window) {
        let mut views = Vec::new();
        collect_views_matching(&root, &|_| true, &mut views);
        for view in views {
            if !is_view_effectively_visible(&view) {
                continue;
            }
            let is_button = view.retain().downcast::<NSButton>().is_ok();
            let is_slider = view.retain().downcast::<NSSlider>().is_ok();
            if !is_button && !is_slider {
                continue;
            }
            checked += 1;
            let label = NSAccessibility::accessibilityLabel(&*view)
                .map(|s| s.to_string())
                .unwrap_or_default();
            let title = view
                .retain()
                .downcast::<NSButton>()
                .ok()
                .map(|b| b.title().to_string())
                .unwrap_or_default();
            if label.trim().is_empty() && title.trim().is_empty() {
                let id = view_identifier(&view).unwrap_or_else(|| "<unidentified>".to_string());
                return Err(format!("visible control '{id}' has empty AX label and title"));
            }
        }
    }
    if checked == 0 {
        return Err("no visible NSButton/NSSlider controls found in window".to_string());
    }
    Ok(checked)
}

/// Helper to check whether `view` responds to `isMainThread` / `Bool` helper if needed.
#[allow(dead_code)]
fn _bool_unused(_: Bool) {}
