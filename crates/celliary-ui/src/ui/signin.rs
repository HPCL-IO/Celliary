use crate::api::{self, ApiErr, LoginMethods};
use crate::dto::{Health, LoginResponse};
use crate::store::*;
use crate::ui::kit::*;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};

#[derive(Clone, PartialEq)]
enum Problem {
    None,
    Wrong(String),
    Locked(String),
    Other(String),
}

pub mod keyfile {
    use argon2::{Algorithm, Argon2, Params, Version};
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
    use chacha20poly1305::aead::{Aead, Payload};
    use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
    use ed25519_dalek::{Signer, SigningKey};
    use serde::Deserialize;
    use zeroize::{Zeroize, Zeroizing};

    const VERSION: u32 = 1;
    const MAX_M_COST: u32 = 1024 * 1024;
    const MAX_T_COST: u32 = 64;
    const MAX_P_COST: u32 = 16;

    #[derive(Deserialize)]
    struct Kdf {
        algorithm: String,
        m_cost: u32,
        t_cost: u32,
        p_cost: u32,
    }

    #[derive(Deserialize)]
    struct Encrypted {
        kdf: Kdf,
        salt: String,
        nonce: String,
        ciphertext: String,
    }

    #[derive(Deserialize)]
    pub struct KeyFile {
        version: u32,
        pub public_key: String,
        seed: Option<String>,
        encrypted: Option<Encrypted>,
    }

    impl Drop for KeyFile {
        fn drop(&mut self) {
            if let Some(s) = self.seed.as_mut() {
                s.zeroize();
            }
        }
    }

    fn bytes(field: &str, text: &str) -> Result<Vec<u8>, String> {
        B64.decode(text.trim())
            .map_err(|_| format!("The key file's {field} is damaged."))
    }

    impl Encrypted {
        fn open(&self, password: &str, public_key: &str) -> Result<Zeroizing<Vec<u8>>, String> {
            if self.kdf.algorithm != "argon2id" {
                return Err(format!(
                    "This key file is sealed with {}, which the panel cannot open.",
                    self.kdf.algorithm
                ));
            }
            if self.kdf.m_cost > MAX_M_COST
                || self.kdf.t_cost > MAX_T_COST
                || self.kdf.p_cost > MAX_P_COST
            {
                return Err(
                    "This key file needs more memory than a browser gives; sign in from the command line."
                        .into(),
                );
            }
            let params =
                Params::new(self.kdf.m_cost, self.kdf.t_cost, self.kdf.p_cost, Some(32))
                    .map_err(|e| format!("The key file's sealing parameters are invalid: {e}"))?;
            let salt = bytes("salt", &self.salt)?;
            let nonce: [u8; 24] = bytes("nonce", &self.nonce)?
                .try_into()
                .map_err(|_| "The key file's nonce is damaged.".to_string())?;
            let ciphertext = bytes("ciphertext", &self.ciphertext)?;
            let mut key = Zeroizing::new([0u8; 32]);
            Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
                .hash_password_into(password.as_bytes(), &salt, &mut key[..])
                .map_err(|e| format!("The key file could not be unlocked: {e}"))?;
            let cipher = XChaCha20Poly1305::new_from_slice(&key[..])
                .map_err(|_| "The key file could not be unlocked.".to_string())?;
            let aad = format!("celliary-keyfile-v1\n{public_key}");
            cipher
                .decrypt(
                    &XNonce::from(nonce),
                    Payload {
                        msg: &ciphertext,
                        aad: aad.as_bytes(),
                    },
                )
                .map(Zeroizing::new)
                .map_err(|_| "Wrong password for this key file.".to_string())
        }
    }

