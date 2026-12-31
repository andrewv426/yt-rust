use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityMenuItemRole, NSAccessibilityMenuRole, NSApplication,
    NSBezierPath, NSBorderType, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType,
    NSFontWeightRegular, NSFontWeightSemibold, NSImageView, NSPasteboard, NSPasteboardTypeString,
    NSResponder, NSScrollView, NSTableView, NSText, NSTextField, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSWindow,
};
use objc2_foundation::{
    NSEdgeInsets, NSIndexSet, NSIntersectionRect, NSObject, NSPoint, NSRect, NSSize, NSString, NSTimer, ns_string,
};

use super::announce_text;
use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::popup::{Placement, Popup, contains, place, screen_for};
use super::theme::{
    font_regular, hairline, ink, ink2, ink3, install_tracking_area, make_label, selection,
    set_tinted_symbol,
};

const PAD: f64 = 6.0;
const ROW_H: f64 = 28.0;
// same height as the playlist picker, so covers fit
const LEAD_ROW_H: f64 = 34.0;
const CAPTION_H: f64 = 26.0;
const SEPARATOR_H: f64 = 9.0;
const ROW_PAD: f64 = 8.0;
const LEAD_W: f64 = 30.0;
const LEAD_SIZE: f64 = 20.0;
const TRAILING_GAP: f64 = 24.0;
const MIN_W: f64 = 176.0;
const MAX_W: f64 = 300.0;
const MAX_LIST_H: f64 = 10.0 * LEAD_ROW_H + SEPARATOR_H + LEAD_ROW_H;
const DRAG_SLOP: f64 = 4.0;
const SUBMENU_DELAY: f64 = 0.1;
const SUBMENU_GRACE: f64 = 0.3;
const TYPE_SELECT_RESET: f64 = 1.0;

const KEY_RETURN: u16 = 36;
const KEY_SPACE: u16 = 49;
const KEY_ESCAPE: u16 = 53;
const KEY_ENTER: u16 = 76;
const KEY_HOME: u16 = 115;
const KEY_END: u16 = 119;
const KEY_LEFT: u16 = 123;
const KEY_RIGHT: u16 = 124;
const KEY_DOWN: u16 = 125;
const KEY_UP: u16 = 126;

/// What a row shows before its title.
#[derive(Clone)]
pub enum Lead {
    None,
    Playlist { url: Option<String>, art_cache: ArtCache },
    Symbol(&'static str),
}

#[derive(Clone)]
pub enum Action {
    Run(Rc<dyn Fn()>),
    Submenu(Vec<Entry>),
    Disabled,
}

#[derive(Clone)]
pub struct Item {
    pub title: String,
    pub shortcut: &'static str,
    pub lead: Lead,
    pub action: Action,
}

#[derive(Clone)]
pub enum Entry {
    Item(Item),
    Caption(String),
    Separator,
}

impl Item {
    pub fn new(title: impl Into<String>, action: Action) -> Self {
        Self { title: title.into(), shortcut: "", lead: Lead::None, action }
    }

    pub fn run(title: impl Into<String>, run: impl Fn() + 'static) -> Self {
        Self::new(title, Action::Run(Rc::new(run)))
    }

    pub fn shortcut(mut self, shortcut: &'static str) -> Self {
        self.shortcut = shortcut;
        self
    }

    pub fn lead(mut self, lead: Lead) -> Self {
        self.lead = lead;
        self
    }

    pub fn enabled_if(mut self, enabled: bool) -> Self {
        if !enabled {
            self.action = Action::Disabled;
        }
        self
    }
}

impl From<Item> for Entry {
    fn from(item: Item) -> Self {
        Entry::Item(item)
    }
}

impl Entry {
    fn is_selectable(&self) -> bool {
        matches!(self, Entry::Item(item) if !matches!(item.action, Action::Disabled))
    }

    fn submenu(&self) -> Option<&[Entry]> {
        match self {
            Entry::Item(Item { action: Action::Submenu(entries), .. }) => Some(entries),
            _ => None,
        }
    }

