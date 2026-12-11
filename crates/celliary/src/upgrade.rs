use crate::client::Api;
use crate::{open_key_file, show_and_act};
use celliary_core::crypto::verify_b64;
use celliary_core::*;
use celliary_trust::{ExternalSigner, RootSigner, SystemRunner};
use clap::Args;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct UpgradeArgs {
    #[arg(long, help = "Version every server moves to, such as 0.2.0")]
    pub version: String,
    #[arg(
        long = "artifact",
        value_name = "TARGET=URL",
        help = "Where servers of a target triple download the binary (repeat per target)"
    )]
    pub artifacts: Vec<String>,
    #[arg(
        long = "file",
        value_name = "TARGET=PATH",
        help = "Hash this local copy of a target's binary instead of downloading its URL"
    )]
    pub files: Vec<String>,
    #[arg(
        long = "sha256",
        value_name = "TARGET=HEX",
        help = "Use this SHA-256 for a target instead of hashing"
    )]
    pub hashes: Vec<String>,
    #[arg(long, help = "Root key file")]
    pub root_key: Option<PathBuf>,
    #[arg(
        long,
        help = "File with the root key's password (asked for when missing)"
    )]
    pub root_password_file: Option<PathBuf>,
    #[arg(
        long,
        value_name = "COMMAND",
        help = "Hardware-key signer command; it reads the message in base64url on standard input"
    )]
    pub root_signer: Option<String>,
    #[arg(
        long,
        help = "Root public key the signer holds (default: the comb's root key)"
    )]
    pub root_public: Option<String>,
    #[arg(
        long = "signature",
        help = "A root signature collected earlier (repeat for threshold roots)"
    )]
    pub signatures: Vec<String>,
    #[arg(
        long,
        help = "Print the signatures and stop, for collecting threshold signatures"
    )]
    pub sign_only: bool,
    #[arg(long, help = "Print the signed message and stop")]
    pub print_message: bool,
    #[arg(long, help = "Write the upgrade without asking for confirmation")]
    pub yes: bool,
}

