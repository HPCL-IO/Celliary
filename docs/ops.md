# Operations duties: alerts, upgrades and the base system

How the three duties of `crates/celliary-ops` deliver alerts, upgrade Celliary itself and keep the base system of every server in shape. The rules are in [specification.md](specification.md), sections 3 (Ansible), 6 (versions N and N-1, waves), 9 (Celliary updates in waves), 14 (alerts and channels), 16 (drills) and 17 (`crates/celliary-ops/ansible/`). The panel API is in `crates/celliary-panel/src/api_ops.rs`, the command `celliary upgrade` in `crates/celliary/src/upgrade.rs`, the playbook in `crates/celliary-ops/ansible/`.

| Duty | Runs on | Every | Does |
|---|---|---|---|
| `ops-alerts` | controller of each cell; voters keep credentials | 5 s | sends alerts, resolutions, escalations and drill notices |
| `ops-upgrade` | controller of each cell drives; every server installs | 5 s | rolls a signed Celliary version through the cells |
| `ops-ansible` | every Linux server under systemd | 60 s | applies the base system playbook |

## Alert delivery

### Who sends what

- **The controller of the cell that raised an alert** delivers it. An alert of a silent cell (`{cell}/silent`) is raised by the responsible cell with its own id, so that cell's controller sends it. An alert raised by a cell that went silent before its controller sent it is taken over by the responsible cell. An alert without a cell goes out from the first cell that is not quarantined.
- An alert goes to **every enabled channel whose minimum severity it reaches**, once per channel. Each attempt is written as `AlertSent` (channel, ok, detail) and the next round reads `Alert.deliveries`, so a new controller after a failover does not send twice. The detail starts with the event: `alert: HTTP 204`, `resolved: message 42`, `escalation to anna: call CA...`.
- A failed attempt is retried after `retry_ms` (60 s) up to `max_attempts` (3). Alerts older than `max_age_ms` (1 h) are not sent any more; they are still in the panel.
- **Resolved**: when an alert is resolved, every channel that got it receives a short `RESOLVED ...` message, once.
- **Escalation**: a critical alert that nobody acknowledged (`AlertAck`) within `escalate_after_ms` (10 min) is sent as a phone call, or SMS if no call channel is enabled, to every admin on duty (`OnDutySet` shifts that cover now and have a phone number). A failed escalation switches to the next call or SMS channel on retry. If nobody on duty has a phone, or no call or SMS channel is enabled, the duty reports it as an error of the service `alert-delivery`.
- SMS and call channels with an empty target are **escalation-only**: they carry escalations and tests, nothing else.
- **Drills** (`DrillSchedule`): every chat channel (messenger bot and Telegram) gets an announcement from the controller of the drill's cell once the drill is less than `drill_notice_ms` (24 h) away, and the report once the drill is done, skipped or stopped (`drill_report_max_age_ms`, 7 days). Each attempt is written as `DrillNotice` (drill, event `drill_announce` or `drill_report`, channel, ok, detail) and kept on the drill (`Drill.notices`), so a new controller does not announce twice and a failed attempt is retried like an alert. Notes written by older versions (`ops: drill <id> ...`) still count.

### Channels and their credentials

The journal keeps the channel (`AlertChannelSet`: kind, name, target, minimum severity, enabled, `secret_ref`). Credentials live in the secret store under `ops/channels/<channel>`; the journal holds only the reference `ops/channels/<channel>#<version>`.

| Kind | Target | Credential fields |
|---|---|---|
| `messenger` | HTTPS endpoint of the messenger's bot API | `token` (required), `chat` |
| `telegram` | chat id, such as `-1001234567890` | `token` (required), `api` (default `https://api.telegram.org`) |
| `email` | addresses, separated by commas | `host`, `from` (required), `port`, `username`, `password`, `tls` (`tls` for implicit TLS, default port 465; `starttls`, default port 587), `ca_pem` |
| `sms` | phone number, or empty for escalation-only | `account_sid`, `auth_token`, `from` (required), `api` (default `https://api.twilio.com`) |
| `call` | phone number, or empty for escalation-only | as `sms` |
| `webhook` | HTTPS URL | `token`, `signing_key` |

Plain `http://` is refused except on loopback addresses, unless `allow_plain_http` is set. Redirects are not followed. E-mail always uses TLS (STARTTLS is required, never optional) and checks the server's certificate against the public roots and `ca_pem`.

