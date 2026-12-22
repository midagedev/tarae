# Contributing

Bug reports, fixes and ideas are welcome, in English or Korean. Reports of agents that tarae wasn't tried with are the most useful.

## Contributions made with agents are welcome

Use a coding agent for the code, the issue or the pull request, as much as you like. tarae is for agents, and much of it is written by
them. Give yours this page to read first. The bar is the same as for any other change: it does what the description says, and the checks
below were really run.

## A bug

Say which agent and version, which system, and the commands with their output. Look through a screen or a history before you attach it:
it has whatever the agent showed.

## A change

- **A test that fails without it.** `crates/tarae/tests/` starts real daemons and real programs, so most behaviour can be shown there.
- **No telemetry and no network.** The daemon listens on a local socket only.
- **`send` never guesses.** If it can't tell that a prompt was submitted, it says so.
- **It also compiles with Rattle,** which CI checks for Linux. You don't need Rattle.

## Checks

    cargo test --workspace
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    bash scripts/scan.sh
