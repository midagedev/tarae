//! Links (OSC 8) in a snapshot: which there are, and how many of them it has room for.

use yeoul::{LinkId, Term};

use crate::core::RowDump;

/// The longest that yeoul takes back. One can have grown past that here, as bytes that are no UTF-8 were replaced.
const MAX_URI: usize = 2083;
const MAX_ID: usize = 250;
/// What a link takes besides its `id` and its target: `OSC 8 ; id= ; ST`, and `OSC 8 ; ; ST` to end it.
const AROUND: usize = 17;

/// Where a link leads, and the `id` that makes one of several pieces, or an empty string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Link {
    pub id: String,
    pub uri: String,
}

/// The links of a terminal that a dump has come across.
pub(crate) struct Links<'a> {
    term: &'a Term,
    /// Whether the dump has any.
    wanted: bool,
    /// By the core's number of each what it is here, once that is known.
    known: Vec<Option<u16>>,
    pub found: Vec<Link>,
}

impl<'a> Links<'a> {
    pub(crate) fn new(term: &'a Term, wanted: bool) -> Links<'a> {
        Links {
            term,
            wanted,
            known: Vec::new(),
            found: Vec::new(),
        }
    }

    /// The place of a link in `found`, from 1, or 0 for none.
    pub(crate) fn number(&mut self, id: LinkId) -> u16 {
        if id.is_none() || !self.wanted {
            return 0;
        }
        let at = usize::from(id.number());
        if at >= self.known.len() {
            self.known.resize(at + 1, None);
        }
        if let Some(number) = self.known[at] {
            return number;
        }
        let link = self.term.hyperlink(id).filter(|it| can_be_sent(it));
        let number = link.map_or(0, |link| {
            self.found.push(Link {
                id: link.id.clone(),
                uri: link.uri.clone(),
            });
            self.found.len() as u16
        });
        self.known[at] = Some(number);
        number
    }
}

/// Whether a link comes out of a sequence as it went in. With a control taken out it would lead elsewhere.
fn can_be_sent(link: &yeoul::Hyperlink) -> bool {
    link.uri.len() <= MAX_URI
        && link.id.len() <= MAX_ID
        && !link.uri.chars().any(char::is_control)
        && !link
            .id
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, ':' | ';'))
}

/// Leaves about `bytes` of links in `rows`, the last ones. Where that is used up, the row and all above it have none.
pub(crate) fn limit(rows: &mut [RowDump], links: &[Link], bytes: usize) {
    if links.is_empty() {
        return;
    }
    let mut left = Some(bytes);
    // The link of the cell after the one the loop is at: one that goes on is sent once.
    let mut after = 0;
    for row in rows.iter_mut().rev() {
        let in_text = row.text.iter().flat_map(|text| text.runs.iter().rev());
        let in_cells = row.links.iter().rev().copied();
        for number in in_text.map(|run| run.2).chain(in_cells) {
            if number != after
                && let Some(link) = links.get(usize::from(number).wrapping_sub(1))
            {
                let size = link.id.len() + link.uri.len() + AROUND;
                left = left.and_then(|left| left.checked_sub(size));
            }
            after = number;
        }
        if left.is_none() {
            row.links.clear();
            for run in row.text.iter_mut().flat_map(|text| &mut text.runs) {
                run.2 = 0;
            }
        }
    }
}