    fn title(&self) -> &str {
        match self {
            Entry::Item(item) => &item.title,
            Entry::Caption(text) => text,
            Entry::Separator => "",
        }
    }
}

/// The next selectable row in the direction of `delta`, wrapping at the ends.
fn step(entries: &[Entry], from: Option<usize>, delta: isize) -> Option<usize> {
    let count = entries.len() as isize;
    let start = match from {
        Some(row) => row as isize,
        None if delta > 0 => -1,
        None => count,
    };
    (1..=count)
        .map(|n| (start + n * delta).rem_euclid(count) as usize)
        .find(|&row| entries[row].is_selectable())
}

fn find_typed(entries: &[Entry], typed: &str) -> Option<usize> {
    let needle = typed.to_lowercase();
    entries
        .iter()
        .position(|e| e.is_selectable() && e.title().to_lowercase().starts_with(&needle))
}

/// True while the pointer heads from `from` to the near edge of an open submenu, so crossing
/// other rows on the way there does not close it.
fn heads_for_submenu(from: NSPoint, to: NSPoint, submenu: NSRect) -> bool {
    let edge_x = if submenu.origin.x >= from.x {
        submenu.origin.x
    } else {
        submenu.origin.x + submenu.size.width
    };
    let toward = (to.x - from.x) * (edge_x - from.x) > 0.0;
    if !toward {
        return false;
    }
    let part = (to.x - from.x) / (edge_x - from.x);
    let low = from.y + (submenu.origin.y - from.y) * part;
    let high = from.y + (submenu.origin.y + submenu.size.height - from.y) * part;
    to.y >= low && to.y <= high
}

struct RowIvars {
    row: usize,
    depth: usize,
    selected: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RowIvars]
    struct MenuRowView;

    impl MenuRowView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            if self.ivars().selected.get() {
                selection().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(self.bounds(), 5.0, 5.0)
                    .fill();
            }
        }

        #[unsafe(method(isAccessibilitySelected))]
        fn is_accessibility_selected(&self) -> bool {
            self.ivars().selected.get()
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            let menu = current();
            if let Some(menu) = &menu {
                menu.activate(self.ivars().depth, self.ivars().row, true);
            }
            menu.is_some()
        }
    }
);

struct ListIvars {
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ListIvars]
    struct MenuListView;

    impl MenuListView {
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
                NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveAlways,
            );
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.hover(event);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            self.hover(event);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, event: &NSEvent) {
            self.hover(event);
        }
    }
);

impl MenuListView {
    fn hover(&self, event: &NSEvent) {
        if let (Some(menu), Some(window)) = (current(), self.window()) {
            menu.hover(window.convertPointToScreen(event.locationInWindow()));
        }
    }
}

struct Level {
    popup: Popup,
    scroll: Retained<NSScrollView>,
    list: Retained<MenuListView>,
    entries: Vec<Entry>,
    // one slot per entry, empty for captions and separators
    rows: Vec<Option<Retained<MenuRowView>>>,
    selected: Cell<Option<usize>>,
}

struct LevelSpec<'a> {
    depth: usize,
    label: &'a str,
    placement: Placement,
}

