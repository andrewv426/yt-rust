use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::{Retained, Weak};
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSFontWeightSemibold, NSImageView, NSScrollView, NSTableColumn,
    NSTableViewDataSource, NSTableViewDelegate, NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{NSMutableIndexSet, NSPoint, NSRect, NSSize, NSString, ns_string};

use crate::app::{App, Message, PlaybackStatus};
use crate::model::{EntryId, Song};

use super::art::{ArtCache, ArtFallbackKind, ArtView};
use super::queue_column::{
    QueueCellView, QueueMenuTarget, QueueMenuTargetIvars, QueueRowModel, QueueTableDelegate,
    QueueTableDelegateIvars, QueueTableView, build_queue_context_menu,
};
use super::theme::{
    ActionButton, ButtonStyle, SurfaceView, color_divider, color_elevated, color_subdued,
    color_surface, color_text, font_medium, font_regular, font_semibold, increase_contrast,
    make_label, make_wrapping_label, reduce_motion, symbol_with_color,
};

pub struct NowPlayingPanel {
    pub view: Retained<SurfaceView>,
    header_title: Retained<NSTextField>,
    more_btn: Retained<ActionButton>,
    pub close_btn: Retained<ActionButton>,
    embed_box: Retained<SurfaceView>,
    artwork: Retained<ArtView>,
    art_cache: ArtCache,
    quality_label: Retained<NSTextField>,
    placeholder: Retained<SurfaceView>,
    placeholder_icon: Retained<NSImageView>,
    placeholder_label: Retained<NSTextField>,
    lower_scroll: Retained<NSScrollView>,
    lower_doc: Retained<SurfaceView>,
    title_label: Retained<NSTextField>,
    subtitle_label: Retained<NSTextField>,
    add_btn: Retained<ActionButton>,
    queue_card: Retained<SurfaceView>,
    queue_divider: Retained<SurfaceView>,
    queue_header_label: Retained<NSTextField>,
    queue_clear_btn: Retained<ActionButton>,
    queue_scroll: Retained<NSScrollView>,
    pub queue_table: Retained<QueueTableView>,
    queue_delegate: Retained<QueueTableDelegate>,
    menu_target: Retained<QueueMenuTarget>,
    current_song: Rc<RefCell<Option<Song>>>,
    current_entry_id: Rc<RefCell<Option<EntryId>>>,
    last_current_id: Cell<Option<EntryId>>,
    last_rows: RefCell<Vec<QueueRowModel>>,
    write_enabled: Cell<bool>,
    last_increase_contrast: Cell<bool>,
    last_reduce_motion: Cell<bool>,
    was_hidden: Cell<bool>,
}

