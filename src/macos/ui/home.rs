use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::NSObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSBezierPath, NSBorderType, NSEvent,
    NSFocusRingType, NSFontWeightSemibold, NSImageView, NSResponder, NSScrollView,
    NSTextAlignment, NSTextField, NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, ns_string};

use crate::app::Message;
use crate::model::{HomeFeed, HomeShelf, ShelfSong, Song, VideoId};

use super::accent::current_accent_color;
use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::menu::{self, Entry, Menu};
use super::popup::Placement;
use super::theme::{
    ActionButton, FocusRing, ButtonStyle, EqualizerView, SurfaceView, hover, ink2, ink,
    font_medium, font_mono_digits, font_regular, font_semibold, format_accessible_duration,
    format_duration, hex_color, install_tracking_area, is_pointer_in_view, make_label, rgba,
    symbol_with_color,
};

const PAD_X: f64 = 24.0;
const PAD_TOP: f64 = 8.0;
const PAD_BOTTOM: f64 = 32.0;
const SECTION_GAP: f64 = 32.0;
const HEADER_H: f64 = 32.0;
const HEADER_GAP: f64 = 4.0;
const ROW_H: f64 = 52.0;
const ROW_PAD_X: f64 = 10.0;
const ROW_GAP: f64 = 12.0;
const ART_SZ: f64 = 40.0;
const RANK_W: f64 = 24.0;
const ROW_COL_GAP: f64 = 40.0;
const TWO_COLUMN_MIN_W: f64 = 720.0;

// Trending rows lead with a rank; Quick picks rows lead with the thumbnail and end with a duration
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemShape {
    Ranked,
    Pick,
}