impl Level {
    fn open(mtm: MainThreadMarker, host: &NSWindow, entries: Vec<Entry>, spec: LevelSpec) -> Self {
        let has_leads = entries
            .iter()
            .any(|e| matches!(e, Entry::Item(item) if !matches!(item.lead, Lead::None)));
        let row_h = if has_leads { LEAD_ROW_H } else { ROW_H };
        let title_x = ROW_PAD + if has_leads { LEAD_W } else { 0.0 };

        let list: Retained<MenuListView> = unsafe {
            let this = MenuListView::alloc(mtm)
                .set_ivars(ListIvars { tracking_area: RefCell::new(None) });
            msg_send![super(this), initWithFrame: NSRect::ZERO]
        };
        let built: Vec<BuiltRow> = entries
            .iter()
            .enumerate()
            .map(|(row, entry)| BuiltRow::new(mtm, entry, row, spec.depth))
            .collect();
        let wanted = built
            .iter()
            .map(|b| title_x + b.title_w + b.trailing_w + ROW_PAD)
            .fold(0.0, f64::max);
        let width = (wanted + PAD * 2.0).ceil().clamp(MIN_W, MAX_W);
        let inner_w = width - PAD * 2.0;

        let mut y = 0.0;
        for (entry, row) in entries.iter().zip(&built) {
            let h = match entry {
                Entry::Item(_) => row_h,
                Entry::Caption(_) => CAPTION_H,
                Entry::Separator => SEPARATOR_H,
            };
            row.layout(NSRect::new(NSPoint::new(0.0, y), NSSize::new(inner_w, h)), title_x);
            list.addSubview(&row.view);
            y += h;
        }
        list.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(inner_w, y)));

        let screen = screen_for(mtm, spec.placement, host);
        let list_h = y.min(MAX_LIST_H).min(screen.size.height - 40.0);
        let scroll = NSScrollView::new(mtm);
        scroll.setDrawsBackground(false);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setHasVerticalScroller(y > list_h);
        scroll.setAutohidesScrollers(true);
        scroll.setAutomaticallyAdjustsContentInsets(false);
        scroll.setContentInsets(NSEdgeInsets { top: 0.0, left: 0.0, bottom: 0.0, right: 0.0 });
        scroll.setDocumentView(Some(&list));

        let content = NSView::new(mtm);
        scroll.setFrame(NSRect::new(NSPoint::new(PAD, PAD), NSSize::new(inner_w, list_h)));
        content.addSubview(&scroll);
        content.setAccessibilityElement(true);
        content.setAccessibilityRole(Some(unsafe { NSAccessibilityMenuRole }));
        content.setAccessibilityLabel(Some(&NSString::from_str(spec.label)));
        content.setAccessibilityIdentifier(Some(if spec.depth == 0 {
            ns_string!("menu")
        } else {
            ns_string!("menu.submenu")
        }));

        let frame = place(spec.placement, NSSize::new(width, list_h + PAD * 2.0), screen);
        let popup = Popup::show(mtm, host, &content, frame, spec.depth == 0);
        Self {
            popup,
            scroll,
            list,
            entries,
            rows: built.into_iter().map(|b| b.item).collect(),
            selected: Cell::new(None),
        }
    }

    fn row_rect(&self, row: usize) -> Option<NSRect> {
        let view = self.rows.get(row)?.as_ref()?;
        let shown = NSIntersectionRect(view.visibleRect(), view.bounds());
        let in_window = view.convertRect_toView(shown, None);
        Some(self.popup.window().convertRectToScreen(in_window))
    }

    /// The selectable row under a point on the screen.
    fn row_at(&self, point: NSPoint) -> Option<usize> {
        if !contains(self.popup.frame(), point) {
            return None;
        }
        (0..self.entries.len()).find(|&row| {
            self.entries[row].is_selectable()
                && self.row_rect(row).is_some_and(|rect| contains(rect, point))
        })
    }

    fn select(&self, next: Option<usize>) -> bool {
        let prev = self.selected.replace(next);
        if prev == next {
            return false;
        }
        for (row, on) in [(prev, false), (next, true)] {
            if let Some(view) = row.and_then(|r| self.rows[r].as_ref()) {
                view.ivars().selected.set(on);
                view.setNeedsDisplay(true);
            }
        }
        true
    }

    fn select_from_keyboard(&self, next: Option<usize>) {
        let Some(row) = next else {
            return;
        };
        if self.select(next)
            && let Some(view) = &self.rows[row]
        {
            self.list.scrollRectToVisible(view.frame());
            self.scroll.reflectScrolledClipView(&self.scroll.contentView());
            announce_text(self.entries[row].title());
        }
    }
}

struct BuiltRow {
    view: Retained<NSView>,
    item: Option<Retained<MenuRowView>>,
    title: Option<Retained<NSTextField>>,
    lead: Option<Retained<NSView>>,
    trailing: Option<Retained<NSView>>,
    title_w: f64,
    trailing_w: f64,
}

impl BuiltRow {
    fn new(mtm: MainThreadMarker, entry: &Entry, row: usize, depth: usize) -> Self {
        match entry {
            Entry::Separator => {
                let line = super::theme::SurfaceView::new(mtm);
                line.set_background(Some(hairline()));
                let view = NSView::new(mtm);
                view.addSubview(&line);
                Self::plain(view, None, Some(Retained::into_super(line)), 0.0)
            }
            Entry::Caption(text) => {
                let label = make_label(mtm, text, &font_regular(11.0), &ink2());
                let view = NSView::new(mtm);
                view.addSubview(&label);
                let title_w = label.fittingSize().width;
                Self::plain(view, Some(label), None, title_w)
            }
            Entry::Item(item) => Self::item(mtm, item, row, depth),
        }
    }

    fn plain(
        view: Retained<NSView>,
        title: Option<Retained<NSTextField>>,
        lead: Option<Retained<NSView>>,
        title_w: f64,
    ) -> Self {
        Self { view, item: None, title, lead, trailing: None, title_w, trailing_w: 0.0 }
    }

