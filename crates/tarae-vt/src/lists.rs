//! What the library's lists do, in less code: for lists of up to some thousands that nobody waits for.
//!
//! `slice::sort_by`, `Vec::retain` and `collect` are compiled again for each type and each closure, 4 KB, 1 KB and 800
//! bytes a time. Here the sort exists once and calls the closure through a pointer, and the others are short loops. What is
//! done for each cell or each byte of output keeps the library's.

use std::cmp::Ordering;

/// Sorts so that equal items stay in the order they had, as `slice::sort_by`.
pub fn sort_by<T>(items: &mut [T], mut order: impl FnMut(&T, &T) -> Ordering) {
    let mut places = places(items.len(), &mut |a, b| order(&items[a], &items[b]));
    for at in 0..places.len() {
        // What belongs here has moved if its place was filled before.
        let mut from = places[at];
        while from < at {
            from = places[from];
        }
        places[at] = from;
        swap(items, at, from);
    }
}

pub fn sort_by_key<T, K: Ord>(items: &mut [T], key: impl Fn(&T) -> K) {
    sort_by(items, |a, b| key(a).cmp(&key(b)));
}

pub fn sort<T: Ord>(items: &mut [T]) {
    sort_by(items, T::cmp);
}

/// Which item goes to each place.
#[inline(never)]
fn places(len: usize, order: &mut dyn FnMut(usize, usize) -> Ordering) -> Vec<usize> {
    let mut all: Vec<usize> = (0..len).collect();
    all.sort_by(|a, b| order(*a, *b));
    all
}

/// Drops the items for which `is_kept` is false, as `Vec::retain`, but after it was asked about all of them.
pub fn keep<T>(items: &mut Vec<T>, mut is_kept: impl FnMut(&T) -> bool) {
    let mut count = 0;
    for at in 0..items.len() {
        if let Some(item) = items.get(at)
            && is_kept(item)
        {
            count = swap(items, count, at);
        }
    }
    items.truncate(count);
}

/// Swaps two, and gives the place after `a`. Once for each type, as it is long for a large one.
#[inline(never)]
fn swap<T>(items: &mut [T], a: usize, b: usize) -> usize {
    items.swap(a, b);
    a + 1
}

/// `push` and `extend` of a `Vec`, and `push` of a `String`. The library's are copied into each place with all that makes
/// it longer: 130, 800 and 250 bytes a time.
pub trait Grow<T> {
    fn put(&mut self, item: T);
    fn put_all(&mut self, items: impl IntoIterator<Item = T>) {
        for item in items {
            self.put(item);
        }
    }
}

// Once for each type, and that is the point of it.
impl<T> Grow<T> for Vec<T> {
    #[inline(never)]
    fn put(&mut self, item: T) {
        self.push(item);
    }
}

impl Grow<char> for String {
    #[inline(never)]
    fn put(&mut self, item: char) {
        self.push(item);
    }
}

/// `collect` into a `Vec`, without the room that it makes beforehand: 300 bytes less in each place.
pub trait ToList: Iterator + Sized {
    fn listed(self) -> Vec<Self::Item> {
        let mut all = Vec::new();
        all.put_all(self);
        all
    }
}

impl<I: Iterator> ToList for I {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_sorts_as_the_library_does_and_keeps_the_order_of_equals() {
        let mut random = 7_u64;
        for len in [0, 1, 2, 3, 20, 21, 500] {
            let mut items: Vec<(u64, usize)> = Vec::new();
            for n in 0..len {
                random = random.wrapping_mul(6_364_136_223_846_793_005) + 1;
                items.push((random >> 60, n));
            }
            let (mut by_std, mut whole) = (items.clone(), items.clone());
            by_std.sort_by_key(|it| it.0);
            sort_by_key(&mut items, |it| it.0);
            assert_eq!(items, by_std);
            sort(&mut whole);
            assert_eq!(whole, by_std);
        }
    }

    #[test]
    fn it_keeps_what_the_library_keeps_in_the_same_order() {
        for bits in 0..1_u32 << 8 {
            let mut items: Vec<u32> = (0..8).collect();
            let mut by_std = items.clone();
            by_std.retain(|n| bits >> n & 1 == 1);
            keep(&mut items, |n| bits >> n & 1 == 1);
            assert_eq!(items, by_std);
        }
    }

    #[test]
    fn it_lists_and_adds_as_the_library_does() {
        let mut all = (0..5).filter(|n| n % 2 == 0).listed();
        all.put(9);
        all.put_all([7, 8]);
        all.put_all(None);
        assert_eq!(all, [0, 2, 4, 9, 7, 8]);
    }
}
