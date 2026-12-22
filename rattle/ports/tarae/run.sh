#!/bin/bash
# Builds tarae for arm64 macOS with punnerud/rattle-macos's baseline backend and runs tarae's own tests on it.
set -u
P=$(cd "$(dirname "$0")" && pwd); T=$(cd "$(mktemp -d)" && pwd -P); cd "$T"
brew install punnerud/rattle/rattle-macos > brew.log 2>&1 || tail -5 brew.log
export RATTLE_BIN=$(brew --prefix)/opt/rattle-macos/bin/rattle
git clone -q --depth 1 -b arm64-macos --filter=blob:none --sparse https://github.com/punnerud/rattle-macos src
git -C src sparse-checkout set rattle antt/lib antt/port antt/third_party x86-model
git -C src log -1 --format='RESULT rattle-macos %H'
git clone -q --depth 1 https://github.com/midagedev/tarae t; git -C t log -1 --format='RESULT tarae %H'
rev=$(sed -n 's/^source = "git+.*yeoul?rev=[0-9a-f]*#\([0-9a-f]*\)"/\1/p' t/Cargo.lock)
git clone -q https://github.com/midagedev/yeoul y && git -C y checkout -q "$rev" && echo "RESULT yeoul $rev"
(cd t && cargo test --locked --no-run -p tarae > ../rustc.log 2>&1); echo "RESULT rustc tests built rc=$?"
cp -R t a; python3 -I "$P/adapt.py" "$T/a" || exit 1
clang -Wall -Werror -c "$P/shim.c" -o shim.o || exit 1
cat > tarae.crates <<C
shim c:$P/shim.c
yeoul y/src/lib.rs std
tarae_ring a/crates/tarae-ring/src/lib.rs std
tarae_vt a/crates/tarae-vt/src/lib.rs std yeoul
tarae a/crates/tarae/src/lib.rs std yeoul tarae_ring tarae_vt
main_program a/crates/tarae/src/main.rs std yeoul tarae_ring tarae_vt tarae
C
s=$SECONDS
/bin/bash src/rattle/tools/rattle-mac/build.sh "$T/tarae.crates" -o "$T/tarae" --jobs 3 > build.log 2>&1; rc=$?
echo "RESULT build rc=$rc $((SECONDS - s)) s"
if [ $rc != 0 ]; then tail -60 build.log | cut -c1-600; find tarae.build -name '*.log' -size +0 -exec sh -c 'echo "== $1"; tail -40 "$1" | cut -c1-600' _ {} \; | head -300; exit 1; fi
ls -l tarae; file tarae
export TARAE_HOME=$(mktemp -d /tmp/tarae-w.XXXX)
./tarae run -- sleep 60; echo "RESULT run rc=$?"; ./tarae daemon info; ./tarae daemon stop; unset TARAE_HOME
bad=0
for test in daemon keeper; do
  (cd t && TARAE_PROGRAM=$T/tarae cargo test --locked -p tarae --test $test -- --test-threads 2 > ../$test.log 2>&1); r=$?
  echo "RESULT $test.rs rc=$r: $(grep '^test result' $test.log)"; [ $r = 0 ] || { bad=1; grep -E "FAILED|panicked" -A3 $test.log | head -80; }
done
one=a_megabyte_typed_at_a_program_that_is_not_reading_yet_arrives_whole
rustc=$(ls t/target/debug/tarae)
for round in 1 2 3 4 5; do for side in rustc rattle; do
  program=$T/tarae; [ $side = rustc ] && program=$T/$rustc
  (cd t && time TARAE_PROGRAM=$program cargo test --locked -p tarae --test keeper -- $one) > one.log 2>&1 & job=$!
  if [ $round = 5 ]; then
    sleep 5
    for keeper in $(pgrep -f __keeper); do ps -o pid,pcpu,time,stat,command -p $keeper; sample $keeper 1 2>/dev/null | sed -n '/Call graph/,/Total number/p' | head -40; done
    ps -axo pid,pcpu,stat,command | grep -E "head -c|wc -c" | grep -v grep
  fi
  wait $job; echo "RESULT $round $side rc=$? $(grep '^real' one.log) $(grep -o 'ring holds.*' one.log)"
done; done
exit $bad
