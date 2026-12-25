#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VideoId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PlaylistId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PlaylistItemId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntryId(pub u64);

/// YouTube Music browse id for an artist (`UC…`) or album (`MPREb_…`) page
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BrowseId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CatalogKind {
    Artist,
    Album,
}

impl CatalogKind {
    pub fn label(self) -> &'static str {
        match self {
            CatalogKind::Artist => "Artist",
            CatalogKind::Album => "Album",
        }
    }
}

/// An artist or album name on a song. `browse_id` is set when YouTube Music linked it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credit {
    pub name: String,
    pub browse_id: Option<BrowseId>,
}

impl Credit {
    pub fn unlinked(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            browse_id: None,
        }
    }

    pub fn linked(name: impl Into<String>, browse_id: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            browse_id: Some(BrowseId(browse_id.into())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogTarget {
    pub kind: CatalogKind,
    pub browse_id: BrowseId,
    pub title: String,
    pub subtitle: Option<String>,
    pub thumbnail_url: Option<String>,
}

/// What the user asked to open. Names without a browse id are resolved through search first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogRequest {
    Browse(CatalogTarget),
    Lookup {
        kind: CatalogKind,
        name: String,
        /// album credits carry their artist so two albums with one title stay apart
        artist: Option<String>,
    },
}

impl CatalogRequest {
    pub fn kind(&self) -> CatalogKind {
        match self {
            CatalogRequest::Browse(target) => target.kind,
            CatalogRequest::Lookup { kind, .. } => *kind,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            CatalogRequest::Browse(target) => &target.title,
            CatalogRequest::Lookup { name, .. } => name,
        }
    }

    fn from_credit(kind: CatalogKind, credit: &Credit, artist: Option<String>) -> Self {
        match &credit.browse_id {
            Some(browse_id) => CatalogRequest::Browse(CatalogTarget {
                kind,
                browse_id: browse_id.clone(),
                title: credit.name.clone(),
                subtitle: None,
                thumbnail_url: None,
            }),
            None => CatalogRequest::Lookup {
                kind,
                name: credit.name.clone(),
                artist,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Song {
    pub video_id: VideoId,
    pub title: String,
    pub thumbnail_url: Option<String>,
    pub artists: Vec<Credit>,
    pub album: Option<Credit>,
    pub duration_secs: Option<u64>,
}

impl Song {
    pub fn artist_names(&self) -> String {
        let names: Vec<&str> = self.artists.iter().map(|a| a.name.as_str()).collect();
        names.join(", ")
    }

    pub fn album_name(&self) -> Option<&str> {
        self.album
            .as_ref()
            .map(|a| a.name.as_str())
            .filter(|name| !name.is_empty())
    }

    pub fn artist_request(&self, index: usize) -> Option<CatalogRequest> {
        let credit = self.artists.get(index)?;
        Some(CatalogRequest::from_credit(
            CatalogKind::Artist,
            credit,
            None,
        ))
    }

    pub fn album_request(&self) -> Option<CatalogRequest> {
        let album = self.album.as_ref().filter(|a| !a.name.is_empty())?;
        let artist = self.artists.first().map(|a| a.name.clone());
        Some(CatalogRequest::from_credit(
            CatalogKind::Album,
            album,
            artist,
        ))
    }
}

/// A loaded artist or album page: the resolved header and its playable tracks in server order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogPage {
    pub target: CatalogTarget,
    pub songs: Vec<Song>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_page_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShelfSong {
    pub song: Song,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeShelf {
    Picks { title: String, songs: Vec<ShelfSong> },
    Ranked { title: String, songs: Vec<ShelfSong> },
}

impl HomeShelf {
    pub fn title(&self) -> &str {
        match self {
            Self::Picks { title, .. } | Self::Ranked { title, .. } => title,
        }
    }

    pub fn songs(&self) -> &[ShelfSong] {
        match self {
            Self::Picks { songs, .. } | Self::Ranked { songs, .. } => songs,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeFeed {
    pub shelves: Vec<HomeShelf>,
}
