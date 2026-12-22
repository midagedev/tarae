#!/bin/bash
# --unproved-o3 as merged in punnerud/rattle-macos: its tests, and two programs of this repository.
set -u
P=$PWD/rattle/probe
T=$(mktemp -d); cd "$T"
brew install punnerud/rattle/rattle-macos > brew.log 2>&1 || tail -5 brew.log
git init -q src; git -C src remote add origin https://github.com/punnerud/rattle-macos
git -C src sparse-checkout set rattle antt/lib antt/port antt/third_party x86-model
git -C src fetch -q --depth 1 --filter=blob:none origin 23577955fee5 2>/dev/null || git -C src fetch -q --depth 1 --filter=blob:none origin main
git -C src checkout -q FETCH_HEAD; git -C src log -1 --format='RESULT source %H'
export RATTLE_BIN=$(brew --prefix)/opt/rattle-macos/bin/rattle; V=$T/src/rattle
B=$V/tools/rattle-mac/build.sh
if [ "$1" != programs ]; then
  bash $V/tests/rattle-mac/$1.sh $T/w > o.txt 2>&1; rc=$?
  tail -25 o.txt | cut -c1-260; echo "RESULT $1 rc=$rc"; exit $rc
fi
bad=0
for p in bench pty; do for m in baseline unproved-o3; do
  o=; [ $m = baseline ] || o=--unproved-o3
  s=$SECONDS
  if bash $B $P/$p.crates -o $T/$p-$m $o > $p-$m.log 2>&1; then echo "RESULT build $p $m $((SECONDS-s)) s"; grep -E "phase|unproved:" $p-$m.log | cut -c1-200
  else bad=1; echo "RESULT build $p $m FAILED"; tail -15 $p-$m.log | cut -c1-300; continue; fi
  for i in 1 2 3; do r=0; out=$($T/$p-$m 2>&1) || r=$?; echo "RESULT run $p $m exit $r: $(echo "$out" | tr '\n' '|' | cut -c1-200)"; [ $r = 0 ] || bad=1; done
done; done
rustc -O --edition 2024 $P/bench.rs -o r && for i in 1 2 3; do echo "RESULT run bench rustc -O: $(./r | tr '\n' '|')"; done
rustc -O -C overflow-checks=on --edition 2024 $P/bench.rs -o r2 && for i in 1 2 3; do echo "RESULT run bench rustc -O checked: $(./r2 | tr '\n' '|')"; done
exit $bad
