//! A ledger window: the first rows of a per-event ledger whole, a rolling tail, and a count of
//! what fell out of the middle -- the shape every ledger the machine and its models keep per
//! event takes, so that none grows without bound.

/// A per-event ledger that cannot grow without bound: the first `head` rows whole, a rolling
/// tail of `keep`, and a COUNT of what fell out of the middle.  Trimmed in blocks of 1024
/// past the window, so appending stays amortised O(1).  `keep` 0 = unbounded.
#[derive(Clone, Debug)]
pub struct Window<T> {
    pub head: usize,
    pub keep: usize,
    pub rows: Vec<T>,
    pub dropped: u64,
}

impl<T> Window<T> {
    pub fn new(head: usize, keep: usize) -> Self {
        Window { head, keep, rows: Vec::new(), dropped: 0 }
    }

    pub fn push(&mut self, row: T) {
        self.rows.push(row);
        if self.keep != 0 && self.rows.len() > self.head + self.keep + 1024 {
            let n = self.rows.len() - (self.head + self.keep);
            self.rows.drain(self.head..self.head + n);
            self.dropped += n as u64;
        }
    }
}

// -- the state file (`solstice_formats::state`)
impl<T: solstice_formats::state::State> solstice_formats::state::State for Window<T> {
    fn put(&self, w: &mut solstice_formats::state::Writer) {
        w.put(&self.head);
        w.put(&self.keep);
        w.put(&self.rows);
        w.u64(self.dropped);
    }
    fn get(r: &mut solstice_formats::state::Reader) -> Result<Self, solstice_formats::state::StateError> {
        Ok(Window { head: r.get()?, keep: r.get()?, rows: r.get()?, dropped: r.u64()? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_keeps_its_head_and_tail_and_counts_the_middle() {
        let mut w = Window::new(2, 3);
        for i in 0..(2 + 3 + 1024 + 1) {
            w.push(i);
        }
        assert_eq!(w.rows.len(), 5);
        assert_eq!(&w.rows[..2], &[0, 1]);
        assert_eq!(&w.rows[2..], &[1027, 1028, 1029]);
        assert_eq!(w.dropped, 1025);
        let mut all = Window::new(2, 0);
        for i in 0..5000 {
            all.push(i);
        }
        assert_eq!((all.rows.len(), all.dropped), (5000, 0), "keep 0 is unbounded");
    }
}
