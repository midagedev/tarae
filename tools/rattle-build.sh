#!/bin/bash
# rattle-build.sh OUT [OPTION]...: compiles tarae with Rattle, crate by crate and without proofs. The options are
# those of its `object` step, such as -O3.
#
# RATTLE_HOME is a prebuilt Rattle distribution with bin/, lib/ and toolchain/ (default: /opt/rattle). It runs on
# x86-64 Linux. TARAE_KEEPER_PROGRAM, if set, is the program that the daemon starts as its keeper.
#
# tarae calls C, so `rattle build` isn't enough: the system's linker makes an image of what Rattle imports from
# libc, and Rattle's linker adds the program to it.
set -euo pipefail
out=$1
shift
here=$(cd "$(dirname "$0")/.." && pwd)
home=${RATTLE_HOME:-/opt/rattle}
toolchain=$home/toolchain
setting() { sed -n "s/^$1=//p" "$toolchain/steps/layout"; }
library=$(setting LIBRARY)
built=$toolchain/root/$(setting BIN)/library
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The engine, at the commit that Cargo.lock has.
source=$(sed -n 's/^source = "git+\(.*yeoul\)?rev=[0-9a-f]*#\([0-9a-f]*\)"/\1 \2/p' "$here/Cargo.lock")
yeoul=$here/target/yeoul-${source#* }
if [ ! -d "$yeoul" ]; then
  git clone --quiet "${source% *}" "$work/yeoul"
  git -C "$work/yeoul" checkout --quiet "${source#* }"
  mkdir -p "$here/target"
  mv "$work/yeoul" "$yeoul"
fi

rattle() { "$home/bin/rattle" "$@"; }

# Everything below the crate that is compiled next.
below=() exports=() objects=()
add() { # add STEM
  below+=(--interface "$1.rti" --codegen-interface "$1.rtc")
  exports+=("$1.rtg")
  objects+=("$1.rto")
}
for it in ${library//,/ }; do add "$built/$it/$it"; done

compile() { # compile NAME ROOT [OPTION]...
  local name=$1 root=$2 started=$SECONDS
  shift 2
  local front=(--crate-name "$name" --library-crates "$library" "${below[@]}" "$@")
  rattle interface "${front[@]}" --output "$work/$name.rti" --codegen-output "$work/$name.rtc" "$root"
  rattle bodies "${front[@]}" --output "$work/$name.rtb" --export-output "$work/$name.rtg" "$root"
  rattle object --crate-name "$name" --library-crates "$library" --threads "$(nproc)" "${level[@]}" \
    --output "$work/$name.rto" "$work/$name.rtb" "${exports[@]}"
  add "$work/$name"
  echo "$name: $((SECONDS - started)) s" >&2
}

level=("$@")
version() { sed -n 's/^version = "\(.*\)"/\1/p' "$here/$1"; }
environment=(--env "tarae/CARGO_PKG_VERSION=$(version crates/tarae/Cargo.toml)")
[ -z "${TARAE_KEEPER_PROGRAM:-}" ] || environment+=(--env "tarae/TARAE_KEEPER_PROGRAM=$TARAE_KEEPER_PROGRAM")
compile yeoul "$yeoul/src/lib.rs"
compile tarae_ring "$here/crates/tarae-ring/src/lib.rs"
compile tarae_vt "$here/crates/tarae-vt/src/lib.rs" --env "tarae_vt/CARGO_PKG_VERSION=$(version Cargo.toml)"
compile tarae "$here/crates/tarae/src/lib.rs" "${environment[@]}"
compile tarae_main "$here/crates/tarae/src/main.rs"

rattle imports --crate-name tarae_main --library-crates "$library" --output "$work/imports.o" "${objects[@]}"
cc "$work/imports.o" -o "$work/image" -lutil
rattle link --unproved --crate-name tarae_main --library-crates "$library" --image "$work/image" \
  --output "$work/program" "${objects[@]}"
cp "$work/program" "$out"
chmod +x "$out"
ls -l "$out" >&2
