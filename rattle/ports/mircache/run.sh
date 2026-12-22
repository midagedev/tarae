#!/bin/bash
# The store of the library's MIR in rattle-mac/build.sh --unproved-o3 (library-mir.patch), one ARM per runner:
#   run.sh time | std | links | global | compiler | same-time | killed | damaged | baseline | test NAME
# Lines that start with RESULT are the evidence; the exit status is 1 if a check fails.
set -u
ARM=$1 HERE=$(cd "$(dirname "$0")" && pwd) P=$PWD/rattle/probe BASE=2d82fa480
ALL="core os access global alloc heap std"
T=$(cd "$(mktemp -d)" && pwd -P); cd "$T" || exit 1
brew install punnerud/rattle/rattle-macos > brew.log 2>&1 || tail -5 brew.log
git init -q src; git -C src remote add origin https://github.com/punnerud/rattle-macos
git -C src sparse-checkout set rattle antt/lib antt/port antt/third_party x86-model
sha=$(git ls-remote https://github.com/punnerud/rattle-macos refs/heads/arm64-macos | cut -f 1)
case $sha in $BASE*) ;; *) echo "RESULT note: arm64-macos is at ${sha:0:9} now, not $BASE" ;; esac
git -C src fetch -q --depth 1 --filter=blob:none origin "$sha" && git -C src checkout -q FETCH_HEAD || exit 1
git -C src log -1 --format='RESULT source %H'
git -C src config user.name probe; git -C src config user.email probe@example.invalid
git -C src apply --index "$HERE/library-mir.patch" || { echo "RESULT FAIL the patch does not apply"; exit 1; }
export RATTLE_BIN=$(brew --prefix)/opt/rattle-macos/bin/rattle
V=$T/src/rattle B=$T/src/rattle/tools/rattle-mac/build.sh bad=0
echo "RESULT machine $(sysctl -n machdep.cpu.brand_string), $(sysctl -n hw.ncpu) CPUs, macOS $(sw_vers -productVersion), $(/bin/bash --version | awk 'NR==1{print $4}'), $(python3 --version)"
ok() { if [ "$1" = 0 ]; then echo "RESULT PASS $2"; else echo "RESULT FAIL $2"; bad=1; fi; }
# build NAME [OPTION...]: OUT is NAME/app, since a signature names its file; /bin/bash is macOS's 3.2
build() {
  local n=$1 rc=0; shift
  perl -e 'alarm shift; exec @ARGV' 2400 /bin/bash "$B" "$T/app.crates" -o "$T/$n/app" "$@" > "$n.log" 2>&1 || rc=$?
  echo "RESULT build $n rc=$rc: $(sed -nE 's/^rattle-mac: (phase [a-zA-Z0-9 ]+ [0-9.]+ s( \(from.*)?).*/\1/p' "$n.log" | tr '\n' ';') total $(sed -nE 's/.* in ([0-9.]+ s)$/\1/p' "$n.log" | tail -1)"
  [ $rc = 0 ] || { bad=1; tail -25 "$n.log" | cut -c1-300; }
  return $rc
}
kept() { # NAME CRATES: exactly these came from the store
  local got; got=$(sed -nE 's/.*phase mir .*\(from the store: (.*)\)$/\1/p' "$1.log"); [ "$got" = "$2" ]; ok $? "$1 took from the store: ${got:-?} (wanted: $2)"; }
same() { # A B: the MIR of every crate, the LLVM IR, the object and the executable
  local f d= n=0
  for f in "$T/$1"/app.build/llvm/*.mir "$T/$1/app.build/llvm/app.ll" "$T/$1/app.build/llvm/app.o" "$T/$1/app"; do
    n=$((n + 1)); cmp -s "$f" "$T/$2/${f#"$T/$1/"}" || d="$d ${f##*/}"; done
  [ -z "$d" ]; ok $? "$1 and $2 are the same, $n files${d:+; these differ:$d}"; }
fresh() { # NAME OPTION...: the same build as NAME with an empty store of MIR, compared with it
  local n=$1; shift; rm -rf "$S/mir.aside"; mv "$S/mir" "$S/mir.aside"; build "$n-fresh" "$@"; kept "$n-fresh" none; same "$n" "$n-fresh"; }
# The same tree without the patch, and so with the same paths; then with it again.
unpatch() { git -C src stash -q && [ ! -e "$V/tools/rattle-mac/library_mir.py" ] && ! grep -q library_mir "$B" || { echo "RESULT FAIL the patch is still there"; exit 1; }; }
patch_again() { git -C src stash pop -q --index && [ -e "$V/tools/rattle-mac/library_mir.py" ] || { echo "RESULT FAIL the patch did not come back"; exit 1; }; }
S=$T/store
printf 'app %s std\n' "$P/bench.rs" > app.crates
[ -f "$P/bench.rs" ] || cp "$P/bench.crates" app.crates
copy_library() { mkdir -p "$1"; cp -a "$V/library" "$1/"; }

