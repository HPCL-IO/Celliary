use celliary_core::*;
use celliary_services::config::Config;
use celliary_services::naming::{access_key, random_token};
use celliary_services::postgres::{self, Bootstrap, Member, Repo};
use celliary_services::{backup, etcd, greptime, iggy, s3};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PG_IMAGE: &str = "localhost/celliary-postgres-patroni:19";

fn podman(args: &[&str]) -> Result<String, String> {
    podman_in(args, None)
}

fn podman_in(args: &[&str], input: Option<&str>) -> Result<String, String> {
    let mut child = Command::new("podman")
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(text) = input {
        let mut stdin = child.stdin.take().expect("stdin");
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "podman {}: {}{}",
            args.iter().take(6).cloned().collect::<Vec<_>>().join(" "),
            String::from_utf8_lossy(&out.stderr).trim(),
            String::from_utf8_lossy(&out.stdout).trim()
        ))
    }
}

struct Lab {
    network: String,
    containers: Mutex<Vec<String>>,
    volumes: Mutex<Vec<String>>,
}

impl Lab {
    fn new(name: &str) -> Self {
        Self::create(name, None)
    }

    fn with_subnet(name: &str, subnet: &str) -> Self {
        Self::create(name, Some(subnet))
    }

    fn create(name: &str, subnet: Option<&str>) -> Self {
        let network = format!("celliary-services-net-{name}");
        let lab = Self {
            network: network.clone(),
            containers: Mutex::new(Vec::new()),
            volumes: Mutex::new(Vec::new()),
        };
        let stale = podman(&[
            "ps",
            "-a",
            "--filter",
            &format!("network={network}"),
            "--format",
            "{{.Names}}",
        ])
        .unwrap_or_default();
        for c in stale
            .lines()
            .filter(|c| c.starts_with("celliary-services-"))
        {
            let _ = podman(&["rm", "-f", "-v", "-t", "1", c]);
        }
        let _ = podman(&["network", "rm", "-f", &network]);
        match subnet {
            Some(s) => podman(&["network", "create", "--subnet", s, &network]),
            None => podman(&["network", "create", &network]),
        }
        .expect("network");
        lab
    }

    fn name(&self, n: &str) -> String {
        let n = format!("celliary-services-t-{n}");
        self.containers.lock().push(n.clone());
        let _ = podman(&["rm", "-f", "-v", "-t", "1", &n]);
        n
    }

    fn volume(&self, n: &str) -> String {
        let n = format!("celliary-services-t-{n}");
        let _ = podman(&["volume", "rm", "-f", &n]);
        podman(&["volume", "create", &n]).expect("volume");
        self.volumes.lock().push(n.clone());
        n
    }

    fn put(&self, volume: &str, file: &str, content: &str, owner: &str, mode: &str) {
        podman_in(
            &[
                "run",
                "--rm",
                "-i",
                "--user",
                "root",
                "--entrypoint",
                "/bin/sh",
                "-v",
                &format!("{volume}:/dst"),
                PG_IMAGE,
                "-c",
                &format!("cat > /dst/{file} && chown {owner}:{owner} /dst/{file} && chmod {mode} /dst/{file}"),
            ],
            Some(content),
        )
        .expect("write file into volume");
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for c in self.containers.lock().iter() {
            let _ = podman(&["rm", "-f", "-v", "-t", "1", c]);
        }
        for c in self.containers.lock().iter() {
            let _ = podman(&["pod", "rm", "-f", c]);
        }
        for v in self.volumes.lock().iter() {
            let _ = podman(&["volume", "rm", "-f", v]);
        }
        let _ = podman(&["network", "rm", "-f", &self.network]);
    }
}

async fn wait<T, F, Fut>(what: &str, secs: u64, mut f: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let start = Instant::now();
    let mut last = String::new();
    while start.elapsed() < Duration::from_secs(secs) {
        match f().await {
            Ok(v) => return v,
            Err(e) => last = e,
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
    }
    panic!("timed out waiting for {what}: {last}");
}

fn server(id: &str, address: &str, site: &str) -> ServerInfo {
    ServerInfo {
        id: ServerId::new(id).unwrap(),
        cell: CellId::new("madrid").unwrap(),
        site: SiteId::new(site).unwrap(),
        address: address.into(),
        roles: BTreeSet::from([Role::Voter]),
        public_key: String::new(),
        os: String::new(),
        cpu: 4,
        memory_mb: 8192,
        disk_gb: 100,
        price: None,
        state: ServerState::Active,
        joined: Hlc::new(0, 0),
        ziti: None,
        wg_public: None,
        overlay: false,
    }
}

fn env_args(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .flat_map(|l| ["-e".to_string(), l.to_string()])
        .collect()
}

fn in_container(args: Vec<String>, default: &str, actual: &str) -> Vec<String> {
    args.into_iter()
        .map(|a| if a == default { actual.to_string() } else { a })
        .collect()
}

fn run(args: &[String]) -> Result<String, String> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    podman(&a)
}

fn start_etcd(
    lab: &Lab,
    cfg: &Config,
    me: &ServerInfo,
    initial: &[(String, String)],
    state: etcd::ClusterState,
    publish: Option<u16>,
) {
    let unit = etcd::unit(cfg, &CellId::new("madrid").unwrap(), me);
    let mut args: Vec<String> = vec![
        "run".into(),
        "-d".into(),
        "--name".into(),
        me.address.clone(),
        "--network".into(),
        lab.network.clone(),
        "--entrypoint".into(),
        "/usr/local/bin/etcd".into(),
    ];
    if let Some(p) = publish {
        args.push("-p".into());
        args.push(format!("127.0.0.1:{p}:2379"));
    }
    args.extend(env_args(&etcd::bootstrap_env(initial, state)));
    args.push(cfg.images.etcd.clone());
    args.extend(unit.exec.iter().cloned());
    run(&args).expect("etcd starts");
}

