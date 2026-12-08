use serde_json::Value;

use crate::model::{HomeFeed, HomeShelf, ShelfSong, Song, VideoId};
use crate::song_search::{
    SearchError, extract_plain_text, extract_video_id, reject_top_level_error,
};

pub fn parse_explore(body: &str) -> Result<HomeFeed, SearchError> {
    let root: Value = serde_json::from_str(body)
        .map_err(|err| SearchError::IncompatibleResponse(format!("invalid JSON: {err}")))?;
    reject_top_level_error(&root)?;

    let sections = root
        .pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents")
        .and_then(Value::as_array)
        .ok_or_else(|| SearchError::IncompatibleResponse("missing explore sections".into()))?;

    // shelf kind comes from the item renderer, so localized or reordered titles still parse
    let mut shelves: Vec<HomeShelf> = sections
        .iter()
        .filter_map(|section| section.get("musicCarouselShelfRenderer"))
        .filter_map(parse_shelf)
        .collect();
    if shelves.is_empty() {
        return Err(SearchError::IncompatibleResponse(
            "no recognized explore shelves".into(),
        ));
    }
    shelves.sort_by_key(|shelf| match shelf {
        HomeShelf::Picks { .. } | HomeShelf::Ranked { .. } => 0,
        HomeShelf::Videos { .. } => 1,
    });
    Ok(HomeFeed { shelves })
}

fn parse_shelf(shelf: &Value) -> Option<HomeShelf> {
    let title = shelf
        .pointer("/header/musicCarouselShelfBasicHeaderRenderer/title")
        .map(extract_plain_text)
        .filter(|title| !title.is_empty())?;
    let items = shelf.get("contents")?.as_array()?;
    let first = items.first()?;

    if first.get("musicResponsiveListItemRenderer").is_some() {
        let songs: Vec<ShelfSong> = items
            .iter()
            .filter_map(|item| item.get("musicResponsiveListItemRenderer"))
            .filter_map(parse_list_item)
            .collect();
        (!songs.is_empty()).then_some(HomeShelf::Ranked { title, songs })
    } else if first
        .pointer("/musicTwoRowItemRenderer/navigationEndpoint/watchEndpoint")
        .is_some()
    {
        let songs: Vec<ShelfSong> = items
            .iter()
            .filter_map(|item| item.get("musicTwoRowItemRenderer"))
            .filter_map(parse_two_row_item)
            .collect();
        (!songs.is_empty()).then_some(HomeShelf::Videos { title, songs })
    } else {
        None
    }
}

fn parse_list_item(item: &Value) -> Option<ShelfSong> {
    let video_id = extract_video_id(item)?;
    let columns = item.get("flexColumns")?.as_array()?;
    let column_text = |index: usize| {
        columns
            .get(index)
            .and_then(|column| column.pointer("/musicResponsiveListItemFlexColumnRenderer/text"))
    };
    let title = column_text(0)
        .map(extract_plain_text)
        .filter(|title| !title.is_empty())?;
    let (artists, detail) = column_text(1).map(split_byline).unwrap_or_default();
    let album = column_text(2)
        .map(extract_plain_text)
        .filter(|album| !album.is_empty());

    Some(ShelfSong {
        song: Song {
            video_id: VideoId(video_id),
            title,
            thumbnail_url: largest_thumbnail(
                item.pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails"),
            ),
            artists,
            album,
            duration_secs: None,
        },
        detail,
    })
}

