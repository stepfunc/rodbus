// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use core::cell::Cell;

pub(crate) struct ReadBuffer {
    buffer: [u8; crate::frame::constants::MAX_FRAME_LENGTH],
    begin: usize,
    end: usize,
}

impl ReadBuffer {
    pub(crate) fn new() -> Self {
        ReadBuffer {
            buffer: [0; crate::frame::constants::MAX_FRAME_LENGTH],
            begin: 0,
            end: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.end.saturating_sub(self.begin)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.begin == self.end
    }

    /// The bytes not read yet
    pub(crate) fn peek(&self) -> &[u8] {
        self.buffer.get(self.begin..self.end).unwrap_or_default()
    }

    /// Mark the first `count` unread bytes read, or all of them if fewer are buffered
    #[cfg_attr(all(test, rodbus_no_panic), no_panic::no_panic)]
    pub(crate) fn consume(&mut self, count: usize) {
        self.begin = self.begin.saturating_add(count).min(self.end);
    }

    /// The space after the unread bytes, moving them to the front first when the buffer is full
    ///
    /// An empty buffer starts over at the front, which allows the biggest read possible and avoids
    /// moving bytes later.
    #[cfg_attr(all(test, rodbus_no_panic), no_panic::no_panic)]
    pub(crate) fn free_space(&mut self) -> &mut [u8] {
        if self.is_empty() {
            self.begin = 0;
            self.end = 0;
        }

        // if we've reached capacity, but still need more data we have to shift
        if self.end == self.buffer.len() {
            let length = self.len();
            // front to back, so each byte is read before the copy overwrites it
            let cells = Cell::from_mut(self.buffer.as_mut_slice()).as_slice_of_cells();
            let unread = cells.get(self.begin..self.end).unwrap_or_default();
            for (dest, src) in cells.iter().zip(unread) {
                dest.set(src.get());
            }
            self.begin = 0;
            self.end = length;
        }

        self.buffer.get_mut(self.end..).unwrap_or_default()
    }

    /// Mark `count` bytes written into the free space as unread, or as many as it has room for
    pub(crate) fn filled(&mut self, count: usize) {
        self.end = self.end.saturating_add(count).min(self.buffer.len());
    }

    /// Append as much of `data` as fits, as a read would, returning how much was taken
    #[cfg(test)]
    pub(crate) fn fill(&mut self, data: &[u8]) -> usize {
        let mut count: usize = 0;
        for (dest, src) in self.free_space().iter_mut().zip(data) {
            *dest = *src;
            count = count.saturating_add(1);
        }
        self.filled(count);
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_data_over_multiple_reads() {
        let mut buffer = ReadBuffer::new();
        assert_eq!(buffer.fill(&[]), 0);
        assert_eq!(buffer.fill(&[0x01, 0x02, 0x03]), 3);
        assert_eq!(buffer.peek(), &[0x01, 0x02, 0x03]);
        buffer.consume(2);
        assert_eq!(buffer.fill(&[0x04, 0x05]), 2);
        assert_eq!(buffer.peek(), &[0x03, 0x04, 0x05]);
    }
}
