//! Safe views of a [`Mapping`]: the mapping is only ever seen as aligned atomics.
//!
//! This is the whole trick that keeps the crate's `unsafe` small. Another process changes this memory at any
//! time, so no `&[u8]` or `&mut [u8]` into it may exist. Instead every byte of the mapping belongs to exactly one
//! aligned 8-byte word, and every access — header fields, ring bytes, checkpoint payloads — is a relaxed atomic
//! load or store of a whole word (or, for the two 32-bit header fields, of an aligned `AtomicU32` that nothing
//! ever accesses at another width). A reader copying bytes the writer is overwriting is therefore not a data
//! race in the language's sense: it reads some mix of old and new words, and the position check that follows the
//! copy (see `ring.rs`) throws the result away.
//!
//! Bytes that do not fill a word are merged: the writer loads the word, replaces its part and stores it back.
//! That is sound because each region has a single writer; the bytes it did not mean to change are rewritten with
//! the value they already had.

use crate::sys::Mapping;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

const WORD: usize = size_of::<AtomicU64>();

impl Mapping {
    /// The `count` words starting at byte offset `off`. Panics if the range is misaligned or out of bounds;
    /// callers pass offsets derived from a validated [`crate::layout::Geometry`], never from the mapping.
    pub(crate) fn words(&self, off: usize, count: usize) -> &[AtomicU64] {
        let end = count.checked_mul(WORD).and_then(|n| n.checked_add(off));
        assert!(
            off.is_multiple_of(WORD) && end.is_some_and(|end| end <= self.len()),
            "word range outside the mapping"
        );
        // SAFETY: the range was just checked to lie inside the mapping, which stays mapped for as long as
        // `&self` lives. The base is page-aligned and `off` is a multiple of 8, so the pointer is aligned for
        // `AtomicU64`. `AtomicU64` has interior mutability and every bit pattern is a valid value, so a shared
        // reference to memory that other threads and processes modify (also only through atomics) is sound.
        // A `Viewer`'s mapping is read-only: it only ever calls `load` on what this returns, and a load of an
        // atomic of this size is a plain read, which read-only memory permits; a store would fault, not
        // corrupt anything.
        unsafe {
            std::slice::from_raw_parts(self.ptr().as_ptr().add(off).cast::<AtomicU64>(), count)
        }
    }

    /// The word at byte offset `off`.
    pub(crate) fn word(&self, off: usize) -> &AtomicU64 {
        &self.words(off, 1)[0]
    }

    /// The 32-bit field at byte offset `off`. Only for the header fields documented as `u32`; those four bytes
    /// are never accessed at another width.
    pub(crate) fn half(&self, off: usize) -> &AtomicU32 {
        assert!(
            off.is_multiple_of(4) && off.checked_add(4).is_some_and(|end| end <= self.len()),
            "field outside the mapping"
        );
        // SAFETY: in bounds and 4-aligned as checked above (the base is page-aligned); the rest as in `words`.
        unsafe { &*self.ptr().as_ptr().add(off).cast::<AtomicU32>() }
    }

    /// Copies `src` into the mapping at byte offset `off`. Single writer per region.
    pub(crate) fn store(&self, off: usize, src: &[u8]) {
        let lead = off % WORD;
        let mut off = off - lead;
        let mut src = src;
        if lead != 0 && !src.is_empty() {
            let n = (WORD - lead).min(src.len());
            self.merge(off, lead, &src[..n]);
            src = &src[n..];
            off += WORD;
        }
        let (body, tail) = src.split_at(src.len() - src.len() % WORD);
        let cells = self.words(off, body.len() / WORD);
        for (cell, chunk) in cells.iter().zip(body.chunks_exact(WORD)) {
            let mut word = [0u8; WORD];
            word.copy_from_slice(chunk);
            cell.store(u64::from_ne_bytes(word), Relaxed);
        }
        if !tail.is_empty() {
            self.merge(off + body.len(), 0, tail);
        }
    }

    /// Replaces `bytes.len()` bytes of the word at `off`, starting `at` bytes into it.
    fn merge(&self, off: usize, at: usize, bytes: &[u8]) {
        let cell = self.word(off);
        let mut word = cell.load(Relaxed).to_ne_bytes();
        word[at..at + bytes.len()].copy_from_slice(bytes);
        cell.store(u64::from_ne_bytes(word), Relaxed);
    }

    /// Copies bytes out of the mapping, starting at byte offset `off`. What it yields while a writer is active
    /// on the same words is some mix of old and new; the caller validates afterwards.
    pub(crate) fn load(&self, off: usize, dst: &mut [u8]) {
        let lead = off % WORD;
        let mut off = off - lead;
        let mut dst = dst;
        if lead != 0 && !dst.is_empty() {
            let n = (WORD - lead).min(dst.len());
            let word = self.word(off).load(Relaxed).to_ne_bytes();
            let (head, rest) = dst.split_at_mut(n);
            head.copy_from_slice(&word[lead..lead + n]);
            dst = rest;
            off += WORD;
        }
        let split = dst.len() - dst.len() % WORD;
        let (body, tail) = dst.split_at_mut(split);
        let cells = self.words(off, body.len() / WORD);
        for (cell, chunk) in cells.iter().zip(body.chunks_exact_mut(WORD)) {
            chunk.copy_from_slice(&cell.load(Relaxed).to_ne_bytes());
        }
        if !tail.is_empty() {
            let word = self.word(off + split).load(Relaxed).to_ne_bytes();
            tail.copy_from_slice(&word[..tail.len()]);
        }
    }
}
