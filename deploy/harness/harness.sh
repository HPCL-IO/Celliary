#!/usr/bin/env bash
set -euo pipefail
export MSYS_NO_PATHCONV=1

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
state="$here/state"
image="localhost/celliary-harness-server:trixie"
net="celliary-harness"
subnet="10.89.40"
cells=(${HARNESS_CELLS:-madrid frankfurt})
sites=(a b c)
declare -A cell_ms=([madrid]=0 [frankfurt]=14 [helsinki]=27 [lisbon]=6)

say() { printf '==> %s\n' "$*" >&2; }

server_names() {
  local i=0
  for c in "${cells[@]}"; do
    for s in "${sites[@]}"; do
      echo "$c $c-$s $c-$s-1 $subnet.$((10 + i))"
      i=$((i + 1))
    done
  done
}

host_path() {
  local p="$1"
  if command -v cygpath >/dev/null 2>&1; then cygpath -w "$p"; else echo "$p"; fi
}

cmd_image() {
  say "building $image"
  podman build -t "$image" -f "$(host_path "$here/server.Containerfile")" "$(host_path "$here")"
}

cmd_build() {
  say "building the Linux binary in a container"
  mkdir -p "$state/bin"
  podman volume exists celliary-harness-cargo || podman volume create celliary-harness-cargo >/dev/null
  podman volume exists celliary-harness-target || podman volume create celliary-harness-target >/dev/null
  podman run --rm \
    -v "$(host_path "$repo"):/src" \
    -v celliary-harness-cargo:/usr/local/cargo/registry \
    -v celliary-harness-target:/target \
    -e CARGO_TARGET_DIR=/target -w /src \
    docker.io/library/rust:1.96-trixie \
    sh -c 'cargo build --release -p celliary && cp /target/release/celliary /src/deploy/harness/state/bin/celliary'
  ls -l "$state/bin/celliary"
}

cmd_up() {
  mkdir -p "$state"
  [ -f "$state/root-password" ] || head -c 18 /dev/urandom | base64 | tr -d '/+=' > "$state/root-password"
  local pw
  pw="$(cat "$state/root-password")"
  podman network exists "$net" || podman network create --subnet "$subnet.0/24" "$net" >/dev/null
  while read -r cell site name ip; do
    if podman container exists "celliary-harness-$name"; then continue; fi
    say "starting $name ($ip)"
    podman run -d --name "celliary-harness-$name" --hostname "$name" --network "$net" --ip "$ip" \
      --privileged --systemd=always --label celliary.harness=1 --label celliary.cell="$cell" \
      "$image" >/dev/null
  done < <(server_names)
  sleep 5
  while read -r cell site name ip; do
    podman exec "celliary-harness-$name" sh -c "echo 'root:$pw' | chpasswd"
  done < <(server_names)
  cmd_latency
}

cmd_latency() {
  say "shaping latency between cells"
  local -a rows
  mapfile -t rows < <(server_names)
  for row in "${rows[@]}"; do
    read -r cell site name ip <<<"$row"
    local c="celliary-harness-$name"
    podman exec "$c" sh -c 'tc qdisc del dev eth0 root 2>/dev/null || true; tc qdisc add dev eth0 root handle 1: htb default 1; tc class add dev eth0 parent 1: classid 1:1 htb rate 10gbit quantum 1514'
    local n=10
    for other in "${cells[@]}"; do
      [ "$other" = "$cell" ] && continue
      local a=${cell_ms[$cell]:-0} b=${cell_ms[$other]:-0}
      local one=$(( (a > b ? a - b : b - a) / 2 + 1 ))
      podman exec "$c" sh -c "tc class add dev eth0 parent 1: classid 1:$n htb rate 10gbit quantum 1514 && tc qdisc add dev eth0 parent 1:$n handle $n: netem delay ${one}ms"
      for orow in "${rows[@]}"; do
        read -r ocell _ _ oip <<<"$orow"
        [ "$ocell" = "$other" ] || continue
        podman exec "$c" tc filter add dev eth0 protocol ip parent 1: prio 1 u32 match ip dst "$oip/32" flowid "1:$n"
      done
      n=$((n + 1))
    done
    podman exec "$c" sh -c "tc class add dev eth0 parent 1: classid 1:9 htb rate 10gbit quantum 1514 && tc qdisc add dev eth0 parent 1:9 handle 9: netem delay 1ms"
    for orow in "${rows[@]}"; do
      read -r ocell _ _ oip <<<"$orow"
      [ "$ocell" = "$cell" ] && [ "$oip" != "$ip" ] || continue
      podman exec "$c" tc filter add dev eth0 protocol ip parent 1: prio 1 u32 match ip dst "$oip/32" flowid 1:9
    done
  done
}

cmd_cut() {
  local a="$1" b="$2"
  say "cutting $a from $b"
  while read -r cell site name ip; do
    [ "$cell" = "$a" ] || continue
    while read -r ocell _ _ oip; do
      [ "$ocell" = "$b" ] || continue
      podman exec "celliary-harness-$name" nft add table inet celliary_harness 2>/dev/null || true
      podman exec "celliary-harness-$name" sh -c "nft list chain inet celliary_harness cut >/dev/null 2>&1 || nft add chain inet celliary_harness cut '{ type filter hook output priority -10; }'"
      podman exec "celliary-harness-$name" nft add rule inet celliary_harness cut ip daddr "$oip" drop
    done < <(server_names)
  done < <(server_names)
}

cmd_heal() {
  while read -r cell site name ip; do
    podman exec "celliary-harness-$name" nft delete table inet celliary_harness 2>/dev/null || true
  done < <(server_names)
}

cmd_ps() {
  podman ps --all --filter label=celliary.harness=1 --format '{{.Names}} {{.Status}}'
}

cmd_down() {
  say "removing harness servers"
  podman ps --all --filter label=celliary.harness=1 --format '{{.Names}}' | xargs -r podman rm -f >/dev/null
  podman network exists "$net" && podman network rm "$net" >/dev/null || true
}

cmd_exec() {
  local name="$1"
  shift
  podman exec "celliary-harness-$name" "$@"
}

case "${1:-}" in
  image) cmd_image ;;
  build) cmd_build ;;
  up) cmd_up ;;
  latency) cmd_latency ;;
  cut) shift; cmd_cut "$@"; cmd_cut "$2" "$1" ;;
  heal) cmd_heal ;;
  ps) cmd_ps ;;
  down) cmd_down ;;
  exec) shift; cmd_exec "$@" ;;
  servers) server_names ;;
  *) echo "usage: $0 image|build|up|latency|cut A B|heal|ps|down|exec SERVER CMD...|servers" >&2; exit 2 ;;
esac