pub struct HomeItemIvars {
    shape: ItemShape,
    hovered: Cell<bool>,
    ring: FocusRing,
    pressed: Cell<bool>,
    current: Cell<bool>,
    playing: Cell<bool>,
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
    on_activate: RefCell<Option<Box<dyn Fn()>>>,
    on_menu: RefCell<Option<Box<dyn Fn() -> Vec<Entry>>>>,
    // keeps the row lit while its menu is open
    menu_open: Cell<bool>,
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
            if self.ivars().hovered.get() {
                hover().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(self.bounds(), 6.0, 6.0)
                    .fill();
            }
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok {
                self.ivars().ring.set_focused(self, true);
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let ok: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok {
                self.ivars().ring.set_focused(self, false);
            }
            ok
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, new_size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: new_size] };
            self.ivars().ring.sync(self);
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] };
            self.ivars().ring.sync(self);
            self.setNeedsDisplay(true);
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
        fn mouse_down(&self, event: &NSEvent) {
            if menu::is_context_click(event) {
                self.open_context_menu(Some(event));
                return;
            }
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

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.open_context_menu(Some(event));
        }

        // Control-Return and the VoiceOver menu command
        #[unsafe(method(showContextMenuForSelection:))]
        fn show_context_menu_for_selection(&self, _sender: Option<&NSObject>) {
            self.open_context_menu(None);
        }

        // labels and artwork would swallow clicks, so the whole row answers
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: point] };
            hit.map(|_| Retained::into_super(self.retain()))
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
        let art = ArtView::new(mtm, 3.0);
        let title = make_label(mtm, "", &font_medium(13.0), &ink());
        let subtitle = make_label(mtm, "", &font_regular(12.0), &ink2());
        let rank = make_label(mtm, "", &font_mono_digits(13.0), &ink2());
        rank.setAlignment(NSTextAlignment::Right);
        let duration = make_label(mtm, "", &font_mono_digits(12.0), &ink2());
        duration.setAlignment(NSTextAlignment::Right);
        let art_overlay = SurfaceView::new(mtm);
        art_overlay.set_background(Some(rgba(0.0, 0.0, 0.0, 0.5)));
        art_overlay.set_corner_radius(3.0);
        let play_glyph = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "play.fill",
            12.0,
            unsafe { NSFontWeightSemibold },
            &hex_color(0xEDECE9, 1.0),
        ) {
            play_glyph.setImage(Some(&img));
        }
        let eq = EqualizerView::new(mtm);
        eq.set_on_art(true);
        for label in [&title, &subtitle, &rank, &duration] {
            label.setAccessibilityElement(false);
        }
        play_glyph.setAccessibilityElement(false);

        let this = Self::alloc(mtm).set_ivars(HomeItemIvars {
            shape,
            hovered: Cell::new(false),
            ring: FocusRing::new(-3.0, 6.0),
            pressed: Cell::new(false),
            current: Cell::new(false),
            playing: Cell::new(false),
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
            on_activate: RefCell::new(None),
            on_menu: RefCell::new(None),
            menu_open: Cell::new(false),
        });
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        view.setFocusRingType(NSFocusRingType::None);
        let iv = view.ivars();
        view.addSubview(&iv.art);
        view.addSubview(&iv.art_overlay);
        view.addSubview(&iv.title);
        view.addSubview(&iv.subtitle);
        if shape == ItemShape::Ranked {
            view.addSubview(&iv.rank);
        }
        view.addSubview(&iv.duration);
        view.addSubview(&iv.play_glyph);
        view.addSubview(&iv.eq);
        view.setAccessibilityElement(true);
        view.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
        view.sync_visuals();
        view
    }

    fn set_song(&self, entry: &ShelfSong, index: usize, art_cache: &ArtCache) {
        let iv = self.ivars();
        let song = &entry.song;
        let artist_line = song.artist_names();
        let trailing = match iv.shape {
            ItemShape::Ranked => entry
                .detail
                .clone()
                .or_else(|| song.duration_secs.map(|s| format_duration(Some(s))))
                .unwrap_or_default(),
            ItemShape::Pick => format_duration(song.duration_secs),
        };
        iv.title.setStringValue(&NSString::from_str(&song.title));
        iv.subtitle.setStringValue(&NSString::from_str(&artist_line));
        iv.rank.setStringValue(&NSString::from_str(&(index + 1).to_string()));
        iv.duration.setStringValue(&NSString::from_str(&trailing));
        art_cache.bind_art_sized(&iv.art, song.thumbnail_url.as_deref(), 80, ArtFallbackKind::Song);
        self.setAccessibilityIdentifier(Some(&NSString::from_str(&format!(
            "home.song.{}",
            song.video_id.0
        ))));
        let mut ax = match iv.shape {
            ItemShape::Ranked => format!("{}. {}", index + 1, song.title),
            ItemShape::Pick => song.title.clone(),
        };
        if !artist_line.is_empty() {
            ax.push_str(", ");
            ax.push_str(&artist_line);
        }
        match (iv.shape, entry.detail.as_deref(), song.duration_secs) {
            (ItemShape::Ranked, Some(detail), _) => {
                ax.push_str(", ");
                ax.push_str(detail);
            }
            (_, _, Some(secs)) => {
                ax.push_str(", ");
                ax.push_str(&format_accessible_duration(secs));
            }
            _ => {}
        }
        *iv.ax_base.borrow_mut() = ax;
        self.sync_ax_label();
    }

    fn set_current(&self, current: bool, playing: bool) {
        let iv = self.ivars();
        let changed = iv.current.replace(current) != current || iv.playing.replace(playing) != playing;
        if changed || (current && playing) {
            let color = if !current {
                ink()
            } else if playing {
                current_accent_color()
            } else {
                ink2()
            };
            iv.title.setTextColor(Some(&color));
        }
        if changed {
            self.sync_ax_label();
            self.sync_visuals();
        }
        iv.eq.set_playing(current && playing);
    }

    fn sync_accent(&self) {
        let iv = self.ivars();
        if iv.current.get() && iv.playing.get() {
            iv.title.setTextColor(Some(&current_accent_color()));
        }
        iv.eq.sync_accent();
    }

    fn open_context_menu(&self, event: Option<&NSEvent>) {
        let (Some(window), Some(rect)) = (self.window(), menu::screen_rect(self)) else {
            return;
        };
        let Some(entries) = self.ivars().on_menu.borrow().as_ref().map(|cb| cb()) else {
            return;
        };
        let placement = event.map_or(
            Placement::At(NSPoint::new(rect.origin.x + 48.0, rect.origin.y + rect.size.height * 0.5)),
            |event| menu::placement_for_click(event, &window),
        );
        let row = Weak::from_retained(&self.retain());
        let menu = Menu { label: "Song", entries, placement, by_keyboard: event.is_none() };
        menu.open_then(&window, move || {
            if let Some(row) = row.load() {
                row.ivars().menu_open.set(false);
                row.set_hovered(is_pointer_in_view(&row));
            }
        });
        self.set_hovered(true);
        self.ivars().menu_open.set(true);
    }

    fn set_hovered(&self, hovered: bool) {
        if self.ivars().menu_open.get() {
            return;
        }
        if self.ivars().hovered.replace(hovered) != hovered {
            self.sync_visuals();
            self.setNeedsDisplay(true);
        }
    }

    fn sync_visuals(&self) {
        let iv = self.ivars();
        let hovered = iv.hovered.get();
        let current = iv.current.get();
        iv.art_overlay.set_background(Some(rgba(
            0.0,
            0.0,
            0.0,
            if current { 0.62 } else { 0.50 },
        )));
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

    fn layout_contents(&self) {
        let iv = self.ivars();
        let w = self.bounds().size.width;
        let art_y = (ROW_H - ART_SZ) * 0.5;
        let (art_x, trail_w) = match iv.shape {
            ItemShape::Ranked => {
                iv.rank.setFrame(NSRect::new(
                    NSPoint::new(ROW_PAD_X, ((ROW_H - 16.0) * 0.5).round()),
                    NSSize::new(RANK_W, 16.0),
                ));
                (ROW_PAD_X + RANK_W + ROW_GAP, 80.0)
            }
            ItemShape::Pick => (ROW_PAD_X, 46.0),
        };
        let art = NSRect::new(NSPoint::new(art_x, art_y), NSSize::new(ART_SZ, ART_SZ));
        iv.art.setFrame(art);
        iv.art_overlay.setFrame(art);
        iv.play_glyph.setFrame(NSRect::new(
            NSPoint::new(art_x + (ART_SZ - 14.0) * 0.5, art_y + (ART_SZ - 14.0) * 0.5),
            NSSize::new(14.0, 14.0),
        ));
        iv.eq.setFrame(NSRect::new(
            NSPoint::new(art_x + (ART_SZ - 16.0) * 0.5, art_y + (ART_SZ - 16.0) * 0.5),
            NSSize::new(16.0, 16.0),
        ));
        let text_x = art_x + ART_SZ + ROW_GAP;
        let dur_x = (w - ROW_PAD_X - trail_w).max(text_x + 40.0);
        let text_w = (dur_x - text_x - ROW_GAP).max(40.0);
        iv.title.setFrame(NSRect::new(
            NSPoint::new(text_x, 9.0),
            NSSize::new(text_w, 17.0),
        ));
        iv.subtitle.setFrame(NSRect::new(
            NSPoint::new(text_x, 27.0),
            NSSize::new(text_w, 16.0),
        ));
        iv.duration.setFrame(NSRect::new(
            NSPoint::new(dur_x, ((ROW_H - 16.0) * 0.5).round()),
            NSSize::new(trail_w, 16.0),
        ));
    }
}

