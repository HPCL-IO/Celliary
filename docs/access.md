# Access: passkeys, hardware keys and key files

How admins sign in to the panel, and the panel API changes that came with this block. The rules are in [specification.md](specification.md), sections 11 and 15.

## Ways to sign in

| Adapter | Where | How |
|---|---|---|
| Password and one-time code | Panel, command line | `POST /api/v1/login`. The code is asked for when the admin has one. |
| Key file | Panel, command line | The panel sends a challenge, the key signs it, `POST /api/v1/login/key`. |
| Passkey | Panel | WebAuthn: `POST /api/v1/login/passkey/start`, then `.../finish`. |
| Hardware key | Panel (WebAuthn), command line (external signer) | Same as a passkey in the browser; must keep its key on the device. |

### Key files in the browser

The sign-in screen has **Sign in with a key file**. The admin picks the file that `celliary init` or `celliary` wrote (version 1: `public_key`, and `seed` or `encrypted`).

- The file is read and opened in the browser, in WebAssembly. It is never uploaded.
- An encrypted file asks for its password. It is opened with the file's own Argon2id parameters and XChaCha20-Poly1305, the same as `celliary-trust`. Files that need more than 1 GiB of memory are refused; sign in from the command line instead.
- The browser fetches a challenge, checks that it is a sign-in challenge for the admin id typed (`celliary-login-v1`), signs it with Ed25519 and sends only the signature.
- The decrypted key is wiped from memory after signing.

### Passkeys and hardware keys

- **Registering.** A signed-in admin adds a key on the admins screen: **Add a passkey** or **Add a hardware key**. The panel writes `admin_passkey_add` with the credential's public part only: the credential id, the COSE public key, the counter at registration and the authenticator's flags.
- **Hardware keys** are asked for as cross-platform authenticators. A key that copies itself to other devices (backup eligible) is refused as a hardware key; add it as a passkey instead.
- **Attestation.** When `passkeys.attestation_ca` lists makers' root certificates, a hardware key must prove its maker: the panel asks for direct attestation and accepts the key only if its attestation chains to one of those certificates (any model of that maker). Otherwise it answers `passkey_rejected`. The key list marks such keys **attested**. Passkeys are never asked for attestation, because phones and password managers do not give one. With the list empty, hardware keys are registered without attestation, as before.
- **Passkeys are discoverable.** The panel asks for a resident key when a passkey is registered (`residentKey: preferred`), so the device remembers which admin it belongs to.
- **User verification is required** (a PIN, fingerprint or face). The key is the whole sign-in, so it must prove the person, not just a touch.
- **Signing in.** The admin presses **Sign in with a passkey or hardware key**. With the admin id typed, the browser offers that admin's keys. With the field empty, the browser offers the passkeys saved on the device; the panel finds the admin from the credential id and the user handle (derived from the admin id), and refuses a credential that does not belong to an admin who is not revoked. Failed attempts count towards the same lock as passwords and key files; a sign-in without an id counts against the admin it turns out to be.
- **Counters.** Each voter keeps the last signature counter it saw in memory and refuses a counter that goes back. The journal holds the counter at registration only, so a cloned key is caught per voter, not across the comb.
- **Removing.** The admins screen lists every admin's keys under **Keys**. **Remove** writes `admin_passkey_remove`, within the remover's rights.

## Which adapters are allowed

Two things decide it:

1. **The comb setting `login.adapters`**, a list of adapters: `key_file`, `hardware_key`, `password`, `otp`, `passkey`. It applies to every sign-in path. Unset, or an empty list, allows all of them, so a bad setting cannot lock every admin out.

   ```json
   { "type": "setting_set", "key": "login.adapters", "value": ["key_file", "hardware_key", "passkey"] }
   ```

   - The password path needs `password`.
   - The key path needs `key_file` or `hardware_key`, because a hardware key signs the same challenge through the command line's external signer.
   - Passkeys need `passkey` or `hardware_key`, matching the kind of the key.

2. **The admin's grant** (`AdminInfo.adapters`). A passkey needs `passkey` in the grant, and a hardware key needs `hardware_key`, both to register and to sign in. Key files and passwords are not checked against the grant yet, because the owner created by `init` is granted only `key_file` and sets a password later.

`GET /api/v1/login/methods` shows the allowed adapters and the passkey relying party. The sign-in screen hides the buttons the comb does not allow.

## Configuration

Passkeys are bound to a relying party: a domain the browser checks against the address it shows. Browsers allow WebAuthn only on `localhost` or over HTTPS, and never on a bare IP address.

The agent's configuration gets a `[passkeys]` section (defaults shown):

