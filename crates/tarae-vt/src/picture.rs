//! Pictures in a snapshot: kitty's graphics commands that send them again and put them where they are.
//!
//! The key `B=1`, which says that a picture is the content of its cells as sixels are, is the core's own. So a snapshot
//! with pictures is for a client that has the same core, and only one that says it draws pictures gets it.

use std::fmt::Write as _;
use std::sync::Arc;

use crate::table::Table;
use yeoul::{Grid, Image, ImageFormat, Placement, Source};

use crate::status::to_base64;

/// The most base64 in one command, as the protocol has it.
const CHUNK: usize = 4096;
/// Numbers for pictures to which the program gave none.
const OWN_IDS: u32 = 0xf000_0000;
/// Less than this part of a cell is a rounding error.
const NEARLY: f64 = 0.001;

/// The pictures of one grid that a snapshot has.
#[derive(Clone, Debug, Default)]
pub(crate) struct PicturesDump {
    /// Commands that send the pictures, and place those that are made of characters.
    send: String,
    /// For each row of the dump, what puts pictures in place once that row is painted.
    after_row: Table<usize, String>,
}

impl PicturesDump {
    /// At most `bytes` of pictures, the ones placed last first. `first` is the line of the first row in the dump, and
    /// `rows` how many it has, of which the last `screen` are visible.
    pub(crate) fn new(
        grid: &Grid,
        bytes: usize,
        first: isize,
        rows: usize,
        screen: usize,
        cell: (f64, f64),
    ) -> PicturesDump {
        let mut out = PicturesDump::default();
        if bytes == 0 {
            return out;
        }
        let placements = grid.placements();
        let images = grid.images();
        // Which pictures there is room for, with the number that each has here.
        let mut left = bytes;
        let mut chosen: Vec<(Arc<Image>, u32, u32)> = Vec::new();
        let placed = placements
            .iter()
            .rev()
            .filter(|it| it.is_virtual || it.line + it.rows as isize > first)
            .map(|it| (it.id, 0, &it.image));
        let stored = images.iter().rev().map(|it| (it.0, it.1, &it.2));
        for (id, number, image) in placed.chain(stored) {
            if let Some(known) = chosen.iter_mut().find(|it| Arc::ptr_eq(&it.0, image)) {
                known.2 = known.2.max(number);
            } else if image.data.len() <= left {
                left -= image.data.len();
                let own = OWN_IDS + chosen.len() as u32;
                chosen.push((Arc::clone(image), if id == 0 { own } else { id }, number));
            }
        }
        // Oldest first again, as that is the order in which they go when there are too many.
        for (image, id, number) in chosen.iter().rev() {
            send(&mut out.send, image, *id, *number);
        }
        for place in &placements {
            let Some((_, id, _)) = chosen.iter().find(|it| Arc::ptr_eq(&it.0, &place.image)) else {
                continue;
            };
            if place.is_virtual {
                let keys = keys(place, cell);
                let _ = write!(out.send, "\x1b_Ga=p,U=1,q=2,i={id}{keys}\x1b\\");
                continue;
            }
            // A piece can be put in place only while all of it is on the screen.
            let mut top = (first - place.line).max(0) as usize;
            while top < place.rows {
                let count = (place.rows - top).min(screen);
                let piece = part(place, top, count);
                top += count;
                let row = (piece.line - first) as usize;
                if row >= rows {
                    break;
                }
                let last = (row + count).min(rows) - 1;
                let text = out.after_row.of(last);
                text.push_str("\x1b7");
                if last > row {
                    let _ = write!(text, "\x1b[{}A", last - row);
                }
                let keys = keys(&piece, cell);
                let _ = write!(
                    text,
                    "\x1b[{}G\x1b_Ga=p,C=1,q=2,i={id}{keys}\x1b\\\x1b8",
                    piece.col + 1
                );
            }
        }
        out
    }

    pub(crate) fn send(&self) -> &str {
        &self.send
    }

    pub(crate) fn after_row(&self, row: usize) -> Option<&str> {
        self.after_row.get(&row).map(String::as_str)
    }
}

/// `count` rows of `place` from `top` on.
fn part(place: &Placement, top: usize, count: usize) -> Placement {
    Placement {
        line: place.line + top as isize,
        rows: count,
        y: place.y - top as f64,
        ..place.clone()
    }
}

fn send(out: &mut String, image: &Image, id: u32, number: u32) {
    let format = match image.format {
        ImageFormat::Rgb => 24,
        ImageFormat::Rgba => 32,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif => 100,
    };
    let _ = write!(out, "\x1b_Ga=t,q=2,i={id},f={format}");
    let _ = write!(out, ",s={},v={}", image.width, image.height);
    if number != 0 {
        let _ = write!(out, ",I={number}");
    }
    send_data(&image.data, out);
}

