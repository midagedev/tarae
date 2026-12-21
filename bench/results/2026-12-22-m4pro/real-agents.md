# Did the prompt get submitted?

2026-12-22, Apple M4 Pro, macOS 27.2; tmux 3.6a, Claude Code 2.1.354, Codex 0.177.4. Five trials per row, ten at a
time, each with a fresh agent and a fresh configuration.

```sh
bench/real-agents/submit.py --tarae PATH --trials 5 --jobs 10 --agents claude     # then: --agents codex
```

A trial counts as submitted when the **whole** prompt arrives at the model endpoint the agent was pointed at. That
endpoint is the script itself: it answers every request with an error, so no model is called. The short prompt is
one line of 40 characters. The long one is 19 lines, about 1,500 characters. "ready" is six seconds after the
agent was started, "at once" is immediately after.

The four ways:

- **send-keys**: `tmux send-keys -t S "$PROMPT" Enter`
- **send-keys, 0.5 s, Enter**: `send-keys -l "$PROMPT"`, a sleep, `send-keys Enter`
- **paste-buffer -p, 0.5 s, Enter**: the prompt as a bracketed paste, a sleep, Enter. The careful way in tmux.
- **tarae**: `tarae send S "$PROMPT"`

| agent | sent | prompt | how | submitted | the sender was told it worked, and it had not |
|---|---|---|---|---|---|
| claude | ready | short | send-keys | 5/5 | 0 |
| claude | ready | short | send-keys, 0.5 s, Enter | 5/5 | 0 |
| claude | ready | short | paste-buffer -p, 0.5 s, Enter | 5/5 | 0 |
| claude | ready | short | tarae | 5/5 | 0 |
| claude | ready | long | send-keys | 0/5 | 5 |
| claude | ready | long | send-keys, 0.5 s, Enter | 1/5 | 4 |
| claude | ready | long | paste-buffer -p, 0.5 s, Enter | 5/5 | 0 |
| claude | ready | long | tarae | 5/5 | 0 |
| claude | at once | long | send-keys | 0/5 | 5 |
| claude | at once | long | send-keys, 0.5 s, Enter | 3/5 | 2 |
| claude | at once | long | paste-buffer -p, 0.5 s, Enter | 2/5 | 3 |
| claude | at once | long | tarae | 5/5 | 0 |
| codex | ready | short | send-keys | 0/5 | 5 |
| codex | ready | short | send-keys, 0.5 s, Enter | 5/5 | 0 |
| codex | ready | short | paste-buffer -p, 0.5 s, Enter | 5/5 | 0 |
| codex | ready | short | tarae | 5/5 | 0 |
| codex | ready | long | send-keys | 0/5 | 5 |
| codex | ready | long | send-keys, 0.5 s, Enter | 0/5 | 5 |
| codex | ready | long | paste-buffer -p, 0.5 s, Enter | 5/5 | 0 |
| codex | ready | long | tarae | 5/5 | 0 |
| codex | at once | long | send-keys | 0/5 | 5 |
| codex | at once | long | send-keys, 0.5 s, Enter | 4/5 | 1 |
| codex | at once | long | paste-buffer -p, 0.5 s, Enter | 2/5 | 3 |
| codex | at once | long | tarae | 5/5 | 0 |

## Reading it

- A prompt with line breaks in it, typed with `send-keys` into an agent that is ready, was submitted whole once in
  twenty trials (and not at all in the three runs before this one): each
  line break is an Enter of its own, and what follows it is lost, split or left in the box. Every one of those
  commands exited 0.
- `send-keys … Enter` failed with Codex even for one short line: the Enter arrives in the same burst as the text
  and is taken as part of a paste.
- A bracketed paste with a sleep before Enter works once the agent is up. If you stay on tmux, do that.
- Sent at once, the tmux rows are a race against the agent's start, and a race gives a different number each time:
  over four runs the same day Claude Code gave 5/5, 1/5, 4/5 and 3/5 with `send-keys`, 0.5 s, Enter, and 4/5, 4/5,
  1/5 and 2/5 with `paste-buffer`. The table is the last run; tarae had 30 of 30 in each.
  Five trials show that the race exists, not how often it is lost.
- tarae's rows have no sleep in them. `send` exits 0 only after it saw the submit taken, which is why its last
  column can be zero without the third being full.

This says nothing about other versions of these agents, longer prompts, images, or a slow remote connection.
