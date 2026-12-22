//! How a stream is cut into `feed` calls changes nothing: not the screen, not the status, not the effects.

mod common;

use common::{step, view};
use proptest::prelude::*;
use tarae_vt::{Effect, Modes, SnapshotOpts, Terminal};

fn fragment() -> impl Strategy<Value = Vec<u8>> {
    let fixed: Vec<&'static [u8]> = vec![
        // Every query that is answered.
        b"\x1b[c",
        b"\x1b[>c",
        b"\x1b[5n",
        b"\x1b[6n",
        b"\x1b[?6n",
        b"\x1b[?2004$p",
        b"\x1b[?2026$p",
        b"\x1b[4$p",
        b"\x1b[>q",
        b"\x1b[?u",
        b"\x1b[18t",
        b"\x1b]10;?\x07",
        b"\x1b]11;?\x1b\\",
        b"\x1b]12;?;?\x07",
        b"\x1b]7501;?\x07",
        b"\x1b]7501;?\x1b\\",
        // Status.
        b"\x1b]7501;state=working\x07",
        b"\x1b]7501;state=working:id=build/1:progress=40:msg=7ZWc6riAIPCfmIA=\x1b\\",
        b"\x1b]7501;state=blocked:kind=permission:app=tongs:title=dGVzdHM=\x07",
        b"\x1b]7501;state=done\x07",
        b"\x1b]7501;state=idle:id=build/1\x07",
        b"\x1b]7501;state=clear:id=build\x07",
        b"\x1b]7501;state=clear\x07",
        b"\x1b]7501;state=nonsense:msg=!!\x07",
        b"\x1b]133;A\x07",
        b"\x1b]133;B\x07",
        b"\x1b]133;C\x1b\\",
        b"\x1b]133;D;1\x07",
        // What else the scanner reads.
        b"\x1b]0;window \xed\x95\x9c\xea\xb8\x80; title\x07",
        b"\x1b]2;other\x1b\\",
        b"\x1b[22;0t",
        b"\x1b[23;0t",
        b"\x1b]7;file://host/Users/me/my%20project\x07",
        b"\x1b]9;build finished\x07",
        b"\x1b]9;4;1;50\x07",
        b"\x1b]777;notify;tongs;turn \xf0\x9f\x9a\x80 done\x1b\\",
        b"\x07",
        b"\x1bc",
        b"\x1b[!p",
        b"\x1b[?1;7;25;2004s",
        b"\x1b[?1;7;25;2004r",
        // Sequences cut short or cancelled by what follows.
        b"\x1b[6",
        b"\x1b]7501;state=wor",
        b"\x1b]0;half a title",
        b"\x18",
        b"\x1b",
        b"\xf0\x9f",
        b"\xed\x95",
    ];
    prop_oneof![
        6 => step(1),
        6 => prop::sample::select(fixed).prop_map(<[u8]>::to_vec),
        1 => prop::collection::vec(any::<u8>(), 0..24),
        1 => prop::collection::vec(prop::sample::select(b"\x1b[]?;0123456789$<=>hlmnpqrtu\x07\\P".to_vec()), 0..16),
    ]
}

/// Everything a caller can learn from a terminal after the fact.
fn outcome(term: &Terminal) -> impl PartialEq + std::fmt::Debug {
    (
        view(term),
        term.status(),
        term.cwd().map(str::to_owned),
        term.history_len(),
        String::from_utf8_lossy(&term.snapshot(SnapshotOpts { history_lines: 50 }))
            .escape_debug()
            .to_string(),
    )
}

fn feed_cut(term: &mut Terminal, stream: &[u8], cuts: &[usize], live: bool) -> Vec<Effect> {
    let mut cuts: Vec<usize> = cuts.iter().map(|cut| cut % (stream.len() + 1)).collect();
    cuts.push(stream.len());
    cuts.sort_unstable();
    let mut effects = Vec::new();
    let mut at = 0;
    for cut in cuts {
        effects.extend(term.feed(&stream[at..cut], live, 0));
        at = cut;
    }
    effects
}

proptest! {
    #![proptest_config(common::config(1500))]

    #[test]
    fn any_cut_gives_the_same_state_and_the_same_effects(
        fragments in prop::collection::vec(fragment(), 0..24),
        cuts in prop::collection::vec(any::<usize>(), 0..12),
        size in common::size(),
        live in any::<bool>(),
    ) {
        let stream = fragments.concat();
        let mut whole = Terminal::new(size.0, size.1, 50);
        let whole_effects = whole.feed(&stream, live, 0);
        let mut cut = Terminal::new(size.0, size.1, 50);
        let cut_effects = feed_cut(&mut cut, &stream, &cuts, live);
        prop_assert_eq!(&whole_effects, &cut_effects);
        prop_assert_eq!(outcome(&whole), outcome(&cut));
        let announced = whole_effects.iter().rev().find_map(|effect| match effect {
            Effect::ModesChanged(modes) => Some(*modes),
            _ => None,
        });
        prop_assert_eq!(announced.unwrap_or(Modes::default()), whole.modes(), "a change of mode nobody was told of");
        prop_assert!(live || !whole_effects.iter().any(|effect| matches!(effect, Effect::Reply(_))), "a reply to history");
    }

    /// The hardest cut: every byte its own call.
    #[test]
    fn byte_at_a_time_is_the_same_as_all_at_once(fragments in prop::collection::vec(fragment(), 0..24), size in common::size()) {
        let stream = fragments.concat();
        let mut whole = Terminal::new(size.0, size.1, 50);
        let whole_effects = whole.feed(&stream, true, 0);
        let mut bytes = Terminal::new(size.0, size.1, 50);
        let mut byte_effects = Vec::new();
        for byte in &stream {
            byte_effects.extend(bytes.feed(&[*byte], true, 0));
        }
        prop_assert_eq!(&whole_effects, &byte_effects);
        prop_assert_eq!(outcome(&whole), outcome(&bytes));
    }
}

#[test]
fn a_cut_inside_each_kind_of_sequence() {
    // The same stream cut at every single position: inside UTF-8, CSI, an OSC 7501 body, each query.
    let stream = "한글 e\u{301} \x1b[1;38;2;1;2;3mbold\x1b[0m\x1b]7501;state=working:id=a/b:msg=7ZWc6riAIPCfmIA=\x1b\\\x1b]7501;?\x07\x1b[c\x1b[6n\x1b[?2004h\x1b[?2004$p\x1b]11;?\x1b\\\x1b]0;제목\x07\x1b[>1u\x1b[?u😀\x1b[?1049h\x1b[2;3Halt"
        .as_bytes();
    let mut whole = Terminal::new(20, 5, 10);
    let want_effects = whole.feed(stream, true, 0);
    assert_eq!(
        want_effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Reply(_)))
            .count(),
        6
    );
    for cut in 0..=stream.len() {
        let mut term = Terminal::new(20, 5, 10);
        let mut effects = term.feed(&stream[..cut], true, 0);
        effects.extend(term.feed(&stream[cut..], true, 0));
        assert_eq!(effects, want_effects, "cut at {cut}");
        assert_eq!(view(&term), view(&whole), "cut at {cut}");
        assert_eq!(term.status(), whole.status(), "cut at {cut}");
    }
}