```toml
[passkeys]
rp_id = "localhost"        # the domain passkeys are bound to
rp_name = "Celliary"       # the name the browser shows
origins = []               # exact origins, such as "https://panel.acme.example:7400"
attestation_ca = []        # PEM files with makers' root certificates, such as "/etc/celliary/yubico-root.pem"
```

- With `origins` empty, the panel accepts `https://<rp_id>` and its subdomains on any port, and `http://localhost` on any port when `rp_id` is `localhost`. This is what an SSH tunnel to the panel needs:

  ```sh
  ssh -L 7400:127.0.0.1:7400 celliary-admin@10.0.1.11
  # then open http://localhost:7400
  ```

- With `origins` set, only those origins are accepted, exactly.
- Keys registered under one `rp_id` do not work under another. The key list says so.
- A file in `attestation_ca` that cannot be read or holds no certificate stops hardware-key registration with 503 and a message naming the file; sign-in is not affected. Get the root certificates from the makers (for example Yubico's attestation root) and copy them to every voter.

## Panel API

| Endpoint | What |
|---|---|
| `GET /api/v1/login/methods` | Allowed adapters and the relying party. Public. |
| `POST /api/v1/login/passkey/start` | `{ admin }`, or `{}` for a passkey saved on the device; returns `{ ticket, options, expires_ms }` for `navigator.credentials.get`. |
| `POST /api/v1/login/passkey/finish` | `{ ticket, credential }`; returns a session like the other sign-ins. |
| `POST /api/v1/passkeys/register/start` | `{ kind: passkey \| hardware_key, label }`; returns options for `navigator.credentials.create`. |
| `POST /api/v1/passkeys/register/finish` | `{ ticket, credential }`; writes `admin_passkey_add`. |
| `GET /api/v1/admins/{admin}/passkeys` | The admin's keys, each with `usable`, `attested`, and a `note` when it cannot sign in here. |
| `DELETE /api/v1/admins/{admin}/passkeys/{credential}` | Writes `admin_passkey_remove`. |

Options and answers use the WebAuthn JSON form, with binary fields in base64url. A ticket lives five minutes on the voter that issued it.

### Other changes in the panel API

- **Latency.** `GET /api/v1/latency` returns every pair of cells. It reads the reports of every reachable cell, each server's `cell_rtt_ms`, and averages both directions (`cells`), with each direction in `directed`. Cells it cannot read are listed in `missing`. The overview's `faces` still come from this cell's own reports, because the overview is fetched every few seconds.
- **Alerts.** Alerts in the overview, a cell and a server carry `server` when they are about one; older alerts get it from their key. A cell's detail has its active `alerts`.
- **Events.** Each `version` event on `GET /api/v1/events` now says what changed: `entries`, `kinds`, `keys` (as in conflicts, such as `server/madrid-a-1/state`), `cells` and `servers`. `full` is true when the change cannot be described (more than 500 entries, or a merge with no new entries), and the client should refetch everything.
- **Releases.** `GET /api/v1/releases` (`level`, `app`, `active`, `limit`) returns releases with their steps, each with its text and how long it took.

## How to check it

- `cargo test -p celliary-panel --test access`: registration, sign-in, replay, a forged signature, removal, hardware keys, grants and the comb setting, origins outside the configuration, latency pairs, events and releases. WebAuthn runs against software authenticators (`webauthn-authenticator-rs`): `SoftPasskey` for passkeys and sign-in without an id, `SoftToken` with its own attestation CA for attested hardware keys.
- `cargo test -p celliary-ui keyfile`: the browser's key-file code opens files written by `celliary-trust`, with and without a password, and signs a challenge the panel accepts.
- In a browser, without a comb: build the UI (`crates/celliary-ui/build.sh`), then run
  `CELLIARY_ACCESS_DIR=<folder> cargo test -p celliary-panel --test access serve_for_a_browser -- --ignored --nocapture`.
  It serves a test comb and the UI on `http://localhost:24000` for 20 minutes (`CELLIARY_ACCESS_PORT`, `CELLIARY_ACCESS_MINUTES`) and writes test key files to the folder: `ann.key` (sealed; its password in `ann.password`) and `bob.key` (no password). Sign in as `ann` or `bob` with **Sign in with a key file**.
- On a comb: open the panel through a tunnel at `http://localhost:7400`, add a passkey on the admins screen, sign out, and sign in with it.

## Notes

- **A grant's adapters** change with a new `admin_grant`, which resets the admin's password and keys. The owner made by `init` may use every adapter: key file, passkey, hardware key, password and one-time codes.
- **Attestation.** `attestation_ca` trusts a maker's root certificates.
- **Sign-in without a typed id** uses a passkey saved on the device as a resident key; any other passkey signs in with the admin id typed.
