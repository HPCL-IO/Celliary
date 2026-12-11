#!/usr/bin/env bash
set -euo pipefail

MAPLIBRE_VERSION="6.21.0"
NATURAL_EARTH="https://raw.githubusercontent.com/nvkelso/natural-earth-vector/v5.1.2/geojson"
TARGET="wasm32-unknown-unknown"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../.." && pwd)"
dist="$here/dist"
vendor="$here/vendor"

say() { printf '\033[1m==>\033[0m %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "$1 is required: $2"; }

need cargo "install Rust from https://rustup.rs"

target_dir="${CARGO_TARGET_DIR:-$root/target}"
case "$target_dir" in
  /* | [A-Za-z]:*) ;;
  *) target_dir="$root/$target_dir" ;;
esac

if command -v rustup >/dev/null 2>&1; then
  if ! rustup target list --installed | grep -qx "$TARGET"; then
    say "adding the $TARGET target"
    rustup target add "$TARGET"
  fi
fi

lock="$root/Cargo.lock"
bindgen_version=""
if [ -f "$lock" ]; then
  bindgen_version="$(awk '/^name = "wasm-bindgen"$/ { getline; gsub(/version = |"/, ""); print; exit }' "$lock")"
fi

have_bindgen=""
if command -v wasm-bindgen >/dev/null 2>&1; then
  have_bindgen="$(wasm-bindgen --version | awk '{ print $2 }')"
fi
if [ -z "$have_bindgen" ] || { [ -n "$bindgen_version" ] && [ "$have_bindgen" != "$bindgen_version" ]; }; then
  [ -n "$bindgen_version" ] || die "cannot read the wasm-bindgen version from $lock; build once with cargo first"
  say "installing wasm-bindgen-cli $bindgen_version"
  cargo install wasm-bindgen-cli --version "$bindgen_version" --locked
fi

say "building the panel (release, $TARGET, optimized for size)"
(
  cd "$root"
  export CARGO_TARGET_DIR="$target_dir"
  export CARGO_PROFILE_RELEASE_OPT_LEVEL="${CARGO_PROFILE_RELEASE_OPT_LEVEL:-z}"
  export CARGO_PROFILE_RELEASE_LTO="${CARGO_PROFILE_RELEASE_LTO:-fat}"
  export CARGO_PROFILE_RELEASE_CODEGEN_UNITS="${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-1}"
  cargo build -p celliary-ui --target "$TARGET" --release
)

wasm="$target_dir/$TARGET/release/celliary_ui.wasm"
[ -f "$wasm" ] || die "missing $wasm"

if [ ! -f "$vendor/maplibre-gl/maplibre-gl.mjs" ] || [ ! -f "$vendor/maplibre-gl/maplibre-gl-worker.mjs" ]; then
  need npm "install Node.js to fetch MapLibre GL"
  say "fetching maplibre-gl $MAPLIBRE_VERSION"
  tmp="$(mktemp -d)"
  (cd "$tmp" && npm pack "maplibre-gl@$MAPLIBRE_VERSION" --silent >/dev/null)
  mkdir -p "$tmp/x"
  tar -xzf "$tmp"/maplibre-gl-*.tgz -C "$tmp/x"
  mkdir -p "$vendor/maplibre-gl"
  cp "$tmp/x/package/dist/maplibre-gl.mjs" "$tmp/x/package/dist/maplibre-gl-worker.mjs" "$tmp/x/package/dist/maplibre-gl.css" "$vendor/maplibre-gl/"
  cp "$tmp/x/package/LICENSE.txt" "$vendor/maplibre-gl/" 2>/dev/null || true
  rm -rf "$tmp"
fi

mkdir -p "$vendor/natural-earth"
for f in ne_110m_land ne_110m_admin_0_boundary_lines_land; do
  if [ ! -s "$vendor/natural-earth/$f.geojson" ]; then
    need curl "install curl to fetch Natural Earth"
    say "fetching $f.geojson"
    curl -fsSL "$NATURAL_EARTH/$f.geojson" -o "$vendor/natural-earth/$f.geojson"
  fi
done

say "generating the JavaScript bindings"
mkdir -p "$dist"
find "$dist" -mindepth 1 -delete
wasm-bindgen "$wasm" --target web --no-typescript --remove-name-section --remove-producers-section --out-dir "$dist" --out-name celliary_ui

if [ "${CELLIARY_WASM_OPT:-0}" = "1" ] && command -v wasm-opt >/dev/null 2>&1; then
  say "optimizing with wasm-opt"
  wasm-opt -Oz --all-features "$dist/celliary_ui_bg.wasm" -o "$dist/celliary_ui_bg.wasm"
fi

say "assembling the static site"
cp "$here/static/"* "$dist/"
mkdir -p "$dist/fixtures" "$dist/vendor/maplibre-gl" "$dist/vendor/natural-earth"
cp "$here/fixtures/demo.json" "$dist/fixtures/demo.json"
sed '/^\/\/# sourceMappingURL=/d' "$vendor/maplibre-gl/maplibre-gl.mjs" > "$dist/vendor/maplibre-gl/maplibre-gl.js"
sed '/^\/\/# sourceMappingURL=/d' "$vendor/maplibre-gl/maplibre-gl-worker.mjs" > "$dist/vendor/maplibre-gl/maplibre-gl-worker.js"
sed '/sourceMappingURL=/d' "$vendor/maplibre-gl/maplibre-gl.css" > "$dist/vendor/maplibre-gl/maplibre-gl.css"
[ -f "$vendor/maplibre-gl/LICENSE.txt" ] && cp "$vendor/maplibre-gl/LICENSE.txt" "$dist/vendor/maplibre-gl/"
cp "$vendor/natural-earth/"*.geojson "$dist/vendor/natural-earth/"

stamped=("$dist/celliary_ui_bg.wasm" "$dist/app.css" "$dist/celliary_ui.js")
while IFS= read -r snippet; do
  stamped+=("$snippet")
done < <(find "$dist/snippets" -type f -name '*.js' | sort)
if command -v sha256sum >/dev/null 2>&1; then
  stamp="$(cat "${stamped[@]}" | sha256sum | cut -c1-10)"
elif command -v shasum >/dev/null 2>&1; then
  stamp="$(cat "${stamped[@]}" | shasum -a 256 | cut -c1-10)"
else
  stamp="$(date +%s)"
fi
sed "s/__V__/$stamp/g" "$dist/index.html" > "$dist/index.html.tmp" && mv "$dist/index.html.tmp" "$dist/index.html"
sed -E "/^import /s#(snippets/[^'\"]+[.]js)#\1?v=$stamp#" "$dist/celliary_ui.js" > "$dist/celliary_ui.js.tmp" && mv "$dist/celliary_ui.js.tmp" "$dist/celliary_ui.js"

if command -v gzip >/dev/null 2>&1; then
  say "precompressing for the panel server"
  find "$dist" -type f \( -name '*.wasm' -o -name '*.js' -o -name '*.css' -o -name '*.json' -o -name '*.geojson' \) -exec gzip -9 -k -f {} \;
fi

size="$(du -sh "$dist" | cut -f1)"
say "done: $dist ($size, version $stamp)"
say "try it: cd \"$dist\" && python3 -m http.server 8080, then open http://localhost:8080/?demo=1"
