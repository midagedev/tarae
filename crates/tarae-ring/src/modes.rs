//! The mode latch: the one thing the keeper parses.
//!
//! A program turns bracketed paste on once, in its first bytes. After the ring has wrapped no replay can recover
//! that, so the keeper runs every output byte through [`ModeLatch`] and publishes the result beside the ring.
//!
//! What is recognised, and nothing else:
//!
//! | bytes                         | effect                                              |
//! |-------------------------------|-----------------------------------------------------|
//! | `ESC [ ? Pm ; Pm ... h`       | set each listed mode that is in the table below     |
//! | `ESC [ ? Pm ; Pm ... l`       | reset each listed mode that is in the table below   |
//! | `ESC c` (RIS)                 | reset all of them                                   |
//!
//! | mode             | flag                         |
//! |------------------|------------------------------|
//! | 2004             | [`Modes::BRACKETED_PASTE`]   |
//! | 47, 1047, 1049   | [`Modes::ALT_SCREEN`]        |
//! | 1004             | [`Modes::FOCUS`]             |
//! | 2026             | [`Modes::SYNC_OUTPUT`]       |
//!
//! Framing follows what terminals do, so the latch and the daemon's emulator agree on the same bytes:
//!
//! - `ESC` anywhere starts a new sequence; `CAN` (0x18) and `SUB` (0x1a) abandon the current one.
//! - Other C0 controls, `DEL` and bytes ≥ 0x80 inside a sequence are skipped and do not end it.
//! - A private sequence with an intermediate byte (`ESC [ ? 2004 $ p`, a mode *query*) or with `:`, `<`, `=`,
//!   `>` or a second `?` among its parameters changes nothing.
//! - Parameters are decimal; `02004` is 2004, an empty parameter is no mode.
//! - The 8-bit CSI (0x9b) is not recognised: in UTF-8 output that byte is a continuation byte.
//! - String payloads (OSC, DCS, APC) are not tracked. A literal `ESC [ ? 2004 h` inside one is acted on —
//!   as it is by a terminal, where `ESC` ends the string.

/// The latched terminal modes: a bitset that fits the header's one `AtomicU32`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modes(u32);

impl Modes {
    /// Mode 2004: pasted text arrives bracketed, so a paste is taken as a paste.
    pub const BRACKETED_PASTE: Modes = Modes(1);
    /// Modes 47, 1047 and 1049: the alternate screen is showing.
    pub const ALT_SCREEN: Modes = Modes(1 << 1);
    /// Mode 1004: the program wants focus in/out reports.
    pub const FOCUS: Modes = Modes(1 << 2);
    /// Mode 2026: a synchronized update is open.
    pub const SYNC_OUTPUT: Modes = Modes(1 << 3);

    const ALL: u32 = 0b1111;

    /// No mode set.
    pub const fn empty() -> Modes {
        Modes(0)
    }

    /// The raw bits, as stored in the mapping.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// From raw bits; bits that are not a known mode are dropped.
    pub const fn from_bits_truncate(bits: u32) -> Modes {
        Modes(bits & Modes::ALL)
    }

    /// Whether every mode in `other` is set.
    pub const fn contains(self, other: Modes) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether no mode is set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Both sets together.
    #[must_use]
    pub const fn union(self, other: Modes) -> Modes {
        Modes(self.0 | other.0)
    }

    /// `self` without the modes in `other`.
    #[must_use]
    pub const fn difference(self, other: Modes) -> Modes {
        Modes(self.0 & !other.0)
    }

    /// The flag a DEC private mode number latches, if it is one of the tracked ones.
    pub const fn of_private_mode(number: u32) -> Option<Modes> {
        match number {
            2004 => Some(Modes::BRACKETED_PASTE),
            47 | 1047 | 1049 => Some(Modes::ALT_SCREEN),
            1004 => Some(Modes::FOCUS),
            2026 => Some(Modes::SYNC_OUTPUT),
            _ => None,
        }
    }
}

