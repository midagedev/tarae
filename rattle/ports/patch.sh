#!/bin/bash
# The unproved-o3 branch of midagedev/rattle-macos, one ARM per runner.
set -u
P=$PWD/rattle/probe; T=$(mktemp -d); cd "$T"
brew install punnerud/rattle/rattle-macos > brew.log 2>&1 || tail -5 brew.log
git clone -q --depth 2 -b unproved-o3 --filter=blob:none --sparse https://github.com/midagedev/rattle-macos src
git -C src sparse-checkout set rattle antt/lib antt/port antt/third_party x86-model; git -C src log -1 --format='branch %H'
export RATTLE_BIN=$(brew --prefix)/opt/rattle-macos/bin/rattle; V=$T/src/rattle
case $1 in
  test) bash $V/tests/rattle-mac/unproved-o3.sh $T/w; echo "RESULT new test rc=$?"; mkdir -p /tmp/mir; cp $T/w/*/optimized.build/llvm/*.mir $T/w/*/optimized.build/llvm/optimized.ll /tmp/mir/; for m in baseline optimized; do b=$(ls $T/w/*/$m); $b > o.txt 2> e.txt; echo "RESULT $m rc=$?"; sed "s/^/RESULT $m: /" o.txt e.txt; done
    lldb -b -o run -k "bt 12" -k "disassemble -c 12" -k quit $b 2>&1 | tail -45 | cut -c1-220 | sed 's/^/LOG /'
    grep -n "low_byte\|call_back\|@mix\|@many\|@getpid" $T/w/*/optimized.build/llvm/optimized.ll | cut -c1-300 | head -20 | sed 's/^/LOG /'; for f in $T/w/*/*.build/llvm.log $T/w/refused.log; do echo "LOG $f"; tail -25 $f | cut -c1-300 | sed 's/^/LOG /'; done
    bash $V/tools/rattle-mac/build.sh $P/../ports/narrow/n.crates -o n --unproved-o3 > n.log 2>&1; echo "RESULT narrow build rc=$?"; ./n | sed 's/^/RESULT narrow new: /'
    bash $V/tools/rattle-mac/build.sh $P/../ports/callback/c.crates -o c --unproved-o3 > c.log 2>&1; echo "RESULT callback build rc=$?"; ./c > c.txt 2>&1; echo "RESULT callback new rc=$? (want 42): $(cat c.txt)" ;;
  old-lowering) git -C src checkout -q HEAD~1 -- rattle/tools/variant-b-llvm/mir2ll.py
    for c in app struct; do bash $V/tools/rattle-mac/build.sh $V/tests/rattle-mac/unproved-o3/$c.crates -o $c --unproved-o3 > $c.log 2>&1; echo "RESULT old lowering $c build rc=$?"; [ -x $c ] && ./$c | sed "s/^/RESULT old lowering $c: /"; tail -25 $c.build/llvm.log | cut -c1-300 | sed 's/^/LOG /'; done
    bash $V/tools/rattle-mac/build.sh $P/../ports/narrow/n.crates -o n --unproved-o3 > n.log 2>&1; echo "RESULT narrow build rc=$?"; ./n | sed 's/^/RESULT narrow old: /'
    bash $V/tools/rattle-mac/build.sh $P/../ports/callback/c.crates -o c --unproved-o3 > c.log 2>&1; echo "RESULT callback build rc=$?"; ./c > c.txt 2>&1; echo "RESULT callback old rc=$? (want 42): $(cat c.txt)" ;;
  bench) for n in bench pty; do printf '%s %s std\n' $n $P/$n.rs > $n.crates
      for m in baseline unproved-o3; do f=(); [ $m = baseline ] || f=(--unproved-o3); s=$SECONDS
        bash $V/tools/rattle-mac/build.sh $n.crates -o $n-$m ${f[@]+"${f[@]}"} > $n-$m.log 2>&1; echo "RESULT $n $m build rc=$? $((SECONDS-s))s"; tail -3 $n-$m.log | cut -c1-250
        [ -x $n-$m ] && for i in 1 2 3; do echo "RESULT $n $m: $(./$n-$m 2>&1 | tail -2 | tr '\n' ' ')"; done; done; done
    printf 'pty %s std\n' $P/pty.rs > p.crates; bash $V/tools/rattle-mac/build.sh p.crates -o p --o3 > p.log 2>&1; echo "RESULT pty --o3 rc=$?"; tail -3 p.log | cut -c1-250 ;;
  regress) bash $V/tests/rattle-mac/prove-llvm.sh $T/w > r.log 2>&1; echo "RESULT prove-llvm.sh rc=$?"; tail -8 r.log | cut -c1-250
    git -C src checkout -q HEAD~1; bash $V/tests/rattle-mac/prove-llvm.sh $T/w0 > r0.log 2>&1; echo "RESULT prove-llvm.sh before the change rc=$?"; tail -8 r0.log | cut -c1-250 ;;
esac
exit 0