fn etcdctl(container: &str, args: &[&str]) -> Result<String, String> {
    run(&in_container(
        etcd::etcdctl(args),
        &etcd::container(),
        container,
    ))
}

#[tokio::test]
#[ignore]
async fn etcd_forms_a_three_member_cluster_and_replaces_a_voter() {
    let lab = Lab::new("etcd");
    let cfg = Config::default();
    let names: Vec<String> = (1..=4).map(|i| lab.name(&format!("etcd-{i}"))).collect();
    let voters: Vec<ServerInfo> = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            server(
                &format!("madrid-{}-1", ["a", "b", "c", "d"][i]),
                n,
                "madrid-a",
            )
        })
        .collect();
    let initial: Vec<(String, String)> = voters[..3]
        .iter()
        .map(|v| (v.id.to_string(), etcd::peer_url(&cfg, v)))
        .collect();
    for v in &voters[..3] {
        start_etcd(&lab, &cfg, v, &initial, etcd::ClusterState::New, None);
    }
    let members = wait("three etcd members", 90, || async {
        let status = etcdctl(&names[0], &["endpoint", "status", "-w", "json"])?;
        let v: Value = serde_json::from_str(&status).map_err(|e| e.to_string())?;
        if v[0]["Status"]["leader"].as_u64().unwrap_or(0) == 0 {
            return Err("no leader".into());
        }
        let m = etcd::parse_members(&etcdctl(&names[0], &["member", "list", "-w", "json"])?)?;
        if m.len() == 3 && m.iter().all(|x| !x.name.is_empty()) {
            Ok(m)
        } else {
            Err(format!("{m:?}"))
        }
    })
    .await;
    assert!(etcd::changes(&cfg, &voters[..3], &members).add.is_empty());
    etcdctl(&names[0], &["put", "/celliary/probe", "one"]).unwrap();
    assert!(
        etcdctl(&names[2], &["get", "/celliary/probe"])
            .unwrap()
            .contains("one")
    );

    let next = vec![voters[0].clone(), voters[1].clone(), voters[3].clone()];
    let ch = etcd::changes(&cfg, &next, &members);
    assert_eq!(ch.remove.len(), 1);
    assert_eq!(ch.remove[0].name, voters[2].id.as_str());
    etcdctl(
        &names[0],
        &["member", "remove", &format!("{:x}", ch.remove[0].id)],
    )
    .unwrap();
    podman(&["rm", "-f", "-v", "-t", "1", &names[2]]).unwrap();
    let members =
        etcd::parse_members(&etcdctl(&names[0], &["member", "list", "-w", "json"]).unwrap())
            .unwrap();
    let ch = etcd::changes(&cfg, &next, &members);
    assert!(ch.remove.is_empty());
    assert_eq!(ch.add.len(), 1);
    let (name, url) = &ch.add[0];
    wait("etcd to accept the new member", 60, || async {
        let m = etcd::parse_members(&etcdctl(&names[0], &["member", "list", "-w", "json"])?)?;
        if m.iter().any(|x| x.peer_urls.iter().any(|u| u == url)) {
            return Ok(());
        }
        etcdctl(
            &names[0],
            &[
                "member",
                "add",
                name.as_str(),
                &format!("--peer-urls={url}"),
            ],
        )
        .map(|_| ())
    })
    .await;
    let members =
        etcd::parse_members(&etcdctl(&names[0], &["member", "list", "-w", "json"]).unwrap())
            .unwrap();
    let initial = etcd::initial_from_members(&cfg, &voters[3], &members);
    assert_eq!(initial.len(), 3);
    start_etcd(
        &lab,
        &cfg,
        &voters[3],
        &initial,
        etcd::ClusterState::Existing,
        None,
    );
    wait("the new voter to join", 90, || async {
        let m = etcd::parse_members(&etcdctl(&names[0], &["member", "list", "-w", "json"])?)?;
        let joined = m.iter().any(|x| x.name == voters[3].id.as_str());
        let value = etcdctl(&names[3], &["get", "/celliary/probe", "--consistency=l"])?;
        if joined && value.contains("one") && m.len() == 3 {
            Ok(())
        } else {
            Err(format!("{m:?} {value}"))
        }
    })
    .await;
    etcdctl(&names[3], &["put", "/celliary/probe", "two"]).unwrap();
    assert!(
        etcdctl(&names[0], &["get", "/celliary/probe"])
            .unwrap()
            .contains("two")
    );
}

#[tokio::test]
#[ignore]
async fn iggy_accepts_a_message_on_an_app_stream_with_its_own_user() {
    let lab = Lab::new("iggy");
    let cfg = Config::default();
    let name = lab.name("iggy");
    let data = lab.volume("iggy-data");
    let me = server("madrid-a-1", &name, "madrid-a");
    let p = iggy::ports(&cfg, 7);
    let root_pw = random_token(24);
    let mut args: Vec<String> = vec![
        "run".into(),
        "-d".into(),
        "--name".into(),
        name.clone(),
        "--network".into(),
        lab.network.clone(),
        "-p".into(),
        format!("127.0.0.1:21100:{}", p.http),
        "-v".into(),
        format!("{data}:/data"),
        "--security-opt".into(),
        "seccomp=unconfined".into(),
    ];
    for (k, v) in iggy::env("madrid-prod", &me, std::slice::from_ref(&me), p) {
        args.push("-e".into());
        args.push(format!("{k}={v}"));
    }
    args.extend(env_args(&iggy::secrets_env(&root_pw, &random_token(32))));
    args.push(cfg.images.iggy.clone());
    run(&args).expect("iggy starts");
    let mut root = iggy::Client::new("http://127.0.0.1:21100").unwrap();
    wait("iggy to answer", 90, || async {
        match root.ping().await {
            Ok(200) => Ok(()),
            Ok(s) => Err(format!("HTTP {s}")),
            Err(e) => Err(e),
        }
    })
    .await;
    root.login(iggy::ROOT, &root_pw).await.expect("root login");
    let cell = CellId::new("madrid").unwrap();
    let app = AppId::new("shop").unwrap();
    let stream = celliary_services::naming::stream_name(&cell, &app);
    let user = iggy::user_name(&cell, &app);
    let pw = random_token(24);
    root.ensure_stream(&stream).await.expect("stream");
    root.ensure_topic(&stream, "events", 1)
        .await
        .expect("topic");
    root.ensure_user(&user, &pw, &stream).await.expect("user");
    root.ensure_stream(&stream).await.expect("stream again");
    root.ensure_topic(&stream, "events", 1)
        .await
        .expect("topic again");
    root.ensure_user(&user, &pw, &stream)
        .await
        .expect("user again");
    let mut client = iggy::Client::new("http://127.0.0.1:21100").unwrap();
    client.login(&user, &pw).await.expect("app login");
    client
        .send(&stream, "events", b"order 42 paid")
        .await
        .expect("send");
    let got = client.poll(&stream, "events").await.expect("poll");
    assert!(got.iter().any(|m| m == b"order 42 paid"), "{got:?}");
    let mut stranger = iggy::Client::new("http://127.0.0.1:21100").unwrap();
    assert!(stranger.login(&user, "wrong").await.is_err());
}