/// The bytes of a picture, as the rest of a command that has its other keys, and as many more commands as that takes.
fn send_data(data: &[u8], out: &mut String) {
    let mut rest = data;
    let mut separator = ",";
    loop {
        let (chunk, after) = rest.split_at(rest.len().min(CHUNK / 4 * 3));
        out.push_str(separator);
        out.push_str(if after.is_empty() { "m=0;" } else { "m=1;" });
        to_base64(chunk, out);
        out.push_str("\x1b\\");
        if after.is_empty() {
            return;
        }
        out.push_str("\x1b_G");
        separator = "";
        rest = after;
    }
}

/// Where a part of `pixels` begins, of which there is at least one, and how many it has: as close to `begin` and `end` as
/// it can be without being empty or reaching outside.
fn within(begin: u32, end: u32, pixels: u32) -> (u32, u32) {
    let begin = begin.min(pixels - 1);
    (begin, end.clamp(begin + 1, pixels) - begin)
}

/// The keys of the command that puts `place` in place: which part of the picture, and how large it is.
fn keys(place: &Placement, (cell_width, cell_height): (f64, f64)) -> String {
    let (cols, rows) = (place.cols as f64, place.rows as f64);
    let (right, bottom) = (place.x + place.width, place.y + place.height);
    let Source {
        x,
        y,
        width,
        height,
    } = place.source;
    let same = |a: f64, b: f64| (a - b).abs() < NEARLY;
    let is_natural = same(place.width * cell_width, f64::from(width))
        && same(place.height * cell_height, f64::from(height));
    let is_whole =
        place.x >= 0.0 && place.y >= 0.0 && right <= cols + NEARLY && bottom <= rows + NEARLY;
    let (left, top) = (place.x.max(0.0), place.y.max(0.0));
    // The part of the picture between two places, of one direction.
    let cut = |start: f64, length: f64, from: f64, to: f64, first: u32, pixels: u32| {
        let scale = f64::from(pixels) / length;
        let begin = ((from - start) * scale).round() as u32;
        let end = ((to - start) * scale).round() as u32;
        let (begin, count) = within(begin, end, pixels);
        (first + begin, count)
    };
    let (x, width) = cut(place.x, place.width, left, right.min(cols), x, width);
    let (y, height) = cut(place.y, place.height, top, bottom.min(rows), y, height);
    let mut out = format!(",x={x},y={y},w={width},h={height}");
    let offset = (
        (left * cell_width).round() as u32,
        (top * cell_height).round() as u32,
    );
    for (key, value) in [
        ("p", place.placement),
        ("X", offset.0),
        ("Y", offset.1),
        ("B", u32::from(place.in_cells)),
    ] {
        if value != 0 {
            let _ = write!(out, ",{key}={value}");
        }
    }
    if place.z != 0 {
        let _ = write!(out, ",z={}", place.z);
    }
    // Without a size it has one cell pixel for each of its own. With only one of them it keeps its shape.
    let (fills_cols, fills_rows) = (same(right, cols), same(bottom, rows));
    if place.is_virtual || !is_natural {
        if place.is_virtual || !is_whole || fills_cols || !fills_rows {
            let _ = write!(out, ",c={}", place.cols);
        }
        if place.is_virtual || !is_whole || fills_rows || !fills_cols {
            let _ = write!(out, ",r={}", place.rows);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As a terminal reads it: the values of `m`, and what the payloads are together.
    fn received(sent: &str) -> (Vec<u8>, String) {
        let (mut more, mut text) = (Vec::new(), String::new());
        for command in sent.split_terminator("\x1b\\") {
            let command = command.strip_prefix("\x1b_G").unwrap_or(command);
            let (keys, payload) = command.split_once(';').expect("a payload");
            assert!(payload.len() <= CHUNK && payload.len().is_multiple_of(4));
            more.push(keys.trim_start_matches(',').as_bytes()[2] - b'0');
            text.push_str(payload);
        }
        (more, text)
    }

    #[test]
    fn a_picture_is_sent_in_chunks_that_are_its_base64_together() {
        for (len, commands) in [
            (0, 1),
            (1, 1),
            (3071, 1),
            (3072, 1),
            (3073, 2),
            (6144, 2),
            (7000, 3),
        ] {
            let data: Vec<u8> = (0..len).map(|at| (at * 7 % 251) as u8).collect();
            let (mut sent, mut whole) = (String::new(), String::new());
            send_data(&data, &mut sent);
            to_base64(&data, &mut whole);
            assert!(sent.ends_with("\x1b\\"), "{len}");
            let (more, text) = received(&sent);
            assert_eq!(text, whole, "{len}");
            let mut expected = vec![1; commands - 1];
            expected.push(0);
            assert_eq!(more, expected, "{len}");
        }
    }

    #[test]
    fn a_part_is_never_empty_and_never_outside() {
        for pixels in 1..6 {
            for (begin, end) in (0..9).flat_map(|begin| (0..9).map(move |end| (begin, end))) {
                let (from, count) = within(begin, end, pixels);
                assert!(count > 0 && from + count <= pixels);
                if begin < end && end <= pixels {
                    assert_eq!((from, from + count), (begin, end));
                }
            }
        }
    }
}