**Setting credentials.** `PUT /api/v1/ops/channels/{channel}/secret` with `{"fields": {...}}` (rights of `AlertChannelSet`: comb-wide admins). The panel's server checks the fields for the kind, writes them to its secret store with a new version, and sends a copy to every other active voter of the comb, sealed to that voter's key (X25519 from its Ed25519 key, ChaCha20-Poly1305, context `ops-channel-secret`, channel and version). Then it writes `AlertChannelSet` with the new `secret_ref`. Voters that were unreachable fetch the version the journal names from a peer within a minute (`secret_sync_ms`); the answer is sealed to the asking voter. Only active voters may store or fetch credentials. Credentials are never written to the journal, to logs or to error messages (passwords are masked in SMTP errors, URLs are removed from HTTP errors because the Telegram URL carries the token).

### What each kind sends

- **Messenger bot**: `POST <target>` with `Authorization: Bearer <token>`, `Idempotency-Key: <alert>:<channel>:<event>`, `Content-Type: application/json` and the body below; any 2xx is success.

  ```json
  {
    "event": "alert",
    "id": "alert-0193...",
    "comb": "acme",
    "cell": "madrid",
    "server": "madrid-a-1",
    "severity": "critical",
    "key": "madrid/disk",
    "subject": "[Celliary acme] CRITICAL madrid/madrid-a-1: disk 93% full",
    "text": "CRITICAL madrid/madrid-a-1: disk 93% full",
    "at_ms": 1765000000000,
    "chat": "ops-room"
  }
  ```

  `event` is `alert`, `resolved`, `escalation`, `drill_announce`, `drill_report` or `test`. `chat` is present when the credentials name one. The idempotency key repeats on retries, so the bot can drop duplicates.
- **Telegram**: `POST {api}/bot<token>/sendMessage` with `chat_id`, `text` and `disable_web_page_preview`; success needs `"ok": true`.
- **SMS and calls** (Twilio-compatible): `POST {api}/2010-04-01/Accounts/<account_sid>/Messages.json` (`To`, `From`, `Body`) or `.../Calls.json` (`To`, `From`, `Twiml` that says the text twice), HTTP basic authentication with the account SID and token. `api` points to any compatible provider.
- **E-mail**: a plain text message with the subject above and the comb, event, cell, server, key and time in the body.
- **Webhook**: `POST <target>` with the same JSON body as the messenger bot (without `chat`), the idempotency key, `Authorization: Bearer <token>` if a token is set, and `X-Celliary-Signature: t=<unix seconds>,v1=<hex HMAC-SHA256(signing_key, "<t>." + body)>` if a signing key is set.

### Panel API

| Call | Who | Does |
|---|---|---|
| `GET /api/v1/ops/channels` | any admin | channels, whether this server holds the credentials the journal names (`set`, `missing`, `outdated`, `not_needed`), and each channel's last delivery |
| `PUT /api/v1/ops/channels/{channel}/secret` | comb-wide admin | set or replace credentials (above); answers which servers stored them |
| `POST /api/v1/ops/channels/{channel}/test` | comb-wide admin | send a test message from the panel's server, optionally to `{"to": ...}`; the result is written as `ChannelTested` (channel, ok, detail; the server is the author), the last 500 are kept |
| `POST /api/v1/ops/alerts/{alert}/ack` | operators and admins | write `AlertAck`; stops escalation; 409 if already acknowledged |
| `GET /api/v1/ops/deliveries?alert=&channel=&limit=` | any admin | deliveries, newest first: alerts, resolutions and escalations; without `alert`, also drill notices (`drill` set, key `drill <id>`) and channel tests (event `test`, `server` set) |

Channels themselves and duty shifts are written with `POST /api/v1/actions` (`alert_channel_set`, `alert_channel_remove`, `on_duty_set`).

## Upgrading Celliary

### Starting an upgrade

```sh
celliary upgrade --version 0.2.0 \
  --artifact x86_64-unknown-linux-gnu=https://releases.example.net/celliary-0.2.0-x86_64 \
  --artifact aarch64-unknown-linux-gnu=https://releases.example.net/celliary-0.2.0-aarch64 \
  --file x86_64-unknown-linux-gnu=./target/release/celliary \
  --root-key root.key
```

- Each `--artifact` names the binary for one target triple. The SHA-256 comes from `--sha256 TARGET=HEX`, from a local copy (`--file TARGET=PATH`), or by downloading the URL.
- The root signs `upgrade_message(version, artifacts)`: `celliary-upgrade-v1`, the version, then one line `<target> <sha256> <url>` per artifact sorted by target. Sign with `--root-key` (key file), `--root-signer "<command>"` (hardware key; the command reads the message in base64url and prints the signature) or `--signature` (collected earlier). For a threshold root, each holder runs the command with `--sign-only` and the last one passes all signatures with `--signature`; they are joined with commas.
- The command checks the signatures against the comb's root before it writes `UpgradeStart` through the panel API, like every other action (preview, confirmation, `--yes`).