    impl KeyFile {
        pub fn parse(text: &str) -> Result<Self, String> {
            let file: KeyFile = serde_json::from_str(text)
                .map_err(|_| "This is not a Celliary key file.".to_string())?;
            if file.version != VERSION {
                return Err(format!(
                    "This key file has version {}; this panel reads version {VERSION}.",
                    file.version
                ));
            }
            if bytes("public key", &file.public_key)?.len() != 32 {
                return Err("The key file's public key is damaged.".into());
            }
            match (&file.seed, &file.encrypted) {
                (Some(_), None) | (None, Some(_)) => Ok(file),
                _ => Err("This is not a Celliary key file.".into()),
            }
        }

        pub fn encrypted(&self) -> bool {
            self.encrypted.is_some()
        }

        pub fn signer(&self, password: Option<&str>) -> Result<SigningKey, String> {
            let seed = match (&self.seed, &self.encrypted, password) {
                (Some(seed), None, _) => Zeroizing::new(bytes("key", seed)?),
                (None, Some(e), Some(pw)) if !pw.is_empty() => e.open(pw, &self.public_key)?,
                _ => return Err("This key file is encrypted; enter its password.".into()),
            };
            let mut raw: [u8; 32] = seed
                .as_slice()
                .try_into()
                .map_err(|_| "The key in this file is damaged.".to_string())?;
            let key = SigningKey::from_bytes(&raw);
            raw.zeroize();
            if B64.encode(key.verifying_key().to_bytes()) != self.public_key.trim() {
                return Err("The key in this file does not match its public key.".into());
            }
            Ok(key)
        }
    }

    pub fn sign(key: &SigningKey, message: &str) -> String {
        B64.encode(key.sign(message.as_bytes()).to_bytes())
    }

    pub fn is_login_challenge(message: &str, admin: &str) -> bool {
        let mut parts = message.split('\n');
        parts.next() == Some("celliary-login-v1")
            && parts.next() == Some(admin)
            && parts.next().is_some_and(|n| !n.is_empty())
            && parts.next().is_some_and(|e| e.parse::<u64>().is_ok())
            && parts.next().is_none()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use celliary_core::crypto::{KeyPair, verify_b64};
        use celliary_trust::{KdfParams, KeyFile as TrustKeyFile};

        const KDF: KdfParams = KdfParams::argon2id(256, 1, 1);

        #[test]
        fn opens_what_the_command_line_writes() {
            let pair = KeyPair::generate();
            let sealed = TrustKeyFile::create_with(&pair, Some("correct horse"), &KDF).unwrap();
            let file = KeyFile::parse(&sealed.to_json()).unwrap();
            assert!(file.encrypted());
            assert!(file.signer(None).is_err());
            assert_eq!(
                file.signer(Some("wrong horse")).err().unwrap(),
                "Wrong password for this key file."
            );
            let key = file.signer(Some("correct horse")).unwrap();
            let message = "celliary-login-v1\nann\nabc\n1765000000";
            assert!(is_login_challenge(message, "ann"));
            verify_b64(&pair.public_b64(), message.as_bytes(), &sign(&key, message)).unwrap();

            let plain = TrustKeyFile::create(&pair, None).unwrap();
            let file = KeyFile::parse(&plain.to_json()).unwrap();
            assert!(!file.encrypted());
            let key = file.signer(None).unwrap();
            verify_b64(&pair.public_b64(), b"x", &sign(&key, "x")).unwrap();
        }

        #[test]
        fn refuses_damaged_files_and_foreign_messages() {
            let pair = KeyPair::generate();
            let mut v: serde_json::Value =
                serde_json::from_str(&TrustKeyFile::create(&pair, None).unwrap().to_json())
                    .unwrap();
            v["public_key"] = KeyPair::generate().public_b64().into();
            let file = KeyFile::parse(&v.to_string()).unwrap();
            assert!(file.signer(None).is_err());
            v["version"] = 2.into();
            assert!(KeyFile::parse(&v.to_string()).is_err());
            assert!(KeyFile::parse("{}").is_err());
            assert!(KeyFile::parse("not json").is_err());
            let mut heavy: serde_json::Value = serde_json::from_str(
                &TrustKeyFile::create_with(&pair, Some("pw"), &KDF)
                    .unwrap()
                    .to_json(),
            )
            .unwrap();
            heavy["encrypted"]["kdf"]["m_cost"] = (4u32 * 1024 * 1024).into();
            let file = KeyFile::parse(&heavy.to_string()).unwrap();
            assert!(
                file.signer(Some("pw"))
                    .unwrap_err()
                    .contains("command line")
            );
            assert!(!is_login_challenge("celliary-login-v1\nbob\nabc\n1", "ann"));
            assert!(!is_login_challenge("celliary-root-v1\nann\nabc\n1", "ann"));
            assert!(!is_login_challenge(
                "celliary-login-v1\nann\nabc\n1\nmore",
                "ann"
            ));
        }
    }
}

