use std::collections::HashMap;

use crate::app::{App, PlaylistEntry, PlaylistItemKind};
use crate::model::{PlaylistId, PlaylistItemId, Song, VideoId};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct TrackRowModel {
    pub kind: PlaylistItemKind,
    pub item_id: Option<PlaylistItemId>,
    pub number: usize,
    pub removing: bool,
    pub is_current_video: bool,
    pub is_playing: bool,
}

impl TrackRowModel {
    pub fn song(&self) -> Option<&Song> {
        match &self.kind {
            PlaylistItemKind::Playable(song) => Some(song),
            PlaylistItemKind::Unavailable { .. } => None,
        }
    }

    pub fn video_id(&self) -> Option<&VideoId> {
        match &self.kind {
            PlaylistItemKind::Playable(song) => Some(&song.video_id),
            PlaylistItemKind::Unavailable { video_id, .. } => video_id.as_ref(),
        }
    }

    pub fn playlist_item_id(&self) -> Option<&PlaylistItemId> {
        self.item_id.as_ref()
    }

    fn from_entry(entry: &PlaylistEntry) -> Self {
        Self {
            kind: entry.kind.clone(),
            item_id: Some(entry.item_id.clone()),
            number: entry.position,
            removing: false,
            is_current_video: false,
            is_playing: false,
        }
    }

