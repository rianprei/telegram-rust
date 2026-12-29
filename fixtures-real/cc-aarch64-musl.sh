#!/bin/sh
exec clang --target=aarch64-unknown-linux-musl -fuse-ld=lld "$@"
