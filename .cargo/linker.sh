#!/usr/bin/env bash
set -euo pipefail

# Prefer system C compiler/linker when available on standard Linux systems.
if command -v cc >/dev/null 2>&1; then
    exec cc "$@"
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SYSROOT="$(rustc --print sysroot)"
LLD="$SYSROOT/lib/rustlib/x86_64-unknown-linux-gnu/bin/rust-lld"
SHIMS="$SCRIPT_DIR/shims"
CRT_OBJ="$SCRIPT_DIR/crt_start.o"

if [ ! -f "$CRT_OBJ" ]; then
    TMP_OBJ="$CRT_OBJ.$$"
    rustc --crate-type=lib --emit=obj -C relocation-model=pic "$SCRIPT_DIR/crt_start.rs" -o "$TMP_OBJ"
    mv -f "$TMP_OBJ" "$CRT_OBJ"
fi

if [ ! -f "$SHIMS/libc.so" ]; then
    mkdir -p "$SHIMS"
    ln -sf /usr/lib/x86_64-linux-gnu/libc.so.6 "$SHIMS/libc.so"
    ln -sf /usr/lib/x86_64-linux-gnu/libm.so.6 "$SHIMS/libm.so"
    ln -sf /usr/lib/x86_64-linux-gnu/libdl.so.2 "$SHIMS/libdl.so"
    ln -sf /usr/lib/x86_64-linux-gnu/libpthread.so.0 "$SHIMS/libpthread.so"
    ln -sf /usr/lib/x86_64-linux-gnu/librt.so.1 "$SHIMS/librt.so"
    ln -sf /usr/lib/x86_64-linux-gnu/libutil.so.1 "$SHIMS/libutil.so"
    ln -sf /usr/lib/x86_64-linux-gnu/libgcc_s.so.1 "$SHIMS/libgcc_s.so"
fi

IS_SHARED=0
LLD_ARGS=()
for arg in "$@"; do
    case "$arg" in
        -shared)
            IS_SHARED=1
            LLD_ARGS+=("-shared")
            ;;
        -m64|-nodefaultlibs|-B/*|-fuse-ld=*|-no-pie)
            ;;
        -Wl,-Bdynamic)
            LLD_ARGS+=("-Bdynamic")
            ;;
        -Wl,-Bstatic)
            LLD_ARGS+=("-Bstatic")
            ;;
        -Wl,*)
            IFS=',' read -ra PARTS <<< "${arg#-Wl,}"
            for p in "${PARTS[@]}"; do
                LLD_ARGS+=("$p")
            done
            ;;
        -pie)
            LLD_ARGS+=("-pie")
            ;;
        *)
            LLD_ARGS+=("$arg")
            ;;
    esac
done

if [ "$IS_SHARED" -eq 1 ]; then
    exec "$LLD" -flavor gnu "${LLD_ARGS[@]}" -L"$SHIMS"
else
    exec "$LLD" -flavor gnu "$CRT_OBJ" "${LLD_ARGS[@]}" \
        -dynamic-linker /lib64/ld-linux-x86-64.so.2 \
        -L"$SHIMS"
fi
