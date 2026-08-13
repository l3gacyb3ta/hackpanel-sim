//! A bounded, shared log the server threads write to and the UI reads.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const CAPACITY: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    /// Attach, detach, listings — the USB/IP transport itself.
    Usbip,
    /// Control transfers, both standard and HackPanel instructions.
    Control,
    /// INPUT packets going device -> host.
    Input,
    /// The simulator talking about itself.
    Sim,
    Error,
}

impl Category {
    pub const ALL: [Category; 5] = [
        Category::Usbip,
        Category::Control,
        Category::Input,
        Category::Sim,
        Category::Error,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Usbip => "usbip",
            Category::Control => "control",
            Category::Input => "input",
            Category::Sim => "sim",
            Category::Error => "error",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub seq: u64,
    pub at: Duration,
    pub category: Category,
    pub text: String,
}

pub struct LogBuffer {
    entries: Mutex<VecDeque<Entry>>,
    seq: AtomicU64,
    start: Instant,
}

impl Default for LogBuffer {
    fn default() -> Self {
        LogBuffer {
            entries: Mutex::new(VecDeque::with_capacity(CAPACITY)),
            seq: AtomicU64::new(0),
            start: Instant::now(),
        }
    }
}

impl LogBuffer {
    pub fn push(&self, category: Category, text: impl Into<String>) {
        let entry = Entry {
            seq: self.seq.fetch_add(1, Ordering::Relaxed),
            at: self.start.elapsed(),
            category,
            text: text.into(),
        };
        let mut entries = self.entries.lock().expect("log mutex poisoned");
        if entries.len() == CAPACITY {
            entries.pop_front();
        }
        entries.push_back(entry);
    }

    /// Copy out the entries matching `filter`, newest last.
    pub fn snapshot(&self, filter: impl Fn(&Entry) -> bool) -> Vec<Entry> {
        let entries = self.entries.lock().expect("log mutex poisoned");
        entries.iter().filter(|e| filter(e)).cloned().collect()
    }

    pub fn clear(&self) {
        self.entries.lock().expect("log mutex poisoned").clear();
    }

    pub fn len(&self) -> usize {
        self.entries.lock().expect("log mutex poisoned").len()
    }

    /// The whole log as text, for the "copy" button.
    pub fn to_text(&self) -> String {
        let entries = self.entries.lock().expect("log mutex poisoned");
        entries
            .iter()
            .map(|e| format!("[{:>9.3}] {:<7} {}", e.at.as_secs_f64(), e.category.label(), e.text))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// `01 02 03` — how bytes are shown in the log and the inspector.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oldest_entries_are_dropped_at_capacity() {
        let log = LogBuffer::default();
        for i in 0..(CAPACITY + 10) {
            log.push(Category::Sim, format!("line {i}"));
        }
        assert_eq!(log.len(), CAPACITY);
        let all = log.snapshot(|_| true);
        assert_eq!(all[0].text, format!("line {}", 10));
        assert_eq!(all[0].seq, 10);
    }

    #[test]
    fn snapshot_applies_the_filter() {
        let log = LogBuffer::default();
        log.push(Category::Sim, "a");
        log.push(Category::Error, "b");
        let errors = log.snapshot(|e| e.category == Category::Error);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].text, "b");
    }

    #[test]
    fn hex_formats_bytes() {
        assert_eq!(hex(&[0x00, 0xAB, 0xFF]), "00 AB FF");
        assert_eq!(hex(&[]), "");
    }
}
