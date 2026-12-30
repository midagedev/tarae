---
name: tarae
description: Start, prompt, watch and stop other coding agents (Claude Code, Codex, any terminal program) in real terminals with the tarae command. Use instead of tmux send-keys and capture-pane when a prompt has to be known to have been submitted, or when you need to know that a turn has ended.
---

# Driving another agent with tarae

```sh
tarae run --label fix-login --cwd ~/src/app -- claude   # prints the session id; the program keeps running
tarae send --wait fix-login "Read issue 142 and propose a fix."
tarae read fix-login                                    # its screen, as text
tarae rm --force fix-login                              # stop it and forget it
```

- Send right after `run`. `send` waits until the program takes input; do not sleep first.
- Pass a long prompt on stdin: `tarae send fix-login < prompt.md`.
- Check the exit status of `send`:
  - 0: the submit was observed.
  - 3: it was not. Run `tarae read` and look before doing anything else; do not simply send again, the text may
    be sitting in the input box. `tarae keys fix-login enter` submits it.
  - 1 with code `blocked`: the program is at a permission prompt, a trust dialog or a menu, where Enter would
    choose an answer. `tarae read` it, then answer with `tarae keys fix-login down enter` and the like, but only
    if you were told you may answer it. Otherwise ask the person.
  - 1 with code `draft_present`: a person is writing in that session. Leave it to them.
  - 1 with code `draft_unknown`: a person may have left something half-written there. Your text would be sent together with
    it. `tarae read` it, and leave it to them unless the input box is empty; then `--force`.
  - 1 with code `input_full`: the program has stopped reading its input, and none of this was typed. `tarae read` it;
    `tarae kill` still works.
- `wait` exits 124 when its `--timeout` (milliseconds) passes. That is not a failure of the program.
- To follow several sessions, read `tarae events`: one JSON line per change. A line with `"settled":true` means
  that session has stopped working; `"state":"blocked"` means it is waiting for an answer.
- A person can look in on any session with `tarae attach fix-login` and leave with ctrl-].
