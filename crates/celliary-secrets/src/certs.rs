use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use x509_parser::extensions::GeneralName;
use x509_parser::pem::Pem;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertInfo {
    pub not_before_ms: u64,
    pub not_after_ms: u64,
    pub fingerprint: String,
    pub issuer: String,
    pub names: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertRecord {
    pub key_pem: String,
    pub chain_pem: String,
    pub not_after_ms: u64,
    pub issued_ms: u64,
    pub fingerprint: String,
    pub issuer: String,
    pub source: String,
}

impl std::fmt::Debug for CertRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "CertRecord({} {} {})",
            self.fingerprint, self.issuer, self.source
        )
    }
}

impl CertRecord {
    pub fn to_map(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("key_pem".to_string(), self.key_pem.clone()),
            ("chain_pem".to_string(), self.chain_pem.clone()),
            ("not_after_ms".to_string(), self.not_after_ms.to_string()),
            ("issued_ms".to_string(), self.issued_ms.to_string()),
            ("fingerprint".to_string(), self.fingerprint.clone()),
            ("issuer".to_string(), self.issuer.clone()),
            ("source".to_string(), self.source.clone()),
        ])
    }

    pub fn from_map(m: &BTreeMap<String, String>) -> Option<Self> {
        Some(Self {
            key_pem: m.get("key_pem")?.clone(),
            chain_pem: m.get("chain_pem")?.clone(),
            not_after_ms: m.get("not_after_ms")?.parse().ok()?,
            issued_ms: m.get("issued_ms").and_then(|v| v.parse().ok()).unwrap_or(0),
            fingerprint: m.get("fingerprint")?.clone(),
            issuer: m.get("issuer").cloned().unwrap_or_default(),
            source: m.get("source").cloned().unwrap_or_default(),
        })
    }
}

pub fn fingerprint(der: &[u8]) -> String {
    hex::encode(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, der).as_ref())
}

fn ms(t: i64) -> u64 {
    u64::try_from(t).unwrap_or(0).saturating_mul(1000)
}

pub fn inspect_chain(chain_pem: &str) -> Result<CertInfo, String> {
    let first = Pem::iter_from_buffer(chain_pem.as_bytes())
        .next()
        .ok_or("no certificate in the chain")?
        .map_err(|e| format!("bad PEM: {e}"))?;
    if first.label != "CERTIFICATE" {
        return Err(format!(
            "the chain starts with {} instead of a certificate",
            first.label
        ));
    }
    let cert = first
        .parse_x509()
        .map_err(|e| format!("bad certificate: {e}"))?;
    let mut names = Vec::new();
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for n in &san.value.general_names {
            match n {
                GeneralName::DNSName(d) => names.push(d.to_ascii_lowercase()),
                GeneralName::IPAddress(ip) => {
                    if let Ok(b) = <[u8; 4]>::try_from(*ip) {
                        names.push(std::net::Ipv4Addr::from(b).to_string());
                    } else if let Ok(b) = <[u8; 16]>::try_from(*ip) {
                        names.push(std::net::Ipv6Addr::from(b).to_string());
                    }
                }
                _ => {}
            }
        }
    }
    Ok(CertInfo {
        not_before_ms: ms(cert.validity().not_before.timestamp()),
        not_after_ms: ms(cert.validity().not_after.timestamp()),
        fingerprint: fingerprint(&first.contents),
        issuer: cert.issuer().to_string(),
        names,
    })
}

pub fn covers(names: &[String], domain: &str) -> bool {
    let domain = domain.to_ascii_lowercase();
    names.iter().any(|n| {
        let n = n.to_ascii_lowercase();
        if n == domain {
            return true;
        }
        match (n.strip_prefix("*."), domain.split_once('.')) {
            (Some(suffix), Some((label, rest))) => {
                !label.is_empty() && label != "*" && rest == suffix
            }
            _ => false,
        }
    })
}

fn spki_of(chain_pem: &str) -> Result<Vec<u8>, String> {
    let first = Pem::iter_from_buffer(chain_pem.as_bytes())
        .next()
        .ok_or("no certificate in the chain")?
        .map_err(|e| format!("bad PEM: {e}"))?;
    let cert = first
        .parse_x509()
        .map_err(|e| format!("bad certificate: {e}"))?;
    Ok(cert.public_key().subject_public_key.data.to_vec())
}

pub fn check_pair(
    chain_pem: &str,
    key_pem: &str,
    domain: &str,
    now_ms: u64,
) -> Result<CertInfo, String> {
    let info = inspect_chain(chain_pem)?;
    if !covers(&info.names, domain) {
        return Err(format!(
            "the certificate is for {} and does not cover {domain}",
            info.names.join(", ")
        ));
    }
    if info.not_after_ms <= now_ms {
        return Err("the certificate has expired".into());
    }
    let key = KeyPair::from_pem(key_pem).map_err(|e| format!("bad private key: {e}"))?;
    if key.public_key_raw() != spki_of(chain_pem)?.as_slice() {
        return Err("the private key does not belong to the certificate".into());
    }
    Ok(info)
}

#[derive(Clone, PartialEq, Eq)]
pub struct TlsFiles {
    pub ca_pem: String,
    pub cert_pem: String,
    pub key_pem: String,
}

impl std::fmt::Debug for TlsFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TlsFiles")
    }
}

