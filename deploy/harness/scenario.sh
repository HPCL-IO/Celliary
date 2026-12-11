#!/usr/bin/env bash
set -euo pipefail
export MSYS_NO_PATHCONV=1

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
state="$here/state"
h="$here/harness.sh"
console="celliary-harness-console"
image="localhost/celliary-harness-server:trixie"

hp() { if command -v cygpath >/dev/null 2>&1; then cygpath -w "$1"; else echo "$1"; fi; }

say() { printf '==> %s\n' "$*" >&2; }
on() { local s="$1"; shift; podman exec "celliary-harness-$s" "$@"; }
admin_box() { if [ "${HARNESS_FIREWALL:-false}" = true ]; then echo celliary-harness-madrid-a-1; else echo "$console"; fi; }
panel_api() { if [ "${HARNESS_FIREWALL:-false}" = true ]; then echo 127.0.0.1:7400; else echo 10.89.40.10:7400; fi; }
cli() { podman exec -w /h "$(admin_box)" celliary "$@"; }

plan() {
  local cells
  cells=$(bash "$h" servers | awk '{print $1}' | sort -u)
  {
    echo 'comb = "harness"'
    echo 'name = "Harness"'
    echo 'owner = "owner"'
    for c in $cells; do
      local others
      others=$(for o in $cells; do [ "$o" = "$c" ] || printf '"%s", ' "$o"; done | sed 's/, $//')
      printf '\n[[cell]]\nid = "%s"\nname = "%s"\nzone = "eu"\ncity = "%s"\nlat = 40.0\nlon = 0.0\nguardians = [%s]\n' "$c" "${c^}" "${c^}" "$others"
      for s in a b c; do
        printf '\n[[cell.site]]\nid = "%s-%s"\ncity = "%s"\nlat = 40.0\nlon = 0.0\n' "$c" "$s" "${c^}"
      done
    done
    bash "$h" servers | while read -r cell site name ip; do
      local roles='"voter", "worker"'
      [ "${site##*-}" = "a" ] && roles='"voter", "worker", "entry"'
      printf '\n[[server]]\nid = "%s"\ncell = "%s"\nsite = "%s"\naddress = "%s"\nroles = [%s]\ncpu = 4\nmemory_mb = 8192\ndisk_gb = 100\n' "$name" "$cell" "$site" "$ip" "$roles"
    done
  } > "$state/plan.toml"
}

agent_toml() {
  local name="$1" cell="$2" ip="$3" anchor="$4" first="$5" voter="$6"
  cat <<EOF
server = "$name"
cell = "$cell"
anchor = "$anchor"
key_file = "/var/lib/celliary/node.key"
data_dir = "/var/lib/celliary"
listen = "0.0.0.0:7401"
bootstrap = ["$first:7401"]
runner = "podman"
unit_dir = "/etc/containers/systemd"
apply_firewall = ${HARNESS_FIREWALL:-false}
repair_clock = false
no_resource_limits = true
EOF
  [ "$voter" = 1 ] && echo 'panel_listen = "0.0.0.0:7400"'
  [ -n "${HARNESS_GREPTIME:-}" ] && echo "greptime = \"$HARNESS_GREPTIME\""
  if [ -f "$state/agent-extra.toml" ]; then cat "$state/agent-extra.toml"; fi
}

unit() {
  cat <<'EOF'
[Unit]
Description=Celliary agent
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/local/bin/celliary agent --config /etc/celliary/agent.toml --seed /var/lib/celliary/genesis.json
Restart=always
RestartSec=3
LimitNOFILE=65536
Environment=RUST_LOG=info
Environment=BUILDAH_ISOLATION=chroot

[Install]
WantedBy=multi-user.target
EOF
}

cmd_bootstrap() {
  [ -f "$state/bin/celliary" ] || { echo "build the binary first: harness.sh build" >&2; exit 1; }
  mkdir -p "$state/h"
  plan
  cp "$state/plan.toml" "$state/h/plan.toml"
  for f in root-pw owner-pw; do [ -f "$state/h/$f" ] || head -c 18 /dev/urandom | base64 | tr -d '/+=' > "$state/h/$f"; done
  cp "$state/root-password" "$state/h/server-root-pw"
  if ! podman container exists "$console"; then
    podman run -d --name "$console" --hostname console --network celliary-harness --ip 10.89.40.250 \
      --label celliary.harness=1 "$image" sleep infinity >/dev/null
  fi
  podman cp "$(hp "$state/bin/celliary")" "$console:/usr/local/bin/celliary"
  podman exec "$console" chmod 755 /usr/local/bin/celliary
  podman exec "$console" rm -rf /h
  podman cp "$(hp "$state/h")" "$console:/h"
  say "init"
  local out anchor
  out=$(podman exec -w /h "$console" celliary init --plan plan.toml --root-key root.key --root-password-file root-pw --owner-key owner.key --owner-password-file owner-pw --out genesis)
  echo "$out" | tail -3
  anchor=$(echo "$out" | sed -n 's/^anchor (root public key): //p')
  echo "$anchor" > "$state/anchor"
  rm -rf "$state/genesis"
  podman cp "$console:/h/genesis" "$(hp "$state/genesis")"
  local first=""
  while read -r cell site name ip; do
    [ -n "$first" ] || first="$ip"
    say "installing the agent on $name"
    podman cp "$(hp "$state/bin/celliary")" "celliary-harness-$name:/usr/local/bin/celliary"
    on "$name" chmod 755 /usr/local/bin/celliary
    on "$name" mkdir -p /var/lib/celliary /etc/celliary
    podman cp "$(hp "$state/genesis/$name.key")" "celliary-harness-$name:/var/lib/celliary/node.key"
    podman cp "$(hp "$state/genesis/genesis.json")" "celliary-harness-$name:/var/lib/celliary/genesis.json"
    on "$name" chmod 600 /var/lib/celliary/node.key
    agent_toml "$name" "$cell" "$ip" "$anchor" "$first" 1 | podman exec -i "celliary-harness-$name" sh -c 'cat > /etc/celliary/agent.toml'
    unit | podman exec -i "celliary-harness-$name" sh -c 'cat > /etc/systemd/system/celliary-agent.service'
    on "$name" sh -c 'systemctl daemon-reload && systemctl enable --now celliary-agent' >/dev/null 2>&1
  done < <(bash "$h" servers)
  local box
  box="$(admin_box)"
  if [ "$box" != "$console" ]; then
    podman exec "$box" rm -rf /h
    podman cp "$console:/h" "$(hp "$state/h-copy")" 2>/dev/null || true
    podman cp "$(hp "$state/h-copy")" "$box:/h"
    rm -rf "$state/h-copy"
  fi
  say "waiting for the panel"
  for _ in $(seq 1 60); do
    if podman exec "$box" curl -fsS -m 3 "http://$(panel_api)/api/v1/health" >/dev/null 2>&1; then break; fi
    sleep 2
  done
  cli login --api "$(panel_api)" --admin owner --key-file owner.key --password-file owner-pw
  cli status
}

cmd_logs() {
  on "$1" journalctl -u celliary-agent --no-pager -n "${2:-60}"
}

case "${1:-}" in
  plan) plan; cat "$state/plan.toml" ;;
  bootstrap) cmd_bootstrap ;;
  cli) shift; cli "$@" ;;
  logs) shift; cmd_logs "$@" ;;
  *) echo "usage: $0 plan|bootstrap|cli ARGS...|logs SERVER [N]" >&2; exit 2 ;;
esac
