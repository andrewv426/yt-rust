use std::collections::{HashSet, VecDeque};

use rand::Rng;

use crate::model::{EntryId, Song};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl RepeatMode {
    pub fn cycle(self) -> Self {
        match self {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvanceCause {
    NaturalEnd,
    ExplicitNext,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueEntry {
    pub id: EntryId,
    pub song: Song,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoveOutcome {
    pub removed_current: bool,
    pub new_current: Option<EntryId>,
    pub should_continue_playback: bool,
    pub queue_became_empty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queue {
    entries: Vec<QueueEntry>,
    current: Option<EntryId>,
    next_entry_id: u64,
    history: Vec<EntryId>,
    shuffle: bool,
    shuffle_played: HashSet<EntryId>,
    requested_next: VecDeque<EntryId>,
    reserved_shuffle: Option<EntryId>,
    repeat: RepeatMode,
}

impl Default for Queue {
    fn default() -> Self {
        Self::new()
    }
}

impl Queue {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            current: None,
            next_entry_id: 1,
            history: Vec::new(),
            shuffle: false,
            shuffle_played: HashSet::new(),
            requested_next: VecDeque::new(),
            reserved_shuffle: None,
            repeat: RepeatMode::Off,
        }
    }

    pub fn entries(&self) -> &[QueueEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn current_id(&self) -> Option<EntryId> {
        self.current
    }

    pub fn current_index(&self) -> Option<usize> {
        let cur = self.current?;
        self.index_of(cur)
    }

    pub fn current_entry(&self) -> Option<&QueueEntry> {
        let idx = self.current_index()?;
        self.entries.get(idx)
    }

    pub fn entry(&self, id: EntryId) -> Option<&QueueEntry> {
        self.index_of(id).and_then(|idx| self.entries.get(idx))
    }

    pub fn index_of(&self, id: EntryId) -> Option<usize> {
        self.entries.iter().position(|entry| entry.id == id)
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    pub fn history(&self) -> &[EntryId] {
        &self.history
    }

    pub fn entries_with_played(&self) -> impl Iterator<Item = (&QueueEntry, bool)> {
        let cur_idx = self.current_index();
        self.entries.iter().enumerate().map(move |(idx, entry)| {
            let played = if self.current == Some(entry.id) {
                false
            } else if self.shuffle {
                self.shuffle_played.contains(&entry.id)
            } else {
                cur_idx.is_some_and(|cur| idx < cur)
            };
            (entry, played)
        })
    }

    pub fn can_previous(&self) -> bool {
        !self.history.is_empty()
    }

    pub fn can_next(&self) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        if self.current.is_none() {
            return true;
        }
        if self.repeat == RepeatMode::All {
            return true;
        }
        if self.shuffle {
            return self
                .entries
                .iter()
                .any(|entry| !self.shuffle_played.contains(&entry.id));
        }
        self.current_index()
            .is_some_and(|idx| idx + 1 < self.entries.len())
    }

    pub fn set_shuffle(&mut self, enabled: bool) {
        if self.shuffle == enabled {
            return;
        }
        self.shuffle = enabled;
        self.reserved_shuffle = None;
        self.shuffle_played.clear();
        if enabled {
            if let Some(cur) = self.current {
                self.shuffle_played.insert(cur);
            }
        }
    }

    pub fn toggle_shuffle(&mut self) -> bool {
        self.set_shuffle(!self.shuffle);
        self.shuffle
    }

    pub fn set_repeat(&mut self, mode: RepeatMode) {
        self.repeat = mode;
    }

    pub fn cycle_repeat(&mut self) -> RepeatMode {
        self.repeat = self.repeat.cycle();
        self.repeat
    }

    /// Inserts new entries right after the current entry, makes the first one current,
    /// and returns its `EntryId`.
    pub fn play_now(&mut self, songs: impl IntoIterator<Item = Song>) -> Option<EntryId> {
        let new_entries = self.allocate_entries(songs);
        let first_id = new_entries.first()?.id;
        let insert_at = self.current_index().map_or(0, |idx| idx + 1);

        if let Some(prev) = self.current {
            self.history.push(prev);
        }

        self.entries.splice(insert_at..insert_at, new_entries);
        self.current = Some(first_id);
        if self.shuffle {
            self.shuffle_played.insert(first_id);
        }
        Some(first_id)
    }

    /// Replaces the whole queue with `songs` and makes `songs[start]` current.
    /// History and shuffle bookkeeping reset; shuffle and repeat flags stay as they are.
    pub fn replace_all(
        &mut self,
        songs: impl IntoIterator<Item = Song>,
        start: usize,
    ) -> Option<EntryId> {
        let new_entries = self.allocate_entries(songs);
        if new_entries.is_empty() {
            return None;
        }
        let start_id = new_entries[start.min(new_entries.len() - 1)].id;

        self.entries = new_entries;
        self.current = Some(start_id);
        self.history.clear();
        self.requested_next.clear();
        self.shuffle_played.clear();
        if self.shuffle {
            self.shuffle_played.insert(start_id);
        }
        Some(start_id)
    }

    /// Inserts new entries right after the current entry without interrupting playback.
    /// If the queue was empty, the first inserted entry becomes current.
    pub fn play_next(&mut self, songs: impl IntoIterator<Item = Song>) -> Vec<EntryId> {
        let new_entries = self.allocate_entries(songs);
        if new_entries.is_empty() {
            return Vec::new();
        }
        let ids: Vec<EntryId> = new_entries.iter().map(|entry| entry.id).collect();
        let insert_at = self.current_index().map_or(0, |idx| idx + 1);
        self.entries.splice(insert_at..insert_at, new_entries);

        if self.current.is_none() {
            let first = ids[0];
            self.current = Some(first);
            if self.shuffle {
                self.shuffle_played.insert(first);
            }
        }
        for &id in ids.iter().rev() {
            if Some(id) != self.current {
                self.requested_next.push_front(id);
            }
        }
        ids
    }

    /// Appends new entries to the end of the queue without interrupting playback.
    /// If the queue was empty, the first inserted entry becomes current.
    pub fn add(&mut self, songs: impl IntoIterator<Item = Song>) -> Vec<EntryId> {
        let new_entries = self.allocate_entries(songs);
        if new_entries.is_empty() {
            return Vec::new();
        }
        let ids: Vec<EntryId> = new_entries.iter().map(|entry| entry.id).collect();
        self.entries.extend(new_entries);

        if self.current.is_none() {
            let first = ids[0];
            self.current = Some(first);
            if self.shuffle {
                self.shuffle_played.insert(first);
            }
        }
        ids
    }

    pub(crate) fn insert_after(&mut self, anchor: EntryId, songs: Vec<Song>) -> Option<EntryId> {
        let insert_at = self.index_of(anchor)? + 1;
        let entries = self.allocate_entries(songs);
        let last = entries.last().map(|entry| entry.id).unwrap_or(anchor);
        self.entries.splice(insert_at..insert_at, entries);
        Some(last)
    }

    /// Selects an existing queue occurrence by its `EntryId`.
    pub fn select(&mut self, id: EntryId) -> Option<EntryId> {
        self.index_of(id)?;
        self.requested_next.retain(|&requested| requested != id);
        if self.current != Some(id) {
            if let Some(prev) = self.current {
                self.history.push(prev);
            }
            self.current = Some(id);
        }
        if self.shuffle {
            self.shuffle_played.insert(id);
        }
        Some(id)
    }

    /// Moves the entry with `id` to `to_index` (clamped to the end).
    /// Returns `false` if `id` is unknown or the entry does not move.
    pub fn move_entry(&mut self, id: EntryId, to_index: usize) -> bool {
        let Some(from) = self.index_of(id) else {
            return false;
        };
        let to = to_index.min(self.entries.len() - 1);
        if from == to {
            return false;
        }
        let entry = self.entries.remove(from);
        self.entries.insert(to, entry);
        // keep play-next requests in visual order; in ordered mode drop ones left above current
        if !self.requested_next.is_empty() {
            let requested: HashSet<EntryId> = self.requested_next.drain(..).collect();
            let start = if self.shuffle {
                0
            } else {
                self.current_index().map_or(0, |idx| idx + 1)
            };
            self.requested_next.extend(
                self.entries[start..]
                    .iter()
                    .map(|entry| entry.id)
                    .filter(|id| requested.contains(id)),
            );
        }
        true
    }

    /// Reserve the natural successor without advancing history or marking it played.
    pub fn upcoming(&mut self) -> Option<&QueueEntry> {
        let (id, _) = self.next_choice(AdvanceCause::NaturalEnd, &mut rand::thread_rng())?;
        if self.shuffle && self.repeat != RepeatMode::One && self.requested_next.is_empty() {
            self.reserved_shuffle = Some(id);
        }
        self.entry(id)
    }

    // The flag marks a new shuffle round. Peeking must leave the current round intact.
    fn next_choice<R: Rng>(&self, cause: AdvanceCause, rng: &mut R) -> Option<(EntryId, bool)> {
        if cause == AdvanceCause::NaturalEnd && self.repeat == RepeatMode::One {
            return self.current.map(|id| (id, false));
        }
        if !self.shuffle {
            let idx = self.current_index().map_or(0, |idx| idx + 1);
            let idx = if idx == self.len() && self.repeat == RepeatMode::All { 0 } else { idx };
            return self.entries.get(idx).map(|entry| (entry.id, false));
        }
        if let Some(&id) = self.requested_next.front() {
            return Some((id, false));
        }
        let mut candidates: Vec<_> = self.entries.iter()
            .filter(|entry| !self.shuffle_played.contains(&entry.id))
            .map(|entry| entry.id)
            .collect();
        let new_round = candidates.is_empty();
        if new_round && self.repeat == RepeatMode::All {
            candidates.extend(self.entries.iter()
                .filter(|entry| self.entries.len() == 1 || Some(entry.id) != self.current)
                .map(|entry| entry.id));
        }
        if candidates.is_empty() {
            return None;
        }
        let id = self.reserved_shuffle.filter(|id| candidates.contains(id))
            .unwrap_or_else(|| candidates[rng.gen_range(0..candidates.len())]);
        Some((id, new_round))
    }

    pub fn advance(&mut self, cause: AdvanceCause) -> Option<EntryId> {
        self.advance_with_rng(cause, &mut rand::thread_rng())
    }

    pub fn advance_with_rng<R: Rng>(&mut self, cause: AdvanceCause, rng: &mut R) -> Option<EntryId> {
        let (next_id, new_round) = self.next_choice(cause, rng)?;
        self.reserved_shuffle = None;
        if new_round {
            self.shuffle_played.clear();
        }
        if let Some(prev) = self.current {
            if prev != next_id {
                self.history.push(prev);
            }
        }
        self.current = Some(next_id);
        self.requested_next.retain(|&requested| requested != next_id);
        if self.shuffle {
            self.shuffle_played.insert(next_id);
        }
        Some(next_id)
    }

    pub fn previous(&mut self) -> Option<EntryId> {
        while let Some(prev_id) = self.history.pop() {
            if self.index_of(prev_id).is_some() {
                self.current = Some(prev_id);
                if self.shuffle {
                    self.shuffle_played.insert(prev_id);
                }
                return Some(prev_id);
            }
        }
        None
    }

    pub fn remove(&mut self, ids: &[EntryId]) -> RemoveOutcome {
        let mut rng = rand::thread_rng();
        self.remove_with_rng(ids, &mut rng)
    }

    pub fn remove_with_rng<R: Rng>(&mut self, ids: &[EntryId], rng: &mut R) -> RemoveOutcome {
        let to_remove: HashSet<EntryId> = ids.iter().copied().collect();
        if to_remove.is_empty() || !self.entries.iter().any(|entry| to_remove.contains(&entry.id)) {
            return RemoveOutcome {
                removed_current: false,
                new_current: self.current,
                should_continue_playback: false,
                queue_became_empty: self.entries.is_empty(),
            };
        }

        let removing_current = self.current.is_some_and(|cur| to_remove.contains(&cur));
        let candidate_next = if removing_current {
            self.next_surviving_after_current(&to_remove, rng)
        } else {
            None
        };

        self.entries.retain(|entry| !to_remove.contains(&entry.id));
        self.requested_next.retain(|id| !to_remove.contains(id) && Some(*id) != candidate_next);
        self.history.retain(|id| !to_remove.contains(id));
        self.shuffle_played.retain(|id| !to_remove.contains(id));

        if self.entries.is_empty() {
            self.current = None;
            return RemoveOutcome {
                removed_current: removing_current,
                new_current: None,
                should_continue_playback: false,
                queue_became_empty: true,
            };
        }

        if !removing_current {
            return RemoveOutcome {
                removed_current: false,
                new_current: self.current,
                should_continue_playback: false,
                queue_became_empty: false,
            };
        }

        if let Some(next_id) = candidate_next {
            self.current = Some(next_id);
            if self.shuffle {
                self.shuffle_played.insert(next_id);
            }
            RemoveOutcome {
                removed_current: true,
                new_current: Some(next_id),
                should_continue_playback: true,
                queue_became_empty: false,
            }
        } else {
            let fallback = self.entries.last().map(|entry| entry.id);
            if let Some(fallback_id) = fallback {
                while self.history.last() == Some(&fallback_id) {
                    self.history.pop();
                }
            }
            self.current = fallback;
            RemoveOutcome {
                removed_current: true,
                new_current: fallback,
                should_continue_playback: false,
                queue_became_empty: false,
            }
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.reserved_shuffle = None;
        self.requested_next.clear();
        self.current = None;
        self.history.clear();
        self.shuffle_played.clear();
    }

    fn allocate_entries(&mut self, songs: impl IntoIterator<Item = Song>) -> Vec<QueueEntry> {
        songs
            .into_iter()
            .map(|song| {
                let id = EntryId(self.next_entry_id);
                self.next_entry_id += 1;
                QueueEntry { id, song }
            })
            .collect()
    }

    fn next_surviving_after_current<R: Rng>(
        &self,
        to_remove: &HashSet<EntryId>,
        rng: &mut R,
    ) -> Option<EntryId> {
        if self.shuffle {
            if let Some(id) = self.requested_next.iter().find(|id| !to_remove.contains(id)) {
                return Some(*id);
            }
            let unplayed: Vec<EntryId> = self
                .entries
                .iter()
                .filter(|entry| {
                    !to_remove.contains(&entry.id) && !self.shuffle_played.contains(&entry.id)
                })
                .map(|entry| entry.id)
                .collect();
            if !unplayed.is_empty() {
                return Some(unplayed[rng.gen_range(0..unplayed.len())]);
            }
            if self.repeat == RepeatMode::All {
                let remaining: Vec<EntryId> = self
                    .entries
                    .iter()
                    .filter(|entry| !to_remove.contains(&entry.id))
                    .map(|entry| entry.id)
                    .collect();
                if !remaining.is_empty() {
                    return Some(remaining[rng.gen_range(0..remaining.len())]);
                }
            }
            return None;
        }

        let cur_idx = self.current_index()?;
        for entry in &self.entries[cur_idx + 1..] {
            if !to_remove.contains(&entry.id) {
                return Some(entry.id);
            }
        }
        if self.repeat == RepeatMode::All {
            for entry in &self.entries[..cur_idx] {
                if !to_remove.contains(&entry.id) {
                    return Some(entry.id);
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use rand::{SeedableRng, rngs::StdRng};

    use super::*;
    use crate::model::{Credit, VideoId};

    fn song(id: &str, title: &str) -> Song {
        Song {
            video_id: VideoId(id.to_string()),
            title: title.to_string(),
            artists: vec![Credit::unlinked("Artist")],
            album: None,
            thumbnail_url: None,
            duration_secs: Some(180),
        }
    }

    #[test]
    fn upcoming_tracks_queue_edits_and_repeat_modes() {
        let mut queue = Queue::new();
        let ids = queue.add([song("a", "First"), song("b", "Second")]);
        assert_eq!(queue.upcoming().unwrap().id, ids[1]);
        let requested = queue.play_next([song("c", "Request")])[0];
        assert_eq!(queue.upcoming().unwrap().id, requested);
        queue.remove(&[requested]);
        assert_eq!(queue.upcoming().unwrap().id, ids[1]);
        queue.select(ids[1]);
        assert!(queue.upcoming().is_none());
        queue.set_repeat(RepeatMode::All);
        assert_eq!(queue.upcoming().unwrap().id, ids[0]);
        queue.set_repeat(RepeatMode::One);
        assert_eq!(queue.upcoming().unwrap().id, ids[1]);
        queue.clear();
        assert!(queue.upcoming().is_none());
    }

    #[test]
    fn shuffle_preload_matches_advance_including_requests_and_new_rounds() {
        let mut queue = Queue::new();
        let ids = queue.add([song("a", "A"), song("b", "B"), song("c", "C")]);
        queue.set_shuffle(true);
        queue.set_repeat(RepeatMode::All);
        let reserved = queue.upcoming().unwrap().id;
        assert_eq!(queue.upcoming().unwrap().id, reserved);
        assert_eq!(queue.current_id(), Some(ids[0]));
        assert!(queue.history().is_empty());
        let request = queue.play_next([song("d", "D")])[0];
        assert_eq!(queue.upcoming().unwrap().id, request);
        assert_eq!(queue.advance(AdvanceCause::ExplicitNext), Some(request));
        for _ in 0..6 {
            let next = queue.upcoming().unwrap().id;
            assert_ne!(queue.current_id(), Some(next));
            assert_eq!(queue.advance(AdvanceCause::NaturalEnd), Some(next));
        }
    }

    #[test]
    fn duplicate_videos_receive_distinct_entry_ids_and_remove_by_occurrence() {
        let mut queue = Queue::new();
        let added = queue.add([song("v1", "One"), song("v1", "One"), song("v2", "Two")]);
        assert_eq!(added.len(), 3);
        assert_ne!(added[0], added[1]);
        assert_eq!(queue.current_id(), Some(added[0]));

        let outcome = queue.remove(&[added[1]]);
        assert!(!outcome.removed_current);
        assert_eq!(outcome.new_current, Some(added[0]));
        assert_eq!(
            queue.entries().iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![added[0], added[2]]
        );
    }

    #[test]
    fn play_now_play_next_and_add_follow_spec_ordering() {
        let mut queue = Queue::new();
        let first = queue.play_now([song("v0", "Zero")]).unwrap();
        let added = queue.add([song("v1", "One"), song("v2", "Two")]);
        let next = queue.play_next([song("v3", "Three")]);
        let newest_next = queue.play_next([song("v4", "Four")]);

        assert_eq!(queue.current_id(), Some(first));
        assert_eq!(
            queue.entries().iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![first, newest_next[0], next[0], added[0], added[1]]
        );
    }

    #[test]
    fn shuffle_honors_play_next_requests_before_random_selection() {
        let mut queue = Queue::new();
        queue.add([song("start", "Start"), song("other", "Other")]);
        queue.set_shuffle(true);
        let older = queue.play_next([song("older", "Older")])[0];
        let latest = queue.play_next([song("first", "First"), song("second", "Second")]);
        assert_eq!(queue.advance(AdvanceCause::NaturalEnd), Some(latest[0]));
        assert_eq!(queue.remove(&[latest[0]]).new_current, Some(latest[1]));
        assert_eq!(queue.advance(AdvanceCause::ExplicitNext), Some(older));
    }

    #[test]
    fn repeat_one_replays_on_natural_end_but_explicit_next_advances() {
        let mut queue = Queue::new();
        let ids = queue.add([song("v1", "One"), song("v2", "Two")]);
        queue.set_repeat(RepeatMode::One);

        assert_eq!(queue.advance(AdvanceCause::NaturalEnd), Some(ids[0]));
        assert_eq!(queue.current_id(), Some(ids[0]));
        assert!(!queue.can_previous());

        assert!(queue.can_next());
        assert_eq!(queue.advance(AdvanceCause::ExplicitNext), Some(ids[1]));
        assert_eq!(queue.current_id(), Some(ids[1]));
        assert!(!queue.can_next());
        assert_eq!(queue.advance(AdvanceCause::ExplicitNext), None);
        assert_eq!(queue.advance(AdvanceCause::NaturalEnd), Some(ids[1]));
    }

    #[test]
    fn shuffle_visits_all_entries_without_repeating_and_previous_follows_actual_history() {
        let mut rng = StdRng::seed_from_u64(42);
        let mut queue = Queue::new();
        let ids = queue.add([
            song("v1", "One"),
            song("v2", "Two"),
            song("v3", "Three"),
            song("v4", "Four"),
        ]);
        queue.set_shuffle(true);

        let mut visited = vec![queue.current_id().unwrap()];
        while let Some(next) = queue.advance_with_rng(AdvanceCause::NaturalEnd, &mut rng) {
            visited.push(next);
        }

        assert_eq!(visited.len(), 4);
        let unique: HashSet<EntryId> = visited.iter().copied().collect();
        assert_eq!(unique.len(), 4);
        assert_eq!(unique, ids.iter().copied().collect());
        assert!(!queue.can_next());

        // Previous walks backwards along the actual shuffled play order.
        assert_eq!(queue.previous(), Some(visited[2]));
        assert_eq!(queue.previous(), Some(visited[1]));
        assert_eq!(queue.previous(), Some(visited[0]));
        assert_eq!(queue.previous(), None);
    }

    #[test]
    fn shuffle_with_repeat_all_starts_a_new_round_without_immediate_self_repeat() {
        let mut rng = StdRng::seed_from_u64(7);
        let mut queue = Queue::new();
        queue.add([song("v1", "One"), song("v2", "Two"), song("v3", "Three")]);
        queue.set_shuffle(true);
        queue.set_repeat(RepeatMode::All);

        let mut prev = queue.current_id().unwrap();
        for _ in 0..10 {
            let next = queue
                .advance_with_rng(AdvanceCause::NaturalEnd, &mut rng)
                .unwrap();
            assert_ne!(next, prev);
            prev = next;
        }
    }

    #[test]
    fn removing_current_acts_as_next_and_emptying_stops() {
        let mut queue = Queue::new();
        let ids = queue.add([song("v1", "One"), song("v2", "Two")]);

        let outcome = queue.remove(&[ids[0]]);
        assert!(outcome.removed_current);
        assert_eq!(outcome.new_current, Some(ids[1]));
        assert!(outcome.should_continue_playback);
        assert!(!outcome.queue_became_empty);
        assert!(!queue.can_previous());

        let outcome = queue.remove(&[ids[1]]);
        assert!(outcome.removed_current);
        assert_eq!(outcome.new_current, None);
        assert!(!outcome.should_continue_playback);
        assert!(outcome.queue_became_empty);
        assert!(queue.is_empty());
    }

    #[test]
    fn removing_last_current_entry_with_earlier_entries_remaining_stops_on_fallback() {
        let mut queue = Queue::new();
        let ids = queue.add([song("v1", "One"), song("v2", "Two")]);
        assert_eq!(queue.advance(AdvanceCause::ExplicitNext), Some(ids[1]));

        let outcome = queue.remove(&[ids[1]]);
        assert!(outcome.removed_current);
        assert_eq!(outcome.new_current, Some(ids[0]));
        assert!(!outcome.should_continue_playback);
        assert!(!outcome.queue_became_empty);
        assert!(!queue.can_previous());
    }

    #[test]
    fn select_and_clear_preserve_monotonic_entry_ids_and_history_semantics() {
        let mut queue = Queue::new();
        let ids = queue.add([song("v1", "One"), song("v2", "Two"), song("v3", "Three")]);
        assert_eq!(queue.select(ids[2]), Some(ids[2]));
        assert_eq!(queue.current_id(), Some(ids[2]));
        assert_eq!(queue.history(), &[ids[0]]);
        assert_eq!(queue.previous(), Some(ids[0]));

        queue.set_shuffle(true);
        queue.set_repeat(RepeatMode::All);
        queue.clear();
        assert!(queue.is_empty());
        assert_eq!(queue.current_id(), None);
        assert!(!queue.can_previous());
        assert!(!queue.can_next());
        assert!(queue.shuffle());
        assert_eq!(queue.repeat(), RepeatMode::All);

        let new_ids = queue.add([song("v1", "One Again")]);
        assert_ne!(new_ids[0], ids[0]);
        assert_ne!(new_ids[0], ids[1]);
        assert_ne!(new_ids[0], ids[2]);
        assert_eq!(queue.current_id(), Some(new_ids[0]));
    }

    #[test]
    fn replace_all_starts_at_index_and_drops_history_but_keeps_flags() {
        let mut queue = Queue::new();
        let old = queue.add([song("v1", "One"), song("v2", "Two")]);
        queue.select(old[1]);
        queue.set_repeat(RepeatMode::All);
        assert!(queue.can_previous());

        let start = queue
            .replace_all([song("a", "A"), song("b", "B"), song("c", "C")], 1)
            .unwrap();
        assert_eq!(queue.current_id(), Some(start));
        assert_eq!(queue.current_entry().unwrap().song.title, "B");
        assert_eq!(queue.entries().len(), 3);
        assert!(queue.history().is_empty());
        assert!(!queue.can_previous());
        assert!(queue.entries().iter().all(|e| !old.contains(&e.id)));
        assert_eq!(queue.repeat(), RepeatMode::All);
        assert!(!queue.shuffle());
    }

    #[test]
    fn replace_all_rejects_empty_and_clamps_start() {
        let mut queue = Queue::new();
        queue.add([song("v1", "One"), song("v2", "Two")]);
        let before = queue.clone();
        assert_eq!(queue.replace_all(Vec::new(), 0), None);
        assert_eq!(queue, before);

        queue.replace_all([song("a", "A"), song("b", "B")], 99).unwrap();
        assert_eq!(queue.current_entry().unwrap().song.title, "B");
    }

    #[test]
    fn replace_all_then_next_walks_forward_from_the_start_row() {
        let mut queue = Queue::new();
        queue
            .replace_all(
                [song("a", "A"), song("b", "B"), song("c", "C"), song("d", "D")],
                1,
            )
            .unwrap();
        let ids: Vec<EntryId> = queue.entries().iter().map(|e| e.id).collect();
        assert_eq!(queue.advance(AdvanceCause::ExplicitNext), Some(ids[2]));
        assert_eq!(queue.advance(AdvanceCause::ExplicitNext), Some(ids[3]));
        assert_eq!(queue.advance(AdvanceCause::ExplicitNext), None);
        assert_eq!(queue.previous(), Some(ids[2]));
    }

    #[test]
    fn replace_all_in_shuffle_marks_start_played_and_never_picks_it_again() {
        let mut rng = StdRng::seed_from_u64(3);
        let mut queue = Queue::new();
        queue.set_shuffle(true);
        let start = queue
            .replace_all(
                [song("a", "A"), song("b", "B"), song("c", "C"), song("d", "D")],
                2,
            )
            .unwrap();
        assert_eq!(queue.current_id(), Some(start));
        let ids: Vec<EntryId> = queue.entries().iter().map(|e| e.id).collect();

        let mut visited = Vec::new();
        while let Some(next) = queue.advance_with_rng(AdvanceCause::ExplicitNext, &mut rng) {
            visited.push(next);
        }
        assert_eq!(visited.len(), 3);
        assert!(!visited.contains(&start));
        assert_eq!(
            visited.iter().copied().collect::<HashSet<_>>(),
            [ids[0], ids[1], ids[3]].into_iter().collect()
        );
    }

    #[test]
    fn entries_with_played_ordered_marks_entries_before_current() {
        let mut queue = Queue::new();
        let ids = queue.add([song("a", "A"), song("b", "B"), song("c", "C"), song("d", "D")]);
        let flags = |q: &Queue| q.entries_with_played().map(|(_, p)| p).collect::<Vec<_>>();

        assert_eq!(flags(&queue), vec![false, false, false, false]);
        queue.select(ids[2]);
        assert_eq!(flags(&queue), vec![true, true, false, false]);
        queue.select(ids[3]);
        assert_eq!(flags(&queue), vec![true, true, true, false]);
    }

    #[test]
    fn entries_with_played_shuffled_uses_shuffle_played_excluding_current() {
        let mut queue = Queue::new();
        let ids = queue.add([song("a", "A"), song("b", "B"), song("c", "C"), song("d", "D")]);
        let flags = |q: &Queue| q.entries_with_played().map(|(_, p)| p).collect::<Vec<_>>();

        queue.set_shuffle(true);
        assert_eq!(flags(&queue), vec![false, false, false, false]);
        queue.select(ids[2]);
        assert_eq!(flags(&queue), vec![true, false, false, false]);
        queue.select(ids[3]);
        assert_eq!(flags(&queue), vec![true, false, true, false]);
        queue.previous();
        assert_eq!(flags(&queue), vec![true, false, false, true]);
    }

    #[test]
    fn entries_with_played_with_no_current_is_empty() {
        let mut queue = Queue::new();
        assert_eq!(queue.current_id(), None);
        assert_eq!(queue.entries_with_played().count(), 0);

        queue.add([song("a", "A"), song("b", "B")]);
        queue.clear();
        assert_eq!(queue.current_id(), None);
        assert_eq!(queue.entries_with_played().count(), 0);
    }

    fn entry_ids(queue: &Queue) -> Vec<EntryId> {
        queue.entries().iter().map(|e| e.id).collect()
    }

    fn drain_ordered(queue: &mut Queue) -> Vec<EntryId> {
        let mut played = Vec::new();
        while let Some(next) = queue.upcoming().map(|e| e.id) {
            assert_eq!(queue.advance(AdvanceCause::NaturalEnd), Some(next));
            played.push(next);
        }
        assert_eq!(queue.advance(AdvanceCause::NaturalEnd), None);
        played
    }

    #[test]
    fn move_entry_up_down_and_past_end_updates_upcoming_and_advance() {
        let mut queue = Queue::new();
        let ids = queue.add([song("a", "A"), song("b", "B"), song("c", "C"), song("d", "D")]);
        queue.select(ids[1]);
        let history_before = queue.history().to_vec();

        // move up (above current)
        assert!(queue.move_entry(ids[3], 0));
        assert_eq!(entry_ids(&queue), vec![ids[3], ids[0], ids[1], ids[2]]);
        assert_eq!(queue.current_id(), Some(ids[1]));
        assert_eq!(queue.history(), history_before.as_slice());
        assert_eq!(queue.upcoming().map(|e| e.id), Some(ids[2]));

        // move down (past the end clamps to last slot)
        assert!(queue.move_entry(ids[0], 99));
        assert_eq!(entry_ids(&queue), vec![ids[3], ids[1], ids[2], ids[0]]);
        assert_eq!(queue.current_id(), Some(ids[1]));
        assert_eq!(queue.history(), history_before.as_slice());
        assert_eq!(drain_ordered(&mut queue), vec![ids[2], ids[0]]);
    }

    #[test]
    fn move_entry_noop_and_unknown_id_return_false() {
        let mut queue = Queue::new();
        let ids = queue.add([song("a", "A"), song("b", "B"), song("c", "C")]);
        let before = queue.clone();

        assert!(!queue.move_entry(ids[1], 1));
        assert!(!queue.move_entry(ids[2], 99));
        assert!(!queue.move_entry(EntryId(999), 0));
        assert_eq!(queue, before);

        let mut empty = Queue::new();
        assert!(!empty.move_entry(ids[0], 0));
    }

    #[test]
    fn move_entry_across_current_in_both_directions_and_moving_current() {
        let mut queue = Queue::new();
        let ids = queue.add([song("a", "A"), song("b", "B"), song("c", "C"), song("d", "D")]);
        queue.select(ids[1]);

        // move entry from before current to directly after current
        assert!(queue.move_entry(ids[0], 1));
        assert_eq!(entry_ids(&queue), vec![ids[1], ids[0], ids[2], ids[3]]);
        assert_eq!(queue.current_id(), Some(ids[1]));
        assert_eq!(queue.upcoming().map(|e| e.id), Some(ids[0]));

        // move entry from after current to before current
        assert!(queue.move_entry(ids[2], 0));
        assert_eq!(entry_ids(&queue), vec![ids[2], ids[1], ids[0], ids[3]]);
        assert_eq!(queue.current_id(), Some(ids[1]));
        assert_eq!(queue.upcoming().map(|e| e.id), Some(ids[0]));

        // move current down past ids[0]
        assert!(queue.move_entry(ids[1], 2));
        assert_eq!(entry_ids(&queue), vec![ids[2], ids[0], ids[1], ids[3]]);
        assert_eq!(queue.current_id(), Some(ids[1]));
        assert_eq!(queue.history(), &[ids[0]]);
        assert_eq!(drain_ordered(&mut queue), vec![ids[3]]);
    }

    #[test]
    fn move_entry_handles_duplicate_songs_by_entry_id() {
        let mut queue = Queue::new();
        let ids = queue.add([
            song("same", "Same"),
            song("mid", "Mid"),
            song("same", "Same"),
            song("end", "End"),
        ]);

        assert!(queue.move_entry(ids[2], 1));
        assert_eq!(entry_ids(&queue), vec![ids[0], ids[2], ids[1], ids[3]]);
        assert_eq!(queue.current_id(), Some(ids[0]));
        assert_eq!(drain_ordered(&mut queue), vec![ids[2], ids[1], ids[3]]);
    }

    #[test]
    fn move_entry_with_repeat_all_follows_new_wrap_order() {
        let mut queue = Queue::new();
        let ids = queue.add([song("a", "A"), song("b", "B"), song("c", "C")]);
        queue.set_repeat(RepeatMode::All);
        queue.select(ids[2]);

        assert!(queue.move_entry(ids[1], 0));
        assert_eq!(entry_ids(&queue), vec![ids[1], ids[0], ids[2]]);
        assert_eq!(queue.current_id(), Some(ids[2]));

        assert_eq!(queue.upcoming().map(|e| e.id), Some(ids[1]));
        assert_eq!(queue.advance(AdvanceCause::NaturalEnd), Some(ids[1]));
        assert_eq!(queue.upcoming().map(|e| e.id), Some(ids[0]));
        assert_eq!(queue.advance(AdvanceCause::NaturalEnd), Some(ids[0]));
        assert_eq!(queue.upcoming().map(|e| e.id), Some(ids[2]));
    }

    #[test]
    fn move_entry_reconciles_play_next_requests_with_shuffle_off() {
        let mut queue = Queue::new();
        let base = queue.add([song("a", "A"), song("b", "B")]);
        let older = queue.play_next([song("n1", "N1")])[0];
        let newer = queue.play_next([song("n2", "N2")])[0];
        // order: [a(cur), n2, n1, b]

        // swap the two play-next entries so n1 sits directly below current
        assert!(queue.move_entry(older, 1));
        assert_eq!(entry_ids(&queue), vec![base[0], older, newer, base[1]]);
        assert_eq!(queue.upcoming().map(|e| e.id), Some(older));

        // move n1 above current; ordered mode drops it from upcoming even if shuffle turns on
        assert!(queue.move_entry(older, 0));
        assert_eq!(entry_ids(&queue), vec![older, base[0], newer, base[1]]);
        assert_eq!(queue.upcoming().map(|e| e.id), Some(newer));

        let mut toggled = queue.clone();
        toggled.set_shuffle(true);
        assert_eq!(toggled.upcoming().map(|e| e.id), Some(newer));
        assert_eq!(toggled.advance(AdvanceCause::NaturalEnd), Some(newer));

        assert_eq!(drain_ordered(&mut queue), vec![newer, base[1]]);
    }

    #[test]
    fn move_entry_drops_play_next_left_above_current_in_ordered_mode() {
        let mut queue = Queue::new();
        let base = queue.add([song("a", "A"), song("b", "B")]);
        let n1 = queue.play_next([song("n1", "N1")])[0];
        let n2 = queue.play_next([song("n2", "N2")])[0];
        // order: [a(cur), n2, n1, b]

        // dragging current below n2 leaves n2 above current, so n1 is next
        assert!(queue.move_entry(base[0], 1));
        assert_eq!(entry_ids(&queue), vec![n2, base[0], n1, base[1]]);
        assert_eq!(queue.upcoming().map(|e| e.id), Some(n1));

        let mut toggled = queue.clone();
        toggled.set_shuffle(true);
        assert_eq!(toggled.upcoming().map(|e| e.id), Some(n1));
        assert_eq!(toggled.advance(AdvanceCause::NaturalEnd), Some(n1));

        assert_eq!(drain_ordered(&mut queue), vec![n1, base[1]]);
    }

    #[test]
    fn move_entry_in_shuffle_keeps_reserved_pick_and_played_flags() {
        let mut rng = StdRng::seed_from_u64(19);
        let mut queue = Queue::new();
        let ids = queue.add([song("a", "A"), song("b", "B"), song("c", "C"), song("d", "D")]);
        queue.set_shuffle(true);
        queue.select(ids[1]);
        let reserved = queue.upcoming().unwrap().id;
        let history_before = queue.history().to_vec();
        let played_before: HashSet<EntryId> = queue
            .entries_with_played()
            .filter_map(|(e, played)| played.then_some(e.id))
            .collect();

        assert!(queue.move_entry(reserved, 0));
        assert!(queue.move_entry(ids[1], 3));
        assert_eq!(queue.current_id(), Some(ids[1]));
        assert_eq!(queue.history(), history_before.as_slice());
        assert_eq!(
            queue
                .entries_with_played()
                .filter_map(|(e, played)| played.then_some(e.id))
                .collect::<HashSet<_>>(),
            played_before
        );
        assert_eq!(queue.upcoming().map(|e| e.id), Some(reserved));
        assert_eq!(
            queue.advance_with_rng(AdvanceCause::NaturalEnd, &mut rng),
            Some(reserved)
        );
    }

    #[test]
    fn move_entry_in_shuffle_plays_requested_entries_in_new_visual_order() {
        let mut rng = StdRng::seed_from_u64(5);
        let mut queue = Queue::new();
        queue.add([song("a", "A"), song("b", "B"), song("c", "C")]);
        queue.set_shuffle(true);
        let n1 = queue.play_next([song("n1", "N1")])[0];
        let n2 = queue.play_next([song("n2", "N2")])[0];
        let n3 = queue.play_next([song("n3", "N3")])[0];
        // order: [a(cur), n3, n2, n1, b, c]

        // move n1 to the very top (above current) and n2 to the very bottom
        assert!(queue.move_entry(n1, 0));
        assert!(queue.move_entry(n2, 99));
        // order: [n1, a(cur), n3, b, c, n2]
        assert_eq!(queue.upcoming().map(|e| e.id), Some(n1));
        assert_eq!(queue.advance_with_rng(AdvanceCause::NaturalEnd, &mut rng), Some(n1));
        assert_eq!(queue.upcoming().map(|e| e.id), Some(n3));
        assert_eq!(queue.advance_with_rng(AdvanceCause::NaturalEnd, &mut rng), Some(n3));
        assert_eq!(queue.upcoming().map(|e| e.id), Some(n2));
        assert_eq!(queue.advance_with_rng(AdvanceCause::NaturalEnd, &mut rng), Some(n2));
    }

    #[test]
    fn move_entry_in_shuffle_with_repeat_all_keeps_play_next_and_upcoming_consistent() {
        let mut rng = StdRng::seed_from_u64(11);
        let mut queue = Queue::new();
        let base = queue.add([song("a", "A"), song("b", "B")]);
        queue.set_shuffle(true);
        queue.set_repeat(RepeatMode::All);
        let n1 = queue.play_next([song("n1", "N1")])[0];
        let n2 = queue.play_next([song("n2", "N2")])[0];

        assert!(queue.move_entry(n1, 1));
        assert_eq!(queue.current_id(), Some(base[0]));
        assert_eq!(queue.upcoming().map(|e| e.id), Some(n1));
        assert_eq!(queue.advance_with_rng(AdvanceCause::NaturalEnd, &mut rng), Some(n1));
        assert_eq!(queue.upcoming().map(|e| e.id), Some(n2));
        assert_eq!(queue.advance_with_rng(AdvanceCause::NaturalEnd, &mut rng), Some(n2));

        // subsequent shuffled picks stay consistent between upcoming and advance
        for _ in 0..4 {
            let next = queue.upcoming().unwrap().id;
            assert_eq!(queue.advance_with_rng(AdvanceCause::NaturalEnd, &mut rng), Some(next));
        }
    }
}