pub fn issue_tls(common_name: &str, names: &[String], days: u32) -> Result<TlsFiles, String> {
    let err = |e: rcgen::Error| e.to_string();
    let now = std::time::SystemTime::now();
    let ca_key = KeyPair::generate().map_err(err)?;
    let mut ca = CertificateParams::new(Vec::<String>::new()).map_err(err)?;
    ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, format!("{common_name} CA"));
    ca.distinguished_name = dn;
    ca.not_before = (now - std::time::Duration::from_secs(3600)).into();
    ca.not_after = (now + std::time::Duration::from_secs(u64::from(days) * 86_400 + 86_400)).into();
    let ca_cert = ca.self_signed(&ca_key).map_err(err)?;
    let issuer = Issuer::new(ca, ca_key);
    let key = KeyPair::generate().map_err(err)?;
    let mut leaf = CertificateParams::new(names.to_vec()).map_err(err)?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, common_name);
    leaf.distinguished_name = dn;
    leaf.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    leaf.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    leaf.not_before = (now - std::time::Duration::from_secs(3600)).into();
    leaf.not_after = (now + std::time::Duration::from_secs(u64::from(days) * 86_400)).into();
    let cert = leaf.signed_by(&key, &issuer).map_err(err)?;
    Ok(TlsFiles {
        ca_pem: ca_cert.pem(),
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    })
}

pub fn simulated_record(domain: &str, now_ms: u64) -> Result<CertRecord, String> {
    let files = issue_tls(domain, &[domain.to_string()], 90)?;
    let chain_pem = format!("{}{}", files.cert_pem, files.ca_pem);
    let info = inspect_chain(&chain_pem)?;
    Ok(CertRecord {
        key_pem: files.key_pem,
        chain_pem,
        not_after_ms: info.not_after_ms,
        issued_ms: now_ms,
        fingerprint: info.fingerprint,
        issuer: "simulated".into(),
        source: "simulated".into(),
    })
}

pub fn csr_for(domains: &[String]) -> Result<(String, Vec<u8>), String> {
    let key = KeyPair::generate().map_err(|e| e.to_string())?;
    let mut params = CertificateParams::new(domains.to_vec()).map_err(|e| e.to_string())?;
    params.distinguished_name = DistinguishedName::new();
    let csr = params.serialize_request(&key).map_err(|e| e.to_string())?;
    Ok((key.serialize_pem(), csr.der().to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_certificates_cover_their_domain_and_never_reach_an_issuer() {
        let r = simulated_record("shop.example.org", 1_000).unwrap();
        assert_eq!(r.source, "simulated");
        assert_eq!(r.issuer, "simulated");
        assert!(
            inspect_chain(&r.chain_pem)
                .unwrap()
                .names
                .contains(&"shop.example.org".to_string())
        );
        assert!(r.not_after_ms > 1_000);
    }

    #[test]
    fn issued_tls_files_parse_and_match() {
        let tls = issue_tls(
            "mad-a-1",
            &["10.0.0.1".into(), "mad-a-1".into(), "localhost".into()],
            30,
        )
        .unwrap();
        let info = inspect_chain(&tls.cert_pem).unwrap();
        assert!(info.names.contains(&"10.0.0.1".to_string()));
        assert!(info.names.contains(&"mad-a-1".to_string()));
        assert!(info.issuer.contains("mad-a-1 CA"));
        assert_eq!(info.fingerprint.len(), 64);
        let now = info.not_before_ms + 7_200_000;
        assert!(info.not_after_ms > now + 29 * 86_400_000);
        check_pair(&tls.cert_pem, &tls.key_pem, "mad-a-1", now).unwrap();
        let other = issue_tls("x", &["mad-a-1".into()], 1).unwrap();
        assert!(
            check_pair(&tls.cert_pem, &other.key_pem, "mad-a-1", now)
                .unwrap_err()
                .contains("does not belong")
        );
        assert!(
            check_pair(&tls.cert_pem, &tls.key_pem, "other.org", now)
                .unwrap_err()
                .contains("does not cover")
        );
        assert!(
            check_pair(&tls.cert_pem, &tls.key_pem, "mad-a-1", info.not_after_ms)
                .unwrap_err()
                .contains("expired")
        );
        assert!(inspect_chain("garbage").is_err());
        assert!(inspect_chain(&tls.key_pem).is_err());
    }

    #[test]
    fn wildcards_cover_one_label() {
        let names = vec!["*.example.org".to_string(), "example.org".to_string()];
        assert!(covers(&names, "a.example.org"));
        assert!(covers(&names, "EXAMPLE.org"));
        assert!(!covers(&names, "a.b.example.org"));
        assert!(!covers(&names, "example.com"));
        assert!(covers(&names, "*.example.org"));
    }

    #[test]
    fn records_round_trip_through_maps() {
        let r = CertRecord {
            key_pem: "K".into(),
            chain_pem: "C".into(),
            not_after_ms: 5,
            issued_ms: 1,
            fingerprint: "f".into(),
            issuer: "i".into(),
            source: "acme".into(),
        };
        assert_eq!(CertRecord::from_map(&r.to_map()), Some(r.clone()));
        assert!(!format!("{r:?}").contains('K'));
        let (key, csr) = csr_for(&["a.example.org".into()]).unwrap();
        assert!(key.contains("PRIVATE KEY") && !csr.is_empty());
    }
}
