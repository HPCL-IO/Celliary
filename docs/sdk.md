# The SDK: units, relocation, names, handoff, failover and clients

Level 2 of Celliary, for applications that spread their data over cells. The rules are in [specification.md](specification.md), sections 4, 6, 7 and 12. The code is in `crates/celliary-sdk`.

## What it does

The SDK is a duty named `sdk` that every agent runs. It has three faces:

- **The application API** under `/app/v1/` on the agent's node API (port 7401). Applications call their local agent. The API is described in `crates/celliary-sdk/openapi/app.json` and served at `/app/v1/openapi.json`.
- **Duty calls** between agents, for fencing, shipping bundles, handoff and name arbitration.
- **The panel** under `/api/v1/sdk/`, described in `crates/celliary-panel/openapi/sdk.json`.

The Rust client library is `celliary_sdk::client`. The examples are in `crates/celliary-sdk/examples/`.

### Applications and their token

An application uses the SDK when its manifest declares a unit on a component:

```toml
[component.web.unit]
kind = "room"
key = "header:x-room"
```

The agent then adds these lines to the container's unit:

| Variable | Value |
|---|---|
| `CELLIARY_AGENT_URL` | `http://<server address>:7401`, or `[sdk] agent_url` |
| `CELLIARY_APP_TOKEN` | the application token |
| `CELLIARY_LEVEL`, `CELLIARY_APP` | the level and application |
| `CELLIARY_CELL`, `CELLIARY_SERVER` | where the container runs |

The token is `cat1.<level>.<app>.<server>.<signature>`. The signature is Ed25519, made by the issuing server's node key, over `celliary-app-token-v1\n<level>\n<app>\n<server>`. It is deterministic, so the unit file does not change between applies.

- **No secret is stored anywhere.** Any agent checks a token with the issuer's public key from the journal. The issuer must not be removed, and the application must still be deployed.
- **The token is a bearer secret.** It is never written to the journal.
- **Any agent accepts it,** so an application may talk to an agent in another cell.
- **To revoke tokens,** remove the issuing server or undeploy the application.

### Units, homes and epochs

A unit has a kind (declared by the application) and a key. Its home is recorded in the journal as `UnitHomeSet` with:

- `kind` = `<level>/<app>/<kind>`;
- `unit` = the key;
- the home cell;
- an epoch.

The journal applies a home only with a strictly higher epoch.

**Epochs are hybrid:** `next = max(previous + 1, now_ms)`. Every change of home therefore raises the epoch, and of two failovers made apart in time, the later one wins.

**Writes are guarded.** The application calls `POST units/{kind}/{unit}/guard` with the epoch it holds before it commits a write:

| Situation | Answer |
|---|---|
| The current home is this cell at that epoch | `200` |
| An old epoch, or the unit lives elsewhere | `409 moved`, with the current home in `details.home` |
| The asked epoch is newer than the agent knows | `503 behind`; the journal has not caught up, retry |
| A relocation has fenced the unit | `423 fenced`; retry after `retry_ms` |

Other routes:

- `GET units` and `GET units/{kind}/{unit}` read the directory.
- `PUT units/{kind}/{unit}` creates a unit homed in this cell.

### Relocation

Relocation is a protocol between two cells and needs no majority. The agent that receives `POST units/{kind}/{unit}/relocate` coordinates it; it must be in the unit's home cell. The relocation id is `<coordinator>~<uuid>`.

1. **Fencing.** The coordinator fences the unit on every live server of the source cell. A unit has one fence at a time; a second relocation gets a conflict. From now on, `guard` answers `fenced` there.
2. **Exporting.** An `export` item goes to the source application through the feed (see Handoff). The application uploads the bundle, base64 with its SHA-256, to `POST relocations/{id}/bundle` on its own agent. The agent forwards it to the coordinator.
3. **Shipping.** The coordinator offers the bundle to the target cell's holder (see Handoff). The target saves the incoming record and queues an `import` item for its application in one transaction.
4. **Activation.** The target application imports the bundle and calls `POST relocations/{id}/imported` with the `server` named in the item. That server writes `UnitHomeSet` to the target cell at the new epoch.
5. **Done.** The coordinator sees the activation and writes its own `UnitHomeSet` with the same epoch, so both cells record the move. It then lifts the fences, leaving a "moved" marker.

After that, writes at the source get `moved`. The source application drops its copy when it sees `moved`.

**Aborting.** `POST relocations/{id}/abort` works until activation. The coordinator cancels at the target first; a target that already activated wins, and the move completes.

**Recovery:**

- A relocation stuck fencing for `fence_timeout_ms`, or exporting for `export_timeout_ms`, aborts.
- A fence whose coordinator is dead or removed is resolved after `orphan_ms`. The agent asks the target cell's servers: if they activated, the fence stays until the journal shows the new home; otherwise it cancels there and lifts the fence.