impl std::fmt::Debug for Modes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = [
            (Modes::BRACKETED_PASTE, "BRACKETED_PASTE"),
            (Modes::ALT_SCREEN, "ALT_SCREEN"),
            (Modes::FOCUS, "FOCUS"),
            (Modes::SYNC_OUTPUT, "SYNC_OUTPUT"),
        ];
        let mut set = f.debug_set();
        for (flag, name) in names {
            if self.contains(flag) {
                set.entry(&format_args!("{name}"));
            }
        }
        set.finish()
    }
}

const ESC: u8 = 0x1b;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;

/// Parameters past this are not a mode anyone has; clamping keeps the accumulator from overflowing.
const PARAM_CAP: u32 = 1_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Plain output. The only state the hot path is ever in for long.
    Ground,
    /// After `ESC`.
    Escape,
    /// After `ESC [`, before the first parameter byte.
    Csi,
    /// After `ESC [ ?`: collecting mode numbers.
    Private,
    /// A control sequence that cannot change a tracked mode, skipped to its final byte.
    CsiOther,
}

/// Streaming matcher for the tracked DEC private modes. See the [module documentation](self) for exactly what
/// it recognises. No allocation; state is a few bytes, so input may be cut anywhere.
#[derive(Clone, Debug)]
pub struct ModeLatch {
    modes: Modes,
    state: State,
    /// The parameter being read.
    param: u32,
    /// Flags named by the parameters of the sequence being read.
    named: Modes,
}

impl Default for ModeLatch {
    fn default() -> Self {
        ModeLatch::new()
    }
}

impl ModeLatch {
    /// A latch with no mode set, as a terminal starts.
    pub const fn new() -> ModeLatch {
        ModeLatch {
            modes: Modes::empty(),
            state: State::Ground,
            param: 0,
            named: Modes::empty(),
        }
    }

    /// The modes as of the last byte fed.
    pub const fn modes(&self) -> Modes {
        self.modes
    }

    /// Runs the next bytes of output through the latch and returns the modes after them.
    pub fn feed(&mut self, bytes: &[u8]) -> Modes {
        let mut rest = bytes;
        loop {
            if self.state == State::Ground {
                match find_esc(rest) {
                    Some(at) => {
                        self.state = State::Escape;
                        rest = &rest[at + 1..];
                    }
                    None => break,
                }
            }
            let Some((&byte, tail)) = rest.split_first() else {
                break;
            };
            rest = tail;
            self.step(byte);
        }
        self.modes
    }

    /// One byte, in a state other than `Ground`.
    fn step(&mut self, byte: u8) {
        match byte {
            ESC => {
                self.state = State::Escape;
                return;
            }
            CAN | SUB => {
                self.state = State::Ground;
                return;
            }
            // Controls and non-ASCII bytes never end a sequence.
            0x00..=0x1f | 0x7f..=0xff => return,
            _ => {}
        }
        // `byte` is now 0x20..=0x7e.
        self.state = match self.state {
            State::Ground => State::Ground,
            State::Escape => match byte {
                b'[' => State::Csi,
                b'c' => {
                    self.modes = Modes::empty();
                    State::Ground
                }
                // Any other escape sequence. Its remaining bytes (intermediates, a final) are not ESC, so
                // skipping them and scanning them as plain output come to the same thing.
                _ => State::Ground,
            },
            State::Csi => match byte {
                b'?' => {
                    self.param = 0;
                    self.named = Modes::empty();
                    State::Private
                }
                0x40..=0x7e => State::Ground,
                _ => State::CsiOther,
            },
            State::Private => match byte {
                b'0'..=b'9' => {
                    self.param = (self.param * 10 + u32::from(byte - b'0')).min(PARAM_CAP);
                    State::Private
                }
                b';' => {
                    self.name_param();
                    State::Private
                }
                b'h' => {
                    self.name_param();
                    self.modes = self.modes.union(self.named);
                    State::Ground
                }
                b'l' => {
                    self.name_param();
                    self.modes = self.modes.difference(self.named);
                    State::Ground
                }
                0x40..=0x7e => State::Ground,
                _ => State::CsiOther,
            },
            State::CsiOther => match byte {
                0x40..=0x7e => State::Ground,
                _ => State::CsiOther,
            },
        };
    }

