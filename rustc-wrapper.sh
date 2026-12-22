#!/bin/sh
# Keeps the builder's home directory out of the compiled binary.
exec "$@" --remap-path-prefix="$HOME=/build"