async fn iggy_login(base: &str, user: &str, password: &str) -> Result<iggy::Client, String> {
    let mut c = iggy::Client::new(base)?;
    c.login(user, password).await?;
    Ok(c)
}

async fn iggy_holds(c: &iggy::Client, stream: &str, wanted: &[&[u8]]) -> Result<(), String> {
    let got = c.poll(stream, "events").await?;
    if wanted.iter().all(|w| got.iter().any(|m| m == w)) {
        Ok(())
    } else {
        Err(format!("{} messages so far", got.len()))
    }
}

#[tokio::test]
#[ignore]
async fn iggy_replicates_across_three_replicas_and_keeps_writing_without_its_primary() {
    let lab = Lab::with_subnet("iggy-cluster", "10.89.79.0/24");
    let cfg = Config::default();
    let p = iggy::ports(&cfg, 7);
    let members: Vec<ServerInfo> = (0..3)
        .map(|i| {
            server(
                &format!("madrid-a-{}", i + 1),
                &format!("10.89.79.1{i}"),
                "madrid-a",
            )
        })
        .collect();
    let root_pw = random_token(24);
    let secrets = iggy::secrets_env(&root_pw, &random_token(32));
    let mut names = Vec::new();
    let bases: Vec<String> = (0..3)
        .map(|i| format!("http://127.0.0.1:{}", 21110 + i))
        .collect();
    for (i, me) in members.iter().enumerate() {
        let name = lab.name(&format!("iggy-replica-{i}"));
        let data = lab.volume(&format!("iggy-replica-data-{i}"));
        let unit = iggy::unit(&cfg, "madrid-prod", me, &members, p);
        assert_eq!(unit.exec, vec!["--replica-id".to_string(), i.to_string()]);
        let mut args: Vec<String> = vec![
            "run".into(),
            "-d".into(),
            "--name".into(),
            name.clone(),
            "--network".into(),
            lab.network.clone(),
            "--ip".into(),
            me.address.clone(),
            "-p".into(),
            format!("127.0.0.1:{}:{}", 21110 + i, p.http),
            "-v".into(),
            format!("{data}:/data"),
            "--security-opt".into(),
            "seccomp=unconfined".into(),
        ];
        for (k, v) in &unit.env {
            args.push("-e".into());
            args.push(format!("{k}={v}"));
        }
        args.extend(env_args(&secrets));
        args.push(cfg.images.iggy.clone());
        args.extend(unit.exec.iter().cloned());
        run(&args).expect("iggy replica starts");
        names.push(name);
    }
    for base in &bases {
        wait("every replica to answer", 120, || async {
            let c = iggy::Client::new(base)?;
            match c.ping().await? {
                200 => Ok(()),
                s => Err(format!("HTTP {s}")),
            }
        })
        .await;
    }
    let root = wait("root to log in on the first replica", 90, || {
        iggy_login(&bases[0], iggy::ROOT, &root_pw)
    })
    .await;
    let cell = CellId::new("madrid").unwrap();
    let app = AppId::new("shop").unwrap();
    let stream = celliary_services::naming::stream_name(&cell, &app);
    let user = iggy::user_name(&cell, &app);
    let pw = random_token(24);
    root.ensure_stream(&stream).await.expect("stream");
    root.ensure_topic(&stream, "events", 1)
        .await
        .expect("topic");
    root.ensure_user(&user, &pw, &stream).await.expect("user");
    let second = wait("the app user to reach the second replica", 60, || {
        iggy_login(&bases[1], &user, &pw)
    })
    .await;
    second
        .send(&stream, "events", b"order 1 paid")
        .await
        .expect("send on a backup");
    let third = wait("the app user to reach the third replica", 60, || {
        iggy_login(&bases[2], &user, &pw)
    })
    .await;
    wait("the message to reach the third replica", 60, || {
        iggy_holds(&third, &stream, &[b"order 1 paid"])
    })
    .await;
    podman(&["stop", "-t", "2", &names[0]]).expect("stop the primary");
    wait("a write without the primary", 90, || async {
        third.send(&stream, "events", b"order 2 paid").await
    })
    .await;
    wait("both messages on the second replica", 60, || {
        iggy_holds(&second, &stream, &[b"order 1 paid", b"order 2 paid"])
    })
    .await;
    podman(&["start", &names[0]]).expect("start the old primary");
    let first = wait("the old primary to answer again", 120, || {
        iggy_login(&bases[0], &user, &pw)
    })
    .await;
    wait("the old primary to catch up", 90, || {
        iggy_holds(&first, &stream, &[b"order 1 paid", b"order 2 paid"])
    })
    .await;
    assert!(iggy_login(&bases[0], &user, "wrong").await.is_err());
}

