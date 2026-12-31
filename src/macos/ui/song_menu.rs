use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSString, NSURL};

use crate::app::{App, Message, NewPlaylistSource, PlaylistSummary};
use crate::model::{CatalogRequest, EntryId, PlaylistId, PlaylistItemId, Song, VideoId};

use super::art::ArtCache;
use super::menu::{Action, Entry, Item, Lead};
use super::sheets::{NEW_PLAYLIST_ITEM_TITLE, RemoveConfirmState};

#[derive(Clone)]
pub struct OpenPlaylist {
    pub id: PlaylistId,
    pub title: String,
    pub writable: bool,
}

/// The songs a menu acts on.
#[derive(Default)]
pub struct SongTargets {
    pub songs: Vec<Song>,
    /// also set for rows that cannot be played
    pub first_video: Option<VideoId>,
    /// the selected entries of the open playlist, with their titles
    pub playlist_items: Vec<(PlaylistItemId, String)>,
}

impl SongTargets {
    pub fn one(song: &Song) -> Self {
        Self {
            songs: vec![song.clone()],
            first_video: Some(song.video_id.clone()),
            playlist_items: Vec::new(),
        }
    }
}

/// What the song, queue and playlist menus need to know, kept up to date by each render.
pub struct SongMenus {
    pub send: Rc<dyn Fn(Message)>,
    pub art_cache: ArtCache,
    pub on_toast: Rc<dyn Fn(&str)>,
    pub on_request_remove: Rc<dyn Fn(RemoveConfirmState)>,
    /// false in a read-only build
    pub write_enabled: Cell<bool>,
    pub can_write: Cell<bool>,
    pub writable_playlists: RefCell<Vec<PlaylistSummary>>,
    pub open_playlist: RefCell<Option<OpenPlaylist>>,
}

impl SongMenus {
    pub fn new(
        send: Rc<dyn Fn(Message)>,
        art_cache: ArtCache,
        on_toast: Rc<dyn Fn(&str)>,
        on_request_remove: Rc<dyn Fn(RemoveConfirmState)>,
    ) -> Self {
        Self {
            send,
            art_cache,
            on_toast,
            on_request_remove,
            write_enabled: Cell::new(true),
            can_write: Cell::new(false),
            writable_playlists: RefCell::new(Vec::new()),
            open_playlist: RefCell::new(None),
        }
    }

    pub fn sync(&self, app: &App) {
        self.write_enabled.set(app.write_enabled);
        self.can_write.set(app.can_write_playlists());
        *self.writable_playlists.borrow_mut() =
            app.writable_playlists().into_iter().cloned().collect();
    }

    fn send_item(&self, title: &str, message: Message) -> Item {
        let send = self.send.clone();
        Item::run(title, move || send(message.clone()))
    }

    fn send_and_toast(&self, title: &str, message: Message, toast: &'static str) -> Item {
        let (send, on_toast) = (self.send.clone(), self.on_toast.clone());
        Item::run(title, move || {
            send(message.clone());
            on_toast(toast);
        })
    }

    pub fn song_menu(&self, targets: SongTargets) -> Vec<Entry> {
        let SongTargets { songs, first_video, playlist_items } = targets;
        let playable = !songs.is_empty();
        let mut entries = selection_caption(songs.len().max(playlist_items.len()));
        entries.push(
            self.send_item("Play now", Message::PlayNow(songs.clone()))
                .shortcut("↩")
                .enabled_if(playable)
                .into(),
        );
        entries.push(
            self.send_and_toast("Play next", Message::PlayNext(songs.clone()), "Playing next")
                .enabled_if(playable)
                .into(),
        );
        entries.push(
            self.send_and_toast("Add to queue", Message::AddToQueue(songs.clone()), "Added to queue")
                .enabled_if(playable)
                .into(),
        );
        entries.extend(self.add_to_playlist(&songs));
        entries.push(Entry::Separator);

        if let [song] = songs.as_slice() {
            entries.extend(self.catalog_links(song));
            entries.push(Entry::Separator);
        }
        if self.write_enabled.get()
            && let Some(playlist) = self.open_playlist.borrow().as_ref().filter(|p| p.writable)
        {
            entries.push(self.remove_from_playlist(playlist, playlist_items).into());
        }
        entries.push(self.open_on_youtube(first_video).into());
        entries
    }

    pub fn queue_menu(&self, songs: Vec<Song>, ids: Vec<EntryId>) -> Vec<Entry> {
        let mut entries = selection_caption(ids.len());
        if let Some(&first) = ids.first() {
            entries.push(
                self.send_item("Play now", Message::PlayQueueEntry(first)).shortcut("↩").into(),
            );
        }
        entries.extend(self.add_to_playlist(&songs));
        entries.push(
            self.send_item("Remove from queue", Message::RemoveFromQueue(ids)).shortcut("⌫").into(),
        );
        entries.push(Entry::Separator);
        let first_video = songs.first().map(|s| s.video_id.clone());
        entries.push(self.open_on_youtube(first_video).into());
        entries
    }

