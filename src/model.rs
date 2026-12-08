#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VideoId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PlaylistId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PlaylistItemId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntryId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Song {
    pub video_id: VideoId,
    pub title: String,
    pub thumbnail_url: Option<String>,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_secs: Option<u64>,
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
    Videos { title: String, songs: Vec<ShelfSong> },
}

impl HomeShelf {
    pub fn title(&self) -> &str {
        match self {
            Self::Picks { title, .. } | Self::Ranked { title, .. } | Self::Videos { title, .. } => {
                title
            }
        }
    }

    pub fn songs(&self) -> &[ShelfSong] {
        match self {
            Self::Picks { songs, .. } | Self::Ranked { songs, .. } | Self::Videos { songs, .. } => {
                songs
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeFeed {
    pub shelves: Vec<HomeShelf>,
}