struct S3Lab {
    container: String,
    admin: (String, String),
    tls: s3::Tls,
}

async fn start_seaweed(
    lab: &Lab,
    cfg: &Config,
    guard: Option<(&str, &str, &str)>,
    apps: &[(&str, &str, &str, Vec<String>)],
) -> S3Lab {
    start_seaweed_at(lab, cfg, guard, apps, 21200, "s3").await
}

async fn start_seaweed_at(
    lab: &Lab,
    cfg: &Config,
    guard: Option<(&str, &str, &str)>,
    apps: &[(&str, &str, &str, Vec<String>)],
    base: u16,
    tag: &str,
) -> S3Lab {
    let name = lab.name(tag);
    let data = lab.volume(&format!("{tag}-data"));
    let tls_vol = lab.volume(&format!("{tag}-tls"));
    let cell = CellId::new("madrid").unwrap();
    let me = server("madrid-a-1", &name, "madrid-a");
    let tls = s3::make_tls(&cell, &[name.clone(), "127.0.0.1".into()]).unwrap();
    lab.put(&tls_vol, "s3.crt", &tls.cert_pem, "0", "644");
    lab.put(&tls_vol, "s3.key", &tls.key_pem, "0", "644");
    let unit = s3::server_unit(cfg, &cell, &me, std::slice::from_ref(&me));
    let mut args: Vec<String> = vec![
        "run".into(),
        "-d".into(),
        "--name".into(),
        name.clone(),
        "--network".into(),
        lab.network.clone(),
        "-p".into(),
        format!("127.0.0.1:{base}:{}", cfg.ports.s3_http),
        "-p".into(),
        format!("127.0.0.1:{}:{}", base + 1, cfg.ports.s3_filer),
        "-p".into(),
        format!("127.0.0.1:{}:{}", base + 2, cfg.ports.s3_https),
        "-v".into(),
        format!("{data}:/data"),
        "-v".into(),
        format!("{tls_vol}:/etc/celliary:ro"),
        "-e".into(),
        "WEED_FIPS_MODE=off".into(),
        cfg.images.seaweedfs.clone(),
    ];
    args.extend(unit.exec.iter().map(|a| {
        if a == "-master.defaultReplication=010" {
            "-master.defaultReplication=000".to_string()
        } else {
            a.clone()
        }
    }));
    run(&args).expect("seaweedfs starts");
    let admin = (access_key(), random_token(40));
    let mut ids = vec![s3::Identity {
        name: s3::ADMIN.into(),
        access_key: admin.0.clone(),
        secret_key: admin.1.clone(),
        buckets: None,
    }];
    if let Some((cellname, ak, sk)) = guard {
        ids.push(s3::Identity {
            name: format!("guard-{cellname}"),
            access_key: ak.into(),
            secret_key: sk.into(),
            buckets: Some(vec![celliary_services::naming::backup_bucket(
                &CellId::new(cellname).unwrap(),
            )]),
        });
    }
    for (n, ak, sk, buckets) in apps {
        ids.push(s3::Identity {
            name: n.to_string(),
            access_key: ak.to_string(),
            secret_key: sk.to_string(),
            buckets: Some(buckets.clone()),
        });
    }
    let text = s3::identities_json(&ids);
    let filer = format!("http://127.0.0.1:{}", base + 1);
    wait("the filer to take the identities", 120, || async {
        s3::upload_identities(&filer, &text).await
    })
    .await;
    S3Lab {
        container: name,
        admin,
        tls,
    }
}

#[tokio::test]
#[ignore]
async fn seaweedfs_serves_buckets_to_generated_credentials_and_keeps_apps_apart() {
    let lab = Lab::new("s3");
    let cfg = Config::default();
    let cell = CellId::new("madrid").unwrap();
    let level = LevelId::new("prod").unwrap();
    let shop = celliary_services::naming::bucket_name(
        &cell,
        &level,
        &AppId::new("shop").unwrap(),
        "files",
    );
    let blog = celliary_services::naming::bucket_name(
        &cell,
        &level,
        &AppId::new("blog").unwrap(),
        "media",
    );
    let app = (access_key(), random_token(40));
    let other = (access_key(), random_token(40));
    let s = start_seaweed(
        &lab,
        &cfg,
        None,
        &[
            ("app-madrid-prod-shop", &app.0, &app.1, vec![shop.clone()]),
            (
                "app-madrid-prod-blog",
                &other.0,
                &other.1,
                vec![blog.clone()],
            ),
        ],
    )
    .await;
    let admin = s3::Client::new(
        "http://127.0.0.1:21200",
        &cfg.s3_region,
        &s.admin.0,
        &s.admin.1,
        None,
        true,
    )
    .unwrap();
    wait("buckets to be created", 120, || async {
        admin.create_bucket(&shop).await?;
        admin.create_bucket(&blog).await
    })
    .await;
    let listed = admin.list_buckets().await.unwrap();
    assert!(
        listed.contains(&shop) && listed.contains(&blog),
        "{listed:?}"
    );
    let c = s3::Client::new(
        "https://127.0.0.1:21202",
        &cfg.s3_region,
        &app.0,
        &app.1,
        Some(&s.tls.ca_pem),
        true,
    )
    .unwrap();
    c.put_object(&shop, "orders/42.json", b"{\"paid\":true}".to_vec())
        .await
        .expect("app writes its bucket over HTTPS");
    let (st, body) = c.get_object(&shop, "orders/42.json").await.unwrap();
    assert_eq!(st, 200);
    assert_eq!(body, b"{\"paid\":true}");
    assert!(
        c.put_object(&blog, "x", b"no".to_vec()).await.is_err(),
        "an app must not write another app's bucket"
    );
    let (st, _) = c.get_object(&blog, "x").await.unwrap();
    assert_eq!(st, 403);
    let wrong = s3::Client::new(
        "http://127.0.0.1:21200",
        &cfg.s3_region,
        &app.0,
        "not-the-key",
        None,
        true,
    )
    .unwrap();
    let (st, _) = wrong.get_object(&shop, "orders/42.json").await.unwrap();
    assert_eq!(st, 403);

    let backup_bucket = celliary_services::naming::backup_bucket(&cell);
    admin.create_bucket(&backup_bucket).await.unwrap();
    for (key, body) in [
        ("restored/a.txt", "alpha"),
        ("restored/deep/b.txt", "beta"),
        ("orders/42.json", "old"),
    ] {
        admin
            .put_object(
                &backup_bucket,
                &format!("buckets/{cell}/{shop}/{key}"),
                body.as_bytes().to_vec(),
            )
            .await
            .unwrap();
    }
    let filer = "http://127.0.0.1:21201";
    let from = s3::takeover_source(&cell, &shop);
    let copied = s3::filer_copy_tree(filer, &from, &format!("/buckets/{shop}"))
        .await
        .unwrap();
    assert_eq!(
        copied, 2,
        "objects that already exist in the live bucket are kept"
    );
    let (st, body) = c.get_object(&shop, "restored/deep/b.txt").await.unwrap();
    assert_eq!((st, body), (200, b"beta".to_vec()));
    let (_, body) = c.get_object(&shop, "orders/42.json").await.unwrap();
    assert_eq!(body, b"{\"paid\":true}");
    assert_eq!(
        s3::filer_copy_tree(filer, &from, &format!("/buckets/{shop}"))
            .await
            .unwrap(),
        0
    );
    let marker = s3::takeover_marker(&shop);
    assert!(!s3::filer_exists(filer, &marker).await.unwrap());
    s3::filer_put(filer, &marker, &from).await.unwrap();
    assert!(s3::filer_exists(filer, &marker).await.unwrap());
    let _ = s.container;
}

