use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::NSObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSBezierPath, NSBorderType, NSEvent,
    NSFontWeightSemibold, NSImageView, NSMenu, NSResponder, NSScrollView, NSTextAlignment,
    NSTextField, NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, ns_string};

use crate::app::Message;
use crate::model::{HomeFeed, HomeShelf, ShelfSong, Song, VideoId};

use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::theme::{
    ActionButton, ButtonStyle, EqualizerView, SurfaceView, color_accent, color_row_hover,
    color_subdued, color_text, font_medium, font_mono_digits, font_regular, font_semibold,
    format_accessible_duration, format_duration, hex_color, install_tracking_area,
    is_pointer_in_view, make_label, symbol_with_color,
};

const PAD_X: f64 = 20.0;
const PAD_TOP: f64 = 16.0;
const PAD_BOTTOM: f64 = 32.0;
const SECTION_GAP: f64 = 36.0;
const HEADER_H: f64 = 28.0;
const HEADER_GAP: f64 = 12.0;
const ROW_H: f64 = 56.0;
const ROW_COL_GAP: f64 = 24.0;
const CARD_GAP_X: f64 = 16.0;
const CARD_GAP_Y: f64 = 20.0;
const CARD_MIN_W: f64 = 240.0;
const CARD_TEXT_H: f64 = 47.0;
const TWO_COLUMN_MIN_W: f64 = 640.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemShape {
    Row,
    Pick,
    Card,
}

pub struct HomeItemIvars {
    shape: ItemShape,
    hovered: Cell<bool>,
    pressed: Cell<bool>,
    current: Cell<bool>,
    ax_base: RefCell<String>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
    art: Retained<ArtView>,
    title: Retained<NSTextField>,
    subtitle: Retained<NSTextField>,
    rank: Retained<NSTextField>,
    duration: Retained<NSTextField>,
    art_overlay: Retained<SurfaceView>,
    play_glyph: Retained<NSImageView>,
    eq: Retained<EqualizerView>,
    more: Retained<ActionButton>,
    fab: Retained<ActionButton>,
    on_activate: RefCell<Option<Box<dyn Fn()>>>,
    on_menu: RefCell<Option<Box<dyn Fn() -> Option<Retained<NSMenu>>>>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = HomeItemIvars]
    pub struct HomeItemView;

    impl HomeItemView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            if self.ivars().shape != ItemShape::Card && self.ivars().hovered.get() {
                color_row_hover().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(self.bounds(), 4.0, 4.0)
                    .fill();
            }
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring_mask(&self) {
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(self.focus_rect(), 4.0, 4.0)
                .fill();
        }

        #[unsafe(method(focusRingMaskBounds))]
        fn focus_ring_mask_bounds(&self) -> NSRect {
            self.focus_rect()
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            install_tracking_area(
                self,
                &self.ivars().tracking_area,
                NSTrackingAreaOptions::MouseEnteredAndExited | NSTrackingAreaOptions::ActiveInKeyWindow,
            );
            // scrolling under a still pointer sends no enter/exit, so re-read the pointer here
            self.set_hovered(is_pointer_in_view(self));
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.set_hovered(true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.set_hovered(false);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            self.ivars().pressed.set(true);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let pt = self.convertPoint_fromView(event.locationInWindow(), None);
            let size = self.bounds().size;
            let inside = pt.x >= 0.0 && pt.y >= 0.0 && pt.x <= size.width && pt.y <= size.height;
            if self.ivars().pressed.replace(false) && inside {
                self.activate();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if matches!(event.keyCode(), 36 | 76) {
                self.activate();
                return;
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }

        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, _event: &NSEvent) -> Option<Retained<NSMenu>> {
            self.ivars().on_menu.borrow().as_ref().and_then(|cb| cb())
        }

        // labels and artwork would swallow clicks, so the whole item answers except its buttons
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: point] };
            let ivars = self.ivars();
            hit.map(|hit| {
                let on_button = [&ivars.more, &ivars.fab]
                    .into_iter()
                    .any(|button| !button.isHidden() && hit.isDescendantOf(button));
                if on_button { hit } else { Retained::into_super(self.retain()) }
            })
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            self.activate();
            true
        }
    }
);