impl NowPlayingPanel {
    pub fn new(
        mtm: MainThreadMarker,
        send: Rc<dyn Fn(Message)>,
        art_cache: ArtCache,
        on_add_to_playlist: Rc<dyn Fn(Vec<Song>, &NSView)>,
        _on_toast: Rc<dyn Fn(&str)>,
    ) -> Self {
        let view = SurfaceView::new(mtm);
        view.set_background(Some(color_surface()));
        view.set_corner_radius(8.0);
        view.setAccessibilityIdentifier(Some(ns_string!("player.pane")));

        let header_title = make_label(mtm, "Now playing", &font_semibold(15.0), &color_text());

        let more_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        more_btn.set_symbol("ellipsis", 16.0, "More options");

        let close_btn = ActionButton::new(mtm, ButtonStyle::RoundIcon);
        close_btn.set_symbol("xmark", 15.0, "Hide Now Playing");
        close_btn.setAccessibilityIdentifier(Some(ns_string!("player.close")));
        {
            let send = send.clone();
            close_btn.set_on_click(move || send(Message::SetPlayerColumnVisible(false)));
        }

        let embed_box = SurfaceView::new(mtm);
        embed_box.set_background(None);
        embed_box.set_corner_radius(0.0);

        let artwork = ArtView::new(mtm, 8.0);
        artwork.setAccessibilityIdentifier(Some(ns_string!("player.artwork")));
        embed_box.addSubview(&artwork);

        let placeholder = SurfaceView::new(mtm);
        placeholder.set_background(Some(color_elevated()));
        placeholder.set_corner_radius(0.0);
        placeholder.setAccessibilityIdentifier(Some(ns_string!("player.placeholder")));

        let placeholder_icon = NSImageView::new(mtm);
        if let Some(img) = symbol_with_color(
            "music.note",
            32.0,
            unsafe { NSFontWeightSemibold },
            &color_subdued(),
        ) {
            placeholder_icon.setImage(Some(&img));
        }
        placeholder_icon.setAccessibilityElement(false);

        let placeholder_label = make_wrapping_label(
            mtm,
            "Nothing playing",
            &font_medium(14.0),
            &color_subdued(),
            NSTextAlignment::Center,
        );
        placeholder.addSubview(&placeholder_icon);
        placeholder.addSubview(&placeholder_label);
        embed_box.addSubview(&placeholder);

        let lower_doc = SurfaceView::new(mtm);
        lower_doc.set_background(None);

        let lower_scroll = NSScrollView::new(mtm);
        lower_scroll.setDrawsBackground(false);
        lower_scroll.setHasVerticalScroller(true);
        lower_scroll.setHasHorizontalScroller(false);
        lower_scroll.setAutohidesScrollers(true);
        lower_scroll.setBorderType(objc2_app_kit::NSBorderType::NoBorder);
        lower_scroll.setDocumentView(Some(&lower_doc));

        let title_label = make_label(mtm, "", &font_semibold(20.0), &color_text());
        title_label.setAccessibilityIdentifier(Some(ns_string!("player.title")));

        let subtitle_label = make_label(mtm, "", &font_regular(14.0), &color_subdued());
        subtitle_label.setAccessibilityIdentifier(Some(ns_string!("player.subtitle")));

        let quality_label = make_label(mtm, "", &font_medium(12.0), &color_subdued());
        quality_label.setAccessibilityIdentifier(Some(ns_string!("player.quality")));
        quality_label.setHidden(true);

        let add_btn = ActionButton::new(mtm, ButtonStyle::RoundOutlined);
        add_btn.set_symbol("plus", 14.0, "Add to Playlist");

        let current_song: Rc<RefCell<Option<Song>>> = Rc::new(RefCell::new(None));
        let current_entry_id: Rc<RefCell<Option<EntryId>>> = Rc::new(RefCell::new(None));
        {
            let song_ref = current_song.clone();
            let add_weak = Weak::from_retained(&add_btn);
            let cb = on_add_to_playlist.clone();
            add_btn.set_on_click(move || {
                if let (Some(song), Some(btn)) = (song_ref.borrow().clone(), add_weak.load()) {
                    cb(vec![song], &btn);
                }
            });
        }

        let queue_card = SurfaceView::new(mtm);
        queue_card.set_background(Some(color_elevated()));
        queue_card.set_corner_radius(8.0);

        let queue_divider = SurfaceView::new(mtm);
        queue_divider.set_background(Some(color_divider()));

        let queue_header_label = make_label(mtm, "Queue · 0", &font_semibold(15.0), &color_text());
        queue_header_label.setAccessibilityIdentifier(Some(ns_string!("queue.header")));

        let queue_clear_btn = ActionButton::new(mtm, ButtonStyle::Text);
        queue_clear_btn.set_label_text("Clear");
        queue_clear_btn.setAccessibilityLabel(Some(ns_string!("Clear queue")));
        queue_clear_btn.setToolTip(Some(ns_string!("Clear queue")));
        {
            let send = send.clone();
            queue_clear_btn.set_on_click(move || send(Message::ClearQueue));
        }

        let queue_table = QueueTableView::new(mtm);
        let qcol =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("QueueEntry"));
        qcol.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::AutoresizingMask);
        queue_table.addTableColumn(&qcol);

        let queue_delegate: Retained<QueueTableDelegate> = unsafe {
            msg_send![
                super(QueueTableDelegate::alloc(mtm).set_ivars(QueueTableDelegateIvars {
                    mtm,
                    rows: RefCell::new(Vec::new()),
                })),
                init
            ]
        };
        let qds: &ProtocolObject<dyn NSTableViewDataSource> =
            ProtocolObject::from_ref(&*queue_delegate);
        let qdl: &ProtocolObject<dyn NSTableViewDelegate> =
            ProtocolObject::from_ref(&*queue_delegate);
        unsafe {
            queue_table.setDataSource(Some(qds));
            queue_table.setDelegate(Some(qdl));
        }

        let queue_scroll = NSScrollView::new(mtm);
        queue_scroll.setDrawsBackground(false);
        queue_scroll.setHasVerticalScroller(true);
        queue_scroll.setHasHorizontalScroller(false);
        queue_scroll.setAutohidesScrollers(true);
        queue_scroll.setBorderType(objc2_app_kit::NSBorderType::NoBorder);
        queue_scroll.setDocumentView(Some(&queue_table));

        queue_card.addSubview(&queue_header_label);
        queue_card.addSubview(&queue_clear_btn);
        queue_card.addSubview(&queue_scroll);

        lower_doc.addSubview(&title_label);
        lower_doc.addSubview(&subtitle_label);
        lower_doc.addSubview(&quality_label);
        lower_doc.addSubview(&add_btn);
        lower_doc.addSubview(&queue_divider);
        lower_doc.addSubview(&queue_card);

        view.addSubview(&header_title);
        view.addSubview(&more_btn);
        view.addSubview(&close_btn);
        view.addSubview(&embed_box);
        view.addSubview(&lower_scroll);

        let menu_target: Retained<QueueMenuTarget> = unsafe {
            msg_send![
                super(QueueMenuTarget::alloc(mtm).set_ivars(QueueMenuTargetIvars {
                    send: send.clone(),
                    write_enabled: Cell::new(true),
                    can_write: Cell::new(false),
                    writable_playlists: RefCell::new(Vec::new()),
                    target_songs: RefCell::new(Vec::new()),
                    target_entry_ids: RefCell::new(Vec::new()),
                    target_video: RefCell::new(None),
                })),
                init
            ]
        };

        // Wire double-click, delete, space, focus, context menu on queue_table
        {
            let tv_weak = Weak::from_retained(&queue_table);
            let qd_weak = Weak::from_retained(&queue_delegate);
            let send_act = send.clone();
            *queue_table.ivars().on_activate.borrow_mut() = Some(Box::new(move || {
                if let (Some(tv), Some(qd)) = (tv_weak.load(), qd_weak.load()) {
                    let row = tv.clickedRow();
                    let target_row = if row >= 0 {
                        Some(row as usize)
                    } else {
                        let first = tv.selectedRowIndexes().firstIndex();
                        (first != objc2_foundation::NSNotFound as usize).then_some(first)
                    };
                    if let Some(idx) = target_row {
                        if let Some(m) = qd.ivars().rows.borrow().get(idx) {
                            send_act(Message::PlayQueueEntry(m.entry.id));
                        }
                    }
                }
            }));
        }
        {
            let tv_weak = Weak::from_retained(&queue_table);
            let qd_weak = Weak::from_retained(&queue_delegate);
            let send_del = send.clone();
            *queue_table.ivars().on_delete.borrow_mut() = Some(Box::new(move || {
                if let (Some(tv), Some(qd)) = (tv_weak.load(), qd_weak.load()) {
                    let indices = tv.selectedRowIndexes();
                    let rows = qd.ivars().rows.borrow();
                    let mut ids = Vec::new();
                    let mut cur = indices.firstIndex();
                    while cur != objc2_foundation::NSNotFound as usize {
                        if let Some(m) = rows.get(cur) {
                            ids.push(m.entry.id);
                        }
                        cur = indices.indexGreaterThanIndex(cur);
                    }
                    if !ids.is_empty() {
                        send_del(Message::RemoveFromQueue(ids));
                    }
                }
            }));
        }
        {
            let send_sp = send.clone();
            *queue_table.ivars().on_space.borrow_mut() = Some(Box::new(move || {
                send_sp(Message::PlayPause);
            }));
        }
        {
            let qc_weak = Weak::from_retained(&queue_card);
            *queue_table.ivars().on_focus.borrow_mut() = Some(Box::new(move |focused| {
                if let Some(qc) = qc_weak.load() {
                    qc.set_focus_ring(focused);
                    if focused {
                        qc.scrollRectToVisible(qc.bounds());
                    }
                }
            }));
        }
        {
            let tv_weak = Weak::from_retained(&queue_table);
            let qd_weak = Weak::from_retained(&queue_delegate);
            let mt_weak = Weak::from_retained(&menu_target);
            *queue_table.ivars().on_context_menu.borrow_mut() = Some(Box::new(move |row| {
                let (Some(tv), Some(qd), Some(mt)) =
                    (tv_weak.load(), qd_weak.load(), mt_weak.load())
                else {
                    return None;
                };
                if row < 0 {
                    return None;
                }
                let indices = tv.selectedRowIndexes();
                let rows = qd.ivars().rows.borrow();
                let mut songs = Vec::new();
                let mut ids = Vec::new();
                let mut cur = indices.firstIndex();
                while cur != objc2_foundation::NSNotFound as usize {
                    if let Some(m) = rows.get(cur) {
                        songs.push(m.entry.song.clone());
                        ids.push(m.entry.id);
                    }
                    cur = indices.indexGreaterThanIndex(cur);
                }
                if ids.is_empty() {
                    return None;
                }
                let first_vid = songs.first().map(|s| s.video_id.clone());
                *mt.ivars().target_songs.borrow_mut() = songs;
                *mt.ivars().target_entry_ids.borrow_mut() = ids;
                *mt.ivars().target_video.borrow_mut() = first_vid;
                Some(build_queue_context_menu(mtm, &mt, true))
            }));
        }

        // Header more button menu
        {
            let more_weak = Weak::from_retained(&more_btn);
            let mt_weak = Weak::from_retained(&menu_target);
            let song_ref = current_song.clone();
            let id_ref = current_entry_id.clone();
            more_btn.set_on_click(move || {
                let (Some(btn), Some(mt), Some(song), Some(eid)) = (
                    more_weak.load(),
                    mt_weak.load(),
                    song_ref.borrow().clone(),
                    *id_ref.borrow(),
                ) else {
                    return;
                };
                *mt.ivars().target_video.borrow_mut() = Some(song.video_id.clone());
                *mt.ivars().target_songs.borrow_mut() = vec![song];
                *mt.ivars().target_entry_ids.borrow_mut() = vec![eid];
                let menu = build_queue_context_menu(mtm, &mt, false);
                let bounds = btn.bounds();
                menu.popUpMenuPositioningItem_atLocation_inView(
                    None,
                    NSPoint::new(0.0, bounds.size.height + 4.0),
                    Some(&btn),
                );
            });
        }

        Self {
            view,
            header_title,
            more_btn,
            close_btn,
            embed_box,
            artwork,
            art_cache,
            quality_label,
            placeholder,
            placeholder_icon,
            placeholder_label,
            lower_scroll,
            lower_doc,
            title_label,
            subtitle_label,
            add_btn,
            queue_card,
            queue_divider,
            queue_header_label,
            queue_clear_btn,
            queue_scroll,
            queue_table,
            queue_delegate,
            menu_target,
            current_song,
            current_entry_id,
            last_current_id: Cell::new(None),
            last_rows: RefCell::new(Vec::new()),
            write_enabled: Cell::new(true),
            last_increase_contrast: Cell::new(increase_contrast()),
            last_reduce_motion: Cell::new(reduce_motion()),
            was_hidden: Cell::new(true),
        }
    }

    pub fn selected_queue_entries(&self) -> (Vec<EntryId>, Vec<Song>) {
        let indices = self.queue_table.selectedRowIndexes();
        let rows = self.queue_delegate.ivars().rows.borrow();
        let mut ids = Vec::new();
        let mut songs = Vec::new();
        let mut cur = indices.firstIndex();
        while cur != objc2_foundation::NSNotFound as usize {
            if let Some(m) = rows.get(cur) {
                ids.push(m.entry.id);
                songs.push(m.entry.song.clone());
            }
            cur = indices.indexGreaterThanIndex(cur);
        }
        (ids, songs)
    }

    fn stop_visible_equalizers(&self) {
        let count = self.queue_table.numberOfRows();
        for r in 0..count {
            if let Some(view) = self.queue_table.viewAtColumn_row_makeIfNecessary(0, r, false) {
                if let Ok(cell) = view.downcast::<QueueCellView>() {
                    cell.ivars().eq.set_playing(false);
                }
            }
        }
    }

    fn rebind_visible_cells(&self) {
        let rows = self.queue_delegate.ivars().rows.borrow();
        let count = rows.len() as isize;
        for r in 0..count {
            if let Some(view) = self.queue_table.viewAtColumn_row_makeIfNecessary(0, r, false) {
                if let Ok(cell) = view.downcast::<QueueCellView>() {
                    if let Some(model) = rows.get(r as usize) {
                        cell.bind(model, self.queue_table.isRowSelected(r));
                    }
                }
            }
        }
    }

    pub fn layout(&self) {
        let bounds = self.view.bounds();
        let w = bounds.size.width;
        let h = bounds.size.height;
        if w <= 0.0 || h <= 0.0 {
            return;
        }

        // 1. Header (56 pt)
        self.header_title.setFrame(NSRect::new(
            NSPoint::new(16.0, 19.0),
            NSSize::new((w - 104.0).max(60.0), 19.0),
        ));
        self.more_btn
            .setFrame(NSRect::new(NSPoint::new(w - 84.0, 12.0), NSSize::new(32.0, 32.0)));
        self.close_btn
            .setFrame(NSRect::new(NSPoint::new(w - 46.0, 12.0), NSSize::new(32.0, 32.0)));

        // 2. Square album artwork, capped so the queue keeps room on short windows
        let embed_w = (w - 32.0).max(200.0);
        let embed_h = embed_w.min((h * 0.42).floor()).max(160.0);
        let embed_y = 56.0;
        let embed_box_rect = NSRect::new(NSPoint::new(16.0, embed_y), NSSize::new(embed_w, embed_h));
        if self.embed_box.frame() != embed_box_rect {
            self.embed_box.setFrame(embed_box_rect);
        }
        let inner_embed_rect = NSRect::new(NSPoint::ZERO, NSSize::new(embed_w, embed_h));
        let art_rect = NSRect::new(
            NSPoint::new(((embed_w - embed_h) * 0.5).floor(), 0.0),
            NSSize::new(embed_h, embed_h),
        );
        if self.artwork.frame() != art_rect {
            self.artwork.setFrame(art_rect);
        }
        if self.placeholder.frame() != inner_embed_rect {
            self.placeholder.setFrame(inner_embed_rect);
        }
        self.placeholder_icon.setFrame(NSRect::new(
            NSPoint::new((embed_w - 40.0) * 0.5, embed_h * 0.5 - 32.0),
            NSSize::new(40.0, 40.0),
        ));
        self.placeholder_label.setFrame(NSRect::new(
            NSPoint::new(16.0, embed_h * 0.5 + 14.0),
            NSSize::new((embed_w - 32.0).max(40.0), 22.0),
        ));

        // 3. Lower scroll region
        let lower_y = embed_y + embed_h + 12.0;
        let avail_lower_h = (h - lower_y - 12.0).max(0.0);
        let content_w = (w - 32.0).max(200.0);

        let lower_rect = NSRect::new(
            NSPoint::new(16.0, lower_y),
            NSSize::new(content_w, avail_lower_h),
        );
        if self.lower_scroll.frame() != lower_rect {
            self.lower_scroll.setFrame(lower_rect);
        }

        let has_current = self.current_song.borrow().is_some();
        let mut cy = 0.0;

        if has_current {
            let add_space = if self.write_enabled.get() { 42.0 } else { 0.0 };
            let title_w = (content_w - add_space).max(80.0);
            self.title_label
                .setFrame(NSRect::new(NSPoint::new(0.0, cy), NSSize::new(title_w, 28.0)));
            self.subtitle_label.setFrame(NSRect::new(
                NSPoint::new(0.0, cy + 30.0),
                NSSize::new(title_w, 20.0),
            ));
            self.add_btn.setFrame(NSRect::new(
                NSPoint::new(content_w - 32.0, cy + 8.0),
                NSSize::new(32.0, 32.0),
            ));
            cy += 58.0;
            if !self.quality_label.isHidden() {
                self.quality_label
                    .setFrame(NSRect::new(NSPoint::new(0.0, cy - 4.0), NSSize::new(title_w, 16.0)));
                cy += 16.0;
            }
        }

        // 1 pt divider separating metadata from the Queue section
        self.queue_divider
            .setFrame(NSRect::new(NSPoint::new(0.0, cy), NSSize::new(content_w, 1.0)));
        cy += 8.0;

        // Queue card fills remaining height (or at least 2 rows when cramped so lower_scroll scrolls as a unit)
        let min_queue_card_h = 44.0 + 98.0 + 8.0;
        let qh = (avail_lower_h - cy).max(min_queue_card_h);
        self.queue_card.setFrame(NSRect::new(
            NSPoint::new(0.0, cy),
            NSSize::new(content_w, qh),
        ));
        self.queue_header_label.setFrame(NSRect::new(
            NSPoint::new(12.0, 14.0),
            NSSize::new((content_w - 84.0).max(60.0), 19.0),
        ));
        self.queue_clear_btn.setFrame(NSRect::new(
            NSPoint::new(content_w - 64.0, 9.0),
            NSSize::new(54.0, 28.0),
        ));
        let qscroll_rect = NSRect::new(
            NSPoint::new(4.0, 44.0),
            NSSize::new((content_w - 8.0).max(40.0), (qh - 48.0).max(0.0)),
        );
        if self.queue_scroll.frame() != qscroll_rect {
            self.queue_scroll.setFrame(qscroll_rect);
        }
        let target_col_w = (content_w - 14.0).max(40.0);
        if let Some(col) = self.queue_table.tableColumns().firstObject() {
            if (col.width() - target_col_w).abs() > 0.5 {
                col.setWidth(target_col_w);
            }
        }

        let total_doc_h = (cy + qh).max(avail_lower_h);
        let doc_rect = NSRect::new(NSPoint::ZERO, NSSize::new(content_w, total_doc_h));
        if self.lower_doc.frame() != doc_rect {
            self.lower_doc.setFrame(doc_rect);
        }
    }

    pub fn render(&self, app: &App) {
        self.write_enabled.set(app.write_enabled);
        let visible = app.player.column_visible;
        self.view.setHidden(!visible);

        let cur_contrast = increase_contrast();
        let cur_motion = reduce_motion();
        let ax_opts_changed = cur_contrast != self.last_increase_contrast.replace(cur_contrast)
            || cur_motion != self.last_reduce_motion.replace(cur_motion);
        if ax_opts_changed {
            self.header_title.setTextColor(Some(&color_text()));
            self.queue_divider.set_background(Some(color_divider()));
            if let Some(img) = symbol_with_color(
                "music.note",
                32.0,
                unsafe { NSFontWeightSemibold },
                &color_subdued(),
            ) {
                self.placeholder_icon.setImage(Some(&img));
            }
        }

        // Placeholder until a song is loaded, then its artwork
        let show_placeholder = app.queue.is_empty() || !app.player.loaded;
        self.placeholder.setHidden(!show_placeholder);
        self.artwork.setHidden(show_placeholder);
        if !show_placeholder {
            let url = app
                .now_playing()
                .and_then(|e| e.song.thumbnail_url.as_deref());
            self.art_cache
                .bind_art_sized(&self.artwork, url, 1088, ArtFallbackKind::Song);
        }
        match app.player.stream_label.as_deref() {
            Some(label) if !show_placeholder => {
                self.quality_label.setStringValue(&NSString::from_str(label));
                self.quality_label.setTextColor(Some(&color_subdued()));
                self.quality_label.setHidden(false);
            }
            _ => self.quality_label.setHidden(true),
        }
        if show_placeholder {
            let msg = if app.queue.is_empty() {
                "Nothing playing"
            } else {
                "Press play to start"
            };
            self.placeholder_label
                .setStringValue(&NSString::from_str(msg));
            self.placeholder_label.setTextColor(Some(&color_subdued()));
        }

        // Update menu target capabilities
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

        // Current song title block
        if let Some(entry) = app.now_playing() {
            *self.current_song.borrow_mut() = Some(entry.song.clone());
            *self.current_entry_id.borrow_mut() = Some(entry.id);
            self.more_btn.setEnabled(true);
            self.title_label.setHidden(false);
            self.subtitle_label.setHidden(false);
            self.add_btn.setHidden(!app.write_enabled);
            self.add_btn.setEnabled(app.can_write_playlists());

            self.title_label
                .setStringValue(&NSString::from_str(&entry.song.title));
            self.title_label.setTextColor(Some(&color_text()));
            let artists = if entry.song.artists.is_empty() {
                "Unknown artist".to_string()
            } else {
                entry.song.artist_names()
            };
            self.subtitle_label
                .setStringValue(&NSString::from_str(&artists));
            self.subtitle_label.setTextColor(Some(&color_subdued()));
        } else {
            *self.current_song.borrow_mut() = None;
            *self.current_entry_id.borrow_mut() = None;
            self.more_btn.setEnabled(false);
            self.title_label.setHidden(true);
            self.subtitle_label.setHidden(true);
            self.add_btn.setHidden(true);
        }

        // Queue card
        let entries = app.queue.entries();
        let q_header = format!("Queue · {}", entries.len());
        self.queue_header_label
            .setStringValue(&NSString::from_str(&q_header));
        self.queue_header_label.setTextColor(Some(&color_text()));
        self.queue_clear_btn.setEnabled(!entries.is_empty());

        let cur_id = app.queue.current_id();
        let is_playing = matches!(
            app.player.status,
            PlaybackStatus::Playing | PlaybackStatus::Buffering
        );
        let models: Vec<QueueRowModel> = app
            .queue
            .entries_with_played()
            .map(|(e, is_played)| QueueRowModel {
                entry: e.clone(),
                is_current: cur_id == Some(e.id),
                is_played,
                is_playing: cur_id == Some(e.id) && is_playing,
            })
            .collect();

        if !visible {
            self.was_hidden.set(true);
            self.stop_visible_equalizers();
        }

        let rows_changed = *self.last_rows.borrow() != models;
        if rows_changed || ax_opts_changed {
            let selected_ids: Vec<EntryId> = {
                let prev_rows = self.queue_delegate.ivars().rows.borrow();
                let indices = self.queue_table.selectedRowIndexes();
                let mut ids = Vec::new();
                let mut cur = indices.firstIndex();
                while cur != objc2_foundation::NSNotFound as usize {
                    if let Some(m) = prev_rows.get(cur) {
                        ids.push(m.entry.id);
                    }
                    cur = indices.indexGreaterThanIndex(cur);
                }
                ids
            };

            self.stop_visible_equalizers();
            *self.last_rows.borrow_mut() = models.clone();
            *self.queue_delegate.ivars().rows.borrow_mut() = models.clone();
            self.queue_table.reloadData();

            if !selected_ids.is_empty() {
                let restore = NSMutableIndexSet::indexSet();
                for (idx, m) in models.iter().enumerate() {
                    if selected_ids.contains(&m.entry.id) {
                        restore.addIndex(idx);
                    }
                }
                if restore.count() > 0 {
                    self.queue_table
                        .selectRowIndexes_byExtendingSelection(&restore, false);
                }
            }
            if visible {
                self.was_hidden.set(false);
            }
        } else if visible && self.was_hidden.replace(false) {
            self.rebind_visible_cells();
        }

        if cur_id != self.last_current_id.get() {
            self.last_current_id.set(cur_id);
            if let Some(cid) = cur_id {
                if let Some(row_idx) = entries.iter().position(|e| e.id == cid) {
                    self.queue_table.scrollRowToVisible(row_idx as isize);
                }
            }
        }

        self.layout();
    }
}
