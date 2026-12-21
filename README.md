# tarae

A runtime that keeps terminal programs alive and lets other programs talk to them: start a coding agent in a real
terminal, put a prompt in its input box, know when it is working and when it is waiting, and come back to it later.

Early work. Nothing here is released yet.

`crates/tarae-bench` holds the measurement tools: a scripted model server (tongs' fake), a relay that timestamps
every byte crossing a terminal, and the harness that runs the same scenarios against tarae and the runtimes it is
compared with.
