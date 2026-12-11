# Secrets: OpenBao, application secrets, certificates and DNS

How the `secrets` duty keeps OpenBao in every cell, hands secrets to applications, rotates them, gets public certificates and keeps DNS in step. The rules are in [specification.md](specification.md), sections 5, 8, 10 and 15. The code is in `crates/celliary-secrets`; the edge listeners are in `crates/celliary-net/src/envoy.rs`; the panel API is in `crates/celliary-panel/src/api_secrets.rs`.

## What it does

### OpenBao on every voter

- Every active voter runs the unit `celliary-secrets-openbao` (image `openbao/openbao:2.4.4`, host network) with integrated Raft storage. Files: `data_dir/secrets/openbao/config` (configuration and TLS) and `data_dir/secrets/openbao/data` (Raft).
- Listeners: `https://<address>:8200` for the API and Raft joins, `:8201` for cluster traffic, both TLS; `http://127.0.0.1:8210` for the local agent only. Each voter has its own CA and certificate (`config/tls`), with its address, server id, `localhost` and `127.0.0.1` as names.
- **Initialisation.** The active voter with the lowest id initialises OpenBao with three key shares, two needed. It deals the shares round robin to the voters of the cell (one each with three voters) and seals each voter's shares and the root token to that voter's node key: X25519 derived from the Ed25519 key, a fresh ephemeral key, BLAKE3 key derivation, ChaCha20-Poly1305. It writes `vault_init` with only these sealed values, and keeps a copy in `data_dir/secrets/vault-init.json` in case the journal write is lost.
- **Joining.** The other voters ask a peer for its CA (`secrets/ca`, signed reply) and join its Raft cluster, the initialising voter first.
- **Unsealing.** After any restart a voter opens its own share and asks another voter for one more with `secrets/share`. The answer is sealed to the caller and signed by the answering voter; only active voters of the same cell may ask. One voter alone cannot unseal; two voters up are enough, with no human step.
- **New shares when voters change.** The shares always belong to the voters of the cell. When a voter joins or leaves, the first active voter that holds a share (the dealer) rekeys OpenBao: one share per voter (at least three), two needed. It seals the new shares and the root token to each voter as above and writes `vault_rekey`. A removed voter's old share no longer opens anything. The new shares are kept in `data_dir/secrets/vault-rekey.json` until the entry is in the journal, so a crash between the rekey and the write loses nothing; a voter that restarts in that window tries the pending shares first.
- **Raft membership.** The dealer removes from OpenBao's Raft cluster every peer that is not a voter of the cell any more, one per round (`sys/storage/raft/remove-peer`), and never itself.
- **Audit.** Every voter's OpenBao has the file audit device `celliary`, which writes every request and response, with secret values hashed (HMAC), to the unit's output: `journalctl -u celliary-secrets-openbao` or `podman logs celliary-secrets-openbao`. journald keeps it for a month (the `journald` role of [ops.md](ops.md)).
- **Races.** If two voters initialised at once, the one whose `vault_init` lost the merge wipes its data and joins the winner. A voter that holds OpenBao data no journal entry explains is wiped and initialised again.
- **Tokens.** The root token is used only for setup (KV v2 mount `celliary`, five versions, policy `celliary-agent`) and to create scoped, periodic tokens (24 hours, renewed hourly). Voters without a share of the root token get theirs with `secrets/token`.

### The secret store

- `secret_store()` gives other duties one store; they reach it through `node.secrets()`. Paths are plain (`net/ziti/admin`); values are string maps.
- On a voter with a healthy OpenBao it is OpenBao KV v2 with the scoped token. On workers, and on a voter whose OpenBao is not ready, it calls the voters of the cell with `secrets/store` (reads come back sealed to the caller, writes go sealed to the voter, every reply is signed).
- Who may use what (`store::may_use`): voters of the cell use everything; workers read `app/<level>/<app>/…` only for applications placed on them and may not write application secrets; `shared/cert/…` is readable by entry servers only; other `shared/…` paths stay on voters; voters of other cells only replicate `app/` and `shared/` paths.
- On a simulated node (`celliary demo`, the in-process harness) the store is an in-memory store per cell, OpenBao is simulated, and certificates are self-signed with the issuer `simulated` instead of being ordered from an ACME server.

### Application secrets

