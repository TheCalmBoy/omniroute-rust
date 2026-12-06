#!/bin/sh
# Launch wrapper for omniroute-rust.
#
# MIMALLOC_ARENA_EAGER_COMMIT=0  lazy-commit mimalloc arena pages
# MIMALLOC_PURGE_DELAY=0         return freed pages to the OS immediately
#
# Together these took idle footprint from 43 MB to 17.8 MB (measured,
# release build, warm). glibc default was 108 MB. See RSS-JOURNEY.md.
# Do not remove without re-measuring.
export MIMALLOC_ARENA_EAGER_COMMIT=0
export MIMALLOC_PURGE_DELAY=0

exec "${OMNIROUTE_BIN:-./target/release/omniroute}" "$@"
