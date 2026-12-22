//! Hyperlinks (OSC 8).
//!
//! A cell has only the number of its link; the links are in one table of a limited size. When the table is full, the
//! links that no cell refers to are dropped. If that doesn't make enough room, the oldest ones go too, and their text
//! stays without a link.

/// How many links a terminal keeps.
pub(crate) const MAX_LINKS: usize = 4096;
/// How many are left at most when room is made. A quarter of the table is then free, so it takes that many new links
/// before all cells are looked at again.
const KEPT_LINKS: usize = MAX_LINKS / 4 * 3;
/// Longest URI and `id` in bytes, the limits that <https://gist.github.com/egmontkob/eb114294efbcd5adb1944c9f3cb5feda>
/// gives for VTE.
const MAX_URI: usize = 2083;
const MAX_ID: usize = 250;

/// Which hyperlink a cell belongs to, or none. [`crate::Term::hyperlink`] has the link.
///
/// Cells with the same value belong together. The value of a link can change in [`crate::Term::feed`], so it must not
/// be kept for longer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LinkId(u16);

impl LinkId {
    /// Whether there is no link.
    #[must_use]
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }
}

/// A hyperlink.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hyperlink {
    /// The `id` that the program gave, or an empty string.
    pub id: String,
    /// The target. Nothing about it was checked.
    pub uri: String,
}

impl Hyperlink {
    /// From what comes after `8;`. `None` if no link starts here: the text closes the last one, or is too long.
    fn parse(params: &[u8], uri: &[u8]) -> Option<Hyperlink> {
        let id = params
            .split(|&byte| byte == b':')
            .find_map(|param| param.strip_prefix(b"id="))
            .unwrap_or(b"");
        if uri.is_empty() || uri.len() > MAX_URI || id.len() > MAX_ID {
            return None;
        }
        Some(Hyperlink {
            id: String::from_utf8_lossy(id).into_owned(),
            uri: String::from_utf8_lossy(uri).into_owned(),
        })
    }
}

/// What an OSC 8 asks for.
pub(crate) enum Request {
    Open(Hyperlink),
    Close,
    /// Not an OSC 8 as it should be.
    Malformed,
}

pub(crate) fn request(text: &[u8]) -> Request {
    let Some(at) = text.iter().position(|&byte| byte == b';') else {
        return Request::Malformed;
    };
    match Hyperlink::parse(&text[..at], &text[at + 1..]) {
        Some(link) => Request::Open(link),
        None => Request::Close,
    }
}

/// The links, oldest first. [`LinkId`] is the place in it, from 1.
#[derive(Clone, Debug, Default)]
pub(crate) struct Links {
    all: Vec<Hyperlink>,
}

impl Links {
    pub(crate) fn get(&self, id: LinkId) -> Option<&Hyperlink> {
        self.all.get(usize::from(id.0).checked_sub(1)?)
    }

    pub(crate) fn is_full(&self) -> bool {
        self.all.len() >= MAX_LINKS
    }

    /// The link with the same `id` and target. Without an `id` every link is a new one.
    pub(crate) fn find(&self, link: &Hyperlink) -> Option<LinkId> {
        if link.id.is_empty() {
            return None;
        }
        let at = self.all.iter().rposition(|other| other == link)?;
        Some(LinkId(at as u16 + 1))
    }

    /// Adds a link. The table must not be full.
    pub(crate) fn add(&mut self, link: Hyperlink) -> LinkId {
        self.all.push(link);
        LinkId(self.all.len() as u16)
    }

    /// Keeps the newest of the links that `used` marks, and returns the new number of every old one.
    pub(crate) fn keep(&mut self, used: &Used) -> Moved {
        let count = used.0[1..].iter().filter(|&&used| used).count();
        let mut dropped = count.saturating_sub(KEPT_LINKS);
        let mut moved = vec![LinkId::default(); self.all.len() + 1];
        let mut kept = Vec::new();
        for (index, link) in std::mem::take(&mut self.all).into_iter().enumerate() {
            if !used.0[index + 1] {
                continue;
            }
            if dropped > 0 {
                dropped -= 1;
                continue;
            }
            kept.push(link);
            moved[index + 1] = LinkId(kept.len() as u16);
        }
        self.all = kept;
        Moved(moved)
    }
}

/// Which links are in use, by their number. The entry for no link means nothing.
pub(crate) struct Used(Vec<bool>);

impl Used {
    pub(crate) fn none(links: &Links) -> Used {
        Used(vec![false; links.all.len() + 1])
    }

    pub(crate) fn mark(&mut self, id: LinkId) {
        self.0[usize::from(id.0)] = true;
    }
}

/// The new number of each link.
pub(crate) struct Moved(Vec<LinkId>);

impl Moved {
    pub(crate) fn new_id(&self, old: LinkId) -> LinkId {
        self.0[usize::from(old.0)]
    }
}