- Values live at `app/<level>/<app>/<name>` (a level-wide secret uses `-` for the app) as `value`, `version`, `source` (`admin` or `generated`) and `rotated_ms`. The journal only has `secret_set` with the version, or `secret_remove`.
- A declared secret that no admin has set is generated (32 random bytes, base64) by the cell controller of the first reachable cell where it is needed and copied to the others. The cells are those where the application lives and their guardians, or every cell for `shared = true` and level-wide secrets.
- Every minute each cell controller pulls what its cell lacks from other cells.
- `container()` adds `Secret=celliary-<level>-<app>-<name>,type=env,target=<NAME>` for the secrets a component lists (all declared secrets when it lists none). An app value takes precedence over a level-wide value, unless only the level value was set by an admin.
- Every 30 seconds each server runs `podman secret create --replace` for the secrets of the applications placed on it, from a 0600 file in `data_dir/secrets/tmp` that is removed right after. Podman secrets no longer needed are removed.
- Applications see a new value at their next start or release.

### Rotation

- The controller of the first reachable cell writes `secrets_rotate` with the reason `scheduled: certificates` every 30 days and `scheduled: passwords` every 90 days, counted from the comb's creation or the last such rotation.
- A rotation of passwords (or a manual one) regenerates generated secrets, replaces the scoped OpenBao tokens, and leaves admin-set values alone. A rotation of certificates reissues the OpenBao TLS certificates, one voter every two minutes so that a cell never loses its quorum. A manual rotation of the whole comb also renews ACME certificates.
- Revoking an admin writes `secrets_rotate` with the admin's scope from the journal and the reason `admin <id> revoked`, once.
- **For other duties.** Read `state.rotations`. Rotate what you generated when an entry's scope covers it, its reason is not `scheduled: certificates`, and its time is later than your value's. Keep your own rotation time next to the value (as `rotated_ms`), and do the work idempotently, because every server sees the same entries.

### Certificates

- Every public domain of a manifest (`public = { domain = … }`) and every domain set with `cert_set` gets a certificate. The issuer is the cell controller of the first reachable cell where the domain's application lives.
- ACME (`instant-acme`): HTTP-01 by default, DNS-01 for wildcards or when an admin chooses it. The account and the certificates live in the secret store under `shared/acme/account` and `shared/cert/<domain>` (a wildcard `*` is written `_`) and are copied to every reachable cell. `cert_issued` records the expiry, fingerprint and issuer. Renewal starts 30 days before expiry. A failed order raises an alert and is retried after 30 minutes.
- HTTP-01: the issuer pushes the token to the entry servers of the domain's cells (`secrets/challenge`); their edge Envoy sends `/.well-known/acme-challenge/` from port 80 to the agent (port 7401), which answers from memory.
- DNS-01: TXT records through Cloudflare, or through own DNS on the entry servers.
- An admin may upload a certificate and key instead; the duty checks that they match and cover the domain.
- **Edge.** Entry servers of the cells where a public domain's application lives run `celliary-secrets-edge` (Envoy 1.39.6, host network, admin `127.0.0.1:9902`, files in `data_dir/secrets/edge`). Port 80 answers ACME challenges and redirects everything else to HTTPS; port 443 serves each domain with its certificate (SNI) and sends traffic to the booked port of the application on every server of the cell that runs an active copy (itself on `127.0.0.1`). Certificates are inline in one SDS file per domain, written atomically before listeners and clusters, so a new certificate takes effect without a restart.

### DNS

- `provider` (Cloudflare): the controller of the first reachable cell keeps the A and AAAA records of every public domain equal to the entry servers of the cells where its application lives, every 5 minutes and whenever that list changes. It only touches A and AAAA records of those names. The API token is in the secret store at `shared/dns/cloudflare` (key `token`).
- `manual`: `GET /api/v1/dns/records` lists the records to create by hand.
- `own`: every entry server runs Hickory DNS 0.26.4 (`celliary-secrets-dns`, port 53) with a generated zone per domain: SOA, NS (`ns1…` = every entry server of the comb), A/AAAA and ACME TXT records. The zone apex is the longest suffix listed in the setting `secrets.dns_zones`, otherwise the last two labels.
- **Records follow the entry servers.** In `provider` and `own` mode an entry server is left out of the A and AAAA records while its last report is older than 30 seconds or its cell is unreachable, and comes back with its next report. A domain never loses all its records this way: when every entry server of its cells would be left out, all of them stay. The TTL is 60 seconds. `GET /api/v1/dns/records` lists the servers left out (`left_out`). A server that never reported to the deciding server since it started is kept until the controller declares it dead.

