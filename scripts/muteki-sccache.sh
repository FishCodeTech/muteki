#!/bin/sh
set -eu

pool=${CARGO_HOME:-"$HOME/.cargo"}/muteki
if [ ! -d "$pool" ]; then
    mkdir -p "$pool"
fi
export SCCACHE_DIR="${SCCACHE_DIR:-$pool/sccache}"
export SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE:-6G}"
if [ -z "${SCCACHE_SERVER_PORT:-}" ]; then
    export SCCACHE_SERVER_UDS="${SCCACHE_SERVER_UDS:-$pool/sccache.sock}"
fi

scripts=${0%/*}
if [ -n "${CARGO_PRIMARY_PACKAGE:-}" ] && [ -f "$scripts/../.git" ]; then
    previous=
    for arg do
        if [ "$previous" = --out-dir ]; then
            case "$arg" in
                "$pool"/worktrees/*/build/*)
                    relative=${arg#"$pool/worktrees/"}
                    slot="$pool/worktrees/${relative%%/build/*}"
                    if [ ! -f "$slot/muteki-worktree.json" ]; then
                        python3 "$scripts/prune-build-cache.py" --register-build "$slot/build" ||
                            echo "Could not register Muteki worktree cache: $slot" >&2
                    fi
                    ;;
            esac
            break
        fi
        previous=$arg
    done
fi
exec sccache "$@"
