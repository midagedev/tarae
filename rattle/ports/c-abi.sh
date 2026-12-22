#!/bin/bash
# The fix/llvm-c-abi branch of midagedev/rattle-macos: its test with the old and the new lowering, and the proof route.
set -u
T=$(mktemp -d); cd "$T"
brew install punnerud/rattle/rattle-macos > brew.log 2>&1 || tail -5 brew.log
git clone -q --depth 2 -b fix/llvm-c-abi --filter=blob:none --sparse https://github.com/midagedev/rattle-macos src
git -C src sparse-checkout set rattle antt/lib antt/port antt/third_party x86-model; git -C src log -1 --format='branch %H'
export RATTLE_BIN=$(brew --prefix)/opt/rattle-macos/bin/rattle; V=$T/src/rattle
case $1 in
  new) want=0; bash $V/tests/rattle-mac/llvm-c.sh $T/w > o.txt 2>&1; rc=$? ;;
  old) want=1; git -C src checkout -q HEAD~1 -- rattle/tools/variant-b-llvm/mir2ll.py
    bash $V/tests/rattle-mac/llvm-c.sh $T/w > o.txt 2>&1; rc=$? ;;
  prove) want=0; bash $V/tests/rattle-mac/prove-llvm.sh $T/w > o.txt 2>&1; rc=$? ;;
esac
tail -25 o.txt | cut -c1-260; echo "RESULT $1 rc=$rc (want $want)"; [ $rc = $want ]