case $ARM in
time)
  unpatch; build old --store "$S" --unproved-o3; build old2 --store "$S" --unproved-o3; patch_again
  [ ! -e "$S/mir" ]; ok $? "the build without the patch kept no MIR"; same old old2
  build cold --store "$S" --unproved-o3; kept cold none; same old cold
  build cold2 --store "$T/a second store" --unproved-o3; kept cold2 none; same cold cold2
  for i in 1 2 3; do build warm$i --store "$S" --unproved-o3; kept warm$i "$ALL"; same cold warm$i; done
  build warm4 --store "$T/a second store" --unproved-o3; kept warm4 "$ALL"; same cold warm4
  for n in old cold warm1; do echo "RESULT run $n: $("$n/app" 2>&1 | tr '\n' '|' | cut -c1-200)"; done
  echo "RESULT store: $(du -sh "$S" | cut -f 1), of which MIR $(du -sh "$S/mir" | cut -f 1)"
  # Where the time goes: each crate alone, then all the library at once, then with threads.
  each() { # LABEL WORD...: makes every crate's MIR as build.sh does
    local label=$1 n o d s all; shift; all=$(perl -MTime::HiRes=time -e 'print time')
    while read -r n root deps; do
      o=(); for d in $deps; do for k in interface codegen-interface; do o+=("--$k" "$(python3 "$V/tools/rattle-mac/crates.py" keys cold/app.build/last-build.json "$S" "$d" $k)"); done; done
      if [ "$label" = parallel ]; then "$RATTLE_BIN" mir --library-crates core,os,access,heap,global,alloc,std --crate-name "$n" --target aarch64-macos ${o[@]+"${o[@]}"} --output "$label.$n" "$root" &
      else s=$(perl -MTime::HiRes=time -e 'print time')
        "$RATTLE_BIN" mir --library-crates core,os,access,heap,global,alloc,std --crate-name "$n" --target aarch64-macos ${o[@]+"${o[@]}"} "$@" --output "$label.$n" "$root"
        echo "RESULT $label $n $(perl -MTime::HiRes=time -e "printf '%.1f', time - $s") s"; fi
      cmp_list="${cmp_list:-} $n"
    done < cold/app.build/rattle.crates
    wait; echo "RESULT $label total $(perl -MTime::HiRes=time -e "printf '%.1f', time - $all") s"
    d=; for n in $cmp_list; do cmp -s "$label.$n" "cold/app.build/llvm/$n.mir" || d="$d $n"; done; cmp_list=
    [ -z "$d" ]; ok $? "$label gives the same MIR${d:+, but for$d}"; }
  cmp_list=
  each alone; each threads3 --threads 3; each parallel ;;
std | links)
  copy_library "$T/one"; L="--store $S --library $T/one/library --unproved-o3"
  build tree --store "$S" --unproved-o3; kept tree none
  build first $L; kept first none                      # the same sources in another folder
  build second $L; kept second "$ALL"; same first second
  d=; for n in $ALL; do cmp -s tree/app.build/llvm/$n.mir first/app.build/llvm/$n.mir || d="$d $n"; done; echo "RESULT crates whose MIR depends on the library's path:${d:- none}"
  if [ "$ARM" = std ]; then f=one/library/std/src/lib.rt; else f=one/library/third_party/rust/std/src/vec.rt; [ -L one/library/std/src/vec.rt ]; ok $? "std's vec.rt is a link"; fi
  cp -p "$f" aside; printf '\npub fn library_mir_probe() -> u32 { 7 }\n' >> "$f"
  build changed $L; kept changed "core os access global alloc heap"; build changed2 $L; kept changed2 "$ALL"
  ! cmp -s first/app.build/llvm/std.mir changed/app.build/llvm/std.mir; ok $? "std's MIR is another one"; fresh changed $L
  cp -p aside "$f"; rm -rf "$S/mir"; mv "$S/mir.aside" "$S/mir"
  build back $L; kept back "$ALL"; same first back
  echo x > one/library/std/src/new_file.txt; build added $L; kept added "core os access global alloc heap"; rm one/library/std/src/new_file.txt ;;
global)
  copy_library "$T/one"; L="--store $S --library $T/one/library --unproved-o3"
  build first $L; kept first none
  printf '\n/// Added by a test, to change the interface.\npub const LIBRARY_MIR_PROBE: u32 = 1;\n' >> one/library/global/src/lib.rt
  build changed $L; kept changed "core os access heap"; fresh changed $L ;;
compiler)
  # Another compiler file that gives the same output; selfbuild makes the whole library again.
  build first --store "$S" --unproved-o3; kept first none
  printf '#!/bin/bash\nexec %s "$@"\n' "$RATTLE_BIN" > other-rattle; chmod +x other-rattle; export RATTLE_BIN=$T/other-rattle
  build other --store "$S" --unproved-o3 --jobs 3; kept other none
  build again --store "$S" --unproved-o3; kept again "$ALL"; same other again ;;
same-time)
  build first --store "$T/other store" --unproved-o3
  for i in 1 2 3; do build par$i --store "$S" --unproved-o3 > par$i.txt & done; wait; cat par?.txt
  ! grep -q 'rc=[^0]' par?.txt; ok $? "three builds at once"
  for i in 1 2 3; do same first par$i; done
  build after --store "$S" --unproved-o3; kept after "$ALL"; same first after
  [ -z "$(find "$S/mir" -name '*.tmp')" ]; ok $? "no leftovers" ;;