### The waves

- Cells upgrade in the order applications are released: the first cell (by id, active and not quarantined) is the canary cell, then waves of `wave_size` (2) cells.
- In each cell, the cell's controller upgrades its own servers **one at a time**: workers first, then voters, the controller last. In the canary cell the first server is the canary (`UpgradeProgress` `canary`); the others wait `canary_ms` (10 min) after it is healthy.
- For each server the controller calls the duty `ops-upgrade/install`. The server checks the root signature against `state.comb` (single key or threshold), picks the artifact for its target triple (`target` or the triple it was built for), downloads it (`max_artifact_bytes`, `download_timeout_ms`), checks the SHA-256, copies it next to the binary, runs `<new> --version` and checks the version, copies the running binary to `<binary>.previous`, renames the new one over the binary (atomic on the same file system), writes `data_dir/upgrade/pending.json` and answers. It then **drains**: it reports `draining`, stops applying units and, if it is the controller, releases the controller lease, so another voter takes over the cell (voters skip a draining voter when they elect the controller). It waits for the apply in progress to end, at most `drain_ms` (30 s), and restarts its unit with `systemctl restart --no-block`. Containers keep running throughout; if the restart fails, the drain ends and the old binary comes back.
- The controller waits until the server reports the new version in its service `celliary` (kind `agent`, role = running version) and is healthy, then writes `UpgradeProgress` `cell {done}/{total}`. When all cells of a wave are done, the canary cell's controller waits `wave_ms` (5 min) and writes the next `wave`, and finally `done`.
- Only servers of the same cell can ask a server to install or roll back.

### When a server does not come back

- **Install fails** (bad signature, no artifact for the target, download, SHA-256, `--version`): the server keeps running the old binary and reports `install of <version> failed: ...`; the controller writes `UpgradeProgress` `rolled_back` with `<server>: <detail>`. The wave stops; no other server or cell starts.
- **No healthy report within `step_timeout_ms`** (15 min): the controller writes `rolled_back` naming the server and calls `ops-upgrade/rollback` on it.
- **The new binary starts but is not confirmed**: a server running from `pending.json` keeps its new binary once a `cell` step of its cell (or a `wave` or `done`) is written after its install. If the upgrade is rolled back naming it, or nothing confirms it within `confirm_ms` (20 min), it copies `<binary>.previous` back and restarts.
- **The new binary does not start at all**: the Ansible role `celliary` installs a drop-in for the agent's unit with `OnFailure=celliary-rollback.service` (and `StartLimitBurst=5` in 300 s). systemd 254 and later (Debian 13, Ubuntu 24.04) trigger it on every failed start; the script `/usr/local/lib/celliary/rollback.sh` acts only while `data_dir/upgrade/pending.json` exists: after the third failure (`celliary_rollback_after`) or a start-limit hit it copies `<binary>.previous` back, resets the unit and starts it. The old binary then finds `pending.json` with another version, reports `install of <version> failed: ... did not start` and removes it, so the controller stops the wave. A crash outside an upgrade never rolls back.
- Servers already upgraded stay on the new version: versions N and N-1 run side by side until an operator starts a new upgrade (to a fixed version, or back to the old one).

### Versions N and N-1

Agents of two versions share the journal during a wave:

- **New actions.** An entry whose action type the old version does not know is kept as it arrived. Signatures cover the action in a canonical form (JSON with keys sorted at every depth), so the old version checks it without knowing its fields; it is stored, passed on to peers and listed as `unknown` in the audit log, but it changes nothing in the old version's state. After the server moves to the new version, replay applies it.
- **New action fields.** They are kept the same way and ignored by the old version, which still applies the fields it knows.
- **New configuration keys.** The agent logs each unknown key as a warning and ignores it.
- **New entry fields** (outside `action`) change the signed format. They need a new signing prefix (`celliary-entry-v2`) and a release that reads both before any server writes them.

So a release may add actions and action fields, but must not rely on servers still on N-1 obeying them until the wave is done. Reports between servers are signed over their raw bytes and tolerate new fields too.

## The base system (Ansible)