    fn item(mtm: MainThreadMarker, item: &Item, row: usize, depth: usize) -> Self {
        let enabled = !matches!(item.action, Action::Disabled);
        let view: Retained<MenuRowView> = unsafe {
            let this = MenuRowView::alloc(mtm).set_ivars(RowIvars {
                row,
                depth,
                selected: Cell::new(false),
            });
            msg_send![super(this), initWithFrame: NSRect::ZERO]
        };
        view.setAccessibilityElement(true);
        view.setAccessibilityRole(Some(unsafe { NSAccessibilityMenuItemRole }));
        view.setAccessibilityLabel(Some(&NSString::from_str(&item.title)));
        view.setAccessibilityEnabled(enabled);
        view.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
            "menu.item.{}",
            item.title
        ))));

        let color = if enabled { ink() } else { ink3() };
        let title = make_label(mtm, &item.title, &font_regular(13.0), &color);
        title.setAccessibilityElement(false);
        view.addSubview(&title);

        let lead: Option<Retained<NSView>> = match &item.lead {
            Lead::None => None,
            Lead::Playlist { url, art_cache } => {
                let art = ArtView::new(mtm, 3.0);
                art_cache.bind_art(&art, url.as_deref(), ArtFallbackKind::Playlist);
                Some(Retained::into_super(art))
            }
            Lead::Symbol(name) => {
                let icon = NSImageView::new(mtm);
                set_tinted_symbol(&icon, name, 13.0, unsafe { NSFontWeightRegular }, &ink2());
                Some(Retained::into_super(Retained::into_super(icon)))
            }
        };

        let trailing: Option<Retained<NSView>> = if matches!(item.action, Action::Submenu(_)) {
            let chevron = NSImageView::new(mtm);
            set_tinted_symbol(&chevron, "chevron.right", 9.0, unsafe { NSFontWeightSemibold }, &ink2());
            Some(Retained::into_super(Retained::into_super(chevron)))
        } else if item.shortcut.is_empty() {
            None
        } else {
            let color = if enabled { ink2() } else { ink3() };
            let label = make_label(mtm, item.shortcut, &font_regular(12.0), &color);
            Some(Retained::into_super(Retained::into_super(label)))
        };
        for extra in lead.iter().chain(&trailing) {
            extra.setAccessibilityElement(false);
            view.addSubview(extra);
        }

        Self {
            title_w: title.fittingSize().width,
            trailing_w: trailing.as_ref().map_or(0.0, |t| TRAILING_GAP + t.fittingSize().width),
            view: Retained::into_super(view.clone()),
            item: Some(view),
            title: Some(title),
            lead,
            trailing,
        }
    }

    fn layout(&self, frame: NSRect, title_x: f64) {
        self.view.setFrame(frame);
        let (w, h) = (frame.size.width, frame.size.height);
        let centered = |x: f64, size: NSSize| {
            NSRect::new(NSPoint::new(x, ((h - size.height) * 0.5).round()), size)
        };
        if self.item.is_none() && self.title.is_none() {
            if let Some(line) = &self.lead {
                line.setFrame(centered(ROW_PAD, NSSize::new(w - ROW_PAD * 2.0, 1.0)));
            }
            return;
        }
        if let Some(lead) = &self.lead {
            lead.setFrame(centered(ROW_PAD, NSSize::new(LEAD_SIZE, LEAD_SIZE)));
        }
        if let Some(trailing) = &self.trailing {
            let size = trailing.fittingSize();
            trailing.setFrame(centered(w - ROW_PAD - size.width, size));
        }
        if let Some(title) = &self.title {
            let x = if self.item.is_some() { title_x } else { ROW_PAD };
            let size = NSSize::new(w - x - ROW_PAD - self.trailing_w, title.fittingSize().height);
            title.setFrame(centered(x, size));
        }
    }
}

struct OpenMenu {
    mtm: MainThreadMarker,
    host: Weak<NSWindow>,
    root: Level,
    // the submenu and the root row it belongs to
    sub: RefCell<Option<(usize, Level)>>,
    monitors: Vec<Retained<AnyObject>>,
    timer: RefCell<Option<Retained<NSTimer>>>,
    opened_at: NSPoint,
    // a press inside the menu, or a drag that started with the click that opened it
    armed: Cell<bool>,
    last_point: Cell<NSPoint>,
    typed: RefCell<(String, f64)>,
    on_close: RefCell<Option<Box<dyn FnOnce()>>>,
}

thread_local! {
    static OPEN: RefCell<Option<Rc<OpenMenu>>> = const { RefCell::new(None) };
    // set before the menu takes key status, so its host can tell a menu from a real focus loss
    static HOST: RefCell<Option<Weak<NSWindow>>> = const { RefCell::new(None) };
}

fn current() -> Option<Rc<OpenMenu>> {
    OPEN.with(|open| open.borrow().clone())
}

/// True while a menu opened from `window` is on screen.
pub fn is_open_from(window: &NSWindow) -> bool {
    HOST.with(|host| host.borrow().as_ref().and_then(|w| w.load()))
        .is_some_and(|host| std::ptr::eq(&*host, window))
}