#[tokio::test]
#[ignore]
async fn a_guardian_hands_bucket_data_written_during_a_takeover_back_to_its_home() {
    let lab = Lab::new("s3back");
    let cfg = Config::default();
    let cell = CellId::new("madrid").unwrap();
    let shop = celliary_services::naming::bucket_name(
        &cell,
        &LevelId::new("prod").unwrap(),
        &AppId::new("shop").unwrap(),
        "files",
    );
    let app = (access_key(), random_token(40));
    let apps = [(
        "app-madrid-prod-shop",
        app.0.as_str(),
        app.1.as_str(),
        vec![shop.clone()],
    )];
    let guardian = start_seaweed_at(&lab, &cfg, None, &apps, 21220, "guardian").await;
    let home = start_seaweed_at(&lab, &cfg, None, &apps, 21230, "home").await;
    let admin = |s: &S3Lab, port: u16| {
        s3::Client::new(
            &format!("http://127.0.0.1:{port}"),
            &cfg.s3_region,
            &s.admin.0,
            &s.admin.1,
            None,
            true,
        )
        .unwrap()
    };
    let (ga, ha) = (admin(&guardian, 21220), admin(&home, 21230));
    wait("buckets to be created", 120, || async {
        ga.create_bucket(&shop).await?;
        ha.create_bucket(&shop).await
    })
    .await;
    let app_at = |s: &S3Lab, port: u16| {
        s3::Client::new(
            &format!("https://127.0.0.1:{port}"),
            &cfg.s3_region,
            &app.0,
            &app.1,
            Some(&s.tls.ca_pem),
            true,
        )
        .unwrap()
    };
    let (g, h) = (app_at(&guardian, 21222), app_at(&home, 21232));
    let pause = || tokio::time::sleep(Duration::from_millis(1_100));
    for (c, key, body) in [
        (&h, "same.json", "{\"paid\":true}"),
        (&h, "changed.txt", "before"),
        (&g, "same.json", "{\"paid\":true}"),
    ] {
        c.put_object(&shop, key, body.as_bytes().to_vec())
            .await
            .unwrap();
    }
    pause().await;
    for (key, body) in [
        ("changed.txt", "during"),
        ("new/deep/one.txt", "new"),
        ("raced.txt", "guardian"),
    ] {
        g.put_object(&shop, key, body.as_bytes().to_vec())
            .await
            .unwrap();
    }
    pause().await;
    h.put_object(&shop, "raced.txt", b"home after return".to_vec())
        .await
        .unwrap();

    let filer = "http://127.0.0.1:21221";
    let listed = s3::filer_list_files(filer, &format!("/buckets/{shop}"))
        .await
        .unwrap();
    assert_eq!(listed.len(), 4, "{listed:?}");
    assert!(
        listed.iter().all(|f| f.md5.is_some() && f.mtime_s > 0),
        "{listed:?}"
    );
    let copied = s3::hand_back(filer, &shop, &h).await.unwrap();
    assert_eq!(
        copied, 2,
        "changed and new objects go home, equal and newer ones stay"
    );
    for (key, want) in [
        ("changed.txt", "during"),
        ("new/deep/one.txt", "new"),
        ("raced.txt", "home after return"),
        ("same.json", "{\"paid\":true}"),
    ] {
        let (st, body) = h.get_object(&shop, key).await.unwrap();
        assert_eq!(
            (st, String::from_utf8_lossy(&body).to_string()),
            (200, want.to_string()),
            "{key}"
        );
    }
    assert_eq!(s3::hand_back(filer, &shop, &h).await.unwrap(), 0);
    let marker = s3::takeover_marker(&shop);
    s3::filer_put(filer, &marker, &s3::takeover_source(&cell, &shop))
        .await
        .unwrap();
    let markers = s3::filer_list_files(filer, s3::TAKEOVER_MARKERS)
        .await
        .unwrap();
    assert_eq!(
        markers.iter().map(|m| m.key.as_str()).collect::<Vec<_>>(),
        [shop.as_str()]
    );
    let text = s3::filer_get(filer, &marker).await.unwrap();
    assert_eq!(
        s3::takeover_home(&String::from_utf8_lossy(&text)),
        Some(cell.clone())
    );
    s3::filer_delete_tree(filer, &format!("/buckets/{shop}"))
        .await
        .unwrap();
    s3::filer_delete_tree(filer, &marker).await.unwrap();
    assert!(
        !s3::filer_exists(filer, &format!("/buckets/{shop}/changed.txt"))
            .await
            .unwrap()
    );
    assert!(!s3::filer_exists(filer, &marker).await.unwrap());
    let (st, _) = h.get_object(&shop, "changed.txt").await.unwrap();
    assert_eq!(st, 200);
    let mut f = celliary_core::fixture::Fixture::new("acme");
    f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
    let secrets = std::collections::BTreeMap::from([(
        "services/madrid/backup".to_string(),
        std::collections::BTreeMap::from([("key".to_string(), random_token(32))]),
    )]);
    let escrow = celliary_services::offsite::seal(&f.state(), &cell, 7, secrets.clone()).unwrap();
    let offsite = celliary_services::config::ExtraRepo {
        name: "offsite".into(),
        endpoint: "http://127.0.0.1:21230".into(),
        region: cfg.s3_region.clone(),
        bucket: shop.clone(),
        secret_ref: "shared/s3/offsite".into(),
        retention_full: 1,
        verify_tls: true,
        path_style: true,
    };
    celliary_services::offsite::upload(&offsite, &home.admin.0, &home.admin.1, &escrow)
        .await
        .unwrap();
    let (st, body) = ha
        .get_object(&shop, &celliary_services::offsite::object_key(&cell))
        .await
        .unwrap();
    assert_eq!(st, 200);
    let fetched: celliary_services::offsite::Escrow = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        celliary_services::offsite::open(&fetched, &f.root)
            .unwrap()
            .secrets,
        secrets
    );
}

