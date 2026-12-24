//! Input the plugin has not accepted yet. Holding it here lets the reader keep reading while a
//! plugin is busy (waiting for the client to catch up), so `sync` answers and `disconnect` are
//! not stuck behind a full event channel.

use crate::InputEvent;
use std::collections::VecDeque;

/// Events held beyond the plugin's channel. Once full, the reader stops reading (backpressure).
const MAX_HELD: usize = 1024;

pub(crate) struct Backlog {
    /// Oldest first; the flag marks a mouse event that only moved the pointer.
    events: VecDeque<(InputEvent, bool)>,
    /// Button mask of the latest mouse event.
    mask: u32,
    clipboard_bytes: usize,
    clipboard_limit: usize,
}

impl Backlog {
    pub fn new(clipboard_limit: usize) -> Self {
        Self {
            events: VecDeque::new(),
            mask: 0,
            clipboard_bytes: 0,
            clipboard_limit,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Whether another event may be read. Clipboard text overshoots the limit by one paste at most.
    pub fn has_room(&self) -> bool {
        self.events.len() < MAX_HELD
            && (self.clipboard_bytes == 0 || self.clipboard_bytes < self.clipboard_limit)
    }

    /// Append an event. Only two things are merged, both with the event right before them: a
    /// pointer move with an earlier pointer move (same buttons), and a repeated refresh. A button
    /// or wheel change is never overwritten, so it keeps the position it happened at.
    pub fn push(&mut self, event: InputEvent) {
        let mut moved = false;
        match &event {
            InputEvent::Mouse { mask, .. } => {
                moved = *mask == self.mask;
                self.mask = *mask;
                if let (true, Some((last @ InputEvent::Mouse { .. }, true))) =
                    (moved, self.events.back_mut())
                {
                    *last = event;
                    return;
                }
            }
            InputEvent::Refresh => {
                if matches!(self.events.back(), Some((InputEvent::Refresh, _))) {
                    return;
                }
            }
            InputEvent::Clipboard(text) => self.clipboard_bytes += text.len(),
            InputEvent::Key { .. } | InputEvent::Resize { .. } => {}
        }
        self.events.push_back((event, moved));
    }

    pub fn pop(&mut self) -> Option<InputEvent> {
        let (event, _) = self.events.pop_front()?;
        if let InputEvent::Clipboard(text) = &event {
            self.clipboard_bytes -= text.len();
        }
        Some(event)
    }

    pub fn clear(&mut self) {
        self.events.clear();
        self.clipboard_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse(x: i32, mask: u32) -> InputEvent {
        InputEvent::Mouse { x, y: 0, mask }
    }

    fn drain(backlog: &mut Backlog) -> Vec<InputEvent> {
        std::iter::from_fn(|| backlog.pop()).collect()
    }

    #[test]
    fn only_adjacent_pointer_moves_and_refreshes_merge() {
        let mut b = Backlog::new(16);
        let key = InputEvent::Key {
            keysym: 1,
            pressed: true,
        };
        for event in [
            mouse(1, 0),
            mouse(2, 0),
            key.clone(),
            mouse(3, 0),
            mouse(4, 1),
            mouse(5, 1),
            mouse(6, 1),
            InputEvent::Refresh,
            InputEvent::Refresh,
            mouse(7, 1),
        ] {
            b.push(event);
        }
        assert_eq!(
            drain(&mut b),
            [
                mouse(2, 0),
                key,
                mouse(3, 0),
                mouse(4, 1),
                mouse(6, 1),
                InputEvent::Refresh,
                mouse(7, 1),
            ]
        );
    }

    #[test]
    fn a_button_change_is_kept_after_the_queue_was_drained() {
        let mut b = Backlog::new(16);
        b.push(mouse(1, 1));
        assert_eq!(drain(&mut b), [mouse(1, 1)]);
        b.push(mouse(2, 1));
        b.push(mouse(3, 0));
        b.push(mouse(4, 0));
        assert_eq!(drain(&mut b), [mouse(2, 1), mouse(3, 0), mouse(4, 0)]);
    }

    #[test]
    fn event_count_and_clipboard_bytes_are_bounded() {
        let mut b = Backlog::new(4);
        b.push(InputEvent::Clipboard("1234".into()));
        assert!(!b.has_room());
        b.pop();
        assert!(b.has_room());
        for keysym in 0..MAX_HELD as u32 {
            assert!(b.has_room());
            b.push(InputEvent::Key {
                keysym,
                pressed: true,
            });
        }
        assert!(!b.has_room());
        b.clear();
        assert!(b.has_room() && b.is_empty());
        assert!(
            Backlog::new(0).has_room(),
            "no clipboard must still accept input"
        );
    }
}
