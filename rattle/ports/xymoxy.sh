#!/bin/bash
# bench and pty with xymoxy/rattle v0.1.4: baseline and -O3.
set -u
P=$PWD/rattle/probe; T=$(mktemp -d); cd "$T"
git clone -q --depth 1 --branch v0.1.4-arm64-macos --filter=blob:none --sparse https://github.com/xymoxy/rattle src
git -C src sparse-checkout set rattle/library; git -C src log -1 --format='xymoxy %H'
curl -sSfLO https://github.com/xymoxy/rattle/releases/download/v0.1.4-arm64-macos/rattle-v0.1.4-arm64-macos.tar.gz
shasum -a 256 *.tar.gz; mkdir x; tar xzf *.tar.gz -C x; R=$(find x -type f -name rattle | head -1); chmod +x "$R"; R=$T/$R
L=$T/src/rattle/library
S=(--library-crates core,os,access,heap,global,alloc,std core=$L/core/src/lib.rt os=$L/os/src/lib.rt,core global=$L/global/src/lib.rt,core access=$L/access/src/lib.rt,core,os alloc=$L/alloc/src/lib.rt,core,global heap=$L/heap/src/lib.rt,core,os,access,alloc std=$L/std/src/lib.rt,core,os,access,heap,global,alloc)
D=core,os,access,heap,global,alloc,std
for n in bench pty; do for o in "" "-O3 --whole-program --no-fallback"; do
  t=$n-$([ -n "$o" ] && echo o3 || echo base); image=(); [ $n = pty ] && image=(--image /usr/lib/libSystem.B.dylib)
  s=$SECONDS; "$R" build --unproved --target arm64-macos $o ${image[@]+"${image[@]}"} --crate-name $n --output $t --threads 3 "${S[@]}" $n=$P/$n.rs,$D > $t.log 2>&1; echo "RESULT xymoxy $t build rc=$? $((SECONDS-s))s"
  if [ -x $t ]; then for i in 1 2 3; do echo "RESULT xymoxy $t: $(./$t 2>&1 | tail -2 | tr '\n' ' ') rc=${PIPESTATUS[0]}"; done; else head -c 1500 $t.log; fi
done; done
exit 0