fn pg_member(cfg: &Config, scope: &str, name: &str, address: &str, etcd_host: &str) -> Member {
    Member {
        scope: scope.into(),
        name: ServerId::new(name).unwrap(),
        address: address.into(),
        dcs: vec![format!("{etcd_host}:2379")],
        port: 15_000,
        rest_port: 15_500,
        nofailover: false,
        nosync: false,
        bootstrap: Bootstrap::Init,
        archive: true,
        dynamic: postgres::dynamic(cfg, scope, true, None, &[]),
    }
}

async fn patroni(port: u16, path: &str) -> Result<Value, String> {
    let r = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
        .get(format!("http://127.0.0.1:{port}{path}"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    r.json::<Value>().await.map_err(|e| e.to_string())
}

fn psql_in(container: &str, scope: &str, db: &str, sql: &str) -> Result<String, String> {
    run(&in_container(
        postgres::psql_at(scope, 15_000, db, sql),
        &postgres::container(scope),
        container,
    ))
}

fn pgbackrest_in(container: &str, scope: &str, args: &[&str]) -> Result<String, String> {
    run(&in_container(
        postgres::pgbackrest(scope, args),
        &postgres::container(scope),
        container,
    ))
}

#[tokio::test]
#[ignore]
async fn patroni_replicates_synchronously_fails_over_and_backs_up_to_seaweedfs_with_a_restore() {
    let lab = Lab::new("pg");
    let cfg = Config::default();
    let scope = "madrid-prod";
    let guard = (access_key(), random_token(40));
    let s = start_seaweed(&lab, &cfg, Some(("madrid", &guard.0, &guard.1)), &[]).await;
    let bucket = celliary_services::naming::backup_bucket(&CellId::new("madrid").unwrap());
    let admin = s3::Client::new(
        "http://127.0.0.1:21200",
        &cfg.s3_region,
        &s.admin.0,
        &s.admin.1,
        None,
        true,
    )
    .unwrap();
    wait("the backup bucket", 120, || async {
        admin.create_bucket(&bucket).await
    })
    .await;

    let etcd_name = lab.name("pg-etcd");
    let e = server("madrid-a-1", &etcd_name, "madrid-a");
    start_etcd(
        &lab,
        &cfg,
        &e,
        &[(e.id.to_string(), etcd::peer_url(&cfg, &e))],
        etcd::ClusterState::New,
        None,
    );

    let repo = Repo {
        id: "frankfurt".into(),
        host: s.container.clone(),
        port: cfg.ports.s3_https,
        bucket: bucket.clone(),
        region: cfg.s3_region.clone(),
        path: format!("/pgbackrest/{scope}"),
        access_key: guard.0.clone(),
        secret_key: guard.1.clone(),
        ca_pem: Some(s.tls.ca_pem.clone()),
        verify_tls: true,
        path_style: true,
        retention_full: 2,
    };
    let cipher = random_token(48);
    let (su, rep, rew) = (random_token(24), random_token(24), random_token(24));
    let mut names = Vec::new();
    let mut confs = Vec::new();
    for i in 1..=3 {
        let name = lab.name(&format!("pg-{i}"));
        let conf = lab.volume(&format!("pg-conf-{i}"));
        let data = lab.volume(&format!("pg-data-{i}"));
        let m = pg_member(
            &cfg,
            scope,
            &format!("madrid-{}-1", ["a", "b", "c"][i - 1]),
            &name,
            &etcd_name,
        );
        lab.put(
            &conf,
            "patroni.yml",
            &postgres::patroni_config(&m, &su, &rep, &rew),
            "999",
            "600",
        );
        lab.put(
            &conf,
            "pgbackrest.conf",
            &postgres::pgbackrest_conf(scope, m.port, std::slice::from_ref(&repo), &cipher),
            "999",
            "600",
        );
        lab.put(&conf, "repo1-ca.pem", &s.tls.ca_pem, "999", "644");
        let unit = postgres::unit(&cfg, &m);
        let mut args: Vec<String> = vec![
            "run".into(),
            "-d".into(),
            "--name".into(),
            name.clone(),
            "--network".into(),
            lab.network.clone(),
            "--shm-size=256m".into(),
            "-p".into(),
            format!("127.0.0.1:{}:15500", 21_400 + i),
            "-v".into(),
            format!("{conf}:{}:ro", postgres::CONF_DIR),
            "-v".into(),
            format!("{data}:{}", postgres::DATA),
        ];
        for (k, v) in &unit.env {
            args.push("-e".into());
            args.push(format!("{k}={v}"));
        }
        args.push(PG_IMAGE.into());
        args.extend(unit.exec.iter().cloned());
        run(&args).expect("patroni starts");
        names.push(name);
        confs.push(conf);
    }
    let rest = |i: usize| 21_401 + i as u16;
    let cluster = wait(
        "a leader, a synchronous standby and a replica",
        240,
        || async {
            let c = patroni(rest(0), "/cluster").await?;
            let members = c["members"].as_array().cloned().unwrap_or_default();
            let roles: Vec<String> = members
                .iter()
                .map(|m| m["role"].as_str().unwrap_or("").to_string())
                .collect();
            let running = members
                .iter()
                .filter(|m| matches!(m["state"].as_str(), Some("running") | Some("streaming")))
                .count();
            if roles.iter().any(|r| r == "leader")
                && roles.iter().any(|r| r == "sync_standby")
                && running == 3
            {
                Ok(c)
            } else {
                Err(format!("{c}"))
            }
        },
    )
    .await;
    let leader_name = cluster["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "leader")
        .unwrap()["host"]
        .as_str()
        .unwrap()
        .to_string();
    let li = names.iter().position(|n| *n == leader_name).unwrap();
    let leader = names[li].clone();
    let status = postgres::parse_patroni(&patroni(rest(li), "/patroni").await.unwrap());
    assert!(status.is_writer() && status.is_leader(), "{status:?}");
    let config = patroni(rest(li), "/config").await.unwrap();
    assert_eq!(config["synchronous_mode_strict"], true);
    assert!(
        postgres::config_diff(&config, &postgres::dynamic(&cfg, scope, true, None, &[])).is_none(),
        "{config}"
    );
    assert!(
        psql_in(&leader, scope, "postgres", "show synchronous_standby_names")
            .unwrap()
            .contains('"')
    );

    let ident = "shop_main";
    let pw = random_token(24);
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).unwrap();
    psql_in(
        &leader,
        scope,
        "postgres",
        &postgres::role_sql(ident, &postgres::scram_verifier(&pw, &salt, 4096)),
    )
    .unwrap();
    assert_eq!(
        psql_in(
            &leader,
            scope,
            "postgres",
            &postgres::database_exists_sql(ident)
        )
        .unwrap()
        .trim(),
        ""
    );
    psql_in(
        &leader,
        scope,
        "postgres",
        &postgres::create_database_sql(ident, ident),
    )
    .unwrap();
    psql_in(
        &leader,
        scope,
        "postgres",
        &postgres::lock_database_sql(ident, ident),
    )
    .unwrap();
    assert_eq!(
        psql_in(
            &leader,
            scope,
            "postgres",
            &postgres::database_exists_sql(ident)
        )
        .unwrap()
        .trim(),
        "1"
    );
    let other = names.iter().find(|n| **n != leader).unwrap().clone();
    let login = format!("postgresql://{ident}:{pw}@{leader}:15000/{ident}");
    run(&[
        "exec".into(),
        "-u".into(),
        "postgres".into(),
        other.clone(),
        "psql".into(),
        login.clone(),
        "-v".into(),
        "ON_ERROR_STOP=1".into(),
        "-c".into(),
        "create table orders (id int primary key, paid bool); insert into orders values (1, true)"
            .into(),
    ])
    .expect("the app role signs in with the password behind the Rust SCRAM verifier");
    let bad = format!("postgresql://{ident}:wrong@{leader}:15000/{ident}");
    assert!(
        run(&[
            "exec".into(),
            "-u".into(),
            "postgres".into(),
            other.clone(),
            "psql".into(),
            bad,
            "-c".into(),
            "select 1".into()
        ])
        .is_err()
    );

    pgbackrest_in(&leader, scope, &["stanza-create"]).expect("stanza-create");
    pgbackrest_in(&leader, scope, &["check"]).expect("pgbackrest check: archiving works");
    pgbackrest_in(&leader, scope, &["--repo=1", "--type=full", "backup"]).expect("full backup");
    psql_in(
        &leader,
        scope,
        ident,
        "insert into orders values (2, false)",
    )
    .unwrap();
    pgbackrest_in(&leader, scope, &["--repo=1", "--type=incr", "backup"])
        .expect("incremental backup");
    let info = backup::parse_info(
        &pgbackrest_in(&leader, scope, &["info", "--output=json"]).unwrap(),
        scope,
    )
    .unwrap();
    let h = &info[&1];
    assert_eq!(h.count, 2);
    assert!(h.last_full_ms.is_some() && h.last_size > 0, "{h:?}");
    assert_eq!(
        backup::due(h.last_any_ms.unwrap() + 1000, h, &cfg.backup),
        None
    );

    let script =
        postgres::restore_check_script(scope, 1, &[ident.to_string(), "missing_db".to_string()]);
    let out = run(&[
        "run".into(),
        "--rm".into(),
        "--name".into(),
        lab.name("restore"),
        "--network".into(),
        lab.network.clone(),
        "--user=postgres".into(),
        "--entrypoint=/bin/sh".into(),
        format!("--volume={}:{}:ro", confs[li], postgres::CONF_DIR),
        PG_IMAGE.into(),
        "-c".into(),
        script,
    ])
    .expect("restore check");
    let r = postgres::parse_restore_output(&out);
    assert!(
        r.label.ends_with('I'),
        "the latest backup is the incremental one: {out}"
    );
    assert!(r.databases >= 2, "{out}");
    assert!(
        r.tables.contains(&(ident.to_string(), "1".to_string())),
        "{out}"
    );
    assert!(
        r.tables
            .contains(&("missing_db".to_string(), "missing".to_string())),
        "{out}"
    );

    psql_in(&leader, scope, ident, "insert into orders values (3, true)").unwrap();
    podman(&["stop", "-t", "2", &leader]).unwrap();
    let new_leader = wait("a failover", 180, || async {
        for (i, n) in names.iter().enumerate().filter(|(_, n)| **n != leader) {
            if let Ok(v) = patroni(rest(i), "/patroni").await
                && postgres::parse_patroni(&v).is_writer()
            {
                return Ok(n.clone());
            }
        }
        Err("no new writer".into())
    })
    .await;
    assert_ne!(new_leader, leader);
    let rows = psql_in(&new_leader, scope, ident, "select count(*) from orders").unwrap();
    assert_eq!(rows.trim(), "3", "a committed row was lost in the failover");
    psql_in(
        &new_leader,
        scope,
        ident,
        "insert into orders values (4, true)",
    )
    .expect("the new leader takes writes");
    podman(&["start", &leader]).unwrap();
    wait("the old leader to come back as a replica", 180, || async {
        let v = patroni(rest(li), "/patroni").await?;
        let s = postgres::parse_patroni(&v);
        let rows = psql_in(&leader, scope, ident, "select count(*) from orders")?;
        if !s.is_writer()
            && matches!(s.state.as_str(), "running" | "streaming")
            && rows.trim() == "4"
        {
            Ok(())
        } else {
            Err(format!("{s:?} rows={rows}"))
        }
    })
    .await;
}

#[tokio::test]
#[ignore]
async fn greptime_runs_distributed_on_etcd_and_exports_to_a_guardian_bucket() {
    let lab = Lab::new("gt");
    let cfg = Config::default();
    let cell = CellId::new("madrid").unwrap();
    let guard = (access_key(), random_token(40));
    let s = start_seaweed(&lab, &cfg, Some(("madrid", &guard.0, &guard.1)), &[]).await;
    let bucket = celliary_services::naming::backup_bucket(&cell);
    let admin = s3::Client::new(
        "http://127.0.0.1:21200",
        &cfg.s3_region,
        &s.admin.0,
        &s.admin.1,
        None,
        true,
    )
    .unwrap();
    wait("the backup bucket", 120, || async {
        admin.create_bucket(&bucket).await
    })
    .await;
    let etcd_name = lab.name("gt-etcd");
    let e = server("madrid-a-1", &etcd_name, "madrid-a");
    start_etcd(
        &lab,
        &cfg,
        &e,
        &[(e.id.to_string(), etcd::peer_url(&cfg, &e))],
        etcd::ClusterState::New,
        None,
    );
    let pod = lab.name("gt");
    let _ = podman(&["pod", "rm", "-f", &pod]);
    podman(&[
        "pod",
        "create",
        "--name",
        &pod,
        "--network",
        &lab.network,
        "-p",
        &format!("127.0.0.1:21600:{}", cfg.ports.greptime_http),
    ])
    .unwrap();
    let me = server("madrid-a-1", &pod, "madrid-a");
    let units = greptime::units(
        &cfg,
        &cell,
        &me,
        std::slice::from_ref(&me),
        &[format!("{etcd_name}:2379")],
        false,
    );
    for u in &units {
        let name = lab.name(u.name.trim_start_matches("celliary-services-"));
        let vol = lab.volume(&format!(
            "{}-data",
            u.name.trim_start_matches("celliary-services-")
        ));
        let mut args: Vec<String> = vec![
            "run".into(),
            "-d".into(),
            "--pod".into(),
            pod.clone(),
            "--name".into(),
            name,
            "-v".into(),
            format!("{vol}:/data"),
            cfg.images.greptime.clone(),
        ];
        args.extend(u.exec.iter().cloned());
        run(&args).expect("greptime part starts");
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    let base = "http://127.0.0.1:21600";
    wait("the GreptimeDB frontend", 180, || async {
        greptime::sql(base, "public", "CREATE DATABASE IF NOT EXISTS celliary").await
    })
    .await;
    wait("a table on the datanode", 120, || async {
        greptime::sql(base, "celliary", "CREATE TABLE IF NOT EXISTS probe (ts TIMESTAMP TIME INDEX, host STRING PRIMARY KEY, v DOUBLE)").await
    })
    .await;
    greptime::sql(
        base,
        "celliary",
        "INSERT INTO probe VALUES (now(), 'madrid-a-1', 42.0)",
    )
    .await
    .unwrap();
    let v = greptime::sql(base, "celliary", "SELECT count(*) FROM probe")
        .await
        .unwrap();
    assert!(
        v.to_string().contains("[1]") || v.to_string().contains("[[1]]"),
        "{v}"
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let sql = greptime::export_sql(
        "celliary",
        &bucket,
        "greptime/probe",
        now - 3_600_000,
        now + 3_600_000,
        &format!("http://{}:{}", s.container, cfg.ports.s3_http),
        &cfg.s3_region,
        &guard.0,
        &guard.1,
    );
    greptime::sql(base, "celliary", &sql)
        .await
        .expect("COPY DATABASE to the guardian bucket");
    let listing = reqwest::Client::new()
        .get(format!(
            "http://127.0.0.1:21201/buckets/{bucket}/greptime/probe/?limit=100"
        ))
        .header("accept", "application/json")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        listing.contains("probe") && listing.contains("parquet"),
        "{listing}"
    );
    let _ = podman(&["pod", "rm", "-f", &pod]);
}