pub fn close() {
    let Some(menu) = OPEN.with(|open| open.borrow_mut().take()) else {
        return;
    };
    menu.cancel_timer();
    for monitor in &menu.monitors {
        unsafe { NSEvent::removeMonitor(monitor) };
    }
    menu.close_submenu();
    menu.root.popup.dismiss();
    HOST.with(|host| *host.borrow_mut() = None);
    let on_close = menu.on_close.borrow_mut().take();
    if let Some(cb) = on_close {
        cb();
    }
}

pub struct Menu<'a> {
    pub label: &'a str,
    pub entries: Vec<Entry>,
    pub placement: Placement,
    /// Selects the first item right away, for menus opened without a pointer.
    pub by_keyboard: bool,
}

impl Menu<'_> {
    pub fn open(self, host: &NSWindow) {
        self.open_then(host, || {});
    }

    pub fn open_then(self, host: &NSWindow, on_close: impl FnOnce() + 'static) {
        close();
        if self.entries.is_empty() {
            return;
        }
        let mtm = MainThreadMarker::from(host);
        let host_ref = Weak::from_retained(&host.retain());
        HOST.with(|slot| *slot.borrow_mut() = Some(host_ref.clone()));
        let spec = LevelSpec { depth: 0, label: self.label, placement: self.placement };
        let root = Level::open(mtm, host, self.entries, spec);
        root.popup.set_on_resign_key(close);
        if self.by_keyboard {
            root.select_from_keyboard(step(&root.entries, None, 1));
        }
        let pointer = NSEvent::mouseLocation();
        let menu = OpenMenu {
            mtm,
            host: host_ref,
            root,
            sub: RefCell::new(None),
            monitors: install_monitors(),
            timer: RefCell::new(None),
            opened_at: pointer,
            armed: Cell::new(false),
            last_point: Cell::new(pointer),
            typed: RefCell::new((String::new(), 0.0)),
            on_close: RefCell::new(Some(Box::new(on_close))),
        };
        OPEN.with(|open| *open.borrow_mut() = Some(Rc::new(menu)));
    }
}

impl OpenMenu {
    fn cancel_timer(&self) {
        if let Some(timer) = self.timer.borrow_mut().take() {
            timer.invalidate();
        }
    }

