#!/bin/bash
# bench and pty with punnerud/rattle-macos: baseline, --o3 as shipped, and its LLVM lowering on unproved MIR.
set -u
P=$PWD/rattle/probe; T=$(mktemp -d); cd "$T"
brew install punnerud/rattle/rattle-macos > brew.log 2>&1 || tail -5 brew.log
git clone -q --depth 1 --filter=blob:none --sparse https://github.com/punnerud/rattle-macos src
git -C src sparse-checkout set rattle antt/lib antt/port antt/third_party x86-model; git -C src log -1 --format='punnerud %H'
export RATTLE_BIN=$(brew --prefix)/opt/rattle-macos/bin/rattle; V=$T/src/rattle; B=$(brew --prefix)/opt/rattle-macos/share/rattle/rattle-lib-aarch64-macos
for n in bench pty; do printf '%s %s std\n' $n $P/$n.rs > $n.crates
  bash $V/tools/rattle-mac/build.sh $n.crates -o $n-shipped-o3 --o3 > $n-shipped.log 2>&1; echo "RESULT punnerud $n --o3 rc=$?"; tail -6 $n-shipped.log | cut -c1-300
  [ -x $n-shipped-o3 ] && for i in 1 2 3; do echo "RESULT punnerud $n --o3: $(./$n-shipped-o3 2>&1 | tail -2 | tr '\n' ' ')"; done
done
F=(--library-crates core,os,access,heap,global,alloc,std --target aarch64-macos); mirs=(); I=()
one() { "$RATTLE_BIN" mir "${F[@]}" --crate-name $1 ${I[@]+"${I[@]}"} --output $1.mir $2 > $1.mir.log 2>&1 || { echo "mir $1 failed"; head -c 600 $1.mir.log; }; }
for n in core os global access alloc heap std; do one $n $V/library/$n/src/lib.rt; mirs+=($n.mir)
  I+=(--interface $B/crates/$n/*/$n.interface --codegen-interface $B/crates/$n/*/$n.codegen-interface); done
for n in bench pty; do one $n $P/$n.rs; s=$SECONDS
  RT_CACHE=$T/rt MIR2LL_FLAGS=--strict bash $V/tools/variant-b-llvm/build.sh $T/$n-llvm macos-arm64 O3 "${mirs[@]}" $n.mir > $n-llvm.log 2>&1; echo "RESULT punnerud $n unproved-llvm rc=$? $((SECONDS-s))s"
  if [ -x $n-llvm ]; then for i in 1 2 3; do echo "RESULT punnerud $n unproved-llvm: $(./$n-llvm 2>&1 | tail -2 | tr '\n' ' ')"; done; else tail -8 $n-llvm.log | cut -c1-400; fi
done
exit 0
