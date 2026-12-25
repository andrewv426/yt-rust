use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::time::Instant;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAppearance, NSAppearanceNameDarkAqua, NSBezierPath,
    NSColor, NSControl, NSControlSize, NSControlTextEditingDelegate, NSEvent,
    NSEventModifierFlags, NSFontWeightSemibold, NSImageView, NSLineBreakMode, NSMenu,
    NSMenuItem, NSProgressIndicator, NSResponder, NSScrollView, NSTableColumn, NSTableRowView,
    NSTableView, NSTableViewAnimationOptions, NSTableViewColumnAutoresizingStyle, NSTableViewDataSource, NSTableViewDelegate,
    NSTableViewStyle, NSTextAlignment, NSTextField, NSTrackingArea, NSTrackingAreaOptions,
    NSUserInterfaceItemIdentification, NSAutoresizingMaskOptions, NSView, NSViewBoundsDidChangeNotification, NSWorkspace,
};
use objc2_foundation::{
    NSIndexSet, NSMutableIndexSet, NSRange, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize, NSString, NSTimer,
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

use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::home::HomeView;
use super::sheets::RemoveConfirmState;
use super::theme::{
    ActionButton, ButtonStyle, EqualizerView, SurfaceView, color_accent, color_divider,
    color_elevated, color_highlight, color_inline_error_bg, color_inline_error_border, color_on_pill, color_pill,
    color_row_hover, color_row_selected, color_subdued, color_surface, color_text,
    font_medium, font_mono_digits, font_regular, font_semibold, format_accessible_duration,
    format_duration, increase_contrast, inset_rect, install_tracking_area, make_label,
    make_spinner, make_wrapping_label, reduce_motion, symbol_image_semibold, symbol_with_color,
    table_hovered_row,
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

pub struct TrackRowViewIvars {
    hovered: Cell<bool>,
    removing: Cell<bool>,
}

impl Default for TrackRowViewIvars {
    fn default() -> Self {
        Self {
            hovered: Cell::new(false),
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
            self.sync_row_visuals();
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(drawSelectionInRect:))]
        fn draw_selection_in_rect(&self, _dirty_rect: NSRect) {
            let bounds = inset_rect(self.bounds(), 4.0, 1.0);
            color_row_selected().setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 4.0, 4.0).fill();
        }

        #[unsafe(method(drawBackgroundInRect:))]
        fn draw_background_in_rect(&self, _dirty_rect: NSRect) {
            if self.isSelected() || self.ivars().removing.get() {
                return;
            }
            if self.ivars().hovered.get() {
                let bounds = inset_rect(self.bounds(), 4.0, 1.0);
                color_row_hover().setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, 4.0, 4.0).fill();
            }
        }
    }
);

impl TrackRowView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TrackRowViewIvars::default());
        let rv: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        rv.setSelectionHighlightStyle(objc2_app_kit::NSTableViewSelectionHighlightStyle::Regular);
        rv
    }

    fn bind(&self, model: &TrackRowModel) {
        self.setAccessibilityLabel(Some(&NSString::from_str(&model.ax_description())));
        self.setAlphaValue(if model.removing { 0.40 } else { 1.0 });
        self.ivars().removing.set(model.removing);
        self.sync_row_visuals();
    }

    fn set_hovered(&self, hovered: bool) {
        if self.ivars().hovered.replace(hovered) == hovered {
            return;
        }
        self.sync_row_visuals();
        self.setNeedsDisplay(true);
    }

    fn sync_row_visuals(&self) {
        let selected = self.isSelected();
        let active = !self.ivars().removing.get() && (self.ivars().hovered.get() || selected);
        let subviews = self.subviews();
        for sv in subviews.iter() {
            match sv.downcast::<IndexCellView>() {
                Ok(ic) => ic.set_revealed(active),
                Err(sv) => match sv.downcast::<TitleCellHost>() {
                    Ok(host) => {
                        if let Some(title) = host.title() {
                            title.set_selected(selected);
                        }
                    }
                    Err(sv) => {
                        if let Ok(dc) = sv.downcast::<DurationCellView>() {
                            dc.set_revealed(active);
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
            self.ivars().num_label.setFrame(NSRect::new(
                NSPoint::new(0.0, ((b.size.height - 16.0) * 0.5).round()),
                NSSize::new((b.size.width - 4.0).max(16.0), 16.0),
            ));
            self.ivars().eq.setFrame(NSRect::new(
                NSPoint::new((b.size.width - 16.0) * 0.5, (b.size.height - 16.0) * 0.5),
                NSSize::new(16.0, 16.0),
            ));
            self.ivars().play_btn.setFrame(NSRect::new(
                NSPoint::new((b.size.width - 28.0) * 0.5, (b.size.height - 28.0) * 0.5),
                NSSize::new(28.0, 28.0),
            ));
        }
    }
);

impl IndexCellView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let num_label = make_label(mtm, "", &font_mono_digits(13.0), &color_subdued());
        num_label.setAlignment(NSTextAlignment::Right);
        let eq = EqualizerView::new(mtm);
        eq.setHidden(true);
        let play_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        play_btn.set_symbol("play.fill", 12.0, "Play");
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
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(40.0, 56.0))]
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
        if revealed {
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
    subtitle: Retained<NSTextField>,
    credits: RefCell<Vec<Retained<ActionButton>>>,
    is_current: Cell<bool>,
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
            self.ivars()
                .art
                .setFrame(NSRect::new(NSPoint::new(2.0, 8.0), NSSize::new(40.0, 40.0)));
            let tx = 52.0;
            let tw = (b.size.width - tx - 8.0).max(40.0);
            self.ivars()
                .title
                .setFrame(NSRect::new(NSPoint::new(tx, 10.0), NSSize::new(tw, 17.0)));
            self.ivars()
                .subtitle
                .setFrame(NSRect::new(NSPoint::new(tx, 29.0), NSSize::new(tw, 16.0)));
            let mut x = tx - 4.0;
            let right = b.size.width - 4.0;
            for btn in self.ivars().credits.borrow().iter().filter(|b| !b.isHidden()) {
                let w = btn.fitting_width().min((right - x).max(0.0));
                btn.setFrame(NSRect::new(NSPoint::new(x, 28.0), NSSize::new(w, 18.0)));
                x += w;
            }
        }
    }
);

impl TitleCellView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let art = ArtView::new(mtm, 4.0);
        let title = make_label(mtm, "", &font_medium(14.0), &color_text());
        let subtitle = make_label(mtm, "", &font_regular(13.0), &color_subdued());
        let ivars = TitleCellIvars {
            bound_kind: RefCell::new(None),
            art: art.clone(),
            title: title.clone(),
            subtitle: subtitle.clone(),
            credits: RefCell::new(Vec::new()),
            is_current: Cell::new(false),
            is_playable: Cell::new(true),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        let v: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(240.0, 56.0))]
        };
        v.addSubview(&art);
        v.addSubview(&title);
        v.addSubview(&subtitle);
        v
    }

    fn bind_credits(&self, song: Option<&Song>, send: &Rc<dyn Fn(Message)>) {
        let artists = song.map(|s| s.artists.as_slice()).unwrap_or_default();
        let mut pool = self.ivars().credits.borrow_mut();
        while pool.len() < artists.len() {
            let btn = ActionButton::new(self.mtm(), ButtonStyle::Text);
            btn.setAccessibilityIdentifier(Some(ns_string!("track.artist")));
            self.addSubview(&btn);
            pool.push(btn);
        }
        for (i, btn) in pool.iter().enumerate() {
            let (Some(song), Some(credit)) = (song, artists.get(i)) else {
                btn.setHidden(true);
                continue;
            };
            let label = if i + 1 < artists.len() { format!("{},", credit.name) } else { credit.name.clone() };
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
        self.ivars().subtitle.setHidden(!artists.is_empty());
        self.setNeedsLayout(true);
    }

    fn bind(
        &self,
        model: &TrackRowModel,
        selected: bool,
        art_cache: &ArtCache,
        send: &Rc<dyn Fn(Message)>,
    ) {
        let iv = self.ivars();
        if iv.bound_kind.borrow().as_ref() != Some(&model.kind) {
            match &model.kind {
                PlaylistItemKind::Playable(song) => {
                    iv.title.setStringValue(&NSString::from_str(&song.title));
                    iv.subtitle.setStringValue(ns_string!("Unknown artist"));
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
                    iv.title.setStringValue(&NSString::from_str(title));
                    iv.subtitle.setStringValue(ns_string!("Unavailable"));
                    art_cache.bind_art(&iv.art, None, ArtFallbackKind::Unavailable);
                }
            }
            self.bind_credits(model.song(), send);
            *iv.bound_kind.borrow_mut() = Some(model.kind.clone());
        }
        iv.is_playable.set(model.song().is_some());
        iv.is_current.set(model.is_current_video);
        self.set_selected(selected);
        iv.subtitle.setTextColor(Some(&color_subdued()));
    }

    fn set_selected(&self, selected: bool) {
        let color = if !self.ivars().is_playable.get() {
            color_subdued()
        } else if self.ivars().is_current.get() && !selected {
            color_accent()
        } else {
            color_text()
        };
        self.ivars().title.setTextColor(Some(&color));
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
    label: Retained<NSTextField>,
    link: Retained<ActionButton>,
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
            self.ivars().label.setFrame(NSRect::new(
                NSPoint::new(4.0, ((b.size.height - 16.0) * 0.5).round()),
                NSSize::new((b.size.width - 8.0).max(20.0), 16.0),
            ));
            let link = &self.ivars().link;
            link.setFrame(NSRect::new(
                NSPoint::new(0.0, ((b.size.height - 18.0) * 0.5).round()),
                NSSize::new(link.fitting_width().min((b.size.width - 4.0).max(20.0)), 18.0),
            ));
        }
    }
);