    fn update_flags(
        &mut self,
        app: &App,
        pid: &PlaylistId,
        current: Option<&VideoId>,
        playing: bool,
    ) {
        self.removing = self
            .item_id
            .as_ref()
            .is_some_and(|id| app.is_playlist_item_removing(pid, id));
        self.is_current_video = self
            .song()
            .is_some_and(|song| Some(&song.video_id) == current);
        self.is_playing = self.is_current_video && playing;
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct RowEdits {
    pub removed: Vec<usize>,
    pub inserted: Vec<usize>,
    pub changed: Vec<usize>,
    pub renumbered: Vec<usize>,
}

impl RowEdits {
    pub fn structural(&self) -> bool {
        !self.removed.is_empty() || !self.inserted.is_empty()
    }
}

// Keep the longest subsequence that is already in destination order. AppKit can
// then express every move, addition and deletion as two batches of row indexes.
pub(super) fn structural_edits(rows: &[TrackRowModel], entries: &[PlaylistEntry]) -> RowEdits {
    let prefix = rows
        .iter()
        .zip(entries)
        .take_while(|(old, new)| old.item_id.as_ref() == Some(&new.item_id))
        .count();
    if prefix == rows.len() || prefix == entries.len() {
        return RowEdits {
            removed: (prefix..rows.len()).collect(),
            inserted: (prefix..entries.len()).collect(),
            ..Default::default()
        };
    }
    let old_indexes: HashMap<_, _> = rows
        .iter()
        .enumerate()
        .skip(prefix)
        .filter_map(|(idx, row)| Some((row.item_id.as_ref()?, idx)))
        .collect();
    let mut tails: Vec<(usize, usize)> = Vec::new(); // old index, new index
    let mut predecessors = vec![None; entries.len()];
    for (idx, entry) in entries.iter().enumerate().skip(prefix) {
        let Some(&old_idx) = old_indexes.get(&entry.item_id) else {
            continue;
        };
        let len = tails.partition_point(|&(tail, _)| tail < old_idx);
        predecessors[idx] = len.checked_sub(1).map(|n| tails[n].1);
        if len == tails.len() {
            tails.push((old_idx, idx));
        } else {
            tails[len] = (old_idx, idx);
        }
    }
    let mut keep_old = vec![false; rows.len()];
    let mut keep_new = vec![false; entries.len()];
    let mut cursor = tails.last().map(|&(_, idx)| idx);
    while let Some(idx) = cursor {
        keep_old[old_indexes[&entries[idx].item_id]] = true;
        keep_new[idx] = true;
        cursor = predecessors[idx];
    }
    RowEdits {
        removed: (prefix..rows.len()).filter(|&i| !keep_old[i]).collect(),
        inserted: (prefix..entries.len()).filter(|&i| !keep_new[i]).collect(),
        ..Default::default()
    }
}

pub(super) fn update_playlist_rows(
    rows: &mut Vec<TrackRowModel>,
    entries: &[PlaylistEntry],
    app: &App,
    pid: &PlaylistId,
    current: Option<&VideoId>,
    playing: bool,
    mut edits: RowEdits,
) -> RowEdits {
    // A continuation page is the common structural update. Keep all existing
    // row allocations in place for both that case and changes in playback.
    if edits.removed.is_empty() && edits.inserted.first().is_none_or(|&idx| idx == rows.len()) {
        rows.extend(entries[rows.len()..].iter().map(TrackRowModel::from_entry));
    } else {
        let mut old_rows: HashMap<_, _> = rows
            .drain(..)
            .filter_map(|row| Some((row.item_id.clone()?, row)))
            .collect();
        rows.extend(entries.iter().map(|entry| {
            old_rows
                .remove(&entry.item_id)
                .unwrap_or_else(|| TrackRowModel::from_entry(entry))
        }));
    }

    let mut inserted = edits.inserted.iter().copied().peekable();
    for (idx, (row, entry)) in rows.iter_mut().zip(entries).enumerate() {
        let old_flags = (row.removing, row.is_current_video, row.is_playing);
        let metadata_changed = row.kind != entry.kind;
        if metadata_changed {
            row.kind.clone_from(&entry.kind);
        }
        row.update_flags(app, pid, current, playing);
        if inserted.next_if_eq(&idx).is_none() {
            if metadata_changed || old_flags != (row.removing, row.is_current_video, row.is_playing)
            {
                edits.changed.push(idx);
            } else if row.number != entry.position {
                edits.renumbered.push(idx);
            }
        }
        row.number = entry.position;
    }
    edits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(ids: &[&str]) -> Vec<PlaylistEntry> {
        ids.iter()
            .enumerate()
            .map(|(i, id)| PlaylistEntry {
                item_id: PlaylistItemId((*id).into()),
                position: i + 1,
                kind: PlaylistItemKind::Playable(Song {
                    video_id: VideoId("shared-video".into()),
                    title: "Song".into(),
                    artists: Vec::new(),
                    album: None,
                    duration_secs: None,
                    thumbnail_url: None,
                }),
            })
            .collect()
    }

    fn sync(rows: &mut Vec<TrackRowModel>, entries: &[PlaylistEntry]) -> RowEdits {
        let edits = structural_edits(rows, entries);
        update_playlist_rows(
            rows,
            entries,
            &App::new(true),
            &PlaylistId("p".into()),
            None,
            false,
            edits,
        )
    }

    #[test]
    fn duplicate_songs_move_by_item_id_and_only_shifted_numbers_change() {
        let mut rows = Vec::new();
        sync(&mut rows, &entries(&["a", "b", "c", "d", "e"]));
        let mut next = entries(&["c", "a", "b", "e", "new"]);
        let PlaylistItemKind::Playable(song) = &mut next[3].kind else {
            unreachable!()
        };
        song.thumbnail_url = Some("new-art".into());
        let edits = sync(&mut rows, &next);
        assert_eq!(edits.removed, [2, 3]);
        assert_eq!(edits.inserted, [0, 4]);
        assert_eq!(edits.changed, [3]);
        assert_eq!(edits.renumbered, [1, 2]);
        assert!(
            rows.iter()
                .zip(&next)
                .all(|(row, entry)| row.item_id.as_ref() == Some(&entry.item_id)
                    && row.kind == entry.kind
                    && row.number == entry.position)
        );
        assert_eq!(sync(&mut rows, &next), RowEdits::default());
    }

    #[test]
    fn continuation_only_inserts_the_new_page() {
        let mut rows = Vec::new();
        sync(&mut rows, &entries(&["a", "b"]));
        assert_eq!(
            sync(&mut rows, &entries(&["a", "b", "c", "d"])),
            RowEdits {
                inserted: vec![2, 3],
                ..Default::default()
            }
        );
    }
}
