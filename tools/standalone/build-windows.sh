#!/usr/bin/env bash
# Build the Windows studio + player templates from Linux (mingw target).
#
# IMPORTANT (2026-12-25 crash): do NOT link with the default mingw gcc/GNU ld.
# GNU ld (binutils 2.41) + Rust std native TLS produces exes that die with
# 0xC0000005 in std::rt::lang_start_internal before main, on Wine and real
# Windows. Link with clang + ld.lld instead. The C runtime is static
# (-static-libgcc) and libstdc++ is forced static via a search dir that
# contains only libstdc++.a (the win32 variant, matching the g++ default),
# so the exes import no mingw DLLs at all.
#
# Prereqs: rustup target x86_64-pc-windows-gnu, mingw-w64 gcc/g++,
# clang + ld.lld on PATH.
set -euo pipefail
cd "$(dirname "$0")/../.."

STATICLIBS="${TMPDIR:-/tmp}/rustudio-staticlibs"
mkdir -p "$STATICLIBS"
# win32-variant static libstdc++ (matches x86_64-w64-mingw32-g++ default).
for cand in /usr/lib/gcc/x86_64-w64-mingw32/13-win32/libstdc++.a \
            /usr/lib/gcc/x86_64-w64-mingw32/*-win32/libstdc++.a; do
  if [ -f "$cand" ]; then ln -sf "$cand" "$STATICLIBS/libstdc++.a"; break; fi
done
[ -f "$STATICLIBS/libstdc++.a" ] || { echo "static libstdc++.a not found" >&2; exit 1; }

# --stack: reserve a 64 MiB main-thread stack. The PE default is 1 MiB;
# standalone Play ticks on the main thread (unlike Studio's 8 MiB play
# worker) and a TeleportService instance load nested in that tick
# overflowed it ("thread overflow" crash on the server template).
export RUSTFLAGS="-C linker=clang -C link-arg=--target=x86_64-pc-windows-gnu -C link-arg=-fuse-ld=lld -C link-arg=-static-libgcc -C link-arg=-L$STATICLIBS -C link-arg=-Wl,--stack,67108864"
cargo build --release --target x86_64-pc-windows-gnu -p rustudio -p rustudio-player "$@"

# Fail loudly if a mingw runtime DLL sneaks back into the imports.
for exe in target/x86_64-pc-windows-gnu/release/rustudio.exe \
           target/x86_64-pc-windows-gnu/release/rustudio-player.exe; do
  if x86_64-w64-mingw32-objdump -p "$exe" | grep -qiE 'DLL Name: (libstdc\+\+|libgcc|libwinpthread)'; then
    echo "ERROR: $exe imports a mingw runtime DLL" >&2; exit 1
  fi
  echo "ok (no mingw DLL imports): $exe"
done