impl AlbumCellView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let label = make_label(mtm, "—", &font_regular(13.0), &color_subdued());
        let link = ActionButton::new(mtm, ButtonStyle::Text);
        link.setAccessibilityIdentifier(Some(ns_string!("track.album")));
        let this = Self::alloc(mtm).set_ivars(AlbumCellIvars {
            label: label.clone(),
            link: link.clone(),
        });
        let v: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(140.0, 56.0))]
        };
        v.addSubview(&label);
        v.addSubview(&link);
        v
    }

    fn bind(&self, song: Option<&Song>, send: &Rc<dyn Fn(Message)>) {
        let request = song.and_then(Song::album_request);
        let link = &self.ivars().link;
        self.ivars().label.setHidden(request.is_some());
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
    more_btn: Retained<ActionButton>,
    duration_label: Retained<NSTextField>,
    spinner: Retained<NSProgressIndicator>,
    removing: Cell<bool>,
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
            self.ivars().more_btn.setFrame(NSRect::new(
                NSPoint::new(2.0, 14.0),
                NSSize::new(28.0, 28.0),
            ));
            self.ivars().duration_label.setFrame(NSRect::new(
                NSPoint::new(32.0, ((b.size.height - 16.0) * 0.5).round()),
                NSSize::new((b.size.width - 42.0).max(32.0), 16.0),
            ));
            self.ivars().spinner.setFrame(NSRect::new(
                NSPoint::new((b.size.width - 26.0).max(34.0), 20.0),
                NSSize::new(16.0, 16.0),
            ));
        }
    }
);