struct LoadedKey {
    file: keyfile::KeyFile,
}

async fn key_sign_in(
    admin: &str,
    key: &keyfile::KeyFile,
    password: Option<String>,
) -> Result<LoginResponse, ApiErr> {
    let fail = |m: String| ApiErr::new(0, "keyfile", m);
    api::sleep(30).await;
    let signer = key.signer(password.as_deref()).map_err(fail)?;
    let challenge: Value = api::post_open("/login/challenge", &json!({ "admin": admin })).await?;
    let nonce = challenge["nonce"].as_str().unwrap_or_default().to_string();
    let message = challenge["message"].as_str().unwrap_or_default();
    if !keyfile::is_login_challenge(message, admin) {
        return Err(fail(
            "The panel asked to sign something that is not a sign-in challenge; nothing was signed."
                .into(),
        ));
    }
    let signature = keyfile::sign(&signer, message);
    drop(signer);
    api::post_open(
        "/login/key",
        &json!({ "admin": admin, "nonce": nonce, "signature": signature }),
    )
    .await
}

fn allows(methods: &Option<LoginMethods>, kinds: &[&str]) -> bool {
    match methods {
        Some(m) if !m.adapters.is_empty() => {
            kinds.iter().any(|k| m.adapters.iter().any(|a| a == k))
        }
        _ => true,
    }
}