    /// The ⋯ menu in a playlist's header.
    pub fn playlist_menu(&self, songs: Vec<Song>) -> Vec<Entry> {
        let playlist = self.open_playlist.borrow().clone();
        let has_songs = !songs.is_empty();
        let can_open = playlist.is_some();
        let open = Item::run("Open on YouTube", move || {
            if let Some(playlist) = &playlist {
                let url = format!("https://www.youtube.com/playlist?list={}", playlist.id.0);
                if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url)) {
                    NSWorkspace::sharedWorkspace().openURL(&url);
                }
            }
        });
        vec![
            self.send_and_toast("Add to queue", Message::AddToQueue(songs), "Added to queue")
                .enabled_if(has_songs)
                .into(),
            self.send_item("Reload", Message::Reload).shortcut("⌘R").into(),
            Entry::Separator,
            open.enabled_if(can_open).into(),
        ]
    }

    fn add_to_playlist(&self, songs: &[Song]) -> Option<Entry> {
        if !self.write_enabled.get() {
            return None;
        }
        let playlists = self.writable_playlists.borrow();
        let mut entries: Vec<Entry> = playlists
            .iter()
            .map(|playlist| {
                let message = Message::AddSongsToPlaylist {
                    playlist_id: playlist.id.clone(),
                    songs: songs.to_vec(),
                };
                let lead = Lead::Playlist {
                    url: playlist.thumbnail_url.clone(),
                    art_cache: self.art_cache.clone(),
                };
                self.send_item(&playlist.title, message).lead(lead).into()
            })
            .collect();
        if !entries.is_empty() {
            entries.push(Entry::Separator);
        }
        let new_playlist = Message::OpenNewPlaylistSheet {
            source: NewPlaylistSource::AddSongs(songs.to_vec()),
        };
        entries.push(
            self.send_item(NEW_PLAYLIST_ITEM_TITLE, new_playlist).lead(Lead::Symbol("plus")).into(),
        );
        let item = Item::new("Add to playlist", Action::Submenu(entries));
        Some(item.enabled_if(!songs.is_empty() && self.can_write.get()).into())
    }

    fn catalog_links(&self, song: &Song) -> [Entry; 2] {
        let artists: Vec<CatalogRequest> =
            (0..song.artists.len()).filter_map(|i| song.artist_request(i)).collect();
        let open = |title: &str, request: &CatalogRequest| {
            self.send_item(title, Message::OpenCatalog(request.clone()))
        };
        let artist = match artists.as_slice() {
            [] => Item::new("Go to artist", Action::Disabled),
            [only] => open("Go to artist", only),
            many => Item::new(
                "Go to artist",
                Action::Submenu(many.iter().map(|r| open(r.title(), r).into()).collect()),
            ),
        };
        let album = match song.album_request() {
            Some(request) => open("Go to album", &request),
            None => Item::new("Go to album", Action::Disabled),
        };
        [artist.into(), album.into()]
    }

    fn remove_from_playlist(
        &self,
        playlist: &OpenPlaylist,
        items: Vec<(PlaylistItemId, String)>,
    ) -> Item {
        let Some((_, first_title)) = items.first().cloned() else {
            return Item::new("Remove from playlist", Action::Disabled).shortcut("⌫");
        };
        let request = RemoveConfirmState {
            playlist_id: playlist.id.clone(),
            playlist_title: playlist.title.clone(),
            item_ids: items.into_iter().map(|(id, _)| id).collect(),
            first_song_title: first_title,
        };
        let ask = self.on_request_remove.clone();
        Item::run("Remove from playlist", move || ask(request.clone())).shortcut("⌫")
    }

    fn open_on_youtube(&self, video: Option<VideoId>) -> Item {
        match video {
            Some(video) => self.send_item("Open on YouTube", Message::OpenOnYouTube(video)),
            None => Item::new("Open on YouTube", Action::Disabled),
        }
    }
}