impl DurationCellView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let more_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        more_btn.set_symbol("ellipsis", 14.0, "More options");
        more_btn.setAlphaValue(0.0);

        let duration_label = make_label(mtm, "—", &font_mono_digits(13.0), &color_subdued());
        duration_label.setAlignment(NSTextAlignment::Right);

        let spinner = make_spinner(mtm, NSControlSize::Small);
        spinner.setHidden(true);

        let ivars = DurationCellIvars {
            more_btn: more_btn.clone(),
            duration_label: duration_label.clone(),
            spinner: spinner.clone(),
            removing: Cell::new(false),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        let v: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(90.0, 56.0))]
        };
        v.addSubview(&more_btn);
        v.addSubview(&duration_label);
        v.addSubview(&spinner);
        v
    }

    fn set_revealed(&self, revealed: bool) {
        if self.ivars().removing.get() {
            self.ivars().more_btn.clear_hover();
            self.ivars().more_btn.setAlphaValue(0.0);
            self.ivars().more_btn.setEnabled(false);
        } else {
            self.ivars().more_btn.setEnabled(true);
            if !revealed {
                self.ivars().more_btn.clear_hover();
            }
            self.ivars()
                .more_btn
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

pub struct TrackTableDelegateIvars {
    mtm: MainThreadMarker,
    send: Rc<dyn Fn(Message)>,
    art_cache: ArtCache,
    rows: RefCell<Vec<TrackRowModel>>,
    source: RefCell<Option<TableSource>>,
    playlist_titles: RefCell<PlaylistTitles>,
    on_row_more: Rc<dyn Fn(&NSView)>,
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
                rv.set_hovered(tv.ivars().hovered_row.get() == Some(row));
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
                rv.set_hovered(false);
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
        rv.bind(self.ivars().rows.borrow().get(usize::try_from(row).ok()?)?);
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
                        12.0,
                        &format!("Play {}", song.title),
                    );
                    let send = self.ivars().send.clone();
                    cell.ivars()
                        .play_btn
                        .set_on_click(move || send(Message::PlayFromRow(row_idx)));
                } else {
                    cell.ivars().play_btn.set_symbol("play.fill", 12.0, "Unavailable");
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
                cell.set_revealed(table_view.isRowSelected(row));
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
                title.bind(
                    model,
                    table_view.isRowSelected(row),
                    &self.ivars().art_cache,
                    &self.ivars().send,
                );
                Some(host.into_super())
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
                cell.ivars().label.setTextColor(Some(&color_subdued()));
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
                cell.ivars().removing.set(removing);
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
                let ax_more = model
                    .song()
                    .map(|s| format!("More options for {}", s.title))
                    .unwrap_or_else(|| "More options".to_string());
                cell.ivars()
                    .more_btn
                    .set_symbol("ellipsis", 14.0, &ax_more);
                let on_more = self.ivars().on_row_more.clone();
                let btn_weak = Weak::from_retained(&cell.ivars().more_btn);
                cell.ivars().more_btn.set_on_click(move || {
                    if let Some(btn) = btn_weak.load() {
                        on_more(&btn);
                    }
                });
                cell.set_revealed(table_view.isRowSelected(row));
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
    hovered_row: Cell<Option<isize>>,
    tracking_area: RefCell<Option<Retained<NSTrackingArea>>>,
}

impl Default for TrackTableIvars {
    fn default() -> Self {
        Self {
            on_activate: RefCell::new(None),
            on_delete: RefCell::new(None),
            on_space: RefCell::new(None),
            on_context_menu: RefCell::new(None),
            hovered_row: Cell::new(None),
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
        tv.setRowHeight(56.0);
        tv.setHeaderView(None);
        tv.setBackgroundColor(&NSColor::clearColor());
        tv.setIntercellSpacing(NSSize::new(0.0, 2.0));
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
        self.set_hovered_row(table_hovered_row(self));
    }

    fn clear_hover(&self) {
        self.set_hovered_row(None);
    }

    fn set_hovered_row(&self, next: Option<isize>) {
        let prev = self.ivars().hovered_row.replace(next);
        if prev == next {
            return;
        }
        let count = self.numberOfRows();
        if let Some(r) = prev {
            if r >= 0 && r < count {
                if let Some(rv) = self.rowViewAtRow_makeIfNecessary(r, false) {
                    if let Ok(trv) = rv.downcast::<TrackRowView>() {
                        trv.set_hovered(false);
                    }
                }
            }
        }
        if let Some(r) = next {
            if r >= 0 && r < count {
                if let Some(rv) = self.rowViewAtRow_makeIfNecessary(r, false) {
                    if let Ok(trv) = rv.downcast::<TrackRowView>() {
                        trv.set_hovered(true);
                    }
                }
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
    on_toast_timer: RefCell<Option<Box<dyn Fn()>>>,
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

        #[unsafe(method(toastTimerFired:))]
        fn toast_timer_fired(&self, _timer: Option<&NSTimer>) {
            if let Some(cb) = self.ivars().on_toast_timer.borrow().as_ref() {
                cb();
            }
        }
    }
);

pub struct MainPanel {
    send: Rc<dyn Fn(Message)>,
    art_cache: ArtCache,
    pub view: Retained<SurfaceView>,
    home: HomeView,
    // Banner
    banner_view: Retained<SurfaceView>,
    banner_icon: Retained<NSImageView>,
    banner_label: Retained<NSTextField>,
    pub(super) banner_action_btn: Retained<ActionButton>,
    pub(super) banner_close_btn: Retained<ActionButton>,
    // Header
    header_view: Retained<SurfaceView>,
    search_title_label: Retained<NSTextField>,
    search_subtitle_label: Retained<NSTextField>,
    match_btns: Vec<Retained<ActionButton>>,
    back_btn: Retained<ActionButton>,
    playlist_cover: Retained<ArtView>,
    playlist_kind_label: Retained<NSTextField>,
    playlist_title_label: Retained<NSTextField>,
    playlist_summary_label: Retained<NSTextField>,
    pub play_playlist_btn: Retained<ActionButton>,
    pub(super) playlist_more_btn: Retained<ActionButton>,
    // Table column header
    col_header_view: Retained<SurfaceView>,
    col_hdr_num: Retained<NSTextField>,
    col_hdr_title: Retained<NSTextField>,
    col_hdr_album: Retained<NSTextField>,
    col_hdr_clock: Retained<NSImageView>,
    col_hdr_divider: Retained<SurfaceView>,
    // Table & scroll
    scroll_view: Retained<NSScrollView>,
    pub table_view: Retained<TrackTableView>,
    table_delegate: Retained<TrackTableDelegate>,
    // Continuation footer
    footer_view: Retained<SurfaceView>,
    footer_spinner: Retained<NSProgressIndicator>,
    footer_error_label: Retained<NSTextField>,
    pub(super) footer_retry_btn: Retained<ActionButton>,
    // Centered state
    state_view: Retained<SurfaceView>,
    state_icon: Retained<NSImageView>,
    state_spinner: Retained<NSProgressIndicator>,
    state_title: Retained<NSTextField>,
    state_subtitle: Retained<NSTextField>,
    pub(super) state_action_btn: Retained<ActionButton>,
    // Toast
    toast_view: Retained<SurfaceView>,
    toast_label: Retained<NSTextField>,
    toast_timer: RefCell<Option<Retained<NSTimer>>>,
    // Spinner 250 ms delay
    loading_since: Cell<Option<Instant>>,
    spinner_timer: RefCell<Option<Retained<NSTimer>>>,
    // Menu target & observer
    menu_target: Retained<SongMenuTarget>,
    observer: Retained<MainPanelObserver>,
    // State tracking
    has_banner: Cell<bool>,
    has_banner_action: Cell<bool>,
    is_playlist_mode: Cell<bool>,
    is_catalog_mode: Cell<bool>,
    show_table: Cell<bool>,
    show_footer: Cell<bool>,
    footer_failed: Cell<bool>,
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
        banner_view.set_background(Some(color_inline_error_bg()));
        banner_view.set_border(Some(color_inline_error_border()), 1.0);
        banner_view.set_corner_radius(8.0);
        banner_view.setAccessibilityIdentifier(Some(ns_string!("banner")));
        banner_view.setHidden(true);

        let banner_icon = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "exclamationmark.triangle.fill",
            16.0,
            unsafe { NSFontWeightSemibold },
            &color_text(),
        ) {
            banner_icon.setImage(Some(&img));
        }
        banner_icon.setAccessibilityElement(false);

        let banner_label = make_wrapping_label(
            mtm,
            "",
            &font_medium(13.0),
            &color_text(),
            NSTextAlignment::Left,
        );
        let banner_action_btn = ActionButton::new(mtm, ButtonStyle::SolidPill);
        banner_action_btn.setAccessibilityIdentifier(Some(ns_string!("banner.action")));
        banner_action_btn.setHidden(true);

        let banner_close_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        banner_close_btn.set_symbol("xmark", 13.0, "Dismiss");
        {
            let send = send.clone();
            banner_close_btn.set_on_click(move || send(Message::DismissBanner));
        }

        banner_view.addSubview(&banner_icon);
        banner_view.addSubview(&banner_label);
        banner_view.addSubview(&banner_action_btn);
        banner_view.addSubview(&banner_close_btn);

        // Header
        let header_view = SurfaceView::new(mtm);
        header_view.set_background(None);
        header_view.setAccessibilityIdentifier(Some(ns_string!("content.header")));
        header_view.setHidden(true);

        let search_title_label = make_label(mtm, "Songs", &font_semibold(22.0), &color_text());
        let search_subtitle_label = make_label(mtm, "", &font_regular(14.0), &color_subdued());

        let playlist_cover = ArtView::new(mtm, 6.0);
        let playlist_kind_label = make_label(mtm, "Playlist", &font_medium(12.0), &color_subdued());
        let playlist_title_label = make_wrapping_label(
            mtm,
            "",
            &font_semibold(40.0),
            &color_text(),
            NSTextAlignment::Left,
        );
        playlist_title_label.setMaximumNumberOfLines(2);
        playlist_title_label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        if let Some(cell) = playlist_title_label.cell() {
            let _: () = unsafe { msg_send![&*cell, setTruncatesLastVisibleLine: true] };
        }
        let playlist_summary_label = make_label(mtm, "", &font_regular(13.0), &color_subdued());

        let play_playlist_btn = ActionButton::new(mtm, ButtonStyle::AccentCircle);
        play_playlist_btn.set_symbol("play.fill", 20.0, "Play playlist");
        play_playlist_btn.setAccessibilityIdentifier(Some(ns_string!("content.play")));
        {
            let send = send.clone();
            play_playlist_btn.set_on_click(move || send(Message::PlayPlaylist));
        }

        let playlist_more_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        playlist_more_btn.set_symbol("ellipsis", 18.0, "Playlist options");

        let match_btns: Vec<Retained<ActionButton>> = (0..MAX_SEARCH_MATCHES)
            .map(|i| {
                let btn = ActionButton::new(mtm, ButtonStyle::OutlinedPill);
                btn.setAccessibilityIdentifier(Some(&NSString::from_str(&format!("search.match.{i}"))));
                btn.setHidden(true);
                header_view.addSubview(&btn);
                btn
            })
            .collect();

        let back_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        back_btn.set_symbol("chevron.left", 15.0, "Back");
        back_btn.setAccessibilityIdentifier(Some(ns_string!("content.back")));
        back_btn.setHidden(true);
        {
            let send = send.clone();
            back_btn.set_on_click(move || send(Message::CatalogBack));
        }
        header_view.addSubview(&back_btn);

        header_view.addSubview(&search_title_label);
        header_view.addSubview(&search_subtitle_label);
        header_view.addSubview(&playlist_cover);
        header_view.addSubview(&playlist_kind_label);
        header_view.addSubview(&playlist_title_label);
        header_view.addSubview(&playlist_summary_label);
        header_view.addSubview(&play_playlist_btn);
        header_view.addSubview(&playlist_more_btn);

        // Column header
        let col_header_view = SurfaceView::new(mtm);
        col_header_view.set_background(None);
        col_header_view.setHidden(true);

        let col_hdr_num = make_label(mtm, "#", &font_medium(12.0), &color_subdued());
        col_hdr_num.setAlignment(NSTextAlignment::Right);
        let col_hdr_title = make_label(mtm, "Title", &font_medium(12.0), &color_subdued());
        let col_hdr_album = make_label(mtm, "Album", &font_medium(12.0), &color_subdued());
        let col_hdr_clock = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "clock",
            13.0,
            unsafe { NSFontWeightSemibold },
            &color_subdued(),
        ) {
            col_hdr_clock.setImage(Some(&img));
        }
        col_hdr_clock.setAccessibilityElement(false);
        let col_hdr_divider = SurfaceView::new(mtm);
        col_hdr_divider.set_background(Some(color_divider()));

        col_header_view.addSubview(&col_hdr_num);
        col_header_view.addSubview(&col_hdr_title);
        col_header_view.addSubview(&col_hdr_album);
        col_header_view.addSubview(&col_hdr_clock);
        col_header_view.addSubview(&col_hdr_divider);

        // Table
        let table_view = TrackTableView::new(mtm);
        let col_index =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("index"));
        col_index.setWidth(40.0);
        col_index.setMinWidth(40.0);
        col_index.setMaxWidth(40.0);
        col_index.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::NoResizing);

        let col_title =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("title"));
        col_title.setWidth(240.0);
        col_title.setMinWidth(180.0);
        col_title.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::AutoresizingMask);

        let col_album =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("album"));
        col_album.setWidth(150.0);
        col_album.setMinWidth(120.0);
        col_album.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::AutoresizingMask);

        let col_dur =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("duration"));
        col_dur.setWidth(92.0);
        col_dur.setMinWidth(92.0);
        col_dur.setMaxWidth(92.0);
        col_dur.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::NoResizing);

        table_view.addTableColumn(&col_index);
        table_view.addTableColumn(&col_title);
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

        let tv_weak = Weak::from_retained(&table_view);
        let mt_weak = Weak::from_retained(&menu_target);
        let td_holder: Rc<RefCell<Option<Weak<TrackTableDelegate>>>> =
            Rc::new(RefCell::new(None));
        let td_holder_more = td_holder.clone();

        let on_row_more: Rc<dyn Fn(&NSView)> = Rc::new(move |anchor| {
            let (Some(tv), Some(mt), Some(td)) = (
                tv_weak.load(),
                mt_weak.load(),
                td_holder_more.borrow().as_ref().and_then(|w| w.load()),
            ) else {
                return;
            };
            let Ok(target_row) = usize::try_from(tv.rowForView(anchor)) else {
                return;
            };
            if !tv.isRowSelected(target_row as isize) {
                let iset = NSIndexSet::indexSetWithIndex(target_row);
                tv.selectRowIndexes_byExtendingSelection(&iset, false);
            }
            if let Some(menu) = build_song_menu_for_selection(mtm, &tv, &td, &mt) {
                let b = anchor.bounds();
                menu.popUpMenuPositioningItem_atLocation_inView(
                    None,
                    NSPoint::new(0.0, b.size.height + 4.0),
                    Some(anchor),
                );
                tv.refresh_hover();
            }
        });

        let table_delegate: Retained<TrackTableDelegate> = unsafe {
            msg_send![
                super(TrackTableDelegate::alloc(mtm).set_ivars(TrackTableDelegateIvars {
                    mtm,
                    send: send.clone(),
                    art_cache: art_cache.clone(),
                    rows: RefCell::new(Vec::new()),
                    source: RefCell::new(None),
                    playlist_titles: RefCell::default(),
                    on_row_more,
                })),
                init
            ]
        };
        *td_holder.borrow_mut() = Some(Weak::from_retained(&table_delegate));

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
                        ns_string!("Add to Queue"),
                        Some(sel!(playlistAddAllToQueue:)),
                        ns_string!(""),
                    )
                };
                add_q.setEnabled(!songs.is_empty());
                if let Some(img) = symbol_image_semibold("text.badge.plus", 13.0) {
                    add_q.setImage(Some(&img));
                }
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
                if let Some(img) = symbol_image_semibold("arrow.clockwise", 13.0) {
                    reload.setImage(Some(&img));
                }
                unsafe { reload.setTarget(Some(&*mt)) };
                menu.addItem(&reload);

                let open_yt = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        ns_string!("Open on YouTube"),
                        Some(sel!(playlistOpenOnYouTube:)),
                        ns_string!(""),
                    )
                };
                if let Some(img) = symbol_image_semibold("arrow.up.right.square", 13.0) {
                    open_yt.setImage(Some(&img));
                }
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
        scroll_view.setBorderType(objc2_app_kit::NSBorderType::NoBorder);
        scroll_view.setDocumentView(Some(&table_view));
        scroll_view.contentView().setPostsBoundsChangedNotifications(true);
        scroll_view.setHidden(true);

        // Continuation footer
        let footer_view = SurfaceView::new(mtm);
        footer_view.set_background(None);
        footer_view.setAccessibilityIdentifier(Some(ns_string!("content.footer")));
        footer_view.setHidden(true);

        let footer_spinner = make_spinner(mtm, NSControlSize::Small);
        let footer_error_label =
            make_label(mtm, "Couldn’t load more.", &font_regular(13.0), &color_subdued());
        footer_error_label.setHidden(true);
        let footer_retry_btn = ActionButton::new(mtm, ButtonStyle::OutlinedPill);
        footer_retry_btn.set_label_text("Try Again");
        footer_retry_btn.setHidden(true);

        footer_view.addSubview(&footer_spinner);
        footer_view.addSubview(&footer_error_label);
        footer_view.addSubview(&footer_retry_btn);

        // Centered state view
        let state_view = SurfaceView::new(mtm);
        state_view.set_background(None);
        state_view.setAccessibilityIdentifier(Some(ns_string!("content.state")));

        let state_icon = NSImageView::new(mtm);
        state_icon.setAccessibilityElement(false);
        let state_spinner = make_spinner(mtm, NSControlSize::Regular);
        state_spinner.setHidden(true);

        let state_title = make_wrapping_label(
            mtm,
            "",
            &font_semibold(22.0),
            &color_text(),
            NSTextAlignment::Center,
        );
        state_title.setAccessibilityIdentifier(Some(ns_string!("content.state.title")));

        let state_subtitle = make_wrapping_label(
            mtm,
            "",
            &font_regular(14.0),
            &color_subdued(),
            NSTextAlignment::Center,
        );

        let state_action_btn = ActionButton::new(mtm, ButtonStyle::SolidPill);
        state_action_btn.setAccessibilityIdentifier(Some(ns_string!("content.state.action")));
        state_action_btn.setHidden(true);

        state_view.addSubview(&state_icon);
        state_view.addSubview(&state_spinner);
        state_view.addSubview(&state_title);
        state_view.addSubview(&state_subtitle);
        state_view.addSubview(&state_action_btn);

        // Toast
        let toast_view = SurfaceView::new(mtm);
        toast_view.set_background(Some(color_pill()));
        toast_view.set_corner_radius(18.0);
        toast_view.setAccessibilityIdentifier(Some(ns_string!("toast")));
        toast_view.setHidden(true);

        let toast_label = make_label(mtm, "", &font_medium(13.5), &color_on_pill());
        toast_label.setAlignment(NSTextAlignment::Center);
        toast_view.addSubview(&toast_label);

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

        view.addSubview(&banner_view);
        view.addSubview(&header_view);
        view.addSubview(&col_header_view);
        view.addSubview(&scroll_view);
        view.addSubview(&footer_view);
        view.addSubview(&home.scroll);
        view.addSubview(&state_view);
        view.addSubview(&toast_view);

        let observer: Retained<MainPanelObserver> = unsafe {
            msg_send![
                super(MainPanelObserver::alloc(mtm).set_ivars(MainPanelObserverIvars {
                    on_bounds_changed: RefCell::new(None),
                    on_spinner_timer: RefCell::new(None),
                    on_toast_timer: RefCell::new(None),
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
            banner_icon,
            banner_label,
            banner_action_btn,
            banner_close_btn,
            header_view,
            search_title_label,
            search_subtitle_label,
            match_btns,
            back_btn,
            playlist_cover,
            playlist_kind_label,
            playlist_title_label,
            playlist_summary_label,
            play_playlist_btn,
            playlist_more_btn,
            col_header_view,
            col_hdr_num,
            col_hdr_title,
            col_hdr_album,
            col_hdr_clock,
            col_hdr_divider,
            scroll_view,
            table_view,
            table_delegate,
            footer_view,
            footer_spinner,
            footer_error_label,
            footer_retry_btn,
            state_view,
            state_icon,
            state_spinner,
            state_title,
            state_subtitle,
            state_action_btn,
            toast_view,
            toast_label,
            toast_timer: RefCell::new(None),
            loading_since: Cell::new(None),
            spinner_timer: RefCell::new(None),
            menu_target,
            observer,
            has_banner: Cell::new(false),
            has_banner_action: Cell::new(false),
            is_playlist_mode: Cell::new(false),
            is_catalog_mode: Cell::new(false),
            show_table: Cell::new(false),
            show_footer: Cell::new(false),
            footer_failed: Cell::new(false),
            last_increase_contrast: Cell::new(increase_contrast()),
            last_reduce_motion: Cell::new(reduce_motion()),
        }
    }

    pub fn install_scroll_continuation_hook(&self, shared: &Rc<RefCell<ContinuationHookState>>) {
        let sv_w = Weak::from_retained(&self.scroll_view);
        let tv_w = Weak::from_retained(&self.table_view);
        let send = self.send.clone();
        let st = shared.clone();
        *self.observer.ivars().on_bounds_changed.borrow_mut() = Some(Box::new(move || {
            let (Some(sv), Some(tv)) = (sv_w.load(), tv_w.load()) else {
                return;
            };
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

        let sp_w = Weak::from_retained(&self.state_spinner);
        *self.observer.ivars().on_spinner_timer.borrow_mut() = Some(Box::new(move || {
            if let Some(sp) = sp_w.load() {
                sp.setHidden(false);
                unsafe { sp.startAnimation(None) };
            }
        }));

        let tv_toast_w = Weak::from_retained(&self.toast_view);
        *self.observer.ivars().on_toast_timer.borrow_mut() = Some(Box::new(move || {
            if let Some(tv) = tv_toast_w.load() {
                tv.setHidden(true);
            }
        }));
    }

    pub fn show_toast(&self, text: &str) {
        self.toast_label.setStringValue(&NSString::from_str(text));
        self.toast_view.setHidden(false);
        self.layout();
        if let Some(old) = self.toast_timer.borrow_mut().take() {
            old.invalidate();
        }
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                3.0,
                &*self.observer,
                sel!(toastTimerFired:),
                None,
                false,
            )
        };
        *self.toast_timer.borrow_mut() = Some(timer);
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

        let narrow = w < 600.0;
        let hide_album = w < 560.0;

        if let Some(album_col) = self
            .table_view
            .tableColumns()
            .iter()
            .find(|c| c.identifier().to_string() == "album")
        {
            album_col.setHidden(hide_album);
        }
        self.col_hdr_album.setHidden(hide_album);

        let pad_x = 20.0;
        let inner_w = (w - pad_x * 2.0).max(200.0);
        let mut y = 12.0;

        // Banner
        if self.has_banner.get() {
            let action_w = if self.has_banner_action.get() { 96.0 } else { 0.0 };
            let text_w = (inner_w - 40.0 - 32.0 - action_w - 12.0).max(80.0);
            let bsz = self.banner_label.sizeThatFits(NSSize::new(text_w, 100.0));
            let text_h = bsz.height.ceil();
            let bh = (text_h + 20.0).max(44.0);
            self.banner_view.setFrame(NSRect::new(
                NSPoint::new(pad_x, y),
                NSSize::new(inner_w, bh),
            ));
            self.banner_icon.setFrame(NSRect::new(
                NSPoint::new(11.0, ((bh - 20.0) * 0.5).round()),
                NSSize::new(20.0, 20.0),
            ));
            self.banner_label.setFrame(NSRect::new(
                NSPoint::new(38.0, ((bh - text_h) * 0.5).round()),
                NSSize::new(text_w, text_h),
            ));
            if self.has_banner_action.get() {
                self.banner_action_btn.setFrame(NSRect::new(
                    NSPoint::new(inner_w - 36.0 - action_w, (bh - 28.0) * 0.5),
                    NSSize::new(action_w, 28.0),
                ));
            }
            self.banner_close_btn.setFrame(NSRect::new(
                NSPoint::new(inner_w - 32.0, (bh - 26.0) * 0.5),
                NSSize::new(26.0, 26.0),
            ));
            y += bh + 10.0;
        }

        // Header
        if !self.header_view.isHidden() {
            if self.is_playlist_mode.get() {
                let art_sz = if narrow { 112.0 } else { 160.0 };
                let title_font_sz = if narrow { 28.0 } else { 40.0 };
                self.playlist_title_label.setFont(Some(&font_semibold(title_font_sz)));

                let top = if self.is_catalog_mode.get() { 40.0 } else { 0.0 };
                self.back_btn
                    .setFrame(NSRect::new(NSPoint::new(-6.0, 0.0), NSSize::new(32.0, 32.0)));
                let hero_h = art_sz + 12.0 + top;
                let action_h = 72.0;
                let total_hdr_h = hero_h + action_h;

                self.header_view.setFrame(NSRect::new(
                    NSPoint::new(pad_x, y),
                    NSSize::new(inner_w, total_hdr_h),
                ));
                self.playlist_cover.setFrame(NSRect::new(
                    NSPoint::new(0.0, 6.0 + top),
                    NSSize::new(art_sz, art_sz),
                ));
                let meta_x = art_sz + 20.0;
                let meta_w = (inner_w - meta_x).max(100.0);
                let title_sz = self
                    .playlist_title_label
                    .sizeThatFits(NSSize::new(meta_w, 120.0));
                let bottom_y = 6.0 + top + art_sz;
                let max_th = (bottom_y - 22.0 - 24.0).max(36.0);
                let th = title_sz.height.ceil().min(max_th).max(36.0);
                self.playlist_summary_label.setFrame(NSRect::new(
                    NSPoint::new(meta_x, bottom_y - 18.0),
                    NSSize::new(meta_w, 18.0),
                ));
                self.playlist_title_label.setFrame(NSRect::new(
                    NSPoint::new(meta_x, bottom_y - 22.0 - th),
                    NSSize::new(meta_w, th),
                ));
                self.playlist_kind_label.setFrame(NSRect::new(
                    NSPoint::new(meta_x, (bottom_y - 22.0 - th - 20.0).max(4.0 + top)),
                    NSSize::new(meta_w, 16.0),
                ));

                self.play_playlist_btn.setFrame(NSRect::new(
                    NSPoint::new(0.0, hero_h + 8.0),
                    NSSize::new(56.0, 56.0),
                ));
                self.playlist_more_btn.setFrame(NSRect::new(
                    NSPoint::new(70.0, hero_h + 20.0),
                    NSSize::new(32.0, 32.0),
                ));
                y += total_hdr_h + 4.0;
            } else {
                let mut x = 0.0;
                let mut match_y = 62.0;
                let mut hdr_h = 56.0;
                for btn in self.match_btns.iter().filter(|b| !b.isHidden()) {
                    let w = (btn.fitting_width() + 20.0).min(inner_w);
                    if x > 0.0 && x + w > inner_w {
                        x = 0.0;
                        match_y += 38.0;
                    }
                    btn.setFrame(NSRect::new(NSPoint::new(x, match_y), NSSize::new(w, 30.0)));
                    x += w + 8.0;
                    hdr_h = match_y + 38.0;
                }
                self.header_view.setFrame(NSRect::new(
                    NSPoint::new(pad_x, y),
                    NSSize::new(inner_w, hdr_h),
                ));
                self.search_title_label.setFrame(NSRect::new(
                    NSPoint::new(0.0, 4.0),
                    NSSize::new(inner_w, 28.0),
                ));
                self.search_subtitle_label.setFrame(NSRect::new(
                    NSPoint::new(0.0, 34.0),
                    NSSize::new(inner_w, 18.0),
                ));
                y += hdr_h + 8.0;
            }
        }

        if !self.home.scroll.isHidden() {
            self.home.scroll.setFrame(NSRect::new(
                NSPoint::new(0.0, y),
                NSSize::new(w, (h - y).max(0.0)),
            ));
            self.home.layout();
        }

        // Table vs Centered State
        if self.show_table.get() {
            let col_hdr_h = 32.0;
            self.col_header_view.setFrame(NSRect::new(
                NSPoint::new(pad_x, y),
                NSSize::new(inner_w, col_hdr_h),
            ));
            let hdr_y = ((col_hdr_h - 15.0) * 0.5).round();
            let (title_col_w, album_col_w) = track_flex_column_widths(inner_w + 4.0, hide_album);
            self.col_hdr_num
                .setFrame(NSRect::new(NSPoint::new(0.0, hdr_y), NSSize::new(32.0, 15.0)));
            let clock_x = inner_w - 24.0;
            self.col_hdr_clock.setFrame(NSRect::new(
                NSPoint::new(clock_x, ((col_hdr_h - 16.0) * 0.5).round()),
                NSSize::new(16.0, 16.0),
            ));
            if hide_album {
                self.col_hdr_title.setFrame(NSRect::new(
                    NSPoint::new(38.0, hdr_y),
                    NSSize::new(title_col_w, 15.0),
                ));
            } else {
                self.col_hdr_title.setFrame(NSRect::new(
                    NSPoint::new(38.0, hdr_y),
                    NSSize::new(title_col_w - 4.0, 15.0),
                ));
                self.col_hdr_album.setFrame(NSRect::new(
                    NSPoint::new(40.0 + title_col_w, hdr_y),
                    NSSize::new(album_col_w.min((inner_w - 40.0 - title_col_w - 30.0).max(40.0)), 15.0),
                ));
            }
            self.col_hdr_divider.setFrame(NSRect::new(
                NSPoint::new(0.0, col_hdr_h - 1.0),
                NSSize::new(inner_w, 1.0),
            ));
            y += col_hdr_h + 4.0;

            let footer_h = if self.show_footer.get() { 44.0 } else { 0.0 };
            let scroll_h = (h - y - footer_h - 8.0).max(0.0);
            self.scroll_view.setFrame(NSRect::new(
                NSPoint::new(pad_x - 4.0, y),
                NSSize::new(inner_w + 8.0, scroll_h),
            ));
            self.size_table_columns(inner_w + 4.0, hide_album);

            if self.show_footer.get() {
                let fy = y + scroll_h;
                self.footer_view.setFrame(NSRect::new(
                    NSPoint::new(pad_x, fy),
                    NSSize::new(inner_w, footer_h),
                ));
                if self.footer_failed.get() {
                    let lbl_w = self
                        .footer_error_label
                        .sizeThatFits(NSSize::new((inner_w - 110.0).max(80.0), 24.0))
                        .width
                        .ceil()
                        .clamp(80.0, (inner_w - 110.0).max(80.0));
                    let btn_w = 90.0;
                    let tot = lbl_w + 10.0 + btn_w;
                    let sx = ((inner_w - tot) * 0.5).round();
                    self.footer_error_label.setFrame(NSRect::new(
                        NSPoint::new(sx, ((footer_h - 16.0) * 0.5).round()),
                        NSSize::new(lbl_w, 16.0),
                    ));
                    self.footer_retry_btn.setFrame(NSRect::new(
                        NSPoint::new(sx + lbl_w + 10.0, 8.0),
                        NSSize::new(btn_w, 28.0),
                    ));
                } else {
                    self.footer_spinner.setFrame(NSRect::new(
                        NSPoint::new((inner_w - 18.0) * 0.5, 13.0),
                        NSSize::new(18.0, 18.0),
                    ));
                }
            }
        } else {
            let state_h = (h - y - 12.0).max(160.0);
            self.state_view.setFrame(NSRect::new(
                NSPoint::new(pad_x, y),
                NSSize::new(inner_w, state_h),
            ));
            let max_tw = (inner_w - 40.0).min(420.0);
            let th = self
                .state_title
                .sizeThatFits(NSSize::new(max_tw, 100.0))
                .height
                .ceil()
                .max(28.0);
            let sh = self
                .state_subtitle
                .sizeThatFits(NSSize::new(max_tw, 120.0))
                .height
                .ceil()
                .max(18.0);
            let has_btn = !self.state_action_btn.isHidden();
            let block_h = 52.0 + 12.0 + th + 6.0 + sh + if has_btn { 52.0 } else { 0.0 };
            let mut cy = ((state_h - block_h) * 0.45).round().max(16.0);
            self.state_icon.setFrame(NSRect::new(
                NSPoint::new(((inner_w - 52.0) * 0.5).round(), cy),
                NSSize::new(52.0, 52.0),
            ));
            self.state_spinner.setFrame(NSRect::new(
                NSPoint::new(((inner_w - 28.0) * 0.5).round(), cy + 12.0),
                NSSize::new(28.0, 28.0),
            ));
            cy += 58.0;
            self.state_title.setFrame(NSRect::new(
                NSPoint::new((inner_w - max_tw) * 0.5, cy),
                NSSize::new(max_tw, th),
            ));
            cy += th + 6.0;
            self.state_subtitle.setFrame(NSRect::new(
                NSPoint::new((inner_w - max_tw) * 0.5, cy),
                NSSize::new(max_tw, sh),
            ));
            cy += sh + 18.0;
            if has_btn {
                let bw = 112.0;
                self.state_action_btn.setFrame(NSRect::new(
                    NSPoint::new((inner_w - bw) * 0.5, cy),
                    NSSize::new(bw, 34.0),
                ));
            }
        }

        // Toast centered 16 pt above bottom edge
        if !self.toast_view.isHidden() {
            let tsz = self
                .toast_label
                .sizeThatFits(NSSize::new((w - 64.0).max(120.0), 40.0));
            let tw = (tsz.width.ceil() + 36.0).clamp(110.0, (w - 32.0).max(110.0));
            let th = 36.0;
            self.toast_view.setFrame(NSRect::new(
                NSPoint::new(((w - tw) * 0.5).round(), (h - th - 16.0).max(8.0)),
                NSSize::new(tw, th),
            ));
            self.toast_label.setFrame(NSRect::new(
                NSPoint::new(14.0, ((th - 17.0) * 0.5).round()),
                NSSize::new((tw - 28.0).max(40.0), 17.0),
            ));
        }
    }

    fn size_table_columns(&self, avail_w: f64, hide_album: bool) {
        let cols = self.table_view.tableColumns();
        let (title_w, album_w) = track_flex_column_widths(avail_w, hide_album);
        for col in cols.iter() {
            match col.identifier().to_string().as_str() {
                "title" => col.setWidth(title_w),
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
            self.col_hdr_album.setTextColor(Some(&color_subdued()));
            if let Some(img) = symbol_with_color(
                "clock",
                13.0,
                unsafe { NSFontWeightSemibold },
                &color_subdued(),
            ) {
                self.col_hdr_clock.setImage(Some(&img));
            }
            self.col_hdr_divider.set_background(Some(color_divider()));
            self.playlist_kind_label.setTextColor(Some(&color_subdued()));
            self.footer_error_label.setTextColor(Some(&color_subdued()));
            self.playlist_cover.setNeedsDisplay(true);
        }
        self.last_increase_contrast.set(cur_contrast);
        self.last_reduce_motion.set(cur_reduce_motion);

        // Menu target capabilities
        {
            let mt = self.menu_target.ivars();
            mt.write_enabled.set(app.write_enabled);
            mt.can_write.set(app.can_write_playlists());
            *mt.writable_playlists.borrow_mut() = app
                .writable_playlists()
                .into_iter()
                .cloned()
                .collect();
        }

        // 1. Banner
        if let Some(b) = &app.banner {
            self.has_banner.set(true);
            self.banner_view.setHidden(false);
            let (bg, border) = match b.kind {
                BannerKind::Info => (color_elevated(), color_divider()),
                BannerKind::Warning => (color_highlight(), color_divider()),
                BannerKind::Error => (color_inline_error_bg(), color_inline_error_border()),
            };
            self.banner_view.set_background(Some(bg));
            self.banner_view.set_border(Some(border), 1.0);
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
                        self.banner_action_btn.set_label_text("Try Again");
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
        let mut source = None;
        let mut show_home = false;

        if app.catalog.is_empty() {
            self.is_catalog_mode.set(false);
            self.back_btn.setHidden(true);
            self.playlist_kind_label.setStringValue(ns_string!("Playlist"));
            self.play_playlist_btn.set_symbol("play.fill", 20.0, "Play playlist");
            let send = self.send.clone();
            self.play_playlist_btn.set_on_click(move || send(Message::PlayPlaylist));
        }

        match (app.catalog.last(), &app.sidebar_selection) {
            (Some(view), _) => {
                self.is_playlist_mode.set(true);
                self.is_catalog_mode.set(true);
                self.set_search_header_widgets(false);
                self.set_playlist_header_widgets(true);
                self.playlist_more_btn.setHidden(true);
                self.back_btn.setHidden(false);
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
                let summary = page.map(|page| {
                    let count = page.songs.len();
                    let unit = if count == 1 { "song" } else { "songs" };
                    match &page.target.subtitle {
                        Some(sub) => format!("{sub} • {count} {unit}"),
                        None => format!("{count} {unit}"),
                    }
                });
                self.playlist_summary_label
                    .setStringValue(&NSString::from_str(summary.as_deref().unwrap_or("")));
                self.playlist_summary_label.setTextColor(Some(&color_subdued()));
                let play_label = match kind {
                    CatalogKind::Artist => "Play artist",
                    CatalogKind::Album => "Play album",
                };
                self.play_playlist_btn.set_symbol("play.fill", 20.0, play_label);
                let send = self.send.clone();
                self.play_playlist_btn.set_on_click(move || send(Message::PlayCatalog));
                self.play_playlist_btn.set_loading(false);
                self.play_playlist_btn
                    .setEnabled(page.is_some_and(|page| !page.songs.is_empty()));
                self.show_footer.set(false);
                self.footer_view.setHidden(true);
                cont_hook.borrow_mut().eligible_is_search = None;

                match &view.content {
                    CatalogContent::Loading => {
                        is_loading = true;
                        self.play_playlist_btn.set_loading(true);
                        self.show_table.set(false);
                        self.show_state_card(None, true, &format!("Loading “{}”…", view.title()), "", None);
                    }
                    CatalogContent::Error(error) => {
                        self.show_table.set(false);
                        let not_found = format!("Couldn’t find “{}”", view.title());
                        let (title, sub) = match error {
                            CatalogErrorKind::Network => (
                                "Can’t reach YouTube Music",
                                "Check your connection and try again.",
                            ),
                            CatalogErrorKind::UnreadableResponse => (
                                "This page isn’t working right now",
                                "YouTube Music sent a page this version can’t read.",
                            ),
                            CatalogErrorKind::NotFound => (
                                not_found.as_str(),
                                "YouTube Music has no page that matches this name.",
                            ),
                        };
                        let send = self.send.clone();
                        self.show_state_card(
                            Some("exclamationmark.triangle"),
                            false,
                            title,
                            sub,
                            Some(("Try Again", Box::new(move || send(Message::RetryCatalog)))),
                        );
                    }
                    CatalogContent::Loaded(page) if page.songs.is_empty() => {
                        self.show_table.set(false);
                        self.show_state_card(
                            Some("music.note.list"),
                            false,
                            "No songs here",
                            "YouTube Music doesn’t list any songs on this page.",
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
                        self.show_state_card(
                            None,
                            true,
                            "Loading Home",
                            "Checking what’s trending on YouTube Music.",
                            None,
                        );
                    }
                    HomeState::Error(kind) => {
                        let (title, sub) = match kind {
                            SearchErrorKind::Network => (
                                "Can’t reach YouTube Music",
                                "Check your connection and try again.",
                            ),
                            SearchErrorKind::UnreadableResponse => (
                                "Home isn’t working right now",
                                "YouTube Music sent a page this version can’t read.",
                            ),
                        };
                        let send = self.send.clone();
                        self.show_state_card(
                            Some("exclamationmark.triangle"),
                            false,
                            title,
                            sub,
                            Some(("Try Again", Box::new(move || send(Message::LoadHome)))),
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
                let query = match &app.search {
                    SearchState::Idle => None,
                    SearchState::Loading { query }
                    | SearchState::Error { query, .. }
                    | SearchState::Loaded { query, .. } => Some(query),
                };
                let has_matches = !app.search_matches.is_empty();
                let has_songs = matches!(&app.search, SearchState::Loaded { results, .. } if !results.is_empty());
                let show_header = has_matches || has_songs;
                self.set_search_header_widgets(show_header);
                self.header_view.setHidden(!show_header);
                if let Some(query) = query.filter(|_| show_header) {
                    self.search_title_label.setStringValue(if has_songs {
                        ns_string!("Songs")
                    } else {
                        ns_string!("Matches")
                    });
                    self.search_subtitle_label.setStringValue(&NSString::from_str(&format!(
                        "Results for “{query}”"
                    )));
                    self.search_subtitle_label.setTextColor(Some(&color_subdued()));
                }
                for (i, btn) in self.match_btns.iter().enumerate() {
                    let Some(target) = app.search_matches.get(i) else {
                        btn.setHidden(true);
                        continue;
                    };
                    btn.set_label_text(&format!("{} · {}", target.title, target.kind.label()));
                    let ax = format!("Go to {} {}", target.kind.label().to_lowercase(), target.title);
                    btn.setAccessibilityLabel(Some(&NSString::from_str(&ax)));
                    btn.setToolTip(target.subtitle.as_deref().map(NSString::from_str).as_deref());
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
                        self.show_table.set(false);
                        self.show_footer.set(false);
                        self.show_state_card(
                            None,
                            true,
                            &format!("Searching for “{query}”…"),
                            "Checking YouTube Music’s catalog.",
                            None,
                        );
                        cont_hook.borrow_mut().eligible_is_search = None;
                    }
                    SearchState::Error { kind, .. } => {
                        self.show_table.set(false);
                        self.show_footer.set(false);
                        let (title, sub) = match kind {
                            SearchErrorKind::Network => (
                                "Can’t reach YouTube Music",
                                "Check your connection and try again.",
                            ),
                            SearchErrorKind::UnreadableResponse => (
                                "Search isn’t working right now",
                                "YouTube Music sent results this version can’t read.",
                            ),
                        };
                        let send = self.send.clone();
                        self.show_state_card(
                            Some("exclamationmark.triangle"),
                            false,
                            title,
                            sub,
                            Some(("Try Again", Box::new(move || send(Message::RetrySearch)))),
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
                            self.show_state_card(
                                Some("magnifyingglass"),
                                false,
                                "No songs found",
                                &format!("No tracks matched “{query}”."),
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
                let (title, subtitle) = app.window_title_and_subtitle();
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
                self.playlist_summary_label.setStringValue(&NSString::from_str(
                    subtitle.as_deref().unwrap_or(""),
                ));
                self.playlist_summary_label.setTextColor(Some(&color_subdued()));

                match app.playlist_content() {
                    None | Some(PlaylistContentState::Loading) => {
                        is_loading = true;
                        self.play_playlist_btn.setEnabled(false);
                        self.play_playlist_btn.set_loading(true);
                        self.show_table.set(false);
                        self.show_footer.set(false);
                        self.show_state_card(
                            None,
                            true,
                            "Loading playlist…",
                            "",
                            None,
                        );
                        cont_hook.borrow_mut().eligible_is_search = None;
                    }
                    Some(PlaylistContentState::Error(err)) => {
                        self.play_playlist_btn.setEnabled(false);
                        self.play_playlist_btn.set_loading(false);
                        self.show_table.set(false);
                        self.show_footer.set(false);
                        let (et, es) = match err {
                            PlaylistLoadError::Network => (
                                "Couldn’t load this playlist",
                                "Check your connection and try again.",
                            ),
                            PlaylistLoadError::AuthExpired => (
                                "Reconnect your Google account",
                                "Your access expired or was removed.",
                            ),
                            PlaylistLoadError::QuotaExceeded => (
                                "YouTube request limit reached",
                                "Try again later.",
                            ),
                            PlaylistLoadError::NotFound => (
                                "Playlist not found",
                                "It may have been deleted on YouTube.",
                            ),
                            PlaylistLoadError::Other(msg) => (
                                "Couldn’t load this playlist",
                                msg.as_str(),
                            ),
                        };
                        let send = self.send.clone();
                        self.show_state_card(
                            Some("exclamationmark.triangle"),
                            false,
                            et,
                            es,
                            Some(("Try Again", Box::new(move || send(Message::Reload)))),
                        );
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
                        let is_paginating = matches!(continuation, ContinuationState::Loading { .. });
                        self.play_playlist_btn.setEnabled(has_playable);
                        self.play_playlist_btn.set_loading(is_paginating);

                        if entries.is_empty() {
                            self.show_table.set(false);
                            self.show_footer.set(false);
                            self.show_state_card(
                                Some("music.note.list"),
                                false,
                                "This playlist is empty",
                                "Find songs with search, then use Add to Playlist.",
                                None,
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

        // 250 ms spinner delay handling
        if is_loading {
            if self.loading_since.get().is_none() {
                self.loading_since.set(Some(Instant::now()));
                unsafe { self.state_spinner.stopAnimation(None) };
                self.state_spinner.setHidden(true);
                if let Some(old) = self.spinner_timer.borrow_mut().take() {
                    old.invalidate();
                }
                let timer = unsafe {
                    NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                        0.26,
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
                self.state_spinner.setHidden(false);
                unsafe { self.state_spinner.startAnimation(None) };
            }
        } else {
            self.loading_since.set(None);
            if let Some(old) = self.spinner_timer.borrow_mut().take() {
                old.invalidate();
            }
            unsafe { self.state_spinner.stopAnimation(None) };
            self.state_spinner.setHidden(true);
        }

        let delegate = self.table_delegate.ivars();
        {
            let mut cache = delegate.playlist_titles.borrow_mut();
            if cache.account_gen != Some(app.account_gen) {
                cache.recent.clear();
                cache.account_gen = Some(app.account_gen);
            }
        }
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
            self.render_playlist_rows(
                entries,
                pid,
                app,
                same_view,
                ax_changed,
                current_vid.as_ref(),
                is_playing,
            );
        } else if !same_view || ax_changed || *delegate.rows.borrow() != new_rows {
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
                self.table_view.scrollRowToVisible(0);
            }
        }

        self.layout();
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
            let top = tv.rowAtPoint(origin);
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
            tv.scrollRowToVisible(0);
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
            for &idx in &edits.changed {
                if let Some(rv) = tv.rowViewAtRow_makeIfNecessary(idx as isize, false)
                    && let Some(view) = rv.downcast_ref::<TrackRowView>()
                {
                    view.bind(&rows[idx]);
                }
            }
        }
    }

    fn set_search_header_widgets(&self, show: bool) {
        self.search_title_label.setHidden(!show);
        self.search_subtitle_label.setHidden(!show);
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
        self.playlist_kind_label.setHidden(!show);
        self.playlist_title_label.setHidden(!show);
        self.playlist_summary_label.setHidden(!show);
        self.play_playlist_btn.setHidden(!show);
        self.playlist_more_btn.setHidden(!show);
    }

    fn show_state_card(
        &self,
        symbol: Option<&str>,
        _spinning: bool,
        title: &str,
        subtitle: &str,
        action: Option<(&str, Box<dyn Fn()>)>,
    ) {
        self.state_view.setHidden(false);
        if let Some(sym) = symbol {
            self.state_icon.setHidden(false);
            if let Some(img) = symbol_with_color(
                sym,
                38.0,
                unsafe { NSFontWeightSemibold },
                &color_subdued(),
            ) {
                self.state_icon.setImage(Some(&img));
            }
        } else {
            self.state_icon.setHidden(true);
        }
        self.state_title.setStringValue(&NSString::from_str(title));
        self.state_title.setTextColor(Some(&color_text()));
        self.state_subtitle
            .setStringValue(&NSString::from_str(subtitle));
        self.state_subtitle.setTextColor(Some(&color_subdued()));

        if let Some((btn_label, cb)) = action {
            self.state_action_btn.setHidden(false);
            self.state_action_btn.set_label_text(btn_label);
            self.state_action_btn.set_on_click(cb);
        } else {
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
                self.footer_view.setHidden(true);
                unsafe { self.footer_spinner.stopAnimation(None) };
                let mut g = cont_hook.borrow_mut();
                g.eligible_is_search = Some(is_search);
                g.current_key = Some(format!("{key_prefix}{tok}"));
            }
            (_, ContinuationState::Loading { .. }) => {
                self.show_footer.set(true);
                self.footer_failed.set(false);
                self.footer_view.setHidden(false);
                self.footer_spinner.setHidden(false);
                unsafe { self.footer_spinner.startAnimation(None) };
                self.footer_error_label.setHidden(true);
                self.footer_retry_btn.setHidden(true);
                cont_hook.borrow_mut().eligible_is_search = None;
            }
            (_, ContinuationState::Failed) => {
                self.show_footer.set(true);
                self.footer_failed.set(true);
                self.footer_view.setHidden(false);
                unsafe { self.footer_spinner.stopAnimation(None) };
                self.footer_spinner.setHidden(true);
                self.footer_error_label.setHidden(false);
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
            }
            (None, ContinuationState::Idle) => {
                self.show_footer.set(false);
                self.footer_view.setHidden(true);
                unsafe { self.footer_spinner.stopAnimation(None) };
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
            ns_string!("Play Now"),
            Some(sel!(playNow:)),
            ns_string!(""),
        )
    };
    play_now.setEnabled(has_playable);
    if let Some(img) = symbol_image_semibold("play.fill", 13.0) {
        play_now.setImage(Some(&img));
    }
    unsafe { play_now.setTarget(Some(target)) };
    menu.addItem(&play_now);

    let play_next = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Play Next"),
            Some(sel!(playNext:)),
            ns_string!(""),
        )
    };
    play_next.setEnabled(has_playable);
    if let Some(img) = symbol_image_semibold("text.insert", 13.0) {
        play_next.setImage(Some(&img));
    }
    unsafe { play_next.setTarget(Some(target)) };
    menu.addItem(&play_next);

    let add_q = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Add to Queue"),
            Some(sel!(addToQueue:)),
            ns_string!(""),
        )
    };
    add_q.setEnabled(has_playable);
    if let Some(img) = symbol_image_semibold("text.badge.plus", 13.0) {
        add_q.setImage(Some(&img));
    }
    unsafe { add_q.setTarget(Some(target)) };
    menu.addItem(&add_q);

    if target.ivars().write_enabled.get() {
        let add_pl = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                ns_string!("Add to Playlist"),
                None,
                ns_string!(""),
            )
        };
        if let Some(img) = symbol_image_semibold("plus.circle", 13.0) {
            add_pl.setImage(Some(&img));
        }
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
                if let Some(img) = symbol_image_semibold("music.note.list", 13.0) {
                    pitem.setImage(Some(&img));
                }
                unsafe { pitem.setTarget(Some(target)) };
                sub.addItem(&pitem);
            }
            if !playlists.is_empty() {
                sub.addItem(&NSMenuItem::separatorItem(mtm));
            }
            let new_item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    ns_string!("New Playlist…"),
                    Some(sel!(newPlaylistWithSongs:)),
                    ns_string!(""),
                )
            };
            if let Some(img) = symbol_image_semibold("plus", 13.0) {
                new_item.setImage(Some(&img));
            }
            unsafe { new_item.setTarget(Some(target)) };
            sub.addItem(&new_item);
            add_pl.setSubmenu(Some(&sub));
        }
        menu.addItem(&add_pl);

        if target
            .ivars()
            .target_playlist
            .borrow()
            .as_ref()
            .is_some_and(|(_, _, w)| *w)
        {
            let rem = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    ns_string!("Remove from Playlist"),
                    Some(sel!(removeFromPlaylist:)),
                    ns_string!(""),
                )
            };
            rem.setEnabled(!rem_items.is_empty());
            if let Some(img) = symbol_image_semibold("trash", 13.0) {
                rem.setImage(Some(&img));
            }
            unsafe { rem.setTarget(Some(target)) };
            menu.addItem(&rem);
        }
    }

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    let mut requests = Vec::new();
    if let [song] = songs.as_slice() {
        let artist_requests: Vec<CatalogRequest> =
            (0..song.artists.len()).filter_map(|i| song.artist_request(i)).collect();
        let direct = (artist_requests.len() == 1).then_some(0);
        let go_artist = catalog_menu_item(mtm, target, "Go to Artist", "person.crop.circle", direct);
        go_artist.setEnabled(!artist_requests.is_empty());
        if artist_requests.len() > 1 {
            let sub = NSMenu::new(mtm);
            sub.setAutoenablesItems(false);
            for (i, request) in artist_requests.iter().enumerate() {
                sub.addItem(&catalog_menu_item(mtm, target, request.title(), "person", Some(i)));
            }
            go_artist.setSubmenu(Some(&sub));
        }
        requests.extend(artist_requests);
        menu.addItem(&go_artist);

        let album_request = song.album_request();
        let go_album = catalog_menu_item(
            mtm,
            target,
            "Go to Album",
            "square.stack",
            album_request.as_ref().map(|_| requests.len()),
        );
        go_album.setEnabled(album_request.is_some());
        requests.extend(album_request);
        menu.addItem(&go_album);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
    }
    *target.ivars().target_catalog.borrow_mut() = requests;

    let yt = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            ns_string!("Open on YouTube"),
            Some(sel!(openOnYouTube:)),
            ns_string!(""),
        )
    };
    yt.setEnabled(first_vid.is_some());
    if let Some(img) = symbol_image_semibold("arrow.up.right.square", 13.0) {
        yt.setImage(Some(&img));
    }
    unsafe { yt.setTarget(Some(target)) };
    menu.addItem(&yt);

    menu
}

fn catalog_menu_item(
    mtm: MainThreadMarker,
    target: &SongMenuTarget,
    title: &str,
    symbol: &str,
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
    if let Some(img) = symbol_image_semibold(symbol, 13.0) {
        item.setImage(Some(&img));
    }
    unsafe { item.setTarget(Some(target)) };
    item
}

fn track_flex_column_widths(avail_w: f64, hide_album: bool) -> (f64, f64) {
    let fixed = 40.0 + 92.0 + 10.0;
    let flex = (avail_w - fixed).max(180.0);
    if hide_album {
        (flex, 0.0)
    } else {
        ((flex * 0.62).max(180.0), (flex * 0.38).max(120.0))
    }
}
