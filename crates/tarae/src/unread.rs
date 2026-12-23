//! How much input a program has not read, as the daemon knows it from what the keeper says.

/// Counts the input that was accepted by the daemon and that the keeper hasn't reported as taken by the program.
#[derive(Default)]
pub struct Unread {
    count: usize,
    /// The keeper reports that. One from before it did stops reading its socket when it has 4 MiB, signals included.
    reports: bool,
}

impl Unread {
    /// What the program hasn't read, if the keeper says so. Without its word it may have been read long ago.
    pub fn known(&self) -> Option<usize> {
        self.reports.then_some(self.count)
    }

    /// The daemon let in this much.
    pub fn typed(&mut self, count: usize) {
        self.count = self.count.saturating_add(count);
    }

    /// The keeper had this much when the daemon came.
    pub fn holds(&mut self, held: usize) {
        self.reports = true;
        self.count = self.count.saturating_add(held);
    }

    /// This much has gone from the keeper.
    pub fn taken(&mut self, taken: usize) {
        self.count = self.count.saturating_sub(taken);
    }
}
