//! The play queue: display order, play order (shuffle), repeat modes and in-place edits.
//! Pure data, no I/O, so every rule here is unit tested.

use rand::Rng as _;
use rand::seq::SliceRandom as _;
use serde::{Deserialize, Serialize};

use crate::model::Track;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

impl Repeat {
    pub fn cycle(self) -> Self {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Queue {
    tracks: Vec<Track>,
    /// Play order: indices into `tracks`.
    order: Vec<usize>,
    /// Position inside `order` of the current track.
    pos: Option<usize>,
    repeat: Repeat,
    shuffle: bool,
}

/// What is saved between runs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub tracks: Vec<Track>,
    pub current: Option<usize>,
    pub repeat: Repeat,
    pub shuffle: bool,
}

impl Queue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_snapshot(s: Snapshot) -> Self {
        let mut q = Queue {
            tracks: s.tracks,
            repeat: s.repeat,
            shuffle: s.shuffle,
            ..Default::default()
        };
        let current = s.current.filter(|i| *i < q.tracks.len());
        q.rebuild_order(current);
        q
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            tracks: self.tracks.clone(),
            current: self.current_index(),
            repeat: self.repeat,
            shuffle: self.shuffle,
        }
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    /// Display index of the current track.
    pub fn current_index(&self) -> Option<usize> {
        self.pos.map(|p| self.order[p])
    }

    pub fn current(&self) -> Option<&Track> {
        self.current_index().map(|i| &self.tracks[i])
    }

    pub fn total_duration(&self) -> f64 {
        self.tracks.iter().map(|t| t.duration).sum()
    }

    /// Replace the queue and make `start` current (`None`: nothing is current yet).
    pub fn set(&mut self, tracks: Vec<Track>, start: Option<usize>) {
        self.tracks = tracks;
        let start = start.filter(|i| *i < self.tracks.len());
        self.rebuild_order(start);
    }

    fn rebuild_order(&mut self, current: Option<usize>) {
        let n = self.tracks.len();
        self.order = (0..n).collect();
        if self.shuffle {
            self.order.shuffle(&mut rand::rng());
            if let Some(c) = current
                && let Some(p) = self.order.iter().position(|i| *i == c)
            {
                self.order.swap(0, p);
            }
        }
        self.pos = current.and_then(|c| self.order.iter().position(|i| *i == c));
    }

    pub fn set_shuffle(&mut self, on: bool) {
        if self.shuffle == on {
            return;
        }
        self.shuffle = on;
        self.rebuild_order(self.current_index());
    }

    pub fn set_repeat(&mut self, r: Repeat) {
        self.repeat = r;
    }

    /// Display index that plays after the current one, without moving. `auto` is true when the
    /// current track ended by itself ("repeat one" repeats only then).
    pub fn peek_next(&self, auto: bool) -> Option<usize> {
        if self.tracks.is_empty() {
            return None;
        }
        let Some(p) = self.pos else {
            return Some(self.order[0]);
        };
        if auto && self.repeat == Repeat::One {
            return Some(self.order[p]);
        }
        if p + 1 < self.order.len() {
            Some(self.order[p + 1])
        } else if self.repeat != Repeat::Off {
            Some(self.order[0])
        } else {
            None
        }
    }

    /// Move to the next track. `None` means the queue is over (current stays where it is).
    pub fn advance(&mut self, auto: bool) -> Option<&Track> {
        let p = self.pos;
        let next_pos = match p {
            None if !self.order.is_empty() => 0,
            None => return None,
            Some(p) if auto && self.repeat == Repeat::One => p,
            Some(p) if p + 1 < self.order.len() => p + 1,
            Some(_) if self.repeat != Repeat::Off => 0,
            Some(_) => return None,
        };
        self.pos = Some(next_pos);
        self.current()
    }

    /// Move to the previous track (the caller restarts the current one when it has played a while).
    pub fn previous(&mut self) -> Option<&Track> {
        let p = self.pos?;
        let prev = if p > 0 {
            p - 1
        } else if self.repeat == Repeat::All {
            self.order.len() - 1
        } else {
            0
        };
        self.pos = Some(prev);
        self.current()
    }

    /// Make the track at display index `i` current.
    pub fn jump(&mut self, i: usize) -> Option<&Track> {
        let p = self.order.iter().position(|x| *x == i)?;
        self.pos = Some(p);
        self.current()
    }

    pub fn clear(&mut self) {
        *self = Queue {
            repeat: self.repeat,
            shuffle: self.shuffle,
            ..Default::default()
        };
    }