impl HomeItemView {
    fn new(mtm: MainThreadMarker, shape: ItemShape) -> Retained<Self> {
        let art = ArtView::new(mtm, 4.0);
        let title = make_label(mtm, "", &font_medium(14.0), &color_text());
        let subtitle = make_label(mtm, "", &font_regular(13.0), &color_subdued());
        let rank = make_label(mtm, "", &font_mono_digits(14.0), &color_subdued());
        rank.setAlignment(NSTextAlignment::Right);
        let duration = make_label(mtm, "", &font_mono_digits(13.0), &color_subdued());
        duration.setAlignment(NSTextAlignment::Right);
        let art_overlay = SurfaceView::new(mtm);
        art_overlay.set_background(Some(hex_color(0x0C0B0A, 0.55)));
        art_overlay.set_corner_radius(4.0);
        let play_glyph = NSImageView::new(mtm);
        if let Some(img) =
            symbol_with_color("play.fill", 12.0, unsafe { NSFontWeightSemibold }, &color_text())
        {
            play_glyph.setImage(Some(&img));
        }
        let eq = EqualizerView::new(mtm);
        let more = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        more.set_symbol("ellipsis", 14.0, "More actions");
        let fab = ActionButton::new(mtm, ButtonStyle::AccentCircle);
        fab.set_symbol("play.fill", 15.0, "Play");
        for label in [&title, &subtitle, &rank, &duration] {
            label.setAccessibilityElement(false);
        }
        play_glyph.setAccessibilityElement(false);

        let this = Self::alloc(mtm).set_ivars(HomeItemIvars {
            shape,
            hovered: Cell::new(false),
            pressed: Cell::new(false),
            current: Cell::new(false),
            ax_base: RefCell::new(String::new()),
            tracking_area: RefCell::new(None),
            art,
            title,
            subtitle,
            rank,
            duration,
            art_overlay,
            play_glyph,
            eq,
            more,
            fab,
            on_activate: RefCell::new(None),
            on_menu: RefCell::new(None),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        let iv = view.ivars();
        view.addSubview(&iv.art);
        view.addSubview(&iv.title);
        view.addSubview(&iv.subtitle);
        match shape {
            ItemShape::Row => {
                view.addSubview(&iv.rank);
                view.addSubview(&iv.play_glyph);
                view.addSubview(&iv.eq);
                view.addSubview(&iv.more);
            }
            ItemShape::Pick => {
                view.addSubview(&iv.art_overlay);
                view.addSubview(&iv.play_glyph);
                view.addSubview(&iv.eq);
                view.addSubview(&iv.duration);
                view.addSubview(&iv.more);
            }
            ItemShape::Card => view.addSubview(&iv.fab),
        }
        view.setAccessibilityElement(true);
        view.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
        view.sync_visuals();
        view
    }

    fn set_song(&self, entry: &ShelfSong, index: usize, art_cache: &ArtCache) {
        let iv = self.ivars();
        let song = &entry.song;
        let byline = byline(entry);
        iv.title.setStringValue(&NSString::from_str(&song.title));
        iv.subtitle.setStringValue(&NSString::from_str(&byline));
        iv.rank.setStringValue(&NSString::from_str(&(index + 1).to_string()));
        iv.duration.setStringValue(&NSString::from_str(&format_duration(song.duration_secs)));
        let target_px = if iv.shape == ItemShape::Card { 640 } else { 80 };
        art_cache.bind_art_sized(&iv.art, song.thumbnail_url.as_deref(), target_px, ArtFallbackKind::Song);
        self.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
            "home.song.{}",
            song.video_id.0
        ))));
        let mut ax = song.title.clone();
        if !byline.is_empty() {
            ax.push_str(", ");
            ax.push_str(&byline);
        }
        match iv.shape {
            ItemShape::Row => ax = format!("{}. {ax}", index + 1),
            ItemShape::Pick => {
                if let Some(secs) = song.duration_secs {
                    ax.push_str(", ");
                    ax.push_str(&format_accessible_duration(secs));
                }
            }
            ItemShape::Card => {}
        }
        *iv.ax_base.borrow_mut() = ax;
        self.sync_ax_label();
    }

    fn set_current(&self, current: bool, playing: bool) {
        let iv = self.ivars();
        if iv.current.replace(current) != current {
            let color = if current { color_accent() } else { color_text() };
            iv.title.setTextColor(Some(&color));
            self.sync_ax_label();
            self.sync_visuals();
        }
        iv.eq.set_playing(current && playing);
    }

    fn set_hovered(&self, hovered: bool) {
        if self.ivars().hovered.replace(hovered) != hovered {
            self.sync_visuals();
            self.setNeedsDisplay(true);
        }
    }

    fn sync_visuals(&self) {
        let iv = self.ivars();
        let hovered = iv.hovered.get();
        let current = iv.current.get();
        // hover-only buttons stay in the AX tree, so fade them instead of hiding
        let reveal = if hovered { 1.0 } else { 0.0 };
        iv.more.setAlphaValue(reveal);
        iv.fab.setAlphaValue(reveal);
        iv.rank.setHidden(hovered || current);
        iv.art_overlay.setHidden(!(hovered || current));
        iv.play_glyph.setHidden(!hovered || current);
        iv.eq.setHidden(!current);
    }

    fn sync_ax_label(&self) {
        let iv = self.ivars();
        let base = iv.ax_base.borrow();
        let label = if iv.current.get() {
            format!("Now playing, {base}")
        } else {
            base.clone()
        };
        self.setAccessibilityLabel(Some(&NSString::from_str(&label)));
    }

    fn activate(&self) {
        if let Some(cb) = self.ivars().on_activate.borrow().as_ref() {
            cb();
        }
    }

    fn art_height(&self) -> f64 {
        (self.bounds().size.height - CARD_TEXT_H).max(0.0)
    }

    fn focus_rect(&self) -> NSRect {
        match self.ivars().shape {
            ItemShape::Row | ItemShape::Pick => self.bounds(),
            ItemShape::Card => NSRect::new(
                NSPoint::ZERO,
                NSSize::new(self.bounds().size.width, self.art_height()),
            ),
        }
    }

    fn layout_contents(&self) {
        let iv = self.ivars();
        let w = self.bounds().size.width;
        match iv.shape {
            ItemShape::Row => {
                iv.rank.setFrame(NSRect::new(NSPoint::new(0.0, 18.0), NSSize::new(32.0, 20.0)));
                iv.play_glyph.setFrame(NSRect::new(NSPoint::new(16.0, 20.0), NSSize::new(16.0, 16.0)));
                iv.eq.setFrame(NSRect::new(NSPoint::new(16.0, 20.0), NSSize::new(16.0, 16.0)));
                iv.art.setFrame(NSRect::new(NSPoint::new(44.0, 8.0), NSSize::new(40.0, 40.0)));
                let text_w = (w - 96.0 - 36.0).max(40.0);
                iv.title.setFrame(NSRect::new(NSPoint::new(96.0, 9.0), NSSize::new(text_w, 18.0)));
                iv.subtitle.setFrame(NSRect::new(NSPoint::new(96.0, 29.0), NSSize::new(text_w, 17.0)));
                iv.more.setFrame(NSRect::new(NSPoint::new(w - 32.0, 14.0), NSSize::new(28.0, 28.0)));
            }
            ItemShape::Pick => {
                let art = NSRect::new(NSPoint::new(8.0, 8.0), NSSize::new(40.0, 40.0));
                iv.art.setFrame(art);
                iv.art_overlay.setFrame(art);
                iv.play_glyph.setFrame(NSRect::new(NSPoint::new(20.0, 20.0), NSSize::new(16.0, 16.0)));
                iv.eq.setFrame(NSRect::new(NSPoint::new(20.0, 20.0), NSSize::new(16.0, 16.0)));
                let text_w = (w - 60.0 - 36.0 - 52.0).max(40.0);
                iv.title.setFrame(NSRect::new(NSPoint::new(60.0, 9.0), NSSize::new(text_w, 18.0)));
                iv.subtitle.setFrame(NSRect::new(NSPoint::new(60.0, 29.0), NSSize::new(text_w, 17.0)));
                iv.duration.setFrame(NSRect::new(NSPoint::new(w - 84.0, 18.0), NSSize::new(48.0, 20.0)));
                iv.more.setFrame(NSRect::new(NSPoint::new(w - 32.0, 14.0), NSSize::new(28.0, 28.0)));
            }
            ItemShape::Card => {
                let art_h = self.art_height();
                iv.art.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(w, art_h)));
                iv.fab.setFrame(NSRect::new(
                    NSPoint::new(w - 48.0, (art_h - 48.0).max(0.0)),
                    NSSize::new(40.0, 40.0),
                ));
                iv.title.setFrame(NSRect::new(NSPoint::new(0.0, art_h + 10.0), NSSize::new(w, 18.0)));
                iv.subtitle.setFrame(NSRect::new(NSPoint::new(0.0, art_h + 30.0), NSSize::new(w, 17.0)));
            }
        }
    }
}