## Panel API

| Endpoint | Rights |
|---|---|
| `GET /api/v1/secrets` | any admin; only secrets in the admin's scope; metadata, never values |
| `PUT /api/v1/secrets/{level}/{app}/{name}` `{"value": …}` | may write `secret_set` (operator or admin in scope); `app` is `-` for a level-wide secret |
| `DELETE /api/v1/secrets/{level}/{app}/{name}` | may write `secret_remove` |
| `POST /api/v1/secrets/rotate` `{"scope"?, "reason"?}` | may write `secrets_rotate`; the admin's scope by default |
| `GET /api/v1/vault`, `GET /api/v1/vault?cell=<cell>` | any admin; another cell is asked live |
| `GET /api/v1/certs`, `PUT /api/v1/certs/{domain}`, `POST /api/v1/certs/{domain}/renew` | `cert_set` (admin); renewal writes `secrets_rotate` with reason `certificate: <domain>` |
| `GET /api/v1/dns`, `PUT /api/v1/dns`, `GET /api/v1/dns/records` | `dns_set` is comb-wide |
| `PUT /api/v1/s3-keys/{name}` `{"access_key", "secret_key"}` | `s3_keys_set` is comb-wide (admin); stores the keys at `shared/s3/<name>` in every cell and writes only the reference to the journal |

Values are checked against the rights before anything is written to OpenBao, and never appear in a response or the journal.

## Configuration

In the agent configuration, section `[secrets]`. Every field is optional.

```toml
[secrets]
openbao_image = "docker.io/openbao/openbao:2.4.4"
acme_directory = "https://acme-v02.api.letsencrypt.org/directory"
# acme_root = "/etc/celliary/acme-root.pem"     # extra CA for a private ACME server
# acme_contact = "ops@example.org"
cloudflare_api = "https://api.cloudflare.com/client/v4"
dns_image = "docker.io/hickorydns/hickory-dns:0.26.4"
dns_port = 53
agent_port = 7401                                  # where the edge sends ACME challenges

[secrets.openbao]
api = 8200
cluster = 8201
local = 8210

[secrets.edge]
http_port = 80
https_port = 443
admin_port = 9902
image = "docker.io/envoyproxy/envoy:distroless-v1.39.6"
```

Comb settings (`setting_set`): `secrets.cert_rotation_days` (30), `secrets.password_rotation_days` (90), `secrets.dns_zones` (a list of zone names).

The firewall must let the voters of a cell reach each other on 8200 and 8201, and let the internet reach entry servers on 80 and 443 (and 53 TCP and UDP with own DNS).

## How to check it

- `GET /api/v1/vault`: who initialised OpenBao, which voters hold sealed shares, and each voter's `openbao` service (`unsealed`, `sealed`, `waiting to join …`). `GET /api/v1/vault?cell=<cell>` asks a voter of another cell for the same live status (`secrets/vault-status` over the node API) and adds that cell's reports.
- On a voter: `curl -s http://127.0.0.1:8210/v1/sys/seal-status`.
- `GET /api/v1/secrets`: `present`, `source`, `version` per secret; `podman secret ls --filter label=celliary.secret=app` on a worker.
- `GET /api/v1/certs`: expiry, issuer and the last ACME error; on an entry server `curl -v https://<domain>/` and `ls data_dir/secrets/edge`.
- `GET /api/v1/dns/records`, and `dig @<entry server> <domain>` with own DNS.
- Tests: `cargo test -p celliary-secrets` (unit tests and a simulated cell). Against real tools, with Podman: `cargo test -p celliary-secrets --test real -- --ignored --test-threads 1` starts OpenBao (three voters), Pebble with its challenge test server and a Cloudflare mock, Hickory DNS and Envoy in containers named `celliary-secrets-*` on host ports 19000–19999, and removes them afterwards.

## Notes

- DNS records are managed through the Cloudflare API; with another provider use `manual` or `own` DNS.
- Own DNS restarts Hickory when its records change (ACME TXT records, an entry server left out or back); for a second or two that server does not answer and resolvers ask another entry server.
- An admin replaces uploaded certificates.
- The seal is Shamir, so a cell depends on no provider's KMS or HSM. Unsealing is automatic among the voters and needs two of them up.
