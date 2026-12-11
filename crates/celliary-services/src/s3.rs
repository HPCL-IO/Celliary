use crate::config::Config;
use crate::naming;
use crate::quadlet::Unit;
use celliary_core::*;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;

pub const ADMIN: &str = "celliary-admin";

pub fn host_dir(cfg: &Config) -> String {
    format!("{}/s3", cfg.data_root)
}

pub fn server_container() -> String {
    naming::container(&["s3"])
}

pub fn volume_container() -> String {
    naming::container(&["s3-volume"])
}

pub fn sync_container(guardian: &CellId) -> String {
    naming::container(&["s3-sync", guardian.as_str()])
}

pub fn masters(cfg: &Config, voters: &[ServerInfo]) -> String {
    voters
        .iter()
        .map(|v| format!("{}:{}", v.address, cfg.ports.s3_master))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn server_unit(cfg: &Config, cell: &CellId, me: &ServerInfo, voters: &[ServerInfo]) -> Unit {
    let p = cfg.ports;
    Unit {
        name: server_container(),
        unit: "s3".into(),
        description: format!("Celliary SeaweedFS of cell {cell}"),
        image: cfg.images.seaweedfs.clone(),
        host_network: true,
        exec: vec![
            "server".into(),
            format!("-ip={}", me.address),
            "-ip.bind=0.0.0.0".into(),
            "-dir=/data".into(),
            "-master".into(),
            format!("-master.port={}", p.s3_master),
            format!("-master.peers={}", masters(cfg, voters)),
            "-master.defaultReplication=010".into(),
            "-master.volumeSizeLimitMB=1024".into(),
            "-volume".into(),
            format!("-volume.port={}", p.s3_volume),
            "-volume.max=0".into(),
            format!("-dataCenter={cell}"),
            format!("-rack={}", me.site),
            "-filer".into(),
            format!("-filer.port={}", p.s3_filer),
            "-s3".into(),
            format!("-s3.port={}", p.s3_http),
            format!("-s3.port.https={}", p.s3_https),
            "-s3.cert.file=/etc/celliary/s3.crt".into(),
            "-s3.key.file=/etc/celliary/s3.key".into(),
            "-s3.port.iceberg=0".into(),
            "-s3.port.lance=0".into(),
        ],
        env: vec![("WEED_FIPS_MODE".into(), "off".into())],
        volumes: vec![
            format!("{}:/data", server_container()),
            format!("{}/tls:/etc/celliary:ro,Z", host_dir(cfg)),
        ],
        stop_timeout_s: 60,
        ..Unit::default()
    }
}

pub fn volume_unit(cfg: &Config, cell: &CellId, me: &ServerInfo, voters: &[ServerInfo]) -> Unit {
    Unit {
        name: volume_container(),
        unit: "s3-volume".into(),
        description: format!("Celliary SeaweedFS volume of cell {cell}"),
        image: cfg.images.seaweedfs.clone(),
        host_network: true,
        exec: vec![
            "volume".into(),
            format!("-ip={}", me.address),
            "-ip.bind=0.0.0.0".into(),
            format!("-port={}", cfg.ports.s3_volume),
            "-dir=/data".into(),
            format!("-master={}", masters(cfg, voters)),
            format!("-dataCenter={cell}"),
            format!("-rack={}", me.site),
            "-max=0".into(),
        ],
        env: vec![("WEED_FIPS_MODE".into(), "off".into())],
        volumes: vec![format!("{}:/data", volume_container())],
        stop_timeout_s: 60,
        ..Unit::default()
    }
}

pub fn sync_dir(cfg: &Config, guardian: &CellId) -> String {
    format!("{}/sync-{guardian}", host_dir(cfg))
}

pub fn sync_unit(cfg: &Config, cell: &CellId, guardian: &CellId) -> Unit {
    Unit {
        name: sync_container(guardian),
        unit: format!("s3-sync-{guardian}"),
        description: format!("Celliary bucket copy of cell {cell} to guardian {guardian}"),
        image: cfg.images.seaweedfs.clone(),
        host_network: true,
        exec: vec![
            "filer.backup".into(),
            format!("-filer=127.0.0.1:{}", cfg.ports.s3_filer),
            "-filerPath=/buckets".into(),
            "-doDeleteFiles".into(),
        ],
        env: vec![("WEED_FIPS_MODE".into(), "off".into())],
        env_files: vec![format!("{}/secrets.env", sync_dir(cfg, guardian))],
        volumes: vec![format!("{}:/etc/seaweedfs:ro,Z", sync_dir(cfg, guardian))],
        stop_timeout_s: 30,
        ..Unit::default()
    }
}

pub fn replication_toml(endpoint: &str, region: &str, bucket: &str, source: &CellId) -> String {
    format!(
        "[source.filer]\nenabled = true\ngrpcAddress = \"127.0.0.1:19350\"\ndirectory = \"/buckets\"\n\n[sink.s3]\nenabled = true\naws_access_key_id = \"\"\naws_secret_access_key = \"\"\nregion = \"{region}\"\nbucket = \"{bucket}\"\ndirectory = \"/buckets/{source}\"\nendpoint = \"{endpoint}\"\nis_incremental = false\n"
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub name: String,
    pub access_key: String,
    pub secret_key: String,
    pub buckets: Option<Vec<String>>,
}

pub fn identities_json(ids: &[Identity]) -> String {
    let list: Vec<Value> = ids
        .iter()
        .map(|i| {
            let actions: Vec<String> = match &i.buckets {
                None => ["Admin", "Read", "List", "Tagging", "Write"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                Some(b) => b
                    .iter()
                    .flat_map(|b| {
                        ["Read", "List", "Tagging", "Write"]
                            .iter()
                            .map(move |a| format!("{a}:{b}"))
                    })
                    .collect(),
            };
            json!({
                "name": i.name,
                "credentials": [{ "accessKey": i.access_key, "secretKey": i.secret_key }],
                "actions": actions,
            })
        })
        .collect();
    serde_json::to_string_pretty(&json!({ "identities": list })).expect("identities serialise")
}

pub struct Tls {
    pub ca_pem: String,
    pub cert_pem: String,
    pub key_pem: String,
}

pub fn make_tls(cell: &CellId, names: &[String]) -> Result<Tls, String> {
    use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
    let ca_key = KeyPair::generate().map_err(|e| e.to_string())?;
    let mut ca = CertificateParams::new(Vec::<String>::new()).map_err(|e| e.to_string())?;
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.distinguished_name
        .push(DnType::CommonName, format!("Celliary S3 CA {cell}"));
    let ca_cert = ca.self_signed(&ca_key).map_err(|e| e.to_string())?;
    let key = KeyPair::generate().map_err(|e| e.to_string())?;
    let mut sans: Vec<String> = names.to_vec();
    sans.push("localhost".into());
    sans.push("127.0.0.1".into());
    sans.sort();
    sans.dedup();
    let mut leaf = CertificateParams::new(sans).map_err(|e| e.to_string())?;
    leaf.distinguished_name
        .push(DnType::CommonName, format!("celliary-s3-{cell}"));
    let issuer = Issuer::from_params(&ca, &ca_key);
    let cert = leaf.signed_by(&key, &issuer).map_err(|e| e.to_string())?;
    Ok(Tls {
        ca_pem: ca_cert.pem(),
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    })
}

pub fn civil(ms: u64) -> (i64, u32, u32, u32, u32, u32) {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    )
}

pub fn amz_date(ms: u64) -> (String, String) {
    let (y, m, d, h, mi, s) = civil(ms);
    (
        format!("{y:04}{m:02}{d:02}T{h:02}{mi:02}{s:02}Z"),
        format!("{y:04}{m:02}{d:02}"),
    )
}

pub fn iso_date(ms: u64) -> String {
    let (y, m, d, h, mi, s) = civil(ms);
    format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

fn hmac(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes keys of any length");
    m.update(msg);
    m.finalize().into_bytes().to_vec()
}

fn uri_encode(s: &str, slash: bool) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || "-_.~".contains(c) || (c == '/' && !slash) {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub struct Signed {
    pub authorization: String,
    pub amz_date: String,
    pub payload_hash: String,
}

#[allow(clippy::too_many_arguments)]
pub fn sign(
    method: &str,
    host: &str,
    path: &str,
    query: &[(String, String)],
    body: &[u8],
    region: &str,
    access_key: &str,
    secret_key: &str,
    now_ms: u64,
) -> Signed {
    let (stamp, date) = amz_date(now_ms);
    let payload_hash = hex::encode(Sha256::digest(body));
    let mut q: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
        .collect();
    q.sort();
    let canonical_query = q
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    let canonical = format!(
        "{method}\n{}\n{canonical_query}\nhost:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{stamp}\n\nhost;x-amz-content-sha256;x-amz-date\n{payload_hash}",
        uri_encode(path, false)
    );
    let scope = format!("{date}/{region}/s3/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical.as_bytes()))
    );
    let k = hmac(format!("AWS4{secret_key}").as_bytes(), date.as_bytes());
    let k = hmac(&k, region.as_bytes());
    let k = hmac(&k, b"s3");
    let k = hmac(&k, b"aws4_request");
    let signature = hex::encode(hmac(&k, to_sign.as_bytes()));
    Signed {
        authorization: format!(
            "AWS4-HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature={signature}"
        ),
        amz_date: stamp,
        payload_hash,
    }
}

#[derive(Clone)]
pub struct Client {
    pub endpoint: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
    http: reqwest::Client,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Client {
    pub fn new(
        endpoint: &str,
        region: &str,
        access_key: &str,
        secret_key: &str,
        ca_pem: Option<&str>,
        verify_tls: bool,
    ) -> Result<Self, String> {
        let mut b = reqwest::Client::builder().timeout(Duration::from_secs(30));
        if let Some(pem) = ca_pem {
            let cert = reqwest::Certificate::from_pem(pem.as_bytes()).map_err(|e| e.to_string())?;
            b = b.add_root_certificate(cert);
        }
        if !verify_tls {
            b = b.danger_accept_invalid_certs(true);
        }
        Ok(Self {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            region: region.into(),
            access_key: access_key.into(),
            secret_key: secret_key.into(),
            http: b.build().map_err(|e| e.to_string())?,
        })
    }

    fn host(&self) -> String {
        self.endpoint
            .split("://")
            .nth(1)
            .unwrap_or(&self.endpoint)
            .split('/')
            .next()
            .unwrap_or_default()
            .to_string()
    }

    pub async fn request(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        body: Vec<u8>,
    ) -> Result<(u16, Vec<u8>), String> {
        let host = self.host();
        let s = sign(
            method,
            &host,
            path,
            query,
            &body,
            &self.region,
            &self.access_key,
            &self.secret_key,
            now_ms(),
        );
        let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
        let mut url = format!("{}{}", self.endpoint, uri_encode(path, false));
        if !query.is_empty() {
            let q: Vec<String> = query
                .iter()
                .map(|(k, v)| format!("{}={}", uri_encode(k, true), uri_encode(v, true)))
                .collect();
            url.push('?');
            url.push_str(&q.join("&"));
        }
        let resp = self
            .http
            .request(m, url)
            .header("authorization", s.authorization)
            .header("x-amz-date", s.amz_date)
            .header("x-amz-content-sha256", s.payload_hash)
            .body(body)
            .send()
            .await
            .map_err(|e| format!("{}: {e}", self.endpoint))?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        Ok((status, bytes.to_vec()))
    }

    pub async fn list_buckets(&self) -> Result<Vec<String>, String> {
        let (st, body) = self.request("GET", "/", &[], Vec::new()).await?;
        if st != 200 {
            return Err(format!("list buckets: HTTP {st}: {}", snippet(&body)));
        }
        Ok(xml_values(&String::from_utf8_lossy(&body), "Name"))
    }

    pub async fn create_bucket(&self, bucket: &str) -> Result<(), String> {
        let (st, body) = self
            .request("PUT", &format!("/{bucket}"), &[], Vec::new())
            .await?;
        let text = String::from_utf8_lossy(&body);
        if st == 200 || text.contains("BucketAlreadyOwnedByYou") {
            Ok(())
        } else {
            Err(format!(
                "create bucket {bucket}: HTTP {st}: {}",
                snippet(&body)
            ))
        }
    }

    pub async fn head_bucket(&self, bucket: &str) -> Result<u16, String> {
        let (st, _) = self
            .request("HEAD", &format!("/{bucket}"), &[], Vec::new())
            .await?;
        Ok(st)
    }

    pub async fn put_object(&self, bucket: &str, key: &str, body: Vec<u8>) -> Result<(), String> {
        let (st, b) = self
            .request("PUT", &format!("/{bucket}/{key}"), &[], body)
            .await?;
        if st == 200 {
            Ok(())
        } else {
            Err(format!("put {bucket}/{key}: HTTP {st}: {}", snippet(&b)))
        }
    }

    pub async fn get_object(&self, bucket: &str, key: &str) -> Result<(u16, Vec<u8>), String> {
        self.request("GET", &format!("/{bucket}/{key}"), &[], Vec::new())
            .await
    }
}

pub fn snippet(body: &[u8]) -> String {
    String::from_utf8_lossy(body).chars().take(200).collect()
}

pub fn xml_values(xml: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find(&open) {
        let after = &rest[i + open.len()..];
        match after.find(&close) {
            Some(j) => {
                out.push(after[..j].to_string());
                rest = &after[j + close.len()..];
            }
            None => break,
        }
    }
    out
}

pub async fn upload_identities(filer: &str, json_text: &str) -> Result<(), String> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = http
        .put(format!(
            "{}/etc/iam/identity.json",
            filer.trim_end_matches('/')
        ))
        .header("content-type", "application/json")
        .body(json_text.to_string())
        .send()
        .await
        .map_err(|e| format!("filer {filer}: {e}"))?;
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(format!("filer {filer}: HTTP {}", resp.status()))
    }
}

pub async fn probe(endpoint: &str, ca_pem: Option<&str>) -> Result<u16, String> {
    let mut b = reqwest::Client::builder().timeout(Duration::from_secs(10));
    if let Some(pem) = ca_pem
        && let Ok(c) = reqwest::Certificate::from_pem(pem.as_bytes())
    {
        b = b.add_root_certificate(c);
    }
    let http = b.build().map_err(|e| e.to_string())?;
    let resp = http
        .get(endpoint)
        .send()
        .await
        .map_err(|e| format!("{endpoint}: {e}"))?;
    Ok(resp.status().as_u16())
}

pub fn encode_path(path: &str) -> String {
    let mut out = String::new();
    for b in path.bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || "-_.~/".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn filer_http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())
}

pub async fn filer_exists(filer: &str, path: &str) -> Result<bool, String> {
    let resp = filer_http()?
        .head(format!(
            "{}{}",
            filer.trim_end_matches('/'),
            encode_path(path)
        ))
        .send()
        .await
        .map_err(|e| format!("filer {filer}: {e}"))?;
    match resp.status().as_u16() {
        200..=299 => Ok(true),
        404 => Ok(false),
        s => Err(format!("filer {filer}{path}: HTTP {s}")),
    }
}

pub async fn filer_put(filer: &str, path: &str, body: &str) -> Result<(), String> {
    let resp = filer_http()?
        .put(format!(
            "{}{}",
            filer.trim_end_matches('/'),
            encode_path(path)
        ))
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| format!("filer {filer}: {e}"))?;
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(format!("filer {filer}{path}: HTTP {}", resp.status()))
    }
}

