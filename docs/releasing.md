# Releasing

1. Set the versions: `tarae-vt` and `tarae-ring` in `Cargo.toml`, `tarae` in `crates/tarae/Cargo.toml`, which also names the two.
2. Say what is new in `docs/releases/vX.Y.Z.md`, by the version of `tarae`.
3. Push to `main`, and wait until the tests have passed.
4. `gh workflow run release.yml` tries it. `gh workflow run release.yml -f publish=true` publishes it, and makes the tag and the release.

It publishes only versions that aren't on crates.io yet, and nothing if the last run of a test on `main` failed or still runs. If it stops in the
middle, "Re-run failed jobs" goes on from there. A published version can't be replaced: a mistake takes the next number.

crates.io trusts `release.yml` of this repository, which is a setting of each of the three crates. So there is no token to keep.