    /// Looks at the pointer again after `delay`, to open or close the submenu under it.
    fn settle_after(&self, delay: f64) {
        self.cancel_timer();
        let done = RcBlock::new(|_: NonNull<NSTimer>| {
            if let Some(menu) = current() {
                menu.settle();
            }
        });
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_repeats_block(delay, false, &done)
        };
        *self.timer.borrow_mut() = Some(timer);
    }

    fn settle(&self) {
        let point = self.last_point.get();
        if self.point_in_submenu(point) {
            return;
        }
        let row = self.root.row_at(point);
        if row.is_none() && self.sub.borrow().is_some() {
            return;
        }
        self.root.select(row);
        match row {
            Some(row) if self.root.entries[row].submenu().is_some() => self.open_submenu(row),
            _ => self.close_submenu(),
        }
    }

    fn point_in_submenu(&self, point: NSPoint) -> bool {
        self.sub
            .borrow()
            .as_ref()
            .is_some_and(|(_, sub)| contains(sub.popup.frame(), point))
    }

    fn hover(&self, point: NSPoint) {
        let from = self.last_point.replace(point);
        if let Some((parent, sub)) = &*self.sub.borrow() {
            if contains(sub.popup.frame(), point) {
                self.cancel_timer();
                self.root.select(Some(*parent));
                sub.select(sub.row_at(point));
                return;
            }
            sub.select(None);
            let row = self.root.row_at(point);
            if row == Some(*parent) || row.is_none() {
                self.cancel_timer();
                return;
            }
            if heads_for_submenu(from, point, sub.popup.frame()) {
                self.settle_after(SUBMENU_GRACE);
                return;
            }
        }
        let row = self.root.row_at(point);
        self.close_submenu();
        if self.root.select(row) {
            self.cancel_timer();
            if row.is_some_and(|r| self.root.entries[r].submenu().is_some()) {
                self.settle_after(SUBMENU_DELAY);
            }
        }
    }

    fn open_submenu(&self, row: usize) {
        if self.sub.borrow().as_ref().is_some_and(|(open, _)| *open == row) {
            return;
        }
        self.close_submenu();
        let (Some(host), Some(entries), Some(rect)) = (
            self.host.load(),
            self.root.entries[row].submenu(),
            self.root.row_rect(row),
        ) else {
            return;
        };
        let spec = LevelSpec {
            depth: 1,
            label: self.root.entries[row].title(),
            placement: Placement::Beside {
                parent: self.root.popup.frame(),
                top: rect.origin.y + rect.size.height + PAD,
            },
        };
        let sub = Level::open(self.mtm, &host, entries.to_vec(), spec);
        *self.sub.borrow_mut() = Some((row, sub));
    }

    fn close_submenu(&self) {
        let sub = self.sub.borrow_mut().take();
        if let Some((_, level)) = sub {
            level.popup.dismiss();
        }
    }

    fn activate(&self, depth: usize, row: usize, by_keyboard: bool) {
        let action = {
            let sub = self.sub.borrow();
            let level = match (depth, sub.as_ref()) {
                (0, _) => &self.root,
                (_, Some((_, level))) => level,
                _ => return,
            };
            match &level.entries[row] {
                Entry::Item(item) => item.action.clone(),
                _ => return,
            }
        };
        match action {
            Action::Run(run) => {
                close();
                run();
            }
            Action::Submenu(_) if depth == 0 => {
                self.cancel_timer();
                self.root.select(Some(row));
                self.open_submenu(row);
                if by_keyboard && let Some((_, sub)) = &*self.sub.borrow() {
                    sub.select_from_keyboard(step(&sub.entries, None, 1));
                }
            }
            Action::Submenu(_) | Action::Disabled => {}
        }
    }

    fn activate_at(&self, point: NSPoint) {
        let hit = match &*self.sub.borrow() {
            Some((_, sub)) if contains(sub.popup.frame(), point) => sub.row_at(point).map(|r| (1, r)),
            _ => self.root.row_at(point).map(|r| (0, r)),
        };
        if let Some((depth, row)) = hit {
            self.activate(depth, row, false);
        }
    }

    fn contains(&self, point: NSPoint) -> bool {
        contains(self.root.popup.frame(), point) || self.point_in_submenu(point)
    }

    fn key_down(&self, event: &NSEvent) {
        self.cancel_timer();
        // the submenu takes the keys once something in it is selected
        let in_sub = self
            .sub
            .borrow()
            .as_ref()
            .is_some_and(|(_, sub)| sub.selected.get().is_some());
        let move_to = |pick: &dyn Fn(&Level) -> Option<usize>| {
            if let (true, Some((_, sub))) = (in_sub, &*self.sub.borrow()) {
                sub.select_from_keyboard(pick(sub));
            } else {
                let next = pick(&self.root);
                self.root.select_from_keyboard(next);
            }
            if !in_sub {
                self.close_submenu();
            }
        };
        match event.keyCode() {
            KEY_ESCAPE => close(),
            KEY_DOWN => move_to(&|level| step(&level.entries, level.selected.get(), 1)),
            KEY_UP => move_to(&|level| step(&level.entries, level.selected.get(), -1)),
            KEY_HOME => move_to(&|level| step(&level.entries, None, 1)),
            KEY_END => move_to(&|level| step(&level.entries, None, -1)),
            KEY_LEFT if in_sub => self.close_submenu(),
            KEY_RIGHT if !in_sub => {
                if let Some(row) = self.root.selected.get()
                    && self.root.entries[row].submenu().is_some()
                {
                    self.activate(0, row, true);
                }
            }
            KEY_RETURN | KEY_ENTER | KEY_SPACE => {
                let sub_row = self.sub.borrow().as_ref().and_then(|(_, sub)| sub.selected.get());
                match sub_row {
                    Some(row) => self.activate(1, row, true),
                    None => {
                        if let Some(row) = self.root.selected.get() {
                            self.activate(0, row, true);
                        }
                    }
                }
            }
            _ => {
                let Some(chars) = event.charactersIgnoringModifiers().map(|c| c.to_string()) else {
                    return;
                };
                if !chars.chars().all(char::is_alphanumeric) {
                    return;
                }
                let typed = {
                    let mut typed = self.typed.borrow_mut();
                    if event.timestamp() - typed.1 > TYPE_SELECT_RESET {
                        typed.0.clear();
                    }
                    typed.0.push_str(&chars);
                    typed.1 = event.timestamp();
                    typed.0.clone()
                };
                move_to(&|level| find_typed(&level.entries, &typed));
            }
        }
    }

    /// Returns true when the event stops here.
    fn handle(&self, event: &NSEvent) -> bool {
        let point = match event.window(self.mtm) {
            Some(window) => window.convertPointToScreen(event.locationInWindow()),
            None => event.locationInWindow(),
        };
        match event.r#type() {
            NSEventType::KeyDown => {
                if event.modifierFlags().contains(NSEventModifierFlags::Command) {
                    close();
                    return false;
                }
                self.key_down(event);
                true
            }
            NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown => {
                if self.contains(point) {
                    self.armed.set(true);
                    self.hover(point);
                    return true;
                }
                close();
                // a right click elsewhere opens the next menu straight away
                event.r#type() != NSEventType::RightMouseDown
            }
            NSEventType::LeftMouseDragged | NSEventType::RightMouseDragged => {
                let moved = (point.x - self.opened_at.x).hypot(point.y - self.opened_at.y);
                if moved > DRAG_SLOP {
                    self.armed.set(true);
                }
                self.hover(point);
                true
            }
            NSEventType::LeftMouseUp | NSEventType::RightMouseUp => {
                if !self.armed.replace(false) {
                    return false;
                }
                self.activate_at(point);
                true
            }
            NSEventType::ScrollWheel => !self.contains(point),
            _ => false,
        }
    }
}