    /// Add tracks at the end.
    pub fn append(&mut self, new: Vec<Track>) {
        for t in new {
            let idx = self.tracks.len();
            self.tracks.push(t);
            if self.shuffle {
                let lo = self.pos.map_or(0, |p| p + 1).min(self.order.len());
                let at = rand::rng().random_range(lo..=self.order.len());
                self.order.insert(at, idx);
            } else {
                self.order.push(idx);
            }
        }
    }

    /// Add tracks right after the current one ("play next").
    pub fn play_next(&mut self, new: Vec<Track>) {
        let after = self.current_index().map_or(0, |c| c + 1);
        let at_pos = self.pos.map_or(0, |p| p + 1);
        for (k, t) in new.into_iter().enumerate() {
            let idx = after + k;
            for o in &mut self.order {
                if *o >= idx {
                    *o += 1;
                }
            }
            self.tracks.insert(idx, t);
            self.order.insert((at_pos + k).min(self.order.len()), idx);
        }
    }

    /// Remove the track at display index `i`. Returns true when it was the current one.
    pub fn remove(&mut self, i: usize) -> bool {
        if i >= self.tracks.len() {
            return false;
        }
        let was_current = self.current_index() == Some(i);
        let op = self.order.iter().position(|x| *x == i).unwrap();
        self.tracks.remove(i);
        self.order.remove(op);
        for o in &mut self.order {
            if *o > i {
                *o -= 1;
            }
        }
        self.pos = match self.pos {
            None => None,
            _ if self.order.is_empty() => None,
            Some(p) if op < p => Some(p - 1),
            // The current track went away: the next one slides into its place.
            Some(p) if op == p => Some(p.min(self.order.len() - 1)),
            Some(p) => Some(p),
        };
        was_current
    }