fn pairs(list: &[String], what: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for item in list {
        let (k, v) = item
            .split_once('=')
            .ok_or_else(|| format!("{what} {item:?} is not TARGET=VALUE"))?;
        let k = k.trim();
        if k.is_empty()
            || !k
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
        {
            return Err(format!("{k:?} is not a target triple"));
        }
        if out.insert(k.to_string(), v.trim().to_string()).is_some() {
            return Err(format!("{what} for {k} is given twice"));
        }
    }
    Ok(out)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn valid_sha(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

pub fn hash_file(path: &Path) -> Result<String, String> {
    let mut f =
        std::fs::File::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

async fn hash_url(url: &str) -> Result<String, String> {
    let mut resp = reqwest::get(url)
        .await
        .map_err(|e| format!("cannot download {url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("{url}: HTTP {}", resp.status().as_u16()));
    }
    let mut h = Sha256::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("cannot download {url}: {e}"))?
    {
        h.update(&chunk);
    }
    Ok(hex(&h.finalize()))
}

pub async fn artifacts(a: &UpgradeArgs) -> Result<Vec<Artifact>, String> {
    let urls = pairs(&a.artifacts, "--artifact")?;
    let files = pairs(&a.files, "--file")?;
    let hashes = pairs(&a.hashes, "--sha256")?;
    if urls.is_empty() {
        return Err("name at least one --artifact TARGET=URL".into());
    }
    for k in files.keys().chain(hashes.keys()) {
        if !urls.contains_key(k) {
            return Err(format!("{k} has no --artifact URL"));
        }
    }
    let mut out = Vec::new();
    for (target, url) in urls {
        let u = reqwest::Url::parse(&url).map_err(|e| format!("{url}: {e}"))?;
        if !matches!(u.scheme(), "https" | "http") {
            return Err(format!("{url}: servers download over https or http"));
        }
        let sha256 = match (hashes.get(&target), files.get(&target)) {
            (Some(h), _) => h.to_lowercase(),
            (None, Some(p)) => hash_file(Path::new(p))?,
            (None, None) => {
                eprintln!("downloading {url} to hash it");
                hash_url(&url).await?
            }
        };
        if !valid_sha(&sha256) {
            return Err(format!("{sha256:?} is not a SHA-256 in hex"));
        }
        out.push(Artifact {
            target,
            url,
            sha256,
        });
    }
    Ok(out)
}

pub fn count_valid(comb: &CombInfo, message: &[u8], sigs: &[String]) -> (usize, usize) {
    match &comb.root_threshold {
        None => (
            usize::from(
                sigs.iter()
                    .any(|s| verify_b64(&comb.root_public, message, s).is_ok()),
            ),
            1,
        ),
        Some(t) => {
            let ok: BTreeSet<&String> = t
                .keys
                .iter()
                .filter(|k| sigs.iter().any(|s| verify_b64(k, message, s).is_ok()))
                .collect();
            (ok.len(), t.k as usize)
        }
    }
}

async fn comb_info(api: &Api) -> Result<CombInfo, String> {
    let state = api.get("/api/v1/state").await?;
    serde_json::from_value(state.get("comb").cloned().unwrap_or(Value::Null))
        .map_err(|_| "the comb is not initialised".to_string())
}

pub async fn run(a: UpgradeArgs) -> Result<(), String> {
    if a.version.trim().is_empty() || a.version.contains(char::is_whitespace) {
        return Err("give a version without spaces".into());
    }
    let arts = artifacts(&a).await?;
    let message = upgrade_message(&a.version, &arts);
    for x in &arts {
        println!("{}  {}  {}", x.target, x.sha256, x.url);
    }
    if a.print_message {
        print!("{}", String::from_utf8_lossy(&message));
        return Ok(());
    }
    let api = if a.sign_only && a.root_public.is_some() {
        None
    } else {
        Some(Api::from_session()?)
    };
    let comb = match &api {
        Some(api) => Some(comb_info(api).await?),
        None => None,
    };
    let mut sigs: Vec<String> = a.signatures.clone();
    if let Some(path) = &a.root_key {
        let key = open_key_file(path, a.root_password_file.as_deref())?;
        sigs.push(key.sign_b64(&message));
    }
    if let Some(cmd) = &a.root_signer {
        let public = match (&a.root_public, &comb) {
            (Some(p), _) => p.clone(),
            (None, Some(c)) if c.root_threshold.is_none() => c.root_public.clone(),
            _ => {
                return Err(
                    "this comb has a threshold root: pass --root-public for the signer's key"
                        .into(),
                );
            }
        };
        let argv: Vec<String> = cmd.split_whitespace().map(String::from).collect();
        let signer = ExternalSigner::new(argv, public, SystemRunner).map_err(|e| e.to_string())?;
        sigs.push(signer.sign(&message).map_err(|e| e.to_string())?);
    }
    if sigs.is_empty() {
        return Err("sign with --root-key, --root-signer or --signature".into());
    }
    if a.sign_only {
        for s in &sigs {
            println!("{s}");
        }
        return Ok(());
    }
    let comb = comb.expect("comb is known when writing");
    let (good, need) = count_valid(&comb, &message, &sigs);
    if good < need {
        return Err(format!(
            "{good} of the {need} needed root signatures match; servers would refuse this upgrade"
        ));
    }
    let action = Action::UpgradeStart {
        upgrade: ObjectId::generate("upg"),
        version: a.version.clone(),
        artifacts: arts,
        signature: sigs.join(","),
    };
    show_and_act(
        api.as_ref().expect("api is known when writing"),
        serde_json::to_value(&action).expect("action serializes"),
        a.yes,
        false,
        Vec::new(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::crypto::KeyPair;

    fn args(artifacts: &[&str], files: &[&str], hashes: &[&str]) -> UpgradeArgs {
        UpgradeArgs {
            version: "0.2.0".into(),
            artifacts: artifacts.iter().map(|s| s.to_string()).collect(),
            files: files.iter().map(|s| s.to_string()).collect(),
            hashes: hashes.iter().map(|s| s.to_string()).collect(),
            root_key: None,
            root_password_file: None,
            root_signer: None,
            root_public: None,
            signatures: Vec::new(),
            sign_only: false,
            print_message: false,
            yes: false,
        }
    }

    #[tokio::test]
    async fn artifacts_are_hashed_from_local_files_or_given() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("celliary");
        std::fs::write(&file, b"abc").unwrap();
        let a = args(
            &[
                "x86_64-unknown-linux-gnu=https://r.example.net/x86",
                "aarch64-unknown-linux-gnu=https://r.example.net/arm",
            ],
            &[&format!("x86_64-unknown-linux-gnu={}", file.display())],
            &[&format!("aarch64-unknown-linux-gnu={}", "AB".repeat(32))],
        );
        let list = artifacts(&a).await.unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].target, "aarch64-unknown-linux-gnu");
        assert_eq!(list[0].sha256, "ab".repeat(32));
        assert_eq!(
            list[1].sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(
            artifacts(&args(&["x=ftp://r.example.net/x"], &[], &[]))
                .await
                .is_err()
        );
        assert!(
            artifacts(&args(&["x=https://a", "x=https://b"], &[], &[]))
                .await
                .is_err()
        );
        assert!(artifacts(&args(&[], &[], &[])).await.is_err());
        assert!(
            artifacts(&args(&["x=https://a"], &[], &["y=00"]))
                .await
                .is_err()
        );
    }

    #[test]
    fn signatures_count_against_single_and_threshold_roots() {
        let root = KeyPair::generate();
        let arts = vec![Artifact {
            target: "x86_64-unknown-linux-gnu".into(),
            url: "https://r.example.net/x".into(),
            sha256: "a".repeat(64),
        }];
        let msg = upgrade_message("0.2.0", &arts);
        let single = CombInfo {
            id: CombId::new("acme").unwrap(),
            name: "Acme".into(),
            root_public: root.public_b64(),
            root_threshold: None,
            created: Hlc::new(1, 0),
        };
        assert_eq!(count_valid(&single, &msg, &[root.sign_b64(&msg)]), (1, 1));
        assert_eq!(
            count_valid(&single, &msg, &[KeyPair::generate().sign_b64(&msg)]),
            (0, 1)
        );
        let keys: Vec<KeyPair> = (0..3).map(|_| KeyPair::generate()).collect();
        let t = CombInfo {
            root_threshold: Some(RootThreshold {
                k: 2,
                keys: keys.iter().map(|k| k.public_b64()).collect(),
            }),
            ..single
        };
        let two = vec![keys[0].sign_b64(&msg), keys[2].sign_b64(&msg)];
        assert_eq!(count_valid(&t, &msg, &two), (2, 2));
        assert_eq!(count_valid(&t, &msg, &two[..1]), (1, 2));
    }
}