fn install_monitors() -> Vec<Retained<AnyObject>> {
    let clicks =
        NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown;
    let in_app = clicks
        | NSEventMask::LeftMouseUp
        | NSEventMask::RightMouseUp
        | NSEventMask::LeftMouseDragged
        | NSEventMask::RightMouseDragged
        | NSEventMask::ScrollWheel
        | NSEventMask::KeyDown;
    // the menu bar would claim Return, Space and Delete before a view sees them
    let local = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
        let handled = current().is_some_and(|menu| menu.handle(unsafe { event.as_ref() }));
        if handled { std::ptr::null_mut() } else { event.as_ptr() }
    });
    // a right click reaches a window without making the app active, so watch other apps too
    let global = RcBlock::new(|_: NonNull<NSEvent>| close());
    unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(in_app, &local) }
        .into_iter()
        .chain(NSEvent::addGlobalMonitorForEventsMatchingMask_handler(clicks, &global))
        .collect()
}

pub fn is_context_click(event: &NSEvent) -> bool {
    event.r#type() == NSEventType::RightMouseDown
        || (event.r#type() == NSEventType::LeftMouseDown
            && event.modifierFlags().contains(NSEventModifierFlags::Control))
}

pub fn screen_rect(view: &NSView) -> Option<NSRect> {
    let window = view.window()?;
    Some(window.convertRectToScreen(view.convertRect_toView(view.bounds(), None)))
}

pub fn placement_for_click(event: &NSEvent, window: &NSWindow) -> Placement {
    Placement::At(window.convertPointToScreen(event.locationInWindow()))
}