fn selection_caption(count: usize) -> Vec<Entry> {
    if count > 1 {
        vec![Entry::Caption(format!("{count} songs"))]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::PlaylistPrivacy;
    use crate::model::Credit;
    use objc2::MainThreadMarker;

    fn song(id: &str, artists: &[&str]) -> Song {
        Song {
            video_id: VideoId(id.into()),
            title: format!("Song {id}"),
            artists: artists.iter().map(|a| Credit::unlinked(*a)).collect(),
            album: Some(Credit::unlinked("Discovery")),
            duration_secs: Some(200),
            thumbnail_url: None,
        }
    }

    fn menus() -> (SongMenus, Rc<RefCell<Vec<String>>>) {
        let log = Rc::new(RefCell::new(Vec::new()));
        let (sent, toasts) = (log.clone(), log.clone());
        // the cache only keeps the marker's promise when it loads images, which these tests never do
        let mtm = unsafe { MainThreadMarker::new_unchecked() };
        let menus = SongMenus::new(
            Rc::new(move |m| sent.borrow_mut().push(format!("{m:?}"))),
            ArtCache::new(mtm),
            Rc::new(move |t| toasts.borrow_mut().push(t.to_string())),
            Rc::new(|_| {}),
        );
        menus.can_write.set(true);
        *menus.writable_playlists.borrow_mut() = vec![PlaylistSummary {
            id: PlaylistId("PL1".into()),
            title: "Drive".into(),
            privacy: PlaylistPrivacy::Private,
            thumbnail_url: None,
            item_count: None,
            writable: true,
        }];
        (menus, log)
    }

    /// One line per entry: "-" for a separator, "(x)" for a disabled item, "x >" for a submenu.
    fn outline(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                Entry::Separator => "-".into(),
                Entry::Caption(text) => format!("# {text}"),
                Entry::Item(item) => match item.action {
                    Action::Run(_) => item.title.clone(),
                    Action::Submenu(_) => format!("{} >", item.title),
                    Action::Disabled => format!("({})", item.title),
                },
            })
            .collect()
    }

    fn item<'a>(entries: &'a [Entry], title: &str) -> &'a Item {
        entries
            .iter()
            .find_map(|e| match e {
                Entry::Item(item) if item.title == title => Some(item),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no item {title}"))
    }

    fn submenu<'a>(entries: &'a [Entry], title: &str) -> &'a [Entry] {
        match &item(entries, title).action {
            Action::Submenu(entries) => entries,
            _ => panic!("{title} has no submenu"),
        }
    }

    fn choose(entries: &[Entry], title: &str) {
        match &item(entries, title).action {
            Action::Run(run) => run(),
            _ => panic!("{title} cannot be chosen"),
        }
    }

    #[test]
    fn a_song_menu_lists_its_items_in_the_documented_order() {
        let (menus, _) = menus();
        let entries = menus.song_menu(SongTargets::one(&song("a", &["Daft Punk"])));
        assert_eq!(
            outline(&entries),
            [
                "Play now", "Play next", "Add to queue", "Add to playlist >", "-",
                "Go to artist", "Go to album", "-", "Open on YouTube",
            ]
        );
        assert_eq!(outline(submenu(&entries, "Add to playlist")), ["Drive", "-", "New playlist…"]);
    }

    #[test]
    fn a_song_with_two_artists_offers_both() {
        let (menus, _) = menus();
        let entries = menus.song_menu(SongTargets::one(&song("a", &["Daft Punk", "Romanthony"])));
        assert_eq!(outline(submenu(&entries, "Go to artist")), ["Daft Punk", "Romanthony"]);
    }

    #[test]
    fn signed_out_and_read_only_menus_cannot_edit_playlists() {
        let (menus, _) = menus();
        menus.can_write.set(false);
        let targets = || SongTargets::one(&song("a", &["Daft Punk"]));
        assert_eq!(outline(&menus.song_menu(targets()))[3], "(Add to playlist)");
        menus.write_enabled.set(false);
        assert_eq!(outline(&menus.song_menu(targets()))[3], "-");
    }

    #[test]
    fn an_unavailable_entry_can_only_be_removed_or_opened() {
        let (menus, _) = menus();
        *menus.open_playlist.borrow_mut() = Some(OpenPlaylist {
            id: PlaylistId("PL1".into()),
            title: "Drive".into(),
            writable: true,
        });
        let entries = menus.song_menu(SongTargets {
            songs: Vec::new(),
            first_video: Some(VideoId("gone".into())),
            playlist_items: vec![(PlaylistItemId("i1".into()), "Unavailable video".into())],
        });
        assert_eq!(
            outline(&entries),
            [
                "(Play now)", "(Play next)", "(Add to queue)", "(Add to playlist)", "-",
                "Remove from playlist", "Open on YouTube",
            ]
        );
    }

    #[test]
    fn choosing_an_item_acts_on_every_selected_song() {
        let (menus, log) = menus();
        let songs = vec![song("a", &["Daft Punk"]), song("b", &["MGMT"])];
        let entries = menus.song_menu(SongTargets { songs, ..Default::default() });
        assert_eq!(outline(&entries)[0], "# 2 songs");

        choose(&entries, "Add to queue");
        choose(submenu(&entries, "Add to playlist"), "Drive");
        let log = log.borrow();
        assert!(log[0].starts_with("AddToQueue") && log[0].contains("Song a") && log[0].contains("Song b"));
        assert_eq!(log[1], "Added to queue");
        assert!(log[2].starts_with("AddSongsToPlaylist") && log[2].contains("PL1"));
    }

    #[test]
    fn the_queue_menu_removes_the_entries_and_plays_the_first() {
        let (menus, log) = menus();
        let songs = vec![song("a", &["Daft Punk"]), song("b", &["MGMT"])];
        let entries = menus.queue_menu(songs, vec![EntryId(4), EntryId(7)]);
        assert_eq!(
            outline(&entries),
            ["# 2 songs", "Play now", "Add to playlist >", "Remove from queue", "-", "Open on YouTube"]
        );
        choose(&entries, "Play now");
        choose(&entries, "Remove from queue");
        assert_eq!(*log.borrow(), ["PlayQueueEntry(EntryId(4))", "RemoveFromQueue([EntryId(4), EntryId(7)])"]);
    }
}