    fn name_param(&mut self) {
        if let Some(flag) = Modes::of_private_mode(self.param) {
            self.named = self.named.union(flag);
        }
        self.param = 0;
    }
}

/// Index of the first `ESC`. Written so the block test vectorises: almost all output is not an escape.
fn find_esc(bytes: &[u8]) -> Option<usize> {
    const BLOCK: usize = 32;
    let mut blocks = bytes.chunks_exact(BLOCK);
    let mut base = 0;
    for block in &mut blocks {
        let hit = block.iter().fold(false, |hit, &b| hit | (b == ESC));
        if hit {
            return block.iter().position(|&b| b == ESC).map(|at| base + at);
        }
        base += BLOCK;
    }
    blocks
        .remainder()
        .iter()
        .position(|&b| b == ESC)
        .map(|at| base + at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// A second implementation with a different shape: no state carried between bytes, the whole input in hand,
    /// each sequence parsed by looking ahead from its `ESC`. An unfinished sequence at the end changes nothing.
    fn reference(input: &[u8]) -> Modes {
        // Controls (other than the three that matter) and non-ASCII bytes are invisible inside a sequence.
        fn next(input: &[u8], mut at: usize) -> Option<(usize, u8)> {
            loop {
                let b = *input.get(at)?;
                if matches!(b, ESC | CAN | SUB) || (0x20..=0x7e).contains(&b) {
                    return Some((at, b));
                }
                at += 1;
            }
        }
        let mut modes = Modes::empty();
        let mut i = 0;
        while i < input.len() {
            if input[i] != ESC {
                i += 1;
                continue;
            }
            // input[i] is ESC; look at what follows it.
            let Some((a, first)) = next(input, i + 1) else {
                break;
            };
            if first == ESC {
                i = a;
                continue;
            }
            if first == b'c' {
                modes = Modes::empty();
            }
            if first != b'[' {
                // Not a control sequence. Its remaining bytes hold no ESC we could miss by scanning on.
                i = a + 1;
                continue;
            }
            // A control sequence: collect up to the final byte.
            let mut body = Vec::new();
            let mut at = a + 1;
            let end = loop {
                match next(input, at) {
                    None => break None,
                    Some((p, ESC | CAN | SUB)) => break Some((p, None)),
                    Some((p, b)) if (0x40..=0x7e).contains(&b) => break Some((p, Some(b))),
                    Some((p, b)) => {
                        body.push(b);
                        at = p + 1;
                    }
                }
            };
            let Some((p, last)) = end else { break };
            let Some(last) = last else {
                // Aborted: by ESC (which starts the next sequence) or by CAN/SUB.
                i = if input[p] == ESC { p } else { p + 1 };
                continue;
            };
            i = p + 1;
            let Some(params) = body.strip_prefix(b"?") else {
                continue;
            };
            if !(last == b'h' || last == b'l')
                || !params.iter().all(|b| b.is_ascii_digit() || *b == b';')
            {
                continue;
            }
            for param in params.split(|b| *b == b';') {
                let number = param.iter().fold(0u64, |n, d| {
                    (n * 10 + u64::from(d - b'0')).min(u64::from(u32::MAX))
                });
                if let Some(flag) = Modes::of_private_mode(number as u32) {
                    modes = if last == b'h' {
                        modes.union(flag)
                    } else {
                        modes.difference(flag)
                    };
                }
            }
        }
        modes
    }

    fn latch(input: &[u8]) -> Modes {
        ModeLatch::new().feed(input)
    }

    const TRACKED: [(u32, Modes); 6] = [
        (2004, Modes::BRACKETED_PASTE),
        (47, Modes::ALT_SCREEN),
        (1047, Modes::ALT_SCREEN),
        (1049, Modes::ALT_SCREEN),
        (1004, Modes::FOCUS),
        (2026, Modes::SYNC_OUTPUT),
    ];

    #[test]
    fn every_mode_sets_and_resets() {
        for (number, flag) in TRACKED {
            let mut l = ModeLatch::new();
            assert_eq!(l.feed(format!("\x1b[?{number}h").as_bytes()), flag);
            assert_eq!(l.modes(), flag);
            assert_eq!(
                l.feed(format!("\x1b[?{number}l").as_bytes()),
                Modes::empty()
            );
        }
    }

    #[test]
    fn modes_are_independent() {
        let mut l = ModeLatch::new();
        let mut want = Modes::empty();
        for (number, flag) in TRACKED {
            want = want.union(flag);
            assert_eq!(l.feed(format!("text\x1b[?{number}hmore").as_bytes()), want);
        }
        assert_eq!(want.bits(), 0b1111);
        assert_eq!(
            l.feed(b"\x1b[?1004l"),
            want.difference(Modes::FOCUS),
            "resetting one leaves the others"
        );
    }

    #[test]
    fn lists() {
        assert_eq!(
            latch(b"\x1b[?1049;2004h"),
            Modes::ALT_SCREEN.union(Modes::BRACKETED_PASTE)
        );
        assert_eq!(
            latch(b"\x1b[?25;1004;7;2026;12h"),
            Modes::FOCUS.union(Modes::SYNC_OUTPUT)
        );
        assert_eq!(
            latch(b"\x1b[?2004;1049;1004;2026h\x1b[?1049;2026l"),
            Modes::BRACKETED_PASTE.union(Modes::FOCUS)
        );
        assert_eq!(
            latch(b"\x1b[?;2004;;h"),
            Modes::BRACKETED_PASTE,
            "empty parameters"
        );
        assert_eq!(
            latch(b"\x1b[?0002004h"),
            Modes::BRACKETED_PASTE,
            "leading zeros"
        );
        // A long list still ends in the right place.
        let mut long = b"\x1b[?".to_vec();
        for n in 0..500 {
            long.extend_from_slice(format!("{n};").as_bytes());
        }
        long.extend_from_slice(b"2004h");
        assert_eq!(
            latch(&long),
            Modes::BRACKETED_PASTE.union(Modes::ALT_SCREEN)
        );
    }

    #[test]
    fn ris_resets_everything() {
        let mut l = ModeLatch::new();
        l.feed(b"\x1b[?2004;1049;1004;2026h");
        assert_eq!(l.modes().bits(), 0b1111);
        assert_eq!(l.feed(b"\x1bc"), Modes::empty());
        assert_eq!(l.feed(b"\x1b[?2004h"), Modes::BRACKETED_PASTE);
        // ESC ( c designates a character set; it is not RIS.
        assert_eq!(l.feed(b"\x1b(c"), Modes::BRACKETED_PASTE);
        // The c of a control sequence (DA) is not RIS either.
        assert_eq!(l.feed(b"\x1b[c\x1b[0c\x1b[>c"), Modes::BRACKETED_PASTE);
    }

    #[test]
    fn things_that_must_not_latch() {
        for input in [
            &b"[?2004h"[..],                            // no ESC
            b"\x1b[2004h",                              // not private (ANSI mode)
            b"\x1b[?2004$p",                            // DECRQM: a query
            b"\x1b[?2004 h",                            // intermediate before the final
            b"\x1b[>2004h",                             // another private marker
            b"\x1b[??2004h",                            // malformed
            b"\x1b[?2004:1h",                           // sub-parameters
            b"\x1b[?2004\x18h",                         // cancelled
            b"\x1b[?2004\x1ah",                         // substituted
            b"\x1b[?2004\x1b[mh",                       // interrupted by another sequence
            b"\x1b[?20040h",                            // a different number
            b"\x1b[?200h",                              // a different number
            b"\x1b[?99999999999999999999999999992004h", // overflow must not wrap into a mode
            b"\x1b[?4294969300h",                       // 2^32 + 2004
            b"\x1b[?2004s",                             // XTSAVE, not a set
            b"\x1b[?2004",                              // unfinished
            b"\x1b]0;[?2004h\x07",                      // inside a title, no ESC before the bracket
        ] {
            assert_eq!(
                latch(input),
                Modes::empty(),
                "{:?}",
                input.escape_ascii().to_string()
            );
        }
    }

    #[test]
    fn controls_inside_a_sequence_do_not_end_it() {
        assert_eq!(latch(b"\x1b[?20\n04h"), Modes::BRACKETED_PASTE);
        assert_eq!(latch(b"\x1b\r[\0?2004\x7fh"), Modes::BRACKETED_PASTE);
        assert_eq!(latch(b"\x1b[?2004\xc3\xa9h"), Modes::BRACKETED_PASTE);
        // ESC restarts, so the second sequence counts.
        assert_eq!(latch(b"\x1b[?1004\x1b[?2004h"), Modes::BRACKETED_PASTE);
        assert_eq!(latch(b"\x1b\x1b\x1b[?2004h"), Modes::BRACKETED_PASTE);
    }

    /// Sequences and near-misses used by the split tests.
    fn corpus() -> Vec<Vec<u8>> {
        let mut corpus: Vec<Vec<u8>> = vec![
            b"\x1b[?2004h".to_vec(),
            b"\x1b[?1049;2004h".to_vec(),
            b"\x1b[?2004;1049;1004;2026h\x1b[?1049l".to_vec(),
            b"\x1b[?2004h\x1bc".to_vec(),
            b"\x1b[?1004h\x1b(c\x1b[?47h".to_vec(),
            b"hello\x1b[1;31mred\x1b[0m\x1b[?2026h\x1b[2J\x1b[?2026l\x1b[?1047h".to_vec(),
            b"\x1b]0;title \x1b[?2004h\x07\x1b[?1004h".to_vec(),
            b"\x1b[?2004$p\x1b[?1004h\x1b[?2026\x18h".to_vec(),
            b"\x1b[?20\n04h\x1b\x1b[?1049h\x1b[?1049\x1b[?1004h".to_vec(),
            b"\xff\x00\x1b\x9b?2004h\x1b[?25;2004;h \x1b[?;1049l".to_vec(),
        ];
        // The same line of ordinary output on both sides of a sequence, longer than the scan block.
        let mut long = vec![b'x'; 70];
        long.extend_from_slice(b"\x1b[?1049;2004h");
        long.extend_from_slice(&[b'y'; 70]);
        long.extend_from_slice(b"\x1b[?1049l");
        corpus.push(long);
        corpus
    }

    #[test]
    fn every_split_point() {
        for input in corpus() {
            let want = reference(&input);
            assert_eq!(latch(&input), want, "whole: {}", input.escape_ascii());
            // Two chunks, every cut.
            for cut in 0..=input.len() {
                let mut l = ModeLatch::new();
                l.feed(&input[..cut]);
                assert_eq!(
                    l.modes(),
                    reference(&input[..cut]),
                    "prefix {cut} of {}",
                    input.escape_ascii()
                );
                assert_eq!(
                    l.feed(&input[cut..]),
                    want,
                    "cut {cut}: {}",
                    input.escape_ascii()
                );
            }
            // Three chunks, every pair of cuts.
            for a in 0..=input.len() {
                for b in a..=input.len() {
                    let mut l = ModeLatch::new();
                    l.feed(&input[..a]);
                    l.feed(&input[a..b]);
                    assert_eq!(l.feed(&input[b..]), want, "cuts {a},{b}");
                }
            }
            // One byte at a time, checked against the reference at every prefix.
            let mut l = ModeLatch::new();
            for (i, b) in input.iter().enumerate() {
                assert_eq!(
                    l.feed(std::slice::from_ref(b)),
                    reference(&input[..=i]),
                    "byte {i} of {}",
                    input.escape_ascii()
                );
            }
        }
    }

    #[test]
    fn corpus_is_not_trivial() {
        // The split test is only worth something if the corpus ends in several different states.
        let finals: std::collections::HashSet<u32> =
            corpus().iter().map(|c| reference(c).bits()).collect();
        assert!(finals.len() >= 5, "{finals:?}");
    }

    #[test]
    fn binary_noise_is_ignored() {
        // Every byte value but ESC, in bulk and in every state the latch can be left in.
        let noise: Vec<u8> = (0..=255u8)
            .filter(|b| *b != ESC)
            .cycle()
            .take(4096)
            .collect();
        for prefix in [
            &b""[..],
            b"\x1b[?2004h",
            b"\x1b[?2004h\x1b",
            b"\x1b[?2004h\x1b[",
            b"\x1b[?2004h\x1b[?",
        ] {
            let mut input = prefix.to_vec();
            input.extend_from_slice(&noise);
            assert_eq!(
                latch(&input),
                reference(&input),
                "{}",
                prefix.escape_ascii()
            );
        }
        assert_eq!(latch(&noise), Modes::empty());
    }

    #[test]
    fn find_esc_matches_a_plain_search() {
        for len in 0..200 {
            let mut bytes = vec![b'a'; len];
            assert_eq!(find_esc(&bytes), None);
            for at in 0..len {
                bytes[at] = ESC;
                assert_eq!(find_esc(&bytes), Some(at));
                if at + 3 < len {
                    bytes[at + 3] = ESC;
                    assert_eq!(find_esc(&bytes), Some(at));
                    bytes[at + 3] = b'a';
                }
                bytes[at] = b'a';
            }
        }
    }

    #[test]
    fn modes_bitset() {
        let m = Modes::BRACKETED_PASTE.union(Modes::FOCUS);
        assert!(m.contains(Modes::FOCUS) && !m.contains(Modes::ALT_SCREEN));
        assert_eq!(Modes::from_bits_truncate(m.bits()), m);
        assert_eq!(Modes::from_bits_truncate(u32::MAX).bits(), 0b1111);
        assert!(Modes::empty().is_empty());
        assert_eq!(format!("{m:?}"), "{BRACKETED_PASTE, FOCUS}");
    }

    /// Fragments that make interesting sequences likely, mixed with arbitrary bytes.
    fn fragment() -> impl Strategy<Value = Vec<u8>> {
        prop_oneof![
            4 => Just(b"\x1b".to_vec()),
            4 => Just(b"[".to_vec()),
            4 => Just(b"?".to_vec()),
            4 => Just(b";".to_vec()),
            4 => prop_oneof![Just(b"h".to_vec()), Just(b"l".to_vec())],
            2 => Just(b"\x1b[?".to_vec()),
            6 => prop::sample::select(vec![2004u32, 1049, 47, 1047, 1004, 2026, 25, 1, 0, 20040, 4])
                .prop_map(|n| n.to_string().into_bytes()),
            2 => Just(b"c".to_vec()),
            1 => prop::sample::select(vec![0x18u8, 0x1a, b'$', b' ', b':', b'>', b'\n', 0x7f, 0x9b, b'(', b'm', b'p'])
                .prop_map(|b| vec![b]),
            2 => any::<u8>().prop_map(|b| vec![b]),
            1 => prop::collection::vec(any::<u8>(), 0..40),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4000))]

        #[test]
        fn latch_agrees_with_reference(
            fragments in prop::collection::vec(fragment(), 0..40),
            cuts in prop::collection::vec(any::<prop::sample::Index>(), 0..8),
        ) {
            let input: Vec<u8> = fragments.concat();
            let want = reference(&input);
            prop_assert_eq!(latch(&input), want);

            let mut cuts: Vec<usize> = cuts.iter().map(|c| c.index(input.len() + 1)).collect();
            cuts.sort_unstable();
            let mut l = ModeLatch::new();
            let mut from = 0;
            for cut in cuts {
                l.feed(&input[from..cut]);
                prop_assert_eq!(l.modes(), reference(&input[..cut]), "after {} bytes", cut);
                from = cut;
            }
            prop_assert_eq!(l.feed(&input[from..]), want);
        }

        #[test]
        fn arbitrary_bytes_agree_with_reference(input in prop::collection::vec(any::<u8>(), 0..600)) {
            prop_assert_eq!(latch(&input), reference(&input));
        }
    }
}
