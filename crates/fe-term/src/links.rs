//! Addresses of hyperlinks (OSC 8).

use alloc::collections::VecDeque;
use alloc::string::String;

const MAX_LINKS: usize = 4096;
const MAX_BYTES: usize = 1024 * 1024;
/// Longest address that is accepted.
pub(crate) const MAX_URI: usize = 2083;
/// Longest link id that is kept.
const MAX_ID: usize = 250;

struct Link {
    id: String,
    uri: String,
}

/// The newest links. Cells refer to them by number, numbers are never reused.
#[derive(Default)]
pub(crate) struct Links {
    links: VecDeque<Link>,
    /// Number of the first link in the queue, minus one.
    base: u32,
    bytes: usize,
}

impl Links {
    /// The number for a link, or 0 if it cannot be kept.
    pub fn add(&mut self, id: &str, uri: &str) -> u32 {
        if uri.is_empty() || uri.len() > MAX_URI || uri.chars().any(char::is_control) {
            return 0;
        }
        let id = if id.len() > MAX_ID { "" } else { id };
        // Programs often repeat the same link for every word of it.
        let recent = self.links.len().saturating_sub(8);
        if let Some(i) = (recent..self.links.len())
            .rev()
            .find(|&i| self.links[i].uri == uri && self.links[i].id == id)
        {
            return self.base + i as u32 + 1;
        }
        while self.links.len() >= MAX_LINKS || self.bytes + uri.len() + id.len() > MAX_BYTES {
            let Some(old) = self.links.pop_front() else {
                break;
            };
            self.bytes -= old.uri.len() + old.id.len();
            self.base = self.base.wrapping_add(1);
        }
        self.bytes += uri.len() + id.len();
        self.links.push_back(Link {
            id: String::from(id),
            uri: String::from(uri),
        });
        self.base.wrapping_add(self.links.len() as u32)
    }

    pub fn uri(&self, link: u32) -> Option<&str> {
        if link == 0 {
            return None;
        }
        let i = link.wrapping_sub(self.base).wrapping_sub(1);
        self.links.get(i as usize).map(|l| l.uri.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    #[test]
    fn old_links_are_forgotten_and_numbers_stay() {
        let mut l = Links::default();
        let first = l.add("", "http://a/");
        assert_eq!(first, 1);
        assert_eq!(l.add("", "http://a/"), first);
        assert_ne!(l.add("x", "http://a/"), first);
        let mut last = 0;
        for i in 0..MAX_LINKS {
            last = l.add("", &format!("http://b/{i}"));
        }
        assert_eq!(l.uri(first), None);
        assert_eq!(l.uri(last), Some("http://b/4095"));
        assert_eq!(l.uri(0), None);
        assert_eq!(l.add("", "bad\x07uri"), 0);
    }
}
