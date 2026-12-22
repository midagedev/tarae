#!/bin/bash
# The fix/llvm-c-abi branch of midagedev/rattle-macos: its test with the old and the new lowering, and the proof route.
set -u
P=$PWD/rattle/ports
T=$(mktemp -d); cd "$T"
brew install punnerud/rattle/rattle-macos > brew.log 2>&1 || tail -5 brew.log
git clone -q --depth 2 -b fix/llvm-c-abi --filter=blob:none --sparse https://github.com/midagedev/rattle-macos src
git -C src sparse-checkout set rattle antt/lib antt/port antt/third_party x86-model; git -C src log -1 --format='branch %H'
export RATTLE_BIN=$(brew --prefix)/opt/rattle-macos/bin/rattle; V=$T/src/rattle
H=$V/tests/rattle-mac; cp "$P"/c-cases/* $H/llvm-c/ 2>/dev/null
# Each defect alone, through the functions of the new test.
sed '/^cat > "\$work\/expected"/,$d' $H/llvm-c.sh > $H/cases.sh
cat >> $H/cases.sh <<'END'
for n in narrow unnamed callback pointer struct; do
  if build $n; then rc=0; out=$("$work/$n-llvm" 2>&1) || rc=$?; r="exit $rc, prints '$out'"
  else r="build fails: $(grep -aE 'error:|Unsupported|No such file' "$work/$n-llvm.log" | tail -1 | cut -c1-150)"; fi
  echo "RESULT case $n: baseline '$("$work/$n" 2>&1)'; LLVM $r"
done
END
case $1 in
  new) want=0; bash $H/cases.sh $T/c 2>&1 | grep RESULT; bash $H/llvm-c.sh $T/w > o.txt 2>&1; rc=$? ;;
  old) want=1; git -C src checkout -q HEAD~1 -- rattle/tools/variant-b-llvm/mir2ll.py
    bash $H/cases.sh $T/c 2>&1 | grep RESULT; bash $H/llvm-c.sh $T/w > o.txt 2>&1; rc=$? ;;
  prove) want=0; bash $H/prove-llvm.sh $T/w > o.txt 2>&1; rc=$? ;;
esac
tail -25 o.txt | cut -c1-260; echo "RESULT $1 rc=$rc (want $want)"; [ $rc = $want ]