    /// Drag and drop: move the entry at `from` so it ends up at `to` (both display indices).
    pub fn move_item(&mut self, from: usize, to: usize) {
        let n = self.tracks.len();
        if from >= n || to >= n || from == to {
            return;
        }
        let current = self.current_index();
        let t = self.tracks.remove(from);
        self.tracks.insert(to, t);
        let remap = |x: usize| -> usize {
            if x == from {
                to
            } else if from < to && x > from && x <= to {
                x - 1
            } else if from > to && x >= to && x < from {
                x + 1
            } else {
                x
            }
        };
        for o in &mut self.order {
            *o = remap(*o);
        }
        if let Some(c) = current {
            let c = remap(c);
            self.pos = self.order.iter().position(|x| *x == c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracks(n: usize) -> Vec<Track> {
        (0..n)
            .map(|i| Track {
                id: format!("t{i}"),
                title: format!("T{i}"),
                duration: 10.0,
                ..Default::default()
            })
            .collect()
    }

    fn ids(q: &Queue) -> Vec<String> {
        q.tracks().iter().map(|t| t.id.clone()).collect()
    }

    fn cur(q: &Queue) -> String {
        q.current().unwrap().id.clone()
    }

    #[test]
    fn plays_through_and_stops() {
        let mut q = Queue::new();
        q.set(tracks(3), Some(0));
        assert_eq!(q.peek_next(true), Some(1));
        assert_eq!(q.advance(true).unwrap().id, "t1");
        assert_eq!(q.advance(true).unwrap().id, "t2");
        assert_eq!(q.peek_next(true), None);
        assert!(q.advance(true).is_none());
        assert_eq!(cur(&q), "t2");
    }

    #[test]
    fn repeat_all_wraps_and_repeat_one_only_repeats_on_auto() {
        let mut q = Queue::new();
        q.set(tracks(2), Some(1));
        q.set_repeat(Repeat::All);
        assert_eq!(q.peek_next(true), Some(0));
        assert_eq!(q.advance(true).unwrap().id, "t0");
        q.set_repeat(Repeat::One);
        assert_eq!(q.peek_next(true), Some(0));
        assert_eq!(q.advance(true).unwrap().id, "t0");
        // The user pressing "next" still moves on.
        assert_eq!(q.advance(false).unwrap().id, "t1");
    }

    #[test]
    fn previous_stays_at_start_without_repeat() {
        let mut q = Queue::new();
        q.set(tracks(3), Some(1));
        assert_eq!(q.previous().unwrap().id, "t0");
        assert_eq!(q.previous().unwrap().id, "t0");
        q.set_repeat(Repeat::All);
        assert_eq!(q.previous().unwrap().id, "t2");
    }

    #[test]
    fn shuffle_visits_everything_once_and_starts_with_current() {
        let mut q = Queue::new();
        q.set_shuffle(true);
        q.set(tracks(20), Some(7));
        assert_eq!(cur(&q), "t7");
        let mut seen = vec![cur(&q)];
        while let Some(t) = q.advance(true) {
            seen.push(t.id.clone());
        }
        assert_eq!(seen.len(), 20);
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 20);
    }

    #[test]
    fn toggling_shuffle_keeps_the_current_track() {
        let mut q = Queue::new();
        q.set(tracks(10), Some(4));
        q.set_shuffle(true);
        assert_eq!(cur(&q), "t4");
        q.set_shuffle(false);
        assert_eq!(cur(&q), "t4");
        assert_eq!(q.advance(true).unwrap().id, "t5");
    }

    #[test]
    fn play_next_and_append() {
        let mut q = Queue::new();
        q.set(tracks(3), Some(0));
        let mut extra = tracks(2);
        extra[0].id = "x0".into();
        extra[1].id = "x1".into();
        q.play_next(extra);
        assert_eq!(ids(&q), ["t0", "x0", "x1", "t1", "t2"]);
        assert_eq!(cur(&q), "t0");
        assert_eq!(q.advance(true).unwrap().id, "x0");
        assert_eq!(q.advance(true).unwrap().id, "x1");
        let mut more = tracks(1);
        more[0].id = "end".into();
        q.append(more);
        assert_eq!(q.tracks().last().unwrap().id, "end");
        assert_eq!(cur(&q), "x1");
    }

    #[test]
    fn append_while_shuffled_lands_after_current() {
        let mut q = Queue::new();
        q.set_shuffle(true);
        q.set(tracks(5), Some(0));
        let mut more = tracks(3);
        for (i, t) in more.iter_mut().enumerate() {
            t.id = format!("n{i}");
        }
        q.append(more);
        let mut seen = vec![cur(&q)];
        while let Some(t) = q.advance(true) {
            seen.push(t.id.clone());
        }
        assert_eq!(seen.len(), 8);
    }

    #[test]
    fn removing_before_current_keeps_current() {
        let mut q = Queue::new();
        q.set(tracks(5), Some(3));
        assert!(!q.remove(1));
        assert_eq!(cur(&q), "t3");
        assert_eq!(ids(&q), ["t0", "t2", "t3", "t4"]);
        assert_eq!(q.current_index(), Some(2));
    }

    #[test]
    fn removing_the_current_track_slides_the_next_in() {
        let mut q = Queue::new();
        q.set(tracks(4), Some(1));
        assert!(q.remove(1));
        assert_eq!(cur(&q), "t2");
        q.remove(2);
        q.remove(1);
        assert_eq!(ids(&q), ["t0"]);
        assert_eq!(cur(&q), "t0");
        q.remove(0);
        assert!(q.current().is_none());
        assert!(q.is_empty());
    }

    #[test]
    fn moving_items_keeps_the_current_track() {
        let mut q = Queue::new();
        q.set(tracks(5), Some(2));
        q.move_item(0, 4);
        assert_eq!(ids(&q), ["t1", "t2", "t3", "t4", "t0"]);
        assert_eq!(cur(&q), "t2");
        q.move_item(4, 0);
        assert_eq!(ids(&q), ["t0", "t1", "t2", "t3", "t4"]);
        assert_eq!(cur(&q), "t2");
        q.move_item(2, 3);
        assert_eq!(cur(&q), "t2");
        assert_eq!(q.current_index(), Some(3));
    }

    #[test]
    fn jump_and_snapshot_round_trip() {
        let mut q = Queue::new();
        q.set(tracks(4), Some(0));
        q.set_repeat(Repeat::All);
        q.jump(2);
        let snap = q.snapshot();
        let json = serde_json::to_string(&snap).unwrap();
        let back = Queue::from_snapshot(serde_json::from_str(&json).unwrap());
        assert_eq!(cur(&back), "t2");
        assert_eq!(back.repeat(), Repeat::All);
        assert_eq!(back.len(), 4);
    }

    #[test]
    fn empty_queue_is_safe() {
        let mut q = Queue::new();
        assert!(q.advance(true).is_none());
        assert!(q.previous().is_none());
        assert_eq!(q.peek_next(true), None);
        q.set(tracks(2), None);
        assert!(q.current().is_none());
        assert_eq!(q.advance(false).unwrap().id, "t0");
    }
}