const MODE_DIR: u64 = 1 << 31;

pub async fn filer_copy_tree(filer: &str, from: &str, to: &str) -> Result<u64, String> {
    let http = filer_http()?;
    let base = filer.trim_end_matches('/');
    let mut stack = vec![(
        from.trim_end_matches('/').to_string(),
        to.trim_end_matches('/').to_string(),
    )];
    let mut copied = 0;
    while let Some((src, dst)) = stack.pop() {
        let mut last = String::new();
        loop {
            let resp = http
                .get(format!(
                    "{base}{}/?limit=1000&lastFileName={}",
                    encode_path(&src),
                    encode_path(&last).replace('/', "%2F")
                ))
                .header("accept", "application/json")
                .send()
                .await
                .map_err(|e| format!("filer {filer}: {e}"))?;
            if resp.status().as_u16() == 404 {
                break;
            }
            if !resp.status().is_success() {
                return Err(format!("filer {filer}{src}: HTTP {}", resp.status()));
            }
            let v: Value = resp
                .json()
                .await
                .map_err(|e| format!("filer {filer}{src}: {e}"))?;
            for e in v["Entries"].as_array().into_iter().flatten() {
                let Some(full) = e["FullPath"].as_str() else {
                    continue;
                };
                let name = full.rsplit('/').next().unwrap_or_default();
                let target = format!("{dst}/{name}");
                if e["Mode"].as_u64().unwrap_or(0) & MODE_DIR != 0 {
                    stack.push((full.to_string(), target));
                    continue;
                }
                if filer_exists(filer, &target).await? {
                    continue;
                }
                let r = http
                    .post(format!(
                        "{base}{}?cp.from={}",
                        encode_path(&target),
                        encode_path(full).replace('/', "%2F")
                    ))
                    .send()
                    .await
                    .map_err(|e| format!("filer {filer}: {e}"))?;
                if !r.status().is_success() {
                    let st = r.status();
                    return Err(format!(
                        "filer copy {full}: HTTP {st}: {}",
                        r.text().await.unwrap_or_default()
                    ));
                }
                copied += 1;
            }
            if v["ShouldDisplayLoadMore"].as_bool() != Some(true) {
                break;
            }
            last = v["LastFileName"].as_str().unwrap_or_default().to_string();
            if last.is_empty() {
                break;
            }
        }
    }
    Ok(copied)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilerFile {
    pub key: String,
    pub size: u64,
    pub mtime_s: u64,
    pub md5: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectInfo {
    pub key: String,
    pub size: u64,
    pub etag: String,
    pub modified_s: u64,
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn parse_time_s(text: &str) -> Option<u64> {
    let (date, time) = text.trim().split_once('T')?;
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let m: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    let mut t = time.get(..8)?.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next()?.parse().ok()?;
    let s: i64 = t.next()?.parse().ok()?;
    let rest = time
        .get(8..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match rest {
        "" | "Z" | "z" => 0,
        o => {
            let sign = match o.chars().next()? {
                '+' => 1,
                '-' => -1,
                _ => return None,
            };
            let (oh, om) = o[1..].split_once(':')?;
            sign * (oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60)
        }
    };
    let secs = days_from_civil(y, m, day) * 86_400 + h * 3600 + mi * 60 + s - offset;
    u64::try_from(secs).ok()
}

pub fn xml_unescape(text: &str) -> String {
    text.replace("&#34;", "\"")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub fn parse_objects(xml: &str) -> Vec<ObjectInfo> {
    xml.split("<Contents>")
        .skip(1)
        .filter_map(|block| {
            let block = block.split("</Contents>").next()?;
            let one = |tag: &str| xml_values(block, tag).into_iter().next();
            Some(ObjectInfo {
                key: xml_unescape(&one("Key")?),
                size: one("Size")?.parse().ok()?,
                etag: xml_unescape(&one("ETag").unwrap_or_default())
                    .trim_matches('"')
                    .to_string(),
                modified_s: parse_time_s(&one("LastModified")?)?,
            })
        })
        .collect()
}

impl Client {
    pub async fn list_objects(&self, bucket: &str) -> Result<Vec<ObjectInfo>, String> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut query = vec![("list-type".to_string(), "2".to_string())];
            if let Some(t) = &token {
                query.push(("continuation-token".into(), t.clone()));
            }
            let (st, body) = self
                .request("GET", &format!("/{bucket}"), &query, Vec::new())
                .await?;
            if st != 200 {
                return Err(format!("list {bucket}: HTTP {st}: {}", snippet(&body)));
            }
            let text = String::from_utf8_lossy(&body);
            out.extend(parse_objects(&text));
            let more = xml_values(&text, "IsTruncated").first().map(String::as_str) == Some("true");
            token = xml_values(&text, "NextContinuationToken")
                .into_iter()
                .next()
                .map(|t| xml_unescape(&t));
            if !more || token.is_none() {
                return Ok(out);
            }
        }
    }
}

fn md5_hex(b64: &str) -> Option<String> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .ok()
        .map(hex::encode)
}

pub async fn filer_list_files(filer: &str, dir: &str) -> Result<Vec<FilerFile>, String> {
    let http = filer_http()?;
    let base = filer.trim_end_matches('/');
    let root = dir.trim_end_matches('/').to_string();
    let mut stack = vec![root.clone()];
    let mut out = Vec::new();
    while let Some(src) = stack.pop() {
        let mut last = String::new();
        loop {
            let resp = http
                .get(format!(
                    "{base}{}/?limit=1000&lastFileName={}",
                    encode_path(&src),
                    encode_path(&last).replace('/', "%2F")
                ))
                .header("accept", "application/json")
                .send()
                .await
                .map_err(|e| format!("filer {filer}: {e}"))?;
            if resp.status().as_u16() == 404 {
                break;
            }
            if !resp.status().is_success() {
                return Err(format!("filer {filer}{src}: HTTP {}", resp.status()));
            }
            let v: Value = resp
                .json()
                .await
                .map_err(|e| format!("filer {filer}{src}: {e}"))?;
            for e in v["Entries"].as_array().into_iter().flatten() {
                let Some(full) = e["FullPath"].as_str() else {
                    continue;
                };
                if e["Mode"].as_u64().unwrap_or(0) & MODE_DIR != 0 {
                    stack.push(full.to_string());
                    continue;
                }
                let Some(key) = full.strip_prefix(&format!("{root}/")) else {
                    continue;
                };
                out.push(FilerFile {
                    key: key.to_string(),
                    size: e["FileSize"].as_u64().unwrap_or(0),
                    mtime_s: e["Mtime"].as_str().and_then(parse_time_s).unwrap_or(0),
                    md5: e["Md5"].as_str().and_then(md5_hex),
                });
            }
            if v["ShouldDisplayLoadMore"].as_bool() != Some(true) {
                break;
            }
            last = v["LastFileName"].as_str().unwrap_or_default().to_string();
            if last.is_empty() {
                break;
            }
        }
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(out)
}

pub async fn filer_get(filer: &str, path: &str) -> Result<Vec<u8>, String> {
    let resp = filer_http()?
        .get(format!(
            "{}{}",
            filer.trim_end_matches('/'),
            encode_path(path)
        ))
        .send()
        .await
        .map_err(|e| format!("filer {filer}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("filer {filer}{path}: HTTP {}", resp.status()));
    }
    resp.bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| format!("filer {filer}{path}: {e}"))
}

pub async fn filer_delete_tree(filer: &str, path: &str) -> Result<(), String> {
    let resp = filer_http()?
        .delete(format!(
            "{}{}?recursive=true&ignoreRecursiveError=true",
            filer.trim_end_matches('/'),
            encode_path(path)
        ))
        .send()
        .await
        .map_err(|e| format!("filer {filer}: {e}"))?;
    match resp.status().as_u16() {
        200..=299 | 404 => Ok(()),
        s => Err(format!("filer {filer}{path}: delete HTTP {s}")),
    }
}

pub fn needs_copy(local: &FilerFile, home: Option<&ObjectInfo>) -> bool {
    let Some(o) = home else {
        return true;
    };
    if local.size == o.size && local.md5.as_deref() == Some(o.etag.as_str()) {
        return false;
    }
    local.mtime_s > o.modified_s
}

pub async fn hand_back(filer: &str, bucket: &str, home: &Client) -> Result<u64, String> {
    let local = filer_list_files(filer, &format!("/buckets/{bucket}")).await?;
    let there: std::collections::BTreeMap<String, ObjectInfo> = home
        .list_objects(bucket)
        .await?
        .into_iter()
        .map(|o| (o.key.clone(), o))
        .collect();
    let mut copied = 0;
    for f in local.iter().filter(|f| needs_copy(f, there.get(&f.key))) {
        let body = filer_get(filer, &format!("/buckets/{bucket}/{}", f.key)).await?;
        home.put_object(bucket, &f.key, body).await?;
        copied += 1;
    }
    Ok(copied)
}

pub fn takeover_home(marker_text: &str) -> Option<CellId> {
    let parts: Vec<&str> = marker_text.trim().split('/').collect();
    match parts.as_slice() {
        ["", "buckets", _, "buckets", home, _] => CellId::new(*home).ok(),
        _ => None,
    }
}

pub const TAKEOVER_MARKERS: &str = "/etc/celliary/takeover";

pub fn takeover_source(home: &CellId, bucket: &str) -> String {
    format!(
        "/buckets/{}/buckets/{home}/{bucket}",
        naming::backup_bucket(home)
    )
}

pub fn takeover_marker(bucket: &str) -> String {
    format!("{TAKEOVER_MARKERS}/{bucket}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_parse_from_the_filer_and_the_s3_listing() {
        let ms = 1_796_935_085_927;
        let (y, m, d, h, mi, s) = civil(ms);
        let text = format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.927612357Z");
        assert_eq!(parse_time_s(&text), Some(ms / 1000));
        assert_eq!(
            parse_time_s(&format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.000Z")),
            Some(ms / 1000)
        );
        assert_eq!(parse_time_s("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(parse_time_s("2000-02-29T00:00:00Z"), Some(951_782_400));
        assert_eq!(parse_time_s("not a time"), None);
    }

    #[test]
    fn listings_parse_and_newer_or_missing_objects_are_copied_back() {
        let xml = "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>dir/a&amp;b.txt</Key><ETag>&#34;5d41402abc4b2a76b9719d911017c592&#34;</ETag><Size>5</Size><LastModified>2026-12-10T20:38:05.000Z</LastModified></Contents><Contents><Key>y.txt</Key><ETag>&quot;08cf&quot;</ETag><Size>6</Size><LastModified>2026-12-10T20:38:07.000Z</LastModified></Contents></ListBucketResult>";
        let list = parse_objects(xml);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].key, "dir/a&b.txt");
        assert_eq!(list[0].etag, "5d41402abc4b2a76b9719d911017c592");
        assert_eq!(list[1].etag, "08cf");
        let t = list[0].modified_s;
        assert_eq!(
            md5_hex("XUFAKrxLKna5cZ2REBfFkg==").as_deref(),
            Some("5d41402abc4b2a76b9719d911017c592")
        );
        let file = |size: u64, mtime_s: u64, md5: Option<&str>| FilerFile {
            key: "dir/a&b.txt".into(),
            size,
            mtime_s,
            md5: md5.map(str::to_string),
        };
        assert!(needs_copy(&file(5, t - 100, None), None));
        assert!(!needs_copy(
            &file(5, t + 100, Some("5d41402abc4b2a76b9719d911017c592")),
            Some(&list[0])
        ));
        assert!(needs_copy(&file(6, t + 1, None), Some(&list[0])));
        assert!(
            !needs_copy(&file(6, t, None), Some(&list[0])),
            "a tie keeps the home copy"
        );
        assert!(!needs_copy(&file(6, t - 1, Some("ffff")), Some(&list[0])));
        assert_eq!(
            takeover_home(&takeover_source(
                &CellId::new("madrid").unwrap(),
                "madrid-prod-shop-files"
            )),
            Some(CellId::new("madrid").unwrap())
        );
        assert_eq!(takeover_home("/somewhere/else"), None);
    }

    #[test]
    fn dates_convert_from_unix_milliseconds() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(amz_date(1_440_938_160_000).0, "20150830T123600Z");
        assert_eq!(civil(951_782_400_000), (2000, 2, 29, 0, 0, 0));
        assert_eq!(iso_date(1_797_000_000_000), "2026-12-11 14:40:00");
    }

    #[test]
    fn signatures_follow_the_aws_get_object_example() {
        let s = sign(
            "GET",
            "examplebucket.s3.amazonaws.com",
            "/test.txt",
            &[],
            b"",
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            1_369_353_600_000,
        );
        assert_eq!(s.amz_date, "20130524T000000Z");
        assert!(s.authorization.starts_with(
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature="
        ));
        assert_eq!(
            s.payload_hash,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn identities_limit_apps_to_their_buckets() {
        let j = identities_json(&[
            Identity {
                name: ADMIN.into(),
                access_key: "A".into(),
                secret_key: "B".into(),
                buckets: None,
            },
            Identity {
                name: "app".into(),
                access_key: "C".into(),
                secret_key: "D".into(),
                buckets: Some(vec!["madrid-prod-shop-files".into()]),
            },
        ]);
        let v: Value = serde_json::from_str(&j).unwrap();
        assert_eq!(v["identities"][0]["actions"][0], "Admin");
        assert_eq!(
            v["identities"][1]["actions"][0],
            "Read:madrid-prod-shop-files"
        );
        assert_eq!(v["identities"][1]["credentials"][0]["accessKey"], "C");
    }

    #[test]
    fn xml_names_are_extracted() {
        let x = "<a><Name>one</Name><Name>two</Name></a>";
        assert_eq!(xml_values(x, "Name"), vec!["one", "two"]);
    }

    #[test]
    fn tls_material_is_generated_for_the_voters() {
        let t = make_tls(
            &CellId::new("madrid").unwrap(),
            &["10.0.0.1".into(), "s3.madrid".into()],
        )
        .unwrap();
        assert!(t.ca_pem.contains("BEGIN CERTIFICATE"));
        assert!(t.cert_pem.contains("BEGIN CERTIFICATE"));
        assert!(t.key_pem.contains("PRIVATE KEY"));
    }
}