#[component]
pub fn SignIn() -> impl IntoView {
    let c = ctx();
    let admin = RwSignal::new(load(false, "celliary.last-admin").unwrap_or_default());
    let password = RwSignal::new(String::new());
    let otp = RwSignal::new(String::new());
    let need_otp = RwSignal::new(false);
    let busy: RwSignal<Option<&'static str>> = RwSignal::new(None);
    let problem = RwSignal::new(Problem::None);
    let health: RwSignal<Option<Result<Health, ApiErr>>> = RwSignal::new(None);
    let methods: RwSignal<Option<LoginMethods>> = RwSignal::new(None);
    let loaded: StoredValue<Option<LoadedKey>, LocalStorage> = StoredValue::new_local(None);
    let key_name: RwSignal<Option<(String, bool)>> = RwSignal::new(None);
    let key_password = RwSignal::new(String::new());
    let file_input = NodeRef::<leptos::html::Input>::new();
    let webauthn = api::webauthn_ready();
    spawn_local(async move {
        let r = api::get_open::<Health>("/health").await;
        health.try_set(Some(r));
    });
    spawn_local(async move {
        if let Ok(m) = api::get_open::<LoginMethods>("/login/methods").await {
            methods.try_set(Some(m));
        }
    });
    focus_id(if admin.get_untracked().is_empty() {
        "si-admin"
    } else {
        "si-password"
    });

    let fail = move |e: ApiErr| {
        busy.set(None);
        match (e.status, e.code.as_str()) {
            (423, _) | (_, "locked") => problem.set(Problem::Locked(e.text())),
            (401, _) => problem.set(Problem::Wrong(if e.message.is_empty() {
                "Wrong admin id or credentials.".into()
            } else {
                e.text()
            })),
            (0, "network") => problem.set(Problem::Other(
                "The panel did not answer. Check that you are on the comb's network.".into(),
            )),
            _ => problem.set(Problem::Other(e.text())),
        }
    };
    let done = move |a: String, r: LoginResponse| {
        save(false, "celliary.last-admin", Some(&a));
        password.set(String::new());
        key_password.set(String::new());
        loaded.set_value(None);
        key_name.set(None);
        c.signed_in(Session {
            token: r.token,
            expires_ms: r.expires_ms,
            admin: r.admin,
        });
    };
    let admin_id = move || -> Option<String> {
        let a = admin.get_untracked().trim().to_string();
        if a.is_empty() {
            problem.set(Problem::Wrong("Enter your admin id first.".into()));
            focus_id("si-admin");
            None
        } else {
            Some(a)
        }
    };

    let submit = move |e: leptos::ev::SubmitEvent| {
        e.prevent_default();
        if busy.get_untracked().is_some() {
            return;
        }
        if let Some((_, encrypted)) = key_name.get_untracked() {
            let Some(a) = admin_id() else { return };
            let pw = key_password.get_untracked();
            if encrypted && pw.is_empty() {
                problem.set(Problem::Wrong("Enter the key file's password.".into()));
                focus_id("si-key-password");
                return;
            }
            busy.set(Some(if encrypted {
                "Unlocking the key…"
            } else {
                "Signing the challenge…"
            }));
            problem.set(Problem::None);
            spawn_local(async move {
                let r = sign_loaded(&a, encrypted.then_some(pw), loaded).await;
                key_password.set(String::new());
                match r {
                    Ok(r) => done(a, r),
                    Err(e) => fail(e),
                }
            });
            return;
        }
        if !methods.with_untracked(|m| allows(m, &["password"])) {
            problem.set(Problem::Other(
                "This comb does not allow passwords; choose a way to sign in below.".into(),
            ));
            return;
        }
        let (a, p, o) = (
            admin.get_untracked().trim().to_string(),
            password.get_untracked(),
            otp.get_untracked().trim().to_string(),
        );
        if a.is_empty() || p.is_empty() {
            problem.set(Problem::Wrong("Enter your admin id and password.".into()));
            return;
        }
        busy.set(Some("Signing in…"));
        problem.set(Problem::None);
        spawn_local(async move {
            let mut body = json!({ "admin": a, "password": p });
            if !o.is_empty() {
                body["otp"] = json!(o);
            }
            match api::post_open::<LoginResponse>("/login", &body).await {
                Ok(r) => done(a, r),
                Err(e) if e.code == "otp_required" => {
                    busy.set(None);
                    need_otp.set(true);
                    problem.set(Problem::None);
                    focus_id("si-otp");
                }
                Err(e) => {
                    if e.status == 401 {
                        otp.set(String::new());
                    }
                    fail(e)
                }
            }
        });
    };

    let passkey = move |_| {
        if busy.get_untracked().is_some() {
            return;
        }
        let a = admin.get_untracked().trim().to_string();
        busy.set(Some("Waiting for your passkey…"));
        problem.set(Problem::None);
        spawn_local(async move {
            match api::passkey_sign_in((!a.is_empty()).then_some(a.as_str())).await {
                Ok(r) => done(r.admin.id.clone(), r),
                Err(e) => fail(e),
            }
        });
    };

    let pick_key = move |_| {
        if busy.get_untracked().is_some() {
            return;
        }
        if let Some(input) = file_input.get() {
            input.set_value("");
            input.click();
        }
    };

    let key_chosen = move |_| {
        let Some(input) = file_input.get() else {
            return;
        };
        let name = input
            .files()
            .and_then(|f| f.get(0))
            .map(|f| f.name())
            .unwrap_or_default();
        problem.set(Problem::None);
        spawn_local(async move {
            let text = match api::read_file(&input).await {
                Ok(Some(t)) => t,
                Ok(None) => return,
                Err(e) => return fail(e),
            };
            input.set_value("");
            let file = match keyfile::KeyFile::parse(&text) {
                Ok(f) => f,
                Err(m) => return fail(ApiErr::new(0, "keyfile", m)),
            };
            drop(text);
            let encrypted = file.encrypted();
            loaded.set_value(Some(LoadedKey { file }));
            key_name.set(Some((name, encrypted)));
            if encrypted {
                focus_id("si-key-password");
                return;
            }
            let Some(a) = admin_id() else { return };
            busy.set(Some("Signing the challenge…"));
            match sign_loaded(&a, None, loaded).await {
                Ok(r) => done(a, r),
                Err(e) => fail(e),
            }
        });
    };

    let forget_key = move |_| {
        loaded.set_value(None);
        key_name.set(None);
        key_password.set(String::new());
        problem.set(Problem::None);
    };

    view! {
        <div class="signin">
            <div class="signin-art" aria-hidden="true">
                <div class="hexfield">
                    {(0..19).map(|i| view! { <span class=format!("hx hx-{i}")></span> }).collect_view()}
                </div>
                <div class="signin-tag">
                    <p class="signin-brand"><Icon name="hex" />"Celliary"</p>
                    <p>"Applications on plain servers, in cells across the planet."</p>
                </div>
            </div>
            <div class="signin-panel">
                <form class="signin-form" on:submit=submit novalidate=true>
                    <h1>"Sign in to the panel"</h1>
                    <p class="muted">
                        {move || match health.get() {
                            None => "Checking this panel…".to_string(),
                            Some(Ok(h)) => format!("Connected to {} · {}", h.cell.unwrap_or_else(|| "a new comb".into()), h.server.unwrap_or_default()),
                            Some(Err(_)) => "This panel does not answer yet.".to_string(),
                        }}
                    </p>
                    {move || c.notice.get().filter(|n| !n.is_empty()).map(|n| view! { <div class="note info" role="status"><Icon name="info" /><p>{n}</p></div> })}
                    {move || match problem.get() {
                        Problem::None => ().into_any(),
                        Problem::Locked(m) => view! {
                            <div class="note locked" role="alert">
                                <Icon name="lock" />
                                <div>
                                    <p class="strong">"Sign-in is locked"</p>
                                    <p>{m}</p>
                                    <p class="muted small">"Wait, then try again. Another admin cannot unlock it sooner."</p>
                                </div>
                            </div>
                        }.into_any(),
                        Problem::Wrong(m) | Problem::Other(m) => view! { <div class="inline-error" role="alert"><Icon name="danger" /><p>{m}</p></div> }.into_any(),
                    }}
                    <div class="field">
                        <label for="si-admin">"Admin id"</label>
                        <input id="si-admin" type="text" autocomplete="username webauthn" autocapitalize="none" spellcheck="false" prop:value=move || admin.get() on:input=move |e| admin.set(event_target_value(&e)) />
                    </div>
                    {move || match key_name.get() {
                        Some((name, encrypted)) => view! {
                            <div class="note info" role="status">
                                <Icon name="key" />
                                <div>
                                    <p class="strong">{name}</p>
                                    <p class="muted small">"Opened in this browser. The key is not sent anywhere; only a signature of the panel's challenge is."</p>
                                </div>
                            </div>
                            {encrypted.then(|| view! {
                                <div class="field">
                                    <label for="si-key-password">"Key file password"</label>
                                    <input id="si-key-password" type="password" autocomplete="off" prop:value=move || key_password.get() on:input=move |e| key_password.set(event_target_value(&e)) />
                                </div>
                            })}
                            <button class="btn primary wide" type="submit" disabled=move || busy.get().is_some()>
                                {move || busy.get().unwrap_or(if encrypted { "Unlock and sign in" } else { "Sign in with this key" })}
                            </button>
                            <button class="btn ghost wide" type="button" on:click=forget_key disabled=move || busy.get().is_some()>"Use another way"</button>
                        }.into_any(),
                        None => view! {
                            <Show when=move || methods.with(|m| allows(m, &["password"]))>
                                <div class="field">
                                    <label for="si-password">"Password"</label>
                                    <input id="si-password" type="password" autocomplete="current-password" prop:value=move || password.get() on:input=move |e| password.set(event_target_value(&e)) />
                                </div>
                                <Show when=move || need_otp.get()>
                                    <div class="field otp">
                                        <label for="si-otp">"One-time code"</label>
                                        <input
                                            id="si-otp"
                                            type="text"
                                            inputmode="numeric"
                                            autocomplete="one-time-code"
                                            maxlength="8"
                                            class="mono"
                                            prop:value=move || otp.get()
                                            on:input=move |e| otp.set(event_target_value(&e))
                                        />
                                        <p class="hint">"Enter the code from your authenticator."</p>
                                    </div>
                                </Show>
                                <button class="btn primary wide" type="submit" disabled=move || busy.get().is_some() || matches!(problem.get(), Problem::Locked(_))>
                                    {move || busy.get().unwrap_or("Sign in")}
                                </button>
                                <p class="muted small" style="text-align:center;margin:.25rem 0">"or"</p>
                            </Show>
                            <Show when=move || methods.with(|m| allows(m, &["passkey", "hardware_key"]))>
                                <button
                                    class="btn wide"
                                    type="button"
                                    on:click=passkey
                                    disabled=move || busy.get().is_some() || !webauthn
                                    title=if webauthn { "" } else { "Passkeys need the panel on localhost or over HTTPS" }
                                >
                                    <Icon name="shield" />"Sign in with a passkey or hardware key"
                                </button>
                                {if webauthn {
                                    view! { <p class="hint">"Leave the admin id empty to pick a passkey saved on this device."</p> }.into_any()
                                } else {
                                    view! { <p class="hint">"Passkeys work when the panel is open on localhost (an SSH tunnel) or over HTTPS at its domain."</p> }.into_any()
                                }}
                            </Show>
                            <Show when=move || methods.with(|m| allows(m, &["key_file", "hardware_key"]))>
                                <button class="btn wide" type="button" on:click=pick_key disabled=move || busy.get().is_some()>
                                    <Icon name="key" />"Sign in with a key file"
                                </button>
                            </Show>
                        }.into_any(),
                    }}
                    <input
                        node_ref=file_input
                        type="file"
                        accept=".key,.json,application/json,text/plain"
                        style="display:none"
                        aria-hidden="true"
                        tabindex="-1"
                        on:change=key_chosen
                    />
                    <details class="muted small">
                        <summary>"Install a cell or connect a server"</summary>
                        <p>"Open Celliary Setup on your computer, or run " <code>"celliary setup"</code> ". Select First cell, Add server or Panel to connect over SSH."</p>
                    </details>
                    <p class="signin-foot muted small">
                        "A key file is opened in this browser and never uploaded. "
                        <a href="?demo=1">"Try the demo"</a>
                        " — a clickable comb that runs in this browser."
                    </p>
                </form>
            </div>
        </div>
    }
}

async fn sign_loaded(
    admin: &str,
    password: Option<String>,
    loaded: StoredValue<Option<LoadedKey>, LocalStorage>,
) -> Result<LoginResponse, ApiErr> {
    let Some(key) = loaded.try_update_value(|k| k.take()).flatten() else {
        return Err(ApiErr::new(0, "keyfile", "Choose the key file again."));
    };
    let r = key_sign_in(admin, &key.file, password).await;
    if r.is_err() {
        loaded.try_set_value(Some(key));
    }
    r
}
