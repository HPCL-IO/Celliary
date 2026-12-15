#!/bin/sh
# Run from the workspace root after building the release binary.
set -eu
binary="${CARGO_TARGET_DIR:-target}/release/celliary-connect"
version=$("$binary" --version)
version=${version#celliary-connect }
name="celliary-connect-$version-linux-$(uname -m)"
out="${1:-output}"
mkdir -p "$out"
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
mkdir "$stage/$name"
install -m 0755 "$binary" deploy/connect/install-menu.sh "$stage/$name/"
install -m 0644 crates/celliary-ui/static/favicon.svg "$stage/$name/celliary.svg"
install -m 0644 docs/connect.md "$stage/$name/README.md"
install -m 0644 LICENSE NOTICE "$stage/$name/"
tar -C "$stage" --owner=0 --group=0 --sort=name --mtime=@0 -czf "$out/$name.tar.gz" "$name"
sha256sum "$out/$name.tar.gz"
