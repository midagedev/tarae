# What is proved

Some functions of the core have a proof, checked by the prover of [Rattle](https://github.com/anthropics/rattle), that
they do what a written contract says for every input. That is not a proof that tarae has no bugs. This page says which
functions, what the contracts promise, and what is taken for granted.

The proofs are of the code in `crates/`, not of a copy: `tools/prove.py` takes each function's body from there and puts
the contract from `proof/` in front of it. If the code changes so that a contract no longer holds, the next run refuses
it. `.github/workflows/proofs.yml` runs all of it on every push that touches the code or the proofs.

## Proved

A proof of a function also means that it doesn't panic: no index out of range, no overflow, no failed `unwrap`.

| Code | What holds for every input |
|---|---|
| `wire::frame` | appends the kind, the length in four bytes and the payload, and leaves what was in the buffer |
| `wire::parse` | a buffer that starts with a whole frame gives that frame and its length; one that doesn't is "not yet" or, only for an announced length above 1 MiB, an error; what it returns is always really there |
| `Inbox`, all of it: what a keeper or the daemon has heard | the frames that go out are those that the bytes are made of, each once, whole and in order, in whatever pieces the bytes arrive and whenever somebody asks: `same_frames` in `proof/wire/proofs/Pieces.antt` says that the same bytes can't be other frames. That a keeper obeys each frame that it is given is tested, not proved |
| `Held`, all of it: the input that a keeper has | it goes to the program once and in order, however little the terminal takes at a time, and what the daemon is told of it adds up: what is told and what is unsaid is what is gone, and less than 32 KiB is unsaid |
| How a daemon and a keeper count (`proof/held/proofs/Count.antt`) | a model of one connection, not code: if each side counts as it should, the daemon never takes less for unread than there is, also after it connected anew, and once it has heard everything at most 32 KiB too much. The keeper's counting (`Held`) and the daemon's (`Unread`) are proved to be those of the model; that `Link` and the keeper call them at the right moments was read |
| `Spec::encode`, `Spec::decode` | the keeper is started with exactly what the daemon wrote: decoding an encoded `Spec` gives it back, all its fields, arguments and variables. No bytes make `decode` panic. That it refuses every damaged one is tested, not proved |
| `Spec::forget_environment` | of the environment only the variables `HOME` and `CLAUDE_CONFIG_DIR` stay, by the names written out in `proof/wire/specs/Lib.antt`; nothing else of the `Spec` changes. That the daemon calls it before it writes a record is tested, not proved |
| `Layout::geometry` | what it accepts is a valid layout, in which the header, both checkpoint slots and the ring don't overlap and lie inside the mapping; it refuses only invalid ones |
| `place::floor` | from that position on, no other position up to the claim has the same place in the ring |
| `place::readable` | how much may be read at a position, and `Lapped` exactly when it was overwritten |
| `place::place` | the one or two pieces of a write or a read lie inside the ring; after the write the ring holds the last bytes of the history; a read gives that slice of the history, in order |
| `place::newer_slot`, `slot_to_write` | a checkpoint is never written over the slot that a reader takes; a write that dies half way leaves the older one in force, and a complete one is the newest |
| `checksum`, over a checkpoint | it is a function of the sequence number, the position, the length and the payload's words of 8 bytes, the last one filled up with zeros. If a single one of those words is wrong, wherever it is, or only the sequence number or only the position, the sum is always another one. More than one wrong word, or a wrong length, is only very likely to be found |
| `ChildState::to_words`, `from_words` | what the keeper writes about its program is read back as the same state, for every pid, exit code and signal, also those below 0. That the two words are stored and loaded in the right order was read, not proved |
| `QueryFilter`, all of it: what a person who attached sees of the output | everything passes, each byte once and in order, except what may be a question to the terminal: ENQ, `ESC Z`, and whole control sequences and strings. In the place of one of those there is nothing or `ESC \`. What is held back until it is known is never more than 4 KiB and an ESC. Which sequences are questions is not part of the contract. That none gets through which tarae answers itself is tested with random output, not proved, and does not hold if a program writes control characters or bytes that aren't ASCII into the middle of the question |
| `Draft`, all of it: whether a person has something half-written | text typed is a draft, and Enter and Ctrl-C end it. Once it isn't sure how much there is, deleting takes nothing away. In a paste they are text like all others, and only `ESC [ 201 ~` ends the paste, in whatever pieces it arrives: `in_pieces` and `only_its_end` in `proof/draft/proofs/Pastes.antt`. Of a sequence at most 64 bytes are kept. Where a paste begins, that deleting as much as was typed ends the draft, what the keys spelled the kitty way mean, and that other input may be cut anywhere is tested, not proved |
| `Processes::of`, `below`: which processes are below a program | for any table, also one with circles, with a number twice or without the program itself, it ends and gives exactly the numbers that can be reached from the program by the parents, each once and never the program's own. Of two entries with one number it isn't said which is given. That only `of` makes a `Processes` was read, not proved. That the table is what the OS has is tested, not proved |
| `parse_stat`, `after_name`: a line of Linux's `/proc/<pid>/stat` | whatever bytes a program has as its name, also `)`, spaces, digits and half a character, the parent and the start are the second and the twentieth word after the last `)`. There is no answer exactly if there is no `)`, what follows isn't UTF-8, or one of the two words is missing or no number that fits. That Linux writes no `)` after the name is assumed |
| `detach_key`, `find_detach` and what they call | the key that leaves a session is a control byte, never tab, line feed, Enter or escape. It is found at the first place outside of a paste where it stands, as its byte or in one of the two longer spellings of `proof/attach/specs/Lib.antt`, and nowhere else. The longer spelling of kitty's protocol counts with Ctrl alone, whether or not Caps Lock or Num Lock is on, and with no other modifier. Nothing between `ESC [ 200 ~` and `ESC [ 201 ~` leaves, in whatever pieces the paste arrives: `in_pieces` and `nothing_in_a_paste` in `proof/attach/proofs/Pastes.antt`. A longer spelling that a read cuts in two is not found. That the keyboard's loop keeps the state between reads was read, not proved |
| `loan::Report`, all of it: whether a person did something | what a terminal sent counts as a person's doing exactly if it is not a row of reports that a terminal makes by itself: focus, dark or light, and the mouse moving, of which the last may be cut off. Where the reads cut the stream makes no difference: `in_pieces` in `proof/loan/proofs/Pieces.antt`. The exception is a read that ends with ESC or `ESC [`: it counts at once, as ESC is a key, and if a report was cut there, that is wrong. A use is never missed, wherever the cuts are. That the daemon keeps one `Report` for each connection was read, not proved |
| `Loan::whose`, `joins`, `leaves` | a client is told that it has the size, that another has, or that nobody borrowed it, as it is; each client's number is higher than all before it, and only the one that leaves is taken out. That a change of the size is told to the others is tested, not proved |
| `Behind`, all of it: what a program wrote faster than its screen could be drawn | each byte that it gives is the one that was written at that position, and it gives none exactly when it has none there or there is no room; at most 16 MiB and one buffer are kept. While the program is far ahead, only what is more than half a ring before the screen is dropped, and copying stops only when that much is kept, all that was there is copied, or the next byte has been overwritten. This rests on what the ring's reader promises, see below |
| `session::bracketed`: a text on its way in as a paste | no text can close its own bracket: what goes in is `ESC [ 200 ~`, a body and `ESC [ 201 ~`, and that end is nowhere but at the very end. There is no line feed in it. With CR for each LF and CR LF, a text that doesn't hold that end goes in whole and otherwise unchanged. What is left of one that does hold it is tested, not proved |
| `key_bytes` | a key's name, in large or small letters, gives the bytes of the table in `proof/keys/specs/Lib.antt` and never none at all; `ctrl-` and a letter is one byte from 1 to 26; a name that isn't there is refused |
| `mouse_report` | a program that reads the report the way it asked for (SGR, bytes, or UTF-8) gets exactly this cell and button, and whether it was let go; the older two say a release only as button 3. There is no report exactly when they can't say the cell: past 222, or 2014 with UTF-8, counted from 0 |
| `session::decode_checkpoint` | gives exactly the two sizes and all the bytes after them, and refuses only what is too short or has a size of zero |
| `ModeLatch::feed` and what it calls | the modes after any bytes are those of the table in `proof/modes/specs/Lib.antt`, applied byte by byte: so it makes no difference where the output is cut into pieces |
| `Tokenizer::next` and what it calls, in tarae-vt | no output of a program makes it panic, and it keeps at most 16 KiB of an OSC. It gives the first token of the table in `proof/token/specs/Lib.antt`, applied byte by byte, and says how many bytes that took: so it makes no difference where the output is cut into pieces |
| `unheard` and what it calls, in tarae-vt | what is passed over before the tokenizer is only text and whole sequences `ESC [ [0-9:;]* m`, and as much of that as there is. By the table of the tokenizer nothing else is lost: `nothing_is_lost` in `proof/token/proofs/Colours.antt` says that whatever comes after it gives the same tokens as if it had been read. That `feed` calls it only outside of a sequence was read, not proved |
| `StatusTable::osc_7501` and what it calls, in tarae-vt | a report of OSC 7501 is read exactly: it is the query, a clear, the state of a task with these fields, or nothing, and never two of them: `one_report` in `proof/report/proofs/Exact.antt`. One that is discarded changes nothing. A clear removes exactly a record and those beneath it. A task's state replaces its record whole, and at most one other goes, the least recently updated, if there were 256. A table never has more, nor an id that is none. A text in base64 is what the letters stand for: nothing if a byte is no letter, a letter is left over or there are more than two `=`; a field gives it exactly if it is UTF-8, not too long and without control characters. That a sound table is sound after `aggregate` and `restore` is proved of copies of what `proof/status` says the two do |
| the rest of `StatusTable`, in tarae-vt | what a hook reported counts before what the program says, and that before the shell's marks. Of the program's tasks the first that is blocked decides, then the first that works, then the first that failed, then the root, then the first that is done. `aggregate` gives that state, what the deciding record says with it, the app of its nearest ancestor that named one, and every task. A new prompt removes exactly what was working or blocked, and a reset all but what was reported. What `aggregate` gave comes back whole after `restore`: `comes_back` in `proof/status/proofs/Checkpoints.antt`. |
| `ScanState::token` and what it calls, in tarae-vt | bytes that are only replayed are never answered: for them it adds no reply and no report of OSC 7577 to the effects, and asks the core for nothing that would be answered. Effects are only added, never taken back, and at most 64 titles are kept. What the replies say, and that live bytes get one, is tested, not proved. That `Terminal::feed` adds no reply to what is replayed was read and is tested. What the status table does with a report is left open here, and proved in `proof/report` |
| `scan::split`, `path_of`, `percent_decoded` | a text is cut at its first `;`. What is taken for the path of a URL begins with a slash and is all of the text, or what follows `://` and the host. Each `%` with two hex digits is one byte, and all else stays. That a path is refused only if it is none is not proved |
| `Table`, all of it but `keys`, `values`, `iter_mut` and the conversions, in tarae-vt | its keys are always in order, each once, whatever type they have. `get`, `get_mut` and `contains_key` find a key exactly if it is there; `insert`, `remove` and `of` change the entry of that key and no other; `retain` keeps exactly what it is told to, in order; `iter` gives every entry in the order of the keys. All of this ends and never panics, but for a panic of what `retain` calls |
| `lists::keep`, in tarae-vt | it does what the library's `Vec::retain` promises: the closure is asked about each item once, in order, and exactly those stay for which it said yes, in the order they had. The crates that use it have a stand-in with the same contract |
| `to_base64`, in tarae-vt | what is written is the base64 of the bytes as RFC 4648 has it. What was written is read back as it was, by what `proof/report` proves of reading: `comes_back` in `proof/base64/proofs/Back.antt`. That a checkpoint puts the message in and takes it out at the right places is tested, not proved |
| `send_data`, in tarae-vt: how a snapshot sends the bytes of a picture | what the commands carry is together exactly the base64 of the bytes. Each has 4096 characters of it but the last, which has at most as many, and all say that more follows but the last. There is always at least one, also for no bytes, and each is ended. Nothing in a payload can end it: `plain` in `proof/base64/proofs/Sending.antt`. The keys before it, with the format, the size and the number, are tested, not proved |
| `snapshot::build` and what it calls, in tarae-vt: what a client is sent to draw a screen again | it always ends and doesn't panic, whatever the sizes, the number of rows and the places of the cursors are. What it writes is, from the first byte to the last, characters that are no controls, NUL, LF, CR, SI, and whole sequences of the few kinds in `proof/snapshot/specs/Lib.antt` (`step`): so nothing in a cell, a title or a link can start a sequence, end one or cut one short, and none of the kinds is a query to the terminal, but that a picture's command isn't one was only read. This holds for a dump whose cells, title and links have no control characters, and whose links have no `;` in their `id`, see below; `build` doesn't look for them itself. That it draws the right screen is tested, not proved |
| `snapshot::color`, `pen`, `goto`, `designate`, `kitty_keyboard`, `private_mode`, `link` | each writes exactly the sequence in `proof/snapshot/specs/Lib.antt`: nothing for a pen that the terminal already has, a link that is open or a mode that is as it should be, and for any other pen `0` first and then every attribute, so what came before makes no difference |
| `scan::without_controls` | of a title all control characters are left out, also DEL and U+0080 to U+009F, and nothing else |
| `within`, in tarae-vt: which part of a picture is shown | it is never empty and never reaches outside, whatever the calculation before it gives, and it is the part that was asked for if that is one. That calculation is with floats, and is tested, not proved |
| `incomplete_utf8_tail`, in tarae-vt | it is not 0 exactly if the last one, two or three bytes begin a character that more bytes can finish, and then it says how many. So where it gives 0, text in UTF-8 is cut between two characters: `cut_between` in `proof/cuts/proofs/Characters.antt`. That `feed` keeps the last three bytes was read, not proved |
| `dark_report`, `dark_in_report`, in tarae-vt | the two reports are `ESC [ ? 997 ; 1 n` for dark and `ESC [ ? 997 ; 2 n` for light, and exactly these two are read, each as what it says |
| `mode_value`, `size`, in tarae-vt | a program that asks for a mode by its number gets what that mode is, by the table in `proof/cuts/specs/Lib.antt`, or that there is none. A terminal has at least two columns and one row, and otherwise the size that was asked for |
| `json::parse` and what it calls | it gives a value exactly if the text is one value of JSON with space around it, with at most 127 arrays and objects within one another, and the value is what the text says: items in their order, and of entries with the same key the last one. Anything else is an error; what the error says is not stated. No text makes it panic. Its scanners also always end. That the parser itself ends is not proved, see below |
| `Parser::string`, `escape`, `unicode`, `hex4` | a string that the parser accepts is JSON's, and what it gives is that string's text: each byte as itself, each escape as its character, two halves of a surrogate pair as one. All four refuse only what is none |
| `json::write_string` | what it writes is a string of JSON that stands for exactly this text, whatever comes after it, and there is no control character in it: no byte below 0x20, so no line feed and no ESC, no DEL, and none of U+0080 to U+009F, of which some terminals take U+009B for the start of a sequence. It gives no error of its own. What is added is only said for a formatter without options, as `{}` gives it. That the rest of the writer puts commas, brackets and keys at the right places is tested, not proved |
| `Queue`, all of it: what waits for the keeper's socket | what is still to be sent is exactly what was pushed, in order, without what was sent: nothing is lost, doubled or moved, however little the socket takes at a time. Only a size of the terminal is taken back, whole and before any of it is sent, and the count of the bytes that wait is right. Input goes in as frames of `INPUT` that together hold exactly its bytes, in order, each of them no longer than a keeper accepts. That `Link` calls it as it should is tested, not proved |
| `wire::order`, `sizes`, `count`: what is inside of the frames between the daemon and a keeper | a size, with or without pixels, a signal, also a negative one, and a count are read as they were written. A keeper ignores a kind that it doesn't know and a size or signal of another length, and nothing else. That `Link` and the keeper call these as they should is tested, not proved |
| `pixels_to_set` in the keeper | after the two frames of a size in pixels the terminal has both the cells and the pixels, whatever it had before; a plain size other than the one remembered sets the pixels to 0; the cells are right after each: `proof/talk/proofs/Told.antt`, a model of the terminal in which setting a size doesn't fail |
| `queue::has_room`, `limit` | input is let in as a whole or not at all, and only while less than 16 MiB wait with it; after a paste that was let in there is still room for a key |
| `Parser::number` and what it calls | what it accepts is a number of JSON, and what it gives is worth what the text says: an integer from -2^63 to 2^64 - 1 is exact, but for -0, and anything else is the finite `f64` that is nearest. It refuses only what is none, or is too large for a finite `f64` |
| `resume::read` and what it calls | no report of OSC 7577 makes it panic, and it always ends. What it accepts ends in the SHA-256 of what stands before it and the token, is at most a minute old or ahead, and names one process, once. A command from it has at most `MAX_ARGUMENTS` words without control characters, and starts with an absolute path or a name that is no option; a report never both sets and clears one. `sha256` is the hash of FIPS 180-4, as `proof/shared/Sha256.antt` writes it down. That nothing is refused that the protocol allows, and that unknown needs are, is tested, not proved |

Each of them was also broken on purpose, in 693 places altogether that `proof/*/broken` lists, and the proof of the
broken code was refused each time: a contract that says nothing would have let it pass.

## Assumed

- **The standard library's contracts.** The proofs use what Rattle's `core`, `alloc` and `std` promise. Whether their
  code keeps that is proved in Rattle's repository, and not checked again here.
- **The prover**, and the port of it to Apple silicon, which isn't Anthropic's.
- **The machine**: that there is enough memory and stack. A proof doesn't count either.
- **The compiler.** What `cargo install` makes comes from rustc, and the builds with Rattle are `--unproved`. The proof is about the
  source.
- **What a caller has to keep to**, where a contract says `requires`. The callers have no proof yet and were read
  instead: a payload is at most 1 MiB, no path, argument or variable of a `Spec` is 4 GiB long, the size of the ring is a power of two and its mask one less (which `geometry`
  establishes), the two checkpoints' sequence numbers differ and are below 2^63,
  no frame that is pushed is empty, fewer than 2^64 - 1 clients join in the life of a daemon, a mouse button is below 96, the part of a picture that is shown has at least one pixel each way (which yeoul's `source` sees to), the key that leaves is below 32 (which `detach_key` establishes), and a socket or a
  terminal says that it took no more than it was given, what a keeper holds stays below 4 GiB, no program writes 2^63 bytes, and none sends 2^64 - 1 reports of OSC 7501.
- **That the newest complete checkpoint is also intact.** Which slot to write is decided by the sequence numbers alone,
  while a reader also checks a checksum. If a machine that lost power left the newest slot with a complete number and
  wrong contents, the next checkpoint goes over the older, good one.
- **What the emulator's library gives to a snapshot.** Its colours, attributes and character sets are written out in
  `proof/snapshot/lib.rt.in` as they are there. That a cell has no control character, a row's first cell isn't the
  second half of a character, and a row whose last column a wide character left free has a column was read in the
  library, and is tested with some input. `core.rs`, which makes the dump, was read: the runs of a row end between two
  characters, and a region's first row is below 65535. That a row has no more numbers of links than cells was read there
  too, and in `link.rs` that it leaves out a link with a control character, or with a `:` or `;` in its `id`, which is
  also tested. That the title of a dump is what `without_controls` made was read in `scan.rs`. What `picture.rs` writes
  was read too: for `build` there is a stand-in, whose text is of the kinds named above.
- **What the ring's reader gives to `Behind`.** `proof/behind` has a stand-in for `Reader` with a contract: what it reads are
  the bytes written at that position, it reads nothing only at the head or without room, it refuses only what was
  overwritten, and the head never goes back. That the real one keeps to it was read in `ring.rs`, not proved.
- **Everything about memory that two processes share**: the order of loads and stores in `ring.rs`, the fences, that
  there is one writer, and the copying in `mem.rs`. The proofs are about which bytes are written and read, not about
  when another process sees them. For that there are the tests in `tarae-ring/tests`, with two processes, and the
  reasoning in the comments of `ring.rs`.

## Tested, not proved

What the writer makes of numbers, arrays and objects (against `serde_json`, with random and broken input), what the scanner's
replies say and which titles, folders and notifications it gives, that a checkpoint brings back what a program and its shell had said (random reports), that a snapshot draws the right screen, and the decisions of the keeper, the daemon and the link between them.

## What stands in the way

- **That the JSON parser ends.** It drops what it has read when the text turns out wrong. Of an array that is known to end.
  Of an object it isn't: the derived drop of `Table`, which has a `Model`, asks that dropping any value ends, and not only
  those in the table. The parser is `#[partial]` for that.

## Running it

```sh
python3 tools/prove.py              # everything in proof/
python3 tools/prove.py ring         # one of wire, ring, modes, json, token, resume, status, queue, held, filter, draft, paste, behind, talk, loan, attach, keys, base64, report, lists, table, scan, procs, cuts, snapshot
python3 tools/prove.py --broken     # breaks the code and expects a refusal
```

It needs an Apple silicon Mac and a compiler of [punnerud/rattle-macos](https://github.com/punnerud/rattle-macos)
(release 2026-12-22b); the head of `tools/prove.py` says where it looks for it. On an M4 Pro one crate takes 6 to 54
seconds and at most 1.5 GB of memory once the library has been checked. The first run checks the library's contracts too, and
took six minutes and 3.7 GB.