fn opened_by_key(mtm: MainThreadMarker) -> bool {
    NSApplication::sharedApplication(mtm)
        .currentEvent()
        .is_some_and(|event| event.r#type() == NSEventType::KeyDown)
}

/// Opens a menu from a button. `side` picks the edge it prefers, given the button's frame.
pub fn open_from_button(
    button: &NSView,
    label: &str,
    side: fn(NSRect) -> Placement,
    entries: Vec<Entry>,
) {
    let (Some(window), Some(rect)) = (button.window(), screen_rect(button)) else {
        return;
    };
    let by_keyboard = opened_by_key(MainThreadMarker::from(button));
    Menu { label, entries, placement: side(rect), by_keyboard }.open(&window);
}

/// Opens the menu for the selected rows. `event` is the click, or none from the keyboard and
/// VoiceOver. A click on a row outside the selection selects that row first.
pub fn open_for_table(
    table: &NSTableView,
    event: Option<&NSEvent>,
    label: &str,
    entries_for: impl FnOnce() -> Option<Vec<Entry>>,
) {
    let Some(window) = table.window() else {
        return;
    };
    let row = match event {
        Some(event) => table.rowAtPoint(table.convertPoint_fromView(event.locationInWindow(), None)),
        None => table.selectedRow(),
    };
    if row < 0 {
        return;
    }
    if !table.isRowSelected(row) {
        let rows = NSIndexSet::indexSetWithIndex(row as usize);
        table.selectRowIndexes_byExtendingSelection(&rows, false);
    }
    let Some(entries) = entries_for() else {
        return;
    };
    let placement = match event {
        Some(event) => placement_for_click(event, &window),
        None => {
            let rect = window.convertRectToScreen(table.convertRect_toView(table.rectOfRow(row), None));
            Placement::At(NSPoint::new(rect.origin.x + 48.0, rect.origin.y + rect.size.height * 0.5))
        }
    };
    Menu { label, entries, placement, by_keyboard: event.is_none() }.open(&window);
}

fn text_field_editor(view: &NSView, window: &NSWindow) -> Option<Retained<NSText>> {
    if let Ok(editor) = view.retain().downcast::<NSText>() {
        return editor.isFieldEditor().then_some(editor);
    }
    let field = view.retain().downcast::<NSTextField>().ok()?;
    if !field.isEditable() || !field.isEnabled() {
        return None;
    }
    if field.currentEditor().is_none() {
        window.makeFirstResponder(Some(&field));
    }
    field.currentEditor()
}

fn text_menu(editor: &Retained<NSText>) -> Vec<Entry> {
    let has_selection = editor.selectedRange().length > 0;
    let has_text = !editor.string().is_empty();
    let can_paste = NSPasteboard::generalPasteboard()
        .stringForType(unsafe { NSPasteboardTypeString })
        .is_some();
    let item = |title: &str, shortcut, enabled, act: unsafe fn(&NSText, Option<&AnyObject>)| {
        let editor = Weak::from_retained(editor);
        Item::run(title, move || {
            if let Some(editor) = editor.load() {
                unsafe { act(&editor, None) };
            }
        })
        .shortcut(shortcut)
        .enabled_if(enabled)
        .into()
    };
    vec![
        item("Cut", "⌘X", has_selection, NSText::cut),
        item("Copy", "⌘C", has_selection, NSText::copy),
        item("Paste", "⌘V", can_paste, NSText::paste),
        Entry::Separator,
        item("Select all", "⌘A", has_text, NSText::selectAll),
    ]
}

/// Gives every text field in the app this menu. Call once.
pub fn install_text_field_menu(mtm: MainThreadMarker) {
    let block = RcBlock::new(move |event_ptr: NonNull<NSEvent>| -> *mut NSEvent {
        let event = unsafe { event_ptr.as_ref() };
        let open = || {
            if !is_context_click(event) {
                return None;
            }
            let window = event.window(mtm)?;
            let content = window.contentView()?;
            let point = event.locationInWindow();
            let in_parent = unsafe { content.superview() }
                .map_or(point, |frame| frame.convertPoint_fromView(point, None));
            let editor = text_field_editor(&*content.hitTest(in_parent)?, &window)?;
            Menu {
                label: "Edit",
                entries: text_menu(&editor),
                placement: placement_for_click(event, &window),
                by_keyboard: false,
            }
            .open(&window);
            Some(())
        };
        if open().is_some() { std::ptr::null_mut() } else { event_ptr.as_ptr() }
    });
    let mask = NSEventMask::RightMouseDown | NSEventMask::LeftMouseDown;
    // lives as long as the app
    std::mem::forget(unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries() -> Vec<Entry> {
        vec![
            Entry::Caption("3 songs".into()),
            Item::run("Play now", || {}).into(),
            Item::run("Play next", || {}).enabled_if(false).into(),
            Entry::Separator,
            Item::run("Open on YouTube", || {}).into(),
        ]
    }

    #[test]
    fn arrow_keys_skip_what_cannot_be_chosen_and_wrap() {
        let entries = entries();
        assert_eq!(step(&entries, None, 1), Some(1));
        assert_eq!(step(&entries, Some(1), 1), Some(4));
        assert_eq!(step(&entries, Some(4), 1), Some(1));
        assert_eq!(step(&entries, Some(1), -1), Some(4));
        assert_eq!(step(&entries, None, -1), Some(4));
    }

    #[test]
    fn arrow_keys_do_nothing_when_every_item_is_disabled() {
        let off = vec![Entry::Separator, Item::run("Cut", || {}).enabled_if(false).into()];
        assert_eq!(step(&off, None, 1), None);
        assert_eq!(step(&[], None, 1), None);
    }

    #[test]
    fn typing_finds_enabled_items_by_prefix() {
        let entries = entries();
        assert_eq!(find_typed(&entries, "o"), Some(4));
        assert_eq!(find_typed(&entries, "play n"), Some(1));
        assert_eq!(find_typed(&entries, "play next"), None);
    }

    #[test]
    fn diagonal_moves_toward_a_submenu_keep_it_open() {
        let submenu = NSRect::new(NSPoint::new(200.0, 0.0), NSSize::new(100.0, 200.0));
        let from = NSPoint::new(100.0, 180.0);
        assert!(heads_for_submenu(from, NSPoint::new(120.0, 160.0), submenu));
        assert!(!heads_for_submenu(from, NSPoint::new(101.0, 160.0), submenu));
        assert!(!heads_for_submenu(from, NSPoint::new(90.0, 180.0), submenu));

        let on_the_left = NSRect::new(NSPoint::new(-150.0, 0.0), NSSize::new(100.0, 200.0));
        assert!(heads_for_submenu(from, NSPoint::new(80.0, 170.0), on_the_left));
        assert!(!heads_for_submenu(from, NSPoint::new(120.0, 170.0), on_the_left));
    }
}