The SDK writes these journal actions with `split_confirmed`, because the protocol itself is the confirmation that the spec asks for during a split.

### Unique names

A name is `<level>/<app>/<space>/<name>` in the journal (`NameClaim`, `NameRelease`).

- **The arbiter** of a name is the cell with the highest SHA-256 of `celliary-arbiter-v1\n<name>\n<cell>`. Adding a cell moves only the names that the new cell wins.
- **Claims** go to the arbiter cell's controller. It serialises them and writes `NameClaim`; other voters there answer "not the controller".
- **During a split,** if no voter of the arbiter answers, the local agent accepts the claim itself, answers `provisional`, and keeps a claim record.
- **After the merge,** the journal's rule decides: the later claim wins. The agent holding the losing record sends a `name_lost` item to the losing unit. A record is dropped after `settle_ms` without a split.
- **Release** goes through the arbiter too; only the holding unit may release. Admins release from the panel.

### Handoff

Handoff is an exactly-once transfer of an operation to a unit (wherever it lives) or to a cell: `POST /app/v1/handoff` with `to`, `op` and `body`.

- **Outbox.** The sending agent keeps one ordered stream per (sending server, target cell, application). Sending the same `(recipient, op)` twice is a no-op that answers `duplicate`.
- **Holder.** In each cell, one server holds each application's inbox: the rendezvous choice among the servers that run the application there (otherwise the voters). Every agent of the cell computes the same holder from the journal.
- **Delivery.** Deliveries carry the lowest outstanding sequence number, and the holder refuses gaps. The holder deduplicates by (application, recipient, operation), so a retry, a second sender or a forwarded copy lands once.
- **Feed.** Items wait in the holder's feed until the application consumes them:
  1. The application pulls `GET /app/v1/feed`. Its agent also pulls from the holder, so it can talk to any agent of its cell.
  2. Pulled items are leased for `lease_ms`.
  3. The application acknowledges them with `POST /app/v1/feed/ack`.

  The sender forgets an item only when the holder reports it consumed. Unacknowledged items are offered again after the lease, so processing must be idempotent by `op`.
- **Forwarding.** An item whose unit has moved, or that sits on a server that is no longer the holder, is forwarded with the same `op`, at most 8 hops. When the holder changes, senders resend what was not consumed.
- **The one feed** also carries the SDK's own items:

  | Item | Purpose |
  |---|---|
  | `export`, `import` | relocation |
  | `merge` | divergent changes from a failover |
  | `unit_lost` | the cell lost a unit to a failover |
  | `name_lost` | a unit lost a name after the merge |

- **Storage.** Queues, fences and relocations survive agent restarts. They live in `<data_dir>/sdk.redb`: redb, the same embedded ACID store as the journal, with one table and JSON values. Each change of a queue is one transaction.

### Failover to a guardian

This is the only change of home that one side makes alone.

- **Cell failover.** An admin writes `GuardianTakeover`. The guardian cell's controller then rehomes every unit of the lost cell to itself, at `next_epoch`, in batches of `failover_batch`.
- **Unit failover.** `POST units/{kind}/{unit}/failover` is accepted when this cell guards the home cell, and that cell is unreachable or already taken over by this cell. The panel can force it.
- **Return.** After `GuardianReturn`, the guardian relocates the units it took over back home, once the cell is reachable again.

**Divergence.** Every agent remembers the units homed in its cell and the epoch it last saw. A unit that leaves at a higher epoch without a clean move (no fence or "moved" marker pointing at the new home) has diverged.

- **Notice.** The cell's application gets one `unit_lost` item (deduplicated across the cell's agents). It names the lost epoch and the new home.
- **Merge.** The application's `diverged` hook returns its divergent changes. The worker hands them to the unit as `merge` items, which reach the winner wherever it lives. Then it drops its copy.
- **Rules.** The `celliary_sdk::merge::MergeRule` trait is the place for the application's rules. Helpers: `unite_by_id`, `later_wins`, `rejoin`.

**Worked example.** The harness test `both_sides_fail_over_during_a_split_and_the_merge_follows_the_app_rules` runs a sample chat application (`crates/celliary-harness/tests/sample_chat`) under the rules of section 12:

- messages are united by id;
- the later failover keeps the room, and the other side hands off its messages;
- the winner's branch is kept, and the other branch's followers are listed to rejoin;
- a username stays with the later claim, and the other account gets a notice.

### Clients: the cell map and the entry server

