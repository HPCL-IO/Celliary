use celliary_core::fixture::Fixture;
use celliary_core::*;
use celliary_net::cluster::ControllerSeat;
use celliary_net::duty::{generate_password, parse_cluster};
use celliary_net::mgmt::{ZitiApi, api_ops};
use celliary_net::tunnels::{
    PortRange, WantedTunnel, carrying_commands, class_route_commands, down_command,
    parse_handshakes, parse_interfaces, up_commands,
};
use celliary_net::units::{
    ControllerMode, Images, RouterConfig, ZitiDirs, ZitiPorts, controller_unit, router_config,
};
use celliary_net::{
    ComponentPlacement, TunnelBook, WgKeyPair, ZitiOptions, check_level_isolation, desired_state,
    router_name, server_identity,
};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn podman_in(args: &[&str], input: Option<&str>) -> Result<String, String> {
    let mut cmd = Command::new("podman");
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = cmd.spawn().map_err(|e| format!("podman: {e}"))?;
    if let Some(text) = input {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status.success() {
        Ok(stdout)
    } else {
        Err(format!(
            "podman {}: {}{}",
            args.join(" "),
            stdout,
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

fn podman(args: &[&str]) -> Result<String, String> {
    podman_in(args, None)
}

struct Cleanup {
    containers: Vec<String>,
    volumes: Vec<String>,
    network: String,
}

impl Cleanup {
    fn run(&self) {
        for c in &self.containers {
            let _ = podman(&["rm", "-f", "-t", "1", c]);
        }
        for v in &self.volumes {
            let _ = podman(&["volume", "rm", "-f", v]);
        }
        let _ = podman(&["network", "rm", "-f", &self.network]);
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.run();
    }
}

const NET: &str = "celliary-net-real";
const CTRL: &str = "celliary-net-real-ctrl";
const IDS: &str = "celliary-net-real-ids";
const HOST: &str = "celliary-net-real-host";

fn s(id: &str) -> ServerId {
    ServerId::new(id).unwrap()
}

fn to_volume(image: &str, volume: &str, path: &str, content: &str) {
    podman_in(
        &[
            "run",
            "--rm",
            "-i",
            "-v",
            &format!("{volume}:/v:U"),
            "--entrypoint",
            "bash",
            image,
            "-c",
            &format!("umask 077; mkdir -p \"$(dirname /v/{path})\"; cat > /v/{path}"),
        ],
        Some(content),
    )
    .unwrap();
}

fn dial(image: &str, identity: &str, service: &str) -> Result<String, String> {
    let script = format!(
        "ziti tunnel proxy -i /ids/{identity}.json {service}:8080 >/tmp/proxy.log 2>&1 & \
         for i in $(seq 1 25); do sleep 1; out=$(curl -s -m 4 'http://127.0.0.1:8080/?input=celliary') \
         && [ -n \"$out\" ] && {{ echo \"$out\"; exit 0; }}; done; tail -3 /tmp/proxy.log; exit 1"
    );
    podman(&[
        "run",
        "--rm",
        "--network",
        NET,
        "-v",
        &format!("{IDS}:/ids:U"),
        "--entrypoint",
        "bash",
        image,
        "-c",
        &script,
    ])
}

async fn wait_for<T, F, Fut>(what: &str, secs: u64, mut probe: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let start = Instant::now();
    loop {
        if let Some(v) = probe().await {
            return v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(secs),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn run_controller(
    name: &str,
    network: &str,
    node: &str,
    mode: ControllerMode,
    password: Option<&str>,
    publish: Option<&str>,
) {
    let images = Images::default();
    let seat = ControllerSeat {
        cell: CellId::new("mad").unwrap(),
        server: s("mad-a-1"),
        node: node.into(),
        host: name.into(),
    };
    let unit = controller_unit(
        &images,
        &ZitiDirs::new(Path::new("/unused")),
        &seat,
        mode,
        "celliary-real",
        &ZitiPorts::default(),
    );
    let mut args: Vec<String> = ["run", "-d", "--name", name, "--network", network]
        .map(String::from)
        .into();
    if let Some(p) = publish {
        args.extend(["-p".to_string(), p.to_string()]);
    }
    args.extend(["-v".to_string(), format!("{name}:/ziti-controller:U")]);
    for line in unit.lines() {
        if let Some(env) = line.strip_prefix("Environment=") {
            args.extend(["-e".to_string(), env.to_string()]);
        }
    }
    if let Some(p) = password {
        args.extend(["-e".to_string(), format!("ZITI_PWD={p}")]);
    }
    args.push(images.controller.clone());
    let exec = unit.lines().find_map(|l| l.strip_prefix("Exec=")).unwrap();
    args.extend(exec.split_whitespace().map(String::from));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    podman(&refs).unwrap();
}

#[tokio::test]
#[ignore = "needs Podman and the OpenZiti images; run with cargo test -p celliary-net --test real -- --ignored --test-threads=1"]
async fn openziti_controller_routers_and_policies_in_podman() {
    let images = Images::default();
    let routers = [
        ("mad-a-1", "celliary-net-real-router-a"),
        ("mad-b-1", "celliary-net-real-router-b"),
    ];
    let cleanup = Cleanup {
        containers: [CTRL, HOST]
            .into_iter()
            .chain(routers.iter().map(|r| r.1))
            .map(String::from)
            .collect(),
        volumes: [CTRL, IDS]
            .into_iter()
            .chain(routers.iter().map(|r| r.1))
            .map(String::from)
            .collect(),
        network: NET.into(),
    };
    cleanup.run();
    podman(&["network", "create", NET]).unwrap();

    let password = generate_password();
    run_controller(
        CTRL,
        NET,
        "ctrl-real",
        ControllerMode::Bootstrap,
        Some(&password),
        Some("127.0.0.1:18081:1280"),
    );

    let api = wait_for("the controller API", 180, || async {
        let ca = podman(&[
            "exec",
            CTRL,
            "cat",
            "/ziti-controller/pki/root/certs/root.cert",
        ])
        .ok()?;
        let api =
            ZitiApi::new("https://127.0.0.1:18081", ca.as_bytes(), "admin", &password).ok()?;
        api.snapshot().await.ok()?;
        Some(api)
    })
    .await;

    let mut f = Fixture::new("acme");
    f.standard_cell("mad", "eu", "Madrid", 40.4, -3.7);
    for (level, kind) in [
        ("prod", LevelKind::Production),
        (
            "dev",
            LevelKind::Staging {
                from: LevelId::new("prod").unwrap(),
            },
        ),
    ] {
        f.root_write(Action::LevelCreate {
            level: LevelId::new(level).unwrap(),
            name: level.into(),
            kind,
            priority: 0,
            servers: None,
            domain_prefix: None,
            resource_share: 50,
        });
    }
    let state = f.state();
    let place = |level: &str, component: &str, server: &str, port: u16| ComponentPlacement {
        level: LevelId::new(level).unwrap(),
        app: AppId::new("shop").unwrap(),
        component: component.into(),
        servers: BTreeSet::from([s(server)]),
        ports: BTreeSet::from([port]),
        public: false,
        book: BTreeMap::new(),
    };
    let placements = [
        place("prod", "web", "mad-a-1", 8080),
        place("prod", "api", "mad-c-1", 8081),
        place("dev", "web", "mad-b-1", 8080),
    ];
    let desired = desired_state(&state, &placements, &ZitiOptions::default()).unwrap();
    check_level_isolation(&desired).unwrap();

    let (report, _) = api.apply(&desired).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(report.done.len() > 20, "{:?}", report.done);
    let (again, snap) = api.apply(&desired).await.unwrap();
    assert!(
        again.done.is_empty() && again.errors.is_empty(),
        "{again:?}"
    );
    assert!(api_ops(&snap.state, &desired).is_empty());

    let mut tokens = BTreeMap::new();
    for server in ["mad-a-1", "mad-b-1", "mad-c-1"] {
        let (router, identity) = api
            .enrolment(
                &server_identity(&s(server)),
                &router_name(&s(server)),
                &desired,
            )
            .await
            .unwrap();
        assert!(router.starts_with("ey") && identity.starts_with("ey"));
        tokens.insert(server, (router, identity));
    }
    for (server, container) in routers {
        let config = router_config(&RouterConfig {
            server: s(server),
            cell: CellId::new("mad").unwrap(),
            host: container.into(),
            controllers: vec![format!("{CTRL}:1280")],
            faces: BTreeSet::new(),
            ports: ZitiPorts::default(),
        });
        to_volume(&images.router, container, "config.yml", &config);
        to_volume(&images.router, container, "enrol.jwt", &tokens[server].0);
        let mount = format!("{container}:/ziti-router:U");
        podman(&[
            "run",
            "--rm",
            "--network",
            NET,
            "-v",
            &mount,
            "--entrypoint",
            "ziti",
            &images.router,
            "router",
            "enroll",
            "/ziti-router/config.yml",
            "--jwt",
            "/ziti-router/enrol.jwt",
        ])
        .unwrap();
        podman(&[
            "run",
            "-d",
            "--name",
            container,
            "--network",
            NET,
            "-v",
            &mount,
            &images.router,
            "run",
            "/ziti-router/config.yml",
        ])
        .unwrap();
    }
    let enrol_identity = |name: &str, jwt: &str| {
        to_volume(&images.router, IDS, &format!("{name}.jwt"), jwt);
        podman(&[
            "run",
            "--rm",
            "--network",
            NET,
            "-v",
            &format!("{IDS}:/ids:U"),
            "--entrypoint",
            "ziti",
            &images.router,
            "edge",
            "enroll",
            "--jwt",
            &format!("/ids/{name}.jwt"),
            "--out",
            &format!("/ids/{name}.json"),
        ])
        .unwrap();
    };
    for (server, (_, identity)) in &tokens {
        enrol_identity(server, identity);
    }
    let laptop_attrs = desired.identities["admin.owner"].role_attributes.clone();
    let device = api
        .device_token("admin.owner.laptop", &laptop_attrs)
        .await
        .unwrap();
    enrol_identity("laptop", &device);
    assert!(
        api.device_token("admin.owner.laptop", &laptop_attrs)
            .await
            .is_err()
    );

    let snap = wait_for("both routers online", 90, || async {
        let snap = api.snapshot().await.ok()?;
        routers
            .iter()
            .all(|(server, _)| snap.routers[&router_name(&s(server))].online)
            .then_some(snap)
    })
    .await;
    for server in ["mad-a-1", "mad-b-1", "mad-c-1"] {
        assert!(snap.identities[&server_identity(&s(server))].enrolled);
    }
    assert!(snap.identities["admin.owner.laptop"].device);
    assert!(snap.identities["admin.owner.laptop"].enrolled);
    let (after_devices, _) = api.apply(&desired).await.unwrap();
    assert!(after_devices.done.is_empty(), "{after_devices:?}");

    let links = wait_for("a router link with latency", 120, || async {
        let links = api.links().await.ok()?;
        links
            .iter()
            .any(|l| l.latency_ms.is_some())
            .then_some(links)
    })
    .await;
    let names: BTreeSet<String> = links
        .iter()
        .flat_map(|l| [l.a.clone(), l.b.clone()])
        .collect();
    assert_eq!(
        names,
        BTreeSet::from(["router.mad-a-1".to_string(), "router.mad-b-1".to_string()])
    );

    let members =
        parse_cluster(&podman(&["exec", CTRL, "ziti", "agent", "cluster", "list"]).unwrap());
    assert_eq!(members.len(), 1, "{members:?}");
    assert_eq!(members[0].id, "ctrl-real");
    assert!(members[0].leader);
    let controllers = api.controllers().await.unwrap();
    assert!(
        controllers
            .iter()
            .any(|c| c.name == "ctrl-real" && c.online)
    );

    podman(&[
        "run",
        "-d",
        "--name",
        HOST,
        "--network",
        NET,
        "-v",
        &format!("{IDS}:/ids:U"),
        "--entrypoint",
        "bash",
        &images.router,
        "-c",
        "ziti demo plain-echo-server --port 8080 & exec ziti tunnel host -i /ids/mad-a-1.json",
    ])
    .unwrap();
    let answer = dial(&images.router, "mad-c-1", "prod.shop.web").unwrap();
    assert!(answer.contains("celliary"), "{answer}");
    let denied = dial(&images.router, "mad-b-1", "prod.shop.web");
    assert!(denied.is_err(), "a dev server reached prod: {denied:?}");
    let denied = dial(&images.router, "laptop", "prod.shop.web");
    assert!(
        denied.is_err(),
        "an admin device reached an app: {denied:?}"
    );
    drop(cleanup);
}

const WG_NET: &str = "celliary-net-wg";
const WG_IMAGE: &str = "localhost/iac-node:trixie";

#[test]
#[ignore = "needs Podman with NET_ADMIN and network access for apt; run with cargo test -p celliary-net --test real -- --ignored --test-threads=1"]
fn wireguard_tunnel_commands_connect_two_containers() {
    let ends = [
        ("wg-a", "celliary-net-wg-a", "10.89.78.10"),
        ("wg-b", "celliary-net-wg-b", "10.89.78.11"),
    ];
    let cleanup = Cleanup {
        containers: ends.iter().map(|e| e.1.to_string()).collect(),
        volumes: Vec::new(),
        network: WG_NET.into(),
    };
    cleanup.run();
    podman(&["network", "create", "--subnet", "10.89.78.0/24", WG_NET]).unwrap();
    let keys: Vec<WgKeyPair> = ends.iter().map(|_| WgKeyPair::generate()).collect();
    for (_, container, ip) in ends {
        podman(&[
            "run",
            "-d",
            "--name",
            container,
            "--network",
            WG_NET,
            "--ip",
            ip,
            "--cap-add",
            "NET_ADMIN",
            "--entrypoint",
            "sleep",
            WG_IMAGE,
            "infinity",
        ])
        .unwrap();
        podman(&[
            "exec",
            container,
            "sh",
            "-c",
            "apt-get update -qq >/dev/null && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq wireguard-tools iputils-ping >/dev/null",
        ])
        .unwrap();
    }
    for (i, (_, container, _)) in ends.iter().enumerate() {
        podman_in(
            &[
                "exec",
                "-i",
                container,
                "sh",
                "-c",
                "umask 077; cat > /run/wg.key",
            ],
            Some(&format!("{}\n", keys[i].private_key)),
        )
        .unwrap();
    }
    let book = TunnelBook::build([(s("wg-a"), s("wg-b"))]).unwrap();
    let wanted: Vec<WantedTunnel> = ends
        .iter()
        .enumerate()
        .map(|(i, (server, _, _))| {
            let side = book.sides(&s(server)).remove(0);
            WantedTunnel {
                side,
                peer_public: keys[1 - i].public_key.clone(),
                peer_ip: ends[1 - i].2.parse().unwrap(),
                classes: BTreeSet::from(["etcd".to_string()]),
            }
        })
        .collect();
    let run = |container: &str, program: &str, args: &[String]| {
        let mut full = vec!["exec", container, program];
        full.extend(args.iter().map(String::as_str));
        podman(&full)
    };
    for (i, t) in wanted.iter().enumerate() {
        for (program, args) in up_commands(t, "/run/wg.key", false) {
            run(ends[i].1, &program, &args).unwrap();
        }
        let conf = t
            .side
            .config(&keys[i].private_key, &t.peer_public, &t.peer_ip.to_string())
            .unwrap();
        podman_in(
            &[
                "exec",
                "-i",
                ends[i].1,
                "sh",
                "-c",
                "cat > /run/check.conf && wg-quick strip /run/check.conf >/dev/null",
            ],
            Some(&conf),
        )
        .unwrap();
    }
    let peer = wanted[0].side.peer_address.to_string();
    let ping = podman(&["exec", ends[0].1, "ping", "-c", "3", "-W", "2", &peer]).unwrap();
    assert!(ping.contains("3 received"), "{ping}");
    let dev = wanted[0].side.interface();
    let listing = podman(&[
        "exec",
        ends[0].1,
        "ip",
        "-o",
        "link",
        "show",
        "type",
        "wireguard",
    ])
    .unwrap();
    assert!(parse_interfaces(&listing).contains(&dev), "{listing}");
    let shakes = podman(&["exec", ends[0].1, "wg", "show", &dev, "latest-handshakes"]).unwrap();
    assert!(
        parse_handshakes(&shakes)
            .get(&keys[1].public_key)
            .is_some_and(|t| *t > 0),
        "{shakes}"
    );
    let before = podman(&["exec", ends[0].1, "wg", "show", &dev, "transfer"]).unwrap();
    let ranges = [PortRange::new(2379, 2380)];
    for (i, t) in wanted.iter().enumerate() {
        for (program, args) in carrying_commands(t, "/run/wg.key", true, true) {
            run(ends[i].1, &program, &args).unwrap();
        }
        let me: std::net::IpAddr = ends[i].2.parse().unwrap();
        for (program, args) in class_route_commands(t, me, &ranges) {
            let out = run(ends[i].1, &program, &args);
            let flush = args.get(1).map(String::as_str) == Some("route")
                && args.get(2).map(String::as_str) == Some("flush");
            if flush {
                continue;
            }
            if program == "sysctl" && out.is_err() {
                run(
                    ends[i].1,
                    "sh",
                    &["-c".to_string(), format!("echo 2 > /proc/sys/net/ipv4/conf/{dev}/rp_filter || test \"$(cat /proc/sys/net/ipv4/conf/all/rp_filter)\" != 1", dev = t.side.interface())],
                )
                .unwrap();
            } else {
                out.unwrap();
            }
        }
    }
    let carried = podman(&[
        "exec", ends[0].1, "ip", "route", "get", ends[1].2, "ipproto", "tcp", "dport", "2379",
    ])
    .unwrap();
    assert!(carried.contains(&format!("dev {dev}")), "{carried}");
    let plain = podman(&[
        "exec", ends[0].1, "ip", "route", "get", ends[1].2, "ipproto", "tcp", "dport", "2381",
    ])
    .unwrap();
    assert!(!plain.contains(&dev), "{plain}");
    podman(&[
        "exec",
        "-d",
        ends[1].1,
        "python3",
        "-c",
        "import socket
s=socket.socket()
s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
s.bind(('0.0.0.0',2379))
s.listen(1)
while True:
 c,a=s.accept()
 c.sendall(('seen '+a[0]+'\\n').encode()+b'x'*200000)
 c.close()",
    ])
    .unwrap();
    let fetch = format!(
        "import socket,time
for _ in range(50):
 try:
  c=socket.create_connection(('{}',2379),timeout=2);break
 except OSError: time.sleep(0.2)
d=b''
while True:
 b=c.recv(65536)
 if not b: break
 d+=b
print(d.split(b'\\n')[0].decode(), len(d))",
        ends[1].2
    );
    let got = podman(&["exec", ends[0].1, "python3", "-c", &fetch]).unwrap();
    assert!(got.starts_with(&format!("seen {}", ends[0].2)), "{got}");
    let after = podman(&["exec", ends[0].1, "wg", "show", &dev, "transfer"]).unwrap();
    let received = |text: &str| -> u64 {
        text.split_whitespace()
            .nth(1)
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    assert!(
        received(&after) >= received(&before) + 200_000,
        "{before} -> {after}"
    );
    let (program, args) = down_command(&dev);
    run(ends[0].1, &program, &args).unwrap();
    let listing = podman(&[
        "exec",
        ends[0].1,
        "ip",
        "-o",
        "link",
        "show",
        "type",
        "wireguard",
    ])
    .unwrap();
    assert!(!parse_interfaces(&listing).contains(&dev));
    drop(cleanup);
}

const JOIN_NET: &str = "celliary-net-join";
const JOIN_A: &str = "celliary-net-join-a";
const JOIN_B: &str = "celliary-net-join-b";

#[tokio::test]
#[ignore = "needs Podman and the OpenZiti controller image; run with cargo test -p celliary-net --test real -- --ignored --test-threads=1"]
async fn a_second_controller_joins_with_the_shared_root_ca() {
    let images = Images::default();
    let cleanup = Cleanup {
        containers: vec![JOIN_A.into(), JOIN_B.into()],
        volumes: vec![JOIN_A.into(), JOIN_B.into()],
        network: JOIN_NET.into(),
    };
    cleanup.run();
    podman(&["network", "create", JOIN_NET]).unwrap();
    let password = generate_password();
    run_controller(
        JOIN_A,
        JOIN_NET,
        "ctrl-join-a",
        ControllerMode::Bootstrap,
        Some(&password),
        None,
    );
    let list = |name: &str| {
        podman(&["exec", name, "ziti", "agent", "cluster", "list"])
            .map(|t| parse_cluster(&t))
            .unwrap_or_default()
    };
    wait_for("the first controller to lead", 180, || async {
        list(JOIN_A).iter().any(|m| m.leader).then_some(())
    })
    .await;
    for (path, file) in [
        ("join/root/certs/root.cert", "pki/root/certs/root.cert"),
        ("join/root/keys/root.key", "pki/root/keys/root.key"),
    ] {
        let content =
            podman(&["exec", JOIN_A, "cat", &format!("/ziti-controller/{file}")]).unwrap();
        to_volume(&images.controller, JOIN_B, path, &content);
    }
    run_controller(
        JOIN_B,
        JOIN_NET,
        "ctrl-join-b",
        ControllerMode::Join,
        None,
        None,
    );
    let address = format!("tls:{JOIN_B}:1280");
    wait_for(
        "the cluster to accept the second controller",
        180,
        || async {
            podman(&["exec", JOIN_A, "ziti", "agent", "cluster", "add", &address])
                .ok()
                .map(|_| ())
        },
    )
    .await;
    let members = wait_for("two connected members", 120, || async {
        let members = list(JOIN_A);
        (members.len() == 2 && members.iter().all(|m| m.connected)).then_some(members)
    })
    .await;
    let ids: BTreeSet<&str> = members.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, BTreeSet::from(["ctrl-join-a", "ctrl-join-b"]));
    let seen_by_b = wait_for("the second controller to see the cluster", 60, || async {
        let members = list(JOIN_B);
        (members.len() == 2).then_some(members)
    })
    .await;
    assert_eq!(seen_by_b.iter().filter(|m| m.leader).count(), 1);
    drop(cleanup);
}