fn parse_two_row_item(item: &Value) -> Option<ShelfSong> {
    let video_id = item
        .pointer("/navigationEndpoint/watchEndpoint/videoId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    let title = item
        .get("title")
        .map(extract_plain_text)
        .filter(|title| !title.is_empty())?;
    let (artists, detail) = item.get("subtitle").map(split_byline).unwrap_or_default();

    Some(ShelfSong {
        song: Song {
            video_id: VideoId(video_id.to_owned()),
            title,
            thumbnail_url: largest_thumbnail(
                item.pointer("/thumbnailRenderer/musicThumbnailRenderer/thumbnail/thumbnails"),
            ),
            artists,
            album: None,
            duration_secs: None,
        },
        detail,
    })
}

// "Dany Ome & Kevincito el 13 • 1.5M views" -> artists before the first bullet, the rest is detail
fn split_byline(text: &Value) -> (Vec<String>, Option<String>) {
    let mut artists = Vec::new();
    let mut detail = String::new();
    let mut in_detail = false;
    for run in text.get("runs").and_then(Value::as_array).into_iter().flatten() {
        let Some(part) = run.get("text").and_then(Value::as_str) else {
            continue;
        };
        let trimmed = part.trim();
        if in_detail {
            detail.push_str(part);
        } else if trimmed == "•" {
            in_detail = true;
        } else if !trimmed.is_empty()
            && (run.get("navigationEndpoint").is_some() || !matches!(trimmed, "," | "&"))
        {
            artists.push(trimmed.to_owned());
        }
    }
    let detail = detail.trim();
    (artists, (!detail.is_empty()).then(|| detail.to_owned()))
}

fn largest_thumbnail(images: Option<&Value>) -> Option<String> {
    images?
        .as_array()?
        .iter()
        .rev()
        .filter_map(|image| image.get("url")?.as_str())
        .find(|url| url.starts_with("https://"))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPLORE_FIXTURE: &str = include_str!("../fixtures/explore/explore.json");
    const UNRECOGNIZED_FIXTURE: &str = include_str!("../fixtures/explore/unrecognized.json");

    #[test]
    fn parses_trending_first_and_skips_albums_moods_and_podcasts() {
        let feed = parse_explore(EXPLORE_FIXTURE).expect("explore fixture parses");
        let titles: Vec<&str> = feed.shelves.iter().map(HomeShelf::title).collect();
        assert_eq!(titles, ["Trending", "New music videos"]);
        assert!(matches!(feed.shelves[0], HomeShelf::Ranked { .. }));
        assert!(matches!(feed.shelves[1], HomeShelf::Videos { .. }));

        let trending = feed.shelves[0].songs();
        assert_eq!(trending.len(), 3);
        assert_eq!(trending[0].song.video_id, VideoId("yBLebDvxH_U".into()));
        assert_eq!(
            trending[0].song.title,
            "FUERZA REGIDA X NETON VEGA - LA NOCHE PERFECTA (LIVE SESSION)"
        );
        assert_eq!(trending[0].song.artists, ["FUERZA REGIDA"]);
        assert_eq!(trending[0].detail.as_deref(), Some("3.6M views"));
        assert!(trending[0].song.thumbnail_url.as_deref().is_some_and(|url| url.starts_with("https://")));

        assert_eq!(trending[1].song.artists, ["Dany Ome", "Kevincito el 13"]);
        assert_eq!(trending[1].detail.as_deref(), Some("1.5M views"));

        assert_eq!(trending[2].song.artists, ["Don Toliver"]);
        assert_eq!(trending[2].song.album.as_deref(), Some("NITROUS"));
        assert_eq!(trending[2].detail, None);

        let videos = feed.shelves[1].songs();
        assert_eq!(videos.len(), 2);
        assert_eq!(videos[0].song.video_id, VideoId("Q0qoa-8XN8I".into()));
        assert_eq!(videos[0].song.title, "OWA");
        assert_eq!(videos[1].song.artists, ["Myke Towers", "Rauw Alejandro"]);
        assert_eq!(videos[1].detail.as_deref(), Some("11M views"));
    }

    #[test]
    fn rejects_a_page_with_no_playable_shelf() {
        let err = parse_explore(UNRECOGNIZED_FIXTURE).expect_err("moods only");
        assert!(matches!(err, SearchError::IncompatibleResponse(_)));
    }

    #[test]
    fn rejects_error_payloads_and_bad_json() {
        let err = parse_explore(r#"{"error":{"message":"bad"}}"#).expect_err("error payload");
        assert!(matches!(err, SearchError::IncompatibleResponse(_)));
        let err = parse_explore("not json").expect_err("bad json");
        assert!(matches!(err, SearchError::IncompatibleResponse(_)));
    }

    #[test]
    fn drops_items_without_a_video_id_and_keeps_the_shelf() {
        let body = r#"{"contents":{"singleColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{"contents":[
            {"musicCarouselShelfRenderer":{"header":{"musicCarouselShelfBasicHeaderRenderer":{"title":{"runs":[{"text":"Trending"}]}}},"contents":[
                {"musicResponsiveListItemRenderer":{"flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"No id"}]}}}]}},
                {"musicResponsiveListItemRenderer":{"playlistItemData":{"videoId":"abc"},"flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Has id"}]}}}]}}
            ]}}
        ]}}}}]}}}"#;
        let feed = parse_explore(body).expect("one valid row");
        let songs = feed.shelves[0].songs();
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].song.title, "Has id");
        assert!(songs[0].song.artists.is_empty());
    }
}