`GET /app/v1/cellmap` (and the panel's `GET /api/v1/sdk/cellmap`) returns one card per cell. Clients verify it in two layers:

1. **Root proof.** The card carries the cell's `CellCreate` journal entry. It is checked against the root public key that the client pins: by the entry's root signatures, or as the genesis entry signed by the root key. This proves the cell's name, zone, place and guardians.
2. **Entry list.** A section lists the cell's entry servers and voter keys, with an hourly issue time and a 7-day expiry. It is signed by at least `min(2, voters)` of the cell's voters.

   Clients pin the voter keys on first use. A later section must carry at least one signature by a pinned voter, so a rotation of voters is accepted only through continuity.

`celliary_sdk::cellmap::verify` does the check. `EntryChooser` picks the entry server by measured round trip:

- an exponential moving average per address;
- a failing address is ejected for a cooldown that grows with repeated failures;
- `probe_tcp` measures the TCP connect time.

See `examples/device_entry.rs`.

**Where the proofs come from.** A duty cannot read journal entries, only state. Root proofs therefore reach the agents in three ways:

- the panel pushes them when its cell map is opened (`root_proofs`);
- agents of a cell gossip them;
- a proof source can be given to the duty.

Each proof is checked before it is kept.

## Configuration

These keys go in the `[sdk]` section of `agent.toml`; all are optional.

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `true` | run the duty and serve `/app/v1/` |
| `tick_ms` | `2000` | how often queues, relocations and checks advance |
| `store` | `"auto"` | `"file"` (`<data_dir>/sdk.redb`), `"memory"`, or `auto`: file unless simulated or without a data directory |
| `agent_url` | none | the URL injected into containers, if the server address is not reachable from them |
| `inject_all` | `false` | inject the variables into every application, not only those declaring units |
| `lease_ms` | `30000` | feed lease |
| `retention_ms` | 24 h | how long consumed and finished records are kept |
| `dedup_ms` | 7 days | how long deduplication markers are kept |
| `max_bundle_bytes` | 32 MiB | the largest unit bundle |
| `max_item_bytes` | 1 MiB | the largest handoff body |
| `batch` | `100` | items per delivery |
| `fence_timeout_ms`, `export_timeout_ms` | 1 min, 10 min | relocation timeouts |
| `settle_ms` | 10 min | how long provisional name claims are watched after a split |
| `failover_batch` | `200` | units rehomed per tick after a takeover |
| `orphan_ms` | 10 min | when a fence without a coordinator is resolved |

## How to check it

```sh
CARGO_TARGET_DIR=<dir> cargo test -p celliary-sdk
CARGO_TARGET_DIR=<dir> cargo test -p celliary-harness --test sdk
CARGO_TARGET_DIR=<dir> cargo test -p celliary-panel api_sdk
```

- **`celliary-sdk` unit and property tests:**
  - epoch fencing and the guard;
  - racing coordinators for one fence;
  - exactly-once handoff under lost requests and replies, restarts of a redb store, expired leases and duplicate sends;
  - arbiter stability;
  - token checks;
  - cell map signatures and tampering;
  - the entry chooser;
  - OpenAPI coverage of every route.
- **Harness scenarios** (simulated comb with the duty on every server):
  - tokens injected into containers and accepted by any agent;
  - guard answers;
  - names claimed, refused and released;
  - a verified cell map;
  - a sample application moving a room between cells and back, with an abort;
  - exactly-once handoff after the move;
  - a split where both sides fail over, then the merge by the application's rules, then the return home.
- **Over real HTTP:** the ignored harness test `the_app_api_answers_over_real_http` serves one agent's application API on `127.0.0.1:23401`. It drives it with the HTTP client and `curl`, then probes the port with `probe_tcp`. Run it with `cargo test -p celliary-harness --test sdk -- --ignored`.
- **On a real agent:** `curl -H "Authorization: Bearer $CELLIARY_APP_TOKEN" $CELLIARY_AGENT_URL/app/v1/whoami` from inside an application container.

### The panel

Everything is under `/api/v1/sdk/`:

- **Units, names, queues and the cell map** are readable by every admin. The queues are gathered from every server of the panel's cell.
- **Relocate and failover** follow the journal's rights for `UnitHomeSet`: the admin role over both cells. The panel's agent forwards the request to a server of the unit's home cell, or of the guardian cell.
- **Aborting a relocation** needs the operator or admin role.
- **Releasing a name** writes `NameRelease` and needs the admin role.

## Notes

- **Data on takeover.** A guardian that takes over a unit starts from the data the application restores; the sample application adopts a snapshot.
- **Ordering of feed items.** Items are ordered per pair of cells; the application's feed interleaves streams.
- **Idempotency by `op`.** Applications process items idempotently by `op`. A retry after an expired lease can deliver an item again, and so can a move of the inbox holder while the application holds a lease on an item at the old holder, because deduplication is per holder.
- **Root proofs** come from the agent's own journal (`cell_create` entries), the panel and gossip.
- **Firewall.** The duty opens the agent's port 7401 to the server's containers (`iifname "podman*"`).
- **Large bundles** travel inside duty calls as base64. Keep `max_bundle_bytes` within what one HTTP request should carry.
