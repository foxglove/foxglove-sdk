use std::collections::VecDeque;

use crate::ChannelId;

/// Limits how many tracks are published at once.
///
/// Channels that ask for a slot while none is free wait for one in the order they asked.
#[derive(Debug)]
pub(super) struct TrackSlots {
    max: usize,
    available: usize,
    waiting: VecDeque<ChannelId>,
}

impl TrackSlots {
    /// Creates a limit of `max` slots.
    pub fn new(max: usize) -> Self {
        Self {
            max,
            available: max,
            waiting: VecDeque::new(),
        }
    }

    /// Returns the number of slots.
    pub fn max(&self) -> usize {
        self.max
    }

    /// Takes a slot for `channel_id`, or adds it to the wait list if none is free.
    ///
    /// Returns `true` if a slot was taken.
    pub fn try_acquire(&mut self, channel_id: ChannelId) -> bool {
        if self.available > 0 {
            self.available -= 1;
            true
        } else {
            debug_assert!(!self.is_waiting(channel_id));
            self.waiting.push_back(channel_id);
            false
        }
    }

    /// Frees a slot. If a channel is waiting, the slot goes to it, and its ID is returned.
    pub fn release(&mut self) -> Option<ChannelId> {
        let next = self.waiting.pop_front();
        if next.is_none() {
            self.available += 1;
        }
        next
    }

    /// Returns `true` if `channel_id` is waiting for a slot.
    pub fn is_waiting(&self, channel_id: ChannelId) -> bool {
        self.waiting.contains(&channel_id)
    }

    /// Removes `channel_id` from the wait list. Returns `true` if it was waiting.
    pub fn remove_waiting(&mut self, channel_id: ChannelId) -> bool {
        let Some(pos) = self.waiting.iter().position(|&id| id == channel_id) else {
            return false;
        };
        self.waiting.remove(pos);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids<const N: usize>() -> [ChannelId; N] {
        std::array::from_fn(|i| ChannelId::new(i as u64 + 1))
    }

    #[test]
    fn release_hands_the_slot_to_the_first_waiting_channel() {
        let [a, b, c] = ids();
        let mut slots = TrackSlots::new(1);
        assert!(slots.try_acquire(a));
        assert!(!slots.try_acquire(c));
        assert!(!slots.try_acquire(b));

        assert_eq!(slots.release(), Some(c));
        assert!(!slots.remove_waiting(c));
        assert_eq!(slots.release(), Some(b));
        assert_eq!(slots.release(), None);

        // The slot freed with no one waiting is available again.
        assert!(slots.try_acquire(a));
        assert!(!slots.try_acquire(b));
    }

    #[test]
    fn removed_channel_stops_waiting() {
        let [a, b, c] = ids();
        let mut slots = TrackSlots::new(1);
        assert!(slots.try_acquire(a));
        assert!(!slots.try_acquire(b));
        assert!(!slots.try_acquire(c));

        assert!(slots.remove_waiting(b));
        assert!(!slots.remove_waiting(b));
        assert_eq!(slots.release(), Some(c));
    }
}