struct Section {
    title: Retained<NSTextField>,
    toggle: Retained<ActionButton>,
    items: Vec<Retained<HomeItemView>>,
}

pub struct HomeView {
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    art_cache: ArtCache,
    song_menu: Rc<dyn Fn(&Song) -> Vec<Entry>>,
    pub scroll: Retained<NSScrollView>,
    doc: Retained<SurfaceView>,
    sections: RefCell<Vec<Section>>,
    feed: RefCell<Option<HomeFeed>>,
    expanded: RefCell<HashSet<usize>>,
    laid_out_width: Cell<f64>,
    laid_out_height: Cell<f64>,
    key_views_changed: Cell<bool>,
}

impl HomeView {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        art_cache: ArtCache,
        song_menu: Rc<dyn Fn(&Song) -> Vec<Entry>>,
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
            laid_out_height: Cell::new(-1.0),
            key_views_changed: Cell::new(false),
        }
    }

    pub fn take_key_views_changed(&self) -> bool {
        self.key_views_changed.replace(false)
    }

    pub fn key_views(&self) -> Vec<Retained<NSView>> {
        let mut views: Vec<Retained<NSView>> = Vec::new();
        for section in self.sections.borrow().iter() {
            views.push(Retained::into_super(Retained::into_super(Retained::into_super(
                section.toggle.clone(),
            ))));
            views.extend(section.items.iter().map(|item| Retained::into_super(item.clone())));
        }
        views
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
            self.laid_out_height.set(-1.0);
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

    pub fn sync_accent(&self) {
        for section in self.sections.borrow().iter() {
            for item in &section.items {
                item.sync_accent();
            }
        }
    }

    fn rebuild(&self, feed: &HomeFeed) {
        for section in self.sections.borrow_mut().drain(..) {
            section.title.removeFromSuperview();
            section.toggle.removeFromSuperview();
            for item in section.items {
                item.ivars().eq.set_playing(false);
                item.removeFromSuperview();
            }
        }
        let mut sections = Vec::new();
        for (index, shelf) in feed.shelves.iter().enumerate() {
            let shape = match shelf {
                HomeShelf::Ranked { .. } => ItemShape::Ranked,
                HomeShelf::Picks { .. } => ItemShape::Pick,
            };
            let title = make_label(self.mtm, shelf.title(), &font_semibold(15.0), &ink());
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
            sections.push(Section { title, toggle, items });
        }
        *self.sections.borrow_mut() = sections;
        self.key_views_changed.set(true);
    }

    fn make_item(&self, shape: ItemShape, entry: &ShelfSong, index: usize) -> Retained<HomeItemView> {
        let item = HomeItemView::new(self.mtm, shape);
        item.set_song(entry, index, &self.art_cache);

        let send = self.send.clone();
        let song = entry.song.clone();
        *item.ivars().on_activate.borrow_mut() =
            Some(Box::new(move || send(Message::PlayNow(vec![song.clone()]))));

        let menu_for_item = self.song_menu.clone();
        let song = entry.song.clone();
        *item.ivars().on_menu.borrow_mut() = Some(Box::new(move || menu_for_item(&song)));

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
        let content_size = self.scroll.contentSize();
        let width = content_size.width;
        let height = content_size.height;
        if width <= 0.0
            || ((width - self.laid_out_width.get()).abs() < 0.5
                && (height - self.laid_out_height.get()).abs() < 0.5)
        {
            return;
        }
        self.laid_out_width.set(width);
        self.laid_out_height.set(height);

        let inner = (width - PAD_X * 2.0).max(200.0);
        let two_up = width >= TWO_COLUMN_MIN_W;
        let expanded = self.expanded.borrow();
        let sections = self.sections.borrow();
        let rows_fit = |top_y: f64| -> usize {
            ((height - top_y - HEADER_H - HEADER_GAP - 12.0) / ROW_H)
                .floor()
                .max(1.0) as usize
        };

        let mut y = PAD_TOP;
        if two_up && sections.len() == 1 {
            let section = &sections[0];
            let fit = rows_fit(y);
            let total = section.items.len();
            let collapsed = fit * 2;
            let shown = if expanded.contains(&0) { total } else { total.min(collapsed) };
            let per_column = shown.div_ceil(2).max(1);
            let col_w = (inner - ROW_COL_GAP) * 0.5;
            let toggle_w = 72.0;
            section.title.setFrame(NSRect::new(
                NSPoint::new(PAD_X, y + 7.0),
                NSSize::new((inner - toggle_w - 12.0).max(80.0), 20.0),
            ));
            section.toggle.setHidden(total <= collapsed);
            section.toggle.setFrame(NSRect::new(
                NSPoint::new(PAD_X + inner - toggle_w + 4.0, y + 4.0),
                NSSize::new(toggle_w, 24.0),
            ));
            let items_y = y + HEADER_H + HEADER_GAP;
            for (i, item) in section.items.iter().enumerate() {
                item.setHidden(i >= shown);
                if i >= shown {
                    continue;
                }
                let (col, row) = (i / per_column, i % per_column);
                item.setFrame(NSRect::new(
                    NSPoint::new(
                        PAD_X + col as f64 * (col_w + ROW_COL_GAP) - ROW_PAD_X,
                        items_y + row as f64 * ROW_H,
                    ),
                    NSSize::new(col_w + ROW_PAD_X * 2.0, ROW_H),
                ));
                item.layout_contents();
            }
            y = items_y + per_column as f64 * ROW_H;
        } else if two_up {
            let col_w = (inner - ROW_COL_GAP) * 0.5;
            for (chunk_idx, pair) in sections.chunks(2).enumerate() {
                if y > PAD_TOP {
                    y += SECTION_GAP;
                }
                let fit = rows_fit(y);
                let mut pair_bottom = y;
                for (col, section) in pair.iter().enumerate() {
                    let section_idx = chunk_idx * 2 + col;
                    let total = section.items.len();
                    let shown = if expanded.contains(&section_idx) { total } else { total.min(fit) };
                    let col_x = PAD_X + col as f64 * (col_w + ROW_COL_GAP);
                    let toggle_w = 72.0;
                    section.title.setFrame(NSRect::new(
                        NSPoint::new(col_x, y + 7.0),
                        NSSize::new((col_w - toggle_w - 8.0).max(60.0), 20.0),
                    ));
                    section.toggle.setHidden(total <= fit);
                    section.toggle.setFrame(NSRect::new(
                        NSPoint::new(col_x + col_w - toggle_w + 4.0, y + 4.0),
                        NSSize::new(toggle_w, 24.0),
                    ));
                    let items_y = y + HEADER_H + HEADER_GAP;
                    for (i, item) in section.items.iter().enumerate() {
                        item.setHidden(i >= shown);
                        if i >= shown {
                            continue;
                        }
                        item.setFrame(NSRect::new(
                            NSPoint::new(col_x - ROW_PAD_X, items_y + i as f64 * ROW_H),
                            NSSize::new(col_w + ROW_PAD_X * 2.0, ROW_H),
                        ));
                        item.layout_contents();
                    }
                    pair_bottom = pair_bottom.max(items_y + shown as f64 * ROW_H);
                }
                y = pair_bottom;
            }
        } else {
            for (index, section) in sections.iter().enumerate() {
                if index > 0 {
                    y += SECTION_GAP;
                }
                let fit = rows_fit(y);
                let total = section.items.len();
                let shown = if expanded.contains(&index) { total } else { total.min(fit) };
                let toggle_w = 72.0;
                section.title.setFrame(NSRect::new(
                    NSPoint::new(PAD_X, y + 7.0),
                    NSSize::new((inner - toggle_w - 8.0).max(80.0), 20.0),
                ));
                section.toggle.setHidden(total <= fit);
                section.toggle.setFrame(NSRect::new(
                    NSPoint::new(PAD_X + inner - toggle_w + 4.0, y + 4.0),
                    NSSize::new(toggle_w, 24.0),
                ));
                let items_y = y + HEADER_H + HEADER_GAP;
                for (i, item) in section.items.iter().enumerate() {
                    item.setHidden(i >= shown);
                    if i >= shown {
                        continue;
                    }
                    item.setFrame(NSRect::new(
                        NSPoint::new(PAD_X - ROW_PAD_X, items_y + i as f64 * ROW_H),
                        NSSize::new(inner + ROW_PAD_X * 2.0, ROW_H),
                    ));
                    item.layout_contents();
                }
                y = items_y + shown as f64 * ROW_H;
            }
        }
        y += PAD_BOTTOM;
        let doc_h = y.max(height);
        self.doc.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(width, doc_h)));
    }
}