killed)
  build first --store "$S" --unproved-o3   # so selfbuild has nothing to do later, and the kill is in the MIR phase
  # With KILL-shell the compiler lives on, and may finish its entry before the next build looks.
  for how in KILL-all KILL-shell INT-all TERM-all; do
    rm -rf "$S/mir" killed
    perl -e '$SIG{INT} = "DEFAULT"; setpgrp; exec @ARGV' /bin/bash "$B" "$T/app.crates" -o "$T/killed/app" --store "$S" --unproved-o3 > killed.log 2>&1 &
    pid=$!; n=0
    until [ -e "$T/killed/app.build/llvm/std.mir.log" ] || [ $n = 1200 ]; do sleep 0.5; n=$((n + 1)); done
    sleep 2; if [ "${how#*-}" = all ]; then kill -"${how%-*}" -- -$pid; else kill -"${how%-*}" $pid; fi
    wait $pid; echo "RESULT $how: exit $?"
    ls "$S"/mir/std/*.mir > /dev/null 2>&1; none=$?; [ $how = KILL-shell ] || { [ $none != 0 ]; ok $? "$how: no entry for std"; }
    build after-$how --store "$S" --unproved-o3; [ $how = KILL-shell ] || kept after-$how "core os access global alloc heap"; same first after-$how
    sleep 5; build later-$how --store "$S" --unproved-o3; kept later-$how "$ALL"; same first later-$how
    echo "RESULT $how: $(find "$S/mir" -name '*.tmp' | wc -l | tr -d ' ') temporary files left"
  done ;;
damaged)
  build first --store "$S" --unproved-o3; e=$(ls "$S"/mir/std/*.mir); c=$(ls "$S"/mir/core/*.mir); cp "$e" good
  damage() { build "$1" --store "$S" --unproved-o3; kept "$1" "core os access global alloc heap"; same first "$1"; cmp -s good "$e"; ok $? "$1: the entry is whole again"; }
  dd if=good of="$e" bs=1000 count=700 2> /dev/null; damage cut
  : > "$e"; damage empty
  cp good "$e"; printf '\001' | dd of="$e" bs=1 seek=100000 conv=notrunc 2> /dev/null; damage one-byte
  cp "$c" "$e"; damage other-crate
  rm "$e"; damage missing ;;
baseline)
  # The other routes: the baseline's executable is the same with and without the patch, and keeps no MIR.
  build new --store "$S"; [ ! -e "$S/mir" ]; ok $? "the baseline keeps no MIR"
  build new2 --store "$S"; cmp -s new/app new2/app; echo "RESULT two baseline builds with the patch: cmp exit $?"
  unpatch; build old --store "$S"; patch_again
  cmp -s new/app old/app; ok $? "the baseline's executable is the same as without the patch"
  mkdir "with space"; /bin/bash "$B" app.crates -o "$T/with space/app" --store "$S" --unproved-o3 > space.log 2>&1; [ $? != 0 ] && grep -q 'without spaces' space.log; ok $? "a work folder with a space is still refused" ;;
test)
  case $2 in
    redundant-o3) # The part of redundant.sh that --unproved-o3 has a part in: brew's release has no Quick compiler
      t="$V/tests/rattle-mac"; sed -e 's/for mode in quick unproved-o3/for mode in unproved-o3/' -e '/^refuses "/d' "$t/redundant.sh" > "$t/redundant-o3.sh"
      ! grep -q 'in quick' "$t/redundant-o3.sh" || exit 1
      for n in 1 2; do bash "$t/redundant-o3.sh" "$T/w" > o.txt 2>&1; ok $? "redundant.sh, --unproved-o3 only, time $n"; tail -5 o.txt | cut -c1-260
        grep -h "phase mir" "$T"/w/*/*.log | sed 's/^/RESULT /' | cut -c1-160; done ;;
    library_mir_test) for p in /usr/bin/python3 "$(brew --prefix)"/bin/python3; do [ -x "$p" ] || continue; "$p" "$V/tests/rattle-mac/$2.py" > o.txt 2>&1; ok $? "$2 with $("$p" --version)"; grep -vE '^PASS' o.txt; done ;;
    *) bash "$V/tests/rattle-mac/$2.sh" "$T/w" > o.txt 2>&1; rc=$?; tail -30 o.txt | cut -c1-260
      if [ $rc = 0 ]; then ok 0 "$2.sh"; elif [ "$2" = unproved-o3 ]; then ok 1 "$2.sh"
      else unpatch; bash "$V/tests/rattle-mac/$2.sh" "$T/w0" > o0.txt 2>&1; rc0=$?; patch_again; tail -30 o0.txt | cut -c1-260
        [ $rc0 != 0 ]; ok $? "$2.sh fails here (exit $rc); without the patch: exit $rc0"; echo "RESULT note: compare the two outputs above"; fi ;;
  esac ;;
*) echo "no arm $ARM"; exit 2 ;;
esac
exit $bad