- The playbook `crates/celliary-ops/ansible/site.yml` is compiled into the binary. Roles: `base` (packages podman, nftables, chrony, wireguard-tools, unattended-upgrades), `chrony` (`makestep 1.0 3`, `rtcsync`, drop-in folder), `ssh` (`/etc/ssh/sshd_config.d/00-00-celliary.conf`: no passwords, no keyboard-interactive, no root login, `MaxAuthTries 3`, checked with `sshd -t` before reload), `sysctl` (`/etc/sysctl.d/90-celliary.conf`: kernel pointer and dmesg restrictions, no redirects or source routes, forwarding for Podman, inotify and socket buffers), `journald` (persistent, `SystemMaxUse=2G`, `SystemKeepFree=4G`, one month), `updates` (daily security updates with unattended-upgrades, never an automatic reboot), `celliary` (the rollback unit above). Only `ansible.builtin` modules are used, so `ansible-core` from the distribution is enough. The playbook refuses other operating systems (`celliary_check_os`). It does not enable `nftables.service`; the agent owns the firewall.
- **When it runs**: the duty writes the bundle to `ansible.dir` (`/var/lib/celliary/ansible`) and runs `ansible-playbook -c local -i localhost, -e @celliary-vars.json site.yml` on first start, whenever the bundle's hash changes (a new Celliary version or new variables), once a day (`interval_ms`), and an hour after a failed run (`retry_ms`). It installs `ansible-core` with apt if it is missing (`install`). The last run is kept in `data_dir/ops/ansible-last.json`.
- **Variables** passed to the playbook: `celliary_binary`, `celliary_unit`, `celliary_data_dir`, and everything in `ansible.vars` (for example `celliary_journald_max_use = "4G"`).
- It runs only on Linux, under systemd (`INVOCATION_ID` set; `require_systemd`), and never in simulated mode.
- The result is the service `ansible` (kind `config`): role `running`, `applied`, `failed` or `skipped`, detail with the `PLAY RECAP` counts, the time and the bundle hash. A failed run is also listed in the server's report errors.

## Configuration

In the agent's configuration file, all optional:

```toml
[ops.alerts]
enabled = true
telegram_api = "https://api.telegram.org"
twilio_api = "https://api.twilio.com"
timeout_ms = 10000
retry_ms = 60000
max_attempts = 3
max_age_ms = 3600000
escalate_after_ms = 600000
drill_notice_ms = 86400000
drill_report_max_age_ms = 604800000
allow_plain_http = false
secret_sync_ms = 60000

[ops.upgrade]
enabled = true
binary = "/usr/local/bin/celliary"
unit = "celliary-agent.service"
# target = "x86_64-unknown-linux-gnu"
wave_size = 2
canary_ms = 600000
wave_ms = 300000
step_timeout_ms = 900000
confirm_ms = 1200000
drain_ms = 30000
max_artifact_bytes = 536870912
download_timeout_ms = 600000
require_systemd = true

[ops.ansible]
enabled = true
dir = "/var/lib/celliary/ansible"
playbook = "ansible-playbook"
install = true
interval_ms = 86400000
retry_ms = 3600000
timeout_ms = 3600000
require_systemd = true
[ops.ansible.vars]
celliary_journald_max_use = "2G"
```

## Simulated mode

With the memory runner (`celliary demo`, tests), deliveries go to an in-memory sink and are written as `AlertSent` with detail `simulated`; no credentials are needed and nothing leaves the process. Upgrades go through every step, with a simulated install that takes four duty rounds and changes only the version the server reports. Ansible is skipped and reported as such.

## How to check

- The server's report (`GET /api/v1/servers/{server}`, field `row.report.services`) shows the services `alert-delivery`, `celliary` and `ansible`.
- `GET /api/v1/ops/channels`: each voter should hold `set` credentials; `missing` or `outdated` that lasts more than a minute means no reachable voter holds that version (set them again).
- `POST /api/v1/ops/channels/{channel}/test` sends a test message.
- `GET /api/v1/ops/deliveries` lists what was sent and what failed.
- `celliary journal --kind upgrade_progress` follows an upgrade; `journalctl -t celliary-rollback` shows what the rollback unit did.
- On a server: `cat /var/lib/celliary/ops/ansible-last.json`.
- Tests: `cargo test -p celliary-ops` (unit, planner, duties on a simulated mesh, real HTTP against local mock servers for Telegram, Twilio SMS and calls, webhooks and the messenger bot, real download, swap and restore); `cargo test -p celliary-ops --test real_tools -- --ignored --test-threads=1` needs Podman and runs e-mail against Mailpit (STARTTLS and implicit TLS with a test CA), the playbook in Debian 13 and Ubuntu 24.04 containers (twice, the second run must change nothing), and the rollback unit in a systemd container.

## Notes

- During the restart (a few seconds) a voter's journal and node API do not answer; the other voters of the cell keep the cell running.
- `ansible-core` comes from the distribution's package mirror; `celliary join` installs it, and the duty installs it again if it is missing.
- In containers the kernel settings are written and applied as far as the container allows; chrony runs on real servers.
- SMS and calls go through Twilio-compatible providers.