fn byline(entry: &ShelfSong) -> String {
    let song = &entry.song;
    let mut parts = Vec::new();
    if !song.artists.is_empty() {
        parts.push(song.artists.join(", "));
    }
    if let Some(extra) = entry.detail.as_ref().or(song.album.as_ref()) {
        parts.push(extra.clone());
    }
    parts.join(" · ")
}

struct Section {
    rows: bool,
    title: Retained<NSTextField>,
    toggle: Retained<ActionButton>,
    items: Vec<Retained<HomeItemView>>,
}

pub struct HomeView {
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    art_cache: ArtCache,
    song_menu: Rc<dyn Fn(&Song) -> Option<Retained<NSMenu>>>,
    pub scroll: Retained<NSScrollView>,
    doc: Retained<SurfaceView>,
    sections: RefCell<Vec<Section>>,
    feed: RefCell<Option<HomeFeed>>,
    expanded: RefCell<HashSet<usize>>,
    laid_out_width: Cell<f64>,
}

impl HomeView {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        art_cache: ArtCache,
        song_menu: Rc<dyn Fn(&Song) -> Option<Retained<NSMenu>>>,
    ) -> Self {
        let doc = SurfaceView::new(mtm);
        doc.set_background(None);
        let scroll = NSScrollView::new(mtm);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setHasHorizontalScroller(false);
        scroll.setAutohidesScrollers(true);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setDocumentView(Some(&doc));
        scroll.setAccessibilityIdentifier(Some(ns_string!("home.view")));
        scroll.setHidden(true);
        Self {
            mtm,
            send,
            art_cache,
            song_menu,
            scroll,
            doc,
            sections: RefCell::new(Vec::new()),
            feed: RefCell::new(None),
            expanded: RefCell::new(HashSet::new()),
            laid_out_width: Cell::new(-1.0),
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.scroll.setHidden(!visible);
    }

    pub fn render(
        &self,
        feed: &HomeFeed,
        expanded: &HashSet<usize>,
        current: Option<&VideoId>,
        playing: bool,
    ) {
        let rebuilt = self.feed.borrow().as_ref() != Some(feed);
        if rebuilt {
            self.rebuild(feed);
            *self.feed.borrow_mut() = Some(feed.clone());
        }
        let expanded_changed = *self.expanded.borrow() != *expanded;
        if rebuilt || expanded_changed {
            *self.expanded.borrow_mut() = expanded.clone();
            self.wire_toggles();
            self.laid_out_width.set(-1.0);
        }
        for (section, shelf) in self.sections.borrow().iter().zip(&feed.shelves) {
            for (item, entry) in section.items.iter().zip(shelf.songs()) {
                let is_current = current == Some(&entry.song.video_id);
                item.set_current(is_current, playing);
            }
        }
        self.layout();
        if rebuilt {
            self.doc.scrollPoint(NSPoint::ZERO);
        }
    }

    fn rebuild(&self, feed: &HomeFeed) {
        for section in self.sections.borrow_mut().drain(..) {
            section.title.removeFromSuperview();
            section.toggle.removeFromSuperview();
            for item in section.items {
                item.ivars().eq.stop_timer();
                item.removeFromSuperview();
            }
        }
        let mut sections = Vec::new();
        for (index, shelf) in feed.shelves.iter().enumerate() {
            let shape = match shelf {
                HomeShelf::Ranked { .. } => ItemShape::Row,
                HomeShelf::Picks { .. } => ItemShape::Pick,
                HomeShelf::Videos { .. } => ItemShape::Card,
            };
            let title = make_label(self.mtm, shelf.title(), &font_semibold(22.0), &color_text());
            title.setAccessibilityIdentifier(Some(&NSString::from_str(&format!("home.shelf.{index}"))));
            let toggle = ActionButton::new(self.mtm, ButtonStyle::Text);
            toggle.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
                "home.shelf.{index}.showAll"
            ))));
            self.doc.addSubview(&title);
            self.doc.addSubview(&toggle);
            let items = shelf
                .songs()
                .iter()
                .enumerate()
                .map(|(i, entry)| self.make_item(shape, entry, i))
                .collect();
            let rows = shape != ItemShape::Card;
            sections.push(Section { rows, title, toggle, items });
        }
        *self.sections.borrow_mut() = sections;
    }

    fn make_item(&self, shape: ItemShape, entry: &ShelfSong, index: usize) -> Retained<HomeItemView> {
        let item = HomeItemView::new(self.mtm, shape);
        item.set_song(entry, index, &self.art_cache);

        let play: Rc<dyn Fn()> = {
            let send = self.send.clone();
            let song = entry.song.clone();
            Rc::new(move || send(Message::PlayNow(vec![song.clone()])))
        };
        let play_item = play.clone();
        *item.ivars().on_activate.borrow_mut() = Some(Box::new(move || play_item()));
        item.ivars().fab.set_on_click(move || play());

        let menu_for_item = self.song_menu.clone();
        let song = entry.song.clone();
        *item.ivars().on_menu.borrow_mut() = Some(Box::new(move || menu_for_item(&song)));

        let menu_for_more = self.song_menu.clone();
        let song = entry.song.clone();
        let more_weak = Weak::from_retained(&item.ivars().more);
        item.ivars().more.set_on_click(move || {
            let Some(button) = more_weak.load() else {
                return;
            };
            if let Some(menu) = menu_for_more(&song) {
                let height = button.bounds().size.height;
                menu.popUpMenuPositioningItem_atLocation_inView(
                    None,
                    NSPoint::new(0.0, height + 4.0),
                    Some(&button),
                );
            }
        });

        self.doc.addSubview(&item);
        item
    }

    fn wire_toggles(&self) {
        let expanded = self.expanded.borrow();
        for (index, section) in self.sections.borrow().iter().enumerate() {
            let is_expanded = expanded.contains(&index);
            section
                .toggle
                .set_label_text(if is_expanded { "Show less" } else { "Show all" });
            let send = self.send.clone();
            section.toggle.set_on_click(move || {
                send(Message::SetHomeShelfExpanded {
                    index,
                    expanded: !is_expanded,
                })
            });
        }
    }

    pub fn layout(&self) {
        let width = self.scroll.contentSize().width;
        if width <= 0.0 || (width - self.laid_out_width.get()).abs() < 0.5 {
            return;
        }
        self.laid_out_width.set(width);

        let inner = (width - PAD_X * 2.0).max(200.0);
        let expanded = self.expanded.borrow();
        let mut y = PAD_TOP;
        for (index, section) in self.sections.borrow().iter().enumerate() {
            if index > 0 {
                y += SECTION_GAP;
            }
            let is_expanded = expanded.contains(&index);
            let total = section.items.len();
            let items_y = y + HEADER_H + HEADER_GAP;

            let (collapsed, body_h) = if section.rows {
                let columns = if inner >= TWO_COLUMN_MIN_W { 2 } else { 1 };
                let collapsed = columns * 5;
                let shown = if is_expanded { total } else { total.min(collapsed) };
                let per_column = shown.div_ceil(columns).max(1);
                let col_w = (inner - ROW_COL_GAP * (columns - 1) as f64) / columns as f64;
                for (i, item) in section.items.iter().enumerate() {
                    item.setHidden(i >= shown);
                    if i >= shown {
                        continue;
                    }
                    let (col, row) = (i / per_column, i % per_column);
                    item.setFrame(NSRect::new(
                        NSPoint::new(PAD_X + col as f64 * (col_w + ROW_COL_GAP), items_y + row as f64 * ROW_H),
                        NSSize::new(col_w, ROW_H),
                    ));
                    item.layout_contents();
                }
                (collapsed, per_column as f64 * ROW_H)
            } else {
                let columns = (((inner + CARD_GAP_X) / (CARD_MIN_W + CARD_GAP_X)).floor() as usize).max(2);
                let card_w = (inner - CARD_GAP_X * (columns - 1) as f64) / columns as f64;
                let card_h = (card_w * 9.0 / 16.0).round() + CARD_TEXT_H;
                let shown = if is_expanded { total } else { total.min(columns) };
                let rows = shown.div_ceil(columns).max(1);
                for (i, item) in section.items.iter().enumerate() {
                    item.setHidden(i >= shown);
                    if i >= shown {
                        continue;
                    }
                    let (col, row) = (i % columns, i / columns);
                    item.setFrame(NSRect::new(
                        NSPoint::new(
                            PAD_X + col as f64 * (card_w + CARD_GAP_X),
                            items_y + row as f64 * (card_h + CARD_GAP_Y),
                        ),
                        NSSize::new(card_w, card_h),
                    ));
                    item.layout_contents();
                }
                (columns, rows as f64 * card_h + (rows - 1) as f64 * CARD_GAP_Y)
            };

            let toggle_w = 80.0;
            section.title.setFrame(NSRect::new(
                NSPoint::new(PAD_X, y),
                NSSize::new((inner - toggle_w - 12.0).max(80.0), HEADER_H),
            ));
            section.toggle.setHidden(total <= collapsed);
            section.toggle.setFrame(NSRect::new(
                NSPoint::new(PAD_X + inner - toggle_w, y + 2.0),
                NSSize::new(toggle_w, 24.0),
            ));
            y = items_y + body_h;
        }
        y += PAD_BOTTOM;
        let doc_h = y.max(self.scroll.contentSize().height);
        self.doc.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(width, doc_h)));
    }
}
