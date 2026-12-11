use celliary_manifest::*;
use std::collections::BTreeMap;
use std::time::Duration;

const WEB: &str = r#"# shop-web.container
[Unit]
Description=Shop web
After=network-online.target

[Container]
Image=registry.example/shop-web:1.4.2
ContainerName=shop-web
Exec=bundle exec puma \
  -C "config/puma.rb"
Environment=RAILS_ENV=production "GREETING=hello world"
Environment=PORT=8080 PRICE=100%%
PublishPort=8080:8080
PublishPort=127.0.0.1:5353:53/udp
HealthCmd=["CMD", "curl", "-f", "http://localhost:8080/up"]
HealthInterval=10s
HealthTimeout=2s
Volume=uploads.volume:/app/uploads
Volume=/srv/config:/app/config:ro,Z
Secret=api_key,type=env,target=API_KEY
Network=shop.network
Label=team=shop

[Service]
Restart=always
TimeoutStopSec=45

[Install]
WantedBy=multi-user.target default.target
"#;

const WORKER: &str = r#"[Unit]
Requires=shop-web.service
After=shop-web.service

[Container]
Image=registry.example/shop-web:1.4.2
Exec=/app/bin/worker --queue 'high priority'
HealthCmd=pgrep -f worker
StopTimeout=20

[Service]
TimeoutStopSec=1min
CPUQuota=50%
"#;

fn files() -> Vec<(String, String)> {
    vec![
        ("quadlets/shop-web.container".to_owned(), WEB.to_owned()),
        (
            "quadlets/shop-worker.container".to_owned(),
            WORKER.to_owned(),
        ),
        ("quadlets/shop.network".to_owned(), "[Network]\n".to_owned()),
        (
            "quadlets/uploads.volume".to_owned(),
            "[Volume]\n".to_owned(),
        ),
    ]
}

#[test]
fn quadlet_containers_become_components() {
    let Imported { manifest, notes } = from_quadlet(&files()).expect("quadlet imports");
    assert_eq!(manifest.app.name.as_str(), "shop");
    let web = &manifest.components["shop-web"];
    assert_eq!(web.image, "registry.example/shop-web:1.4.2");
    assert_eq!(
        web.command,
        ["bundle", "exec", "puma", "-C", "config/puma.rb"]
    );
    assert_eq!(
        web.env,
        BTreeMap::from([
            ("GREETING".to_owned(), "hello world".to_owned()),
            ("PORT".to_owned(), "8080".to_owned()),
            ("PRICE".to_owned(), "100%".to_owned()),
            ("RAILS_ENV".to_owned(), "production".to_owned()),
        ])
    );
    assert_eq!(
        web.ports,
        BTreeMap::from([
            ("http".to_owned(), Port::http(8080)),
            (
                "udp".to_owned(),
                Port {
                    port: 53,
                    protocol: Protocol::Udp
                }
            ),
        ])
    );
    let health = web.health.as_ref().expect("health");
    assert_eq!(
        health.check,
        HealthCheck::Command(vec![
            "curl".into(),
            "-f".into(),
            "http://localhost:8080/up".into()
        ])
    );
    assert_eq!(health.interval, Some(Duration::from_secs(10)));
    assert_eq!(health.timeout, Some(Duration::from_secs(2)));
    assert_eq!(
        web.volumes,
        [Volume {
            name: "uploads".into(),
            path: "/app/uploads".into(),
            kind: VolumeKind::Local
        }]
    );
    assert_eq!(web.secrets, ["api-key"]);
    assert!(manifest.secrets.contains_key("api-key"));
    assert_eq!(web.drain, Some(Duration::from_secs(45)));
    assert!(web.depends_on.is_empty());

    let worker = &manifest.components["shop-worker"];
    assert_eq!(
        worker.command,
        ["/app/bin/worker", "--queue", "high priority"]
    );
    assert_eq!(worker.depends_on, ["shop-web"]);
    assert_eq!(
        worker.health.as_ref().map(|h| &h.check),
        Some(&HealthCheck::Command(vec![
            "/bin/sh".into(),
            "-c".into(),
            "pgrep -f worker".into()
        ]))
    );
    assert_eq!(worker.drain, Some(Duration::from_secs(20)));

    for fragment in [
        "the app is named shop",
        "shop.network: only .container files are imported",
        "uploads.volume: only .container files are imported",
        "shop-web.container: bind mount /srv/config -> /app/config is not imported",
        "shop-web.container: Network=shop.network is not imported",
        "shop-web.container: not imported: [Container] Label",
        "shop-web.container: host ports are not imported",
        "shop-web.container: port 8080 is taken as http",
        "shop-worker.container: not imported: [Service] CPUQuota",
    ] {
        assert!(
            notes.iter().any(|n| n.contains(fragment)),
            "{fragment} missing in {notes:#?}"
        );
    }
    let text = to_toml(&manifest);
    assert_eq!(
        parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}")),
        manifest
    );
    assert!(validate(&manifest).is_ok());
}

#[test]
fn quadlet_import_rejects_what_it_cannot_read() {
    assert!(matches!(from_quadlet(&[]), Err(Error::Syntax(_))));
    assert!(matches!(
        from_quadlet(&[("web.network".into(), "[Network]\n".into())]),
        Err(Error::Syntax(_))
    ));
    let broken = from_quadlet(&[("web.container".into(), "[Container]\nImage\n".into())]);
    assert!(
        matches!(broken, Err(Error::Syntax(m)) if m == "web.container: line 2: expected Key=Value")
    );
    let outside = from_quadlet(&[("web.container".into(), "Image=x\n".into())]);
    assert!(matches!(outside, Err(Error::Syntax(m)) if m.contains("outside of any section")));
    let single = from_quadlet(&[(
        "Api_Server.container".into(),
        "[Container]\nImage=x\n".into(),
    )])
    .unwrap();
    assert_eq!(single.manifest.app.name.as_str(), "api-server");
    assert!(single.manifest.components.contains_key("api-server"));
}

const CRM: &str = r#"
[app]
name = "crm"
level = "production"

[component.web]
image = "registry.example/crm-web@sha256:abc123"
command = ["serve", "--listen", "0.0.0.0:8080", "--motd", "it's \"live\""]
secrets = ["smtp"]
ports = { http = 8080, quic = { port = 4433, protocol = "udp" } }
health = { http = "/readyz", interval = "5s" }
resources = { cpu = 1.5, memory = "1GiB" }
drain = "30s"
volumes = [{ name = "cache", path = "/var/cache/crm" }, { name = "files", path = "/srv/files", kind = "bucket" }]

[component.web.env]
GREETING = "hello world"
LOG_LEVEL = "info"
PRICE = "$5 or 100%"

[component.db-check]
image = "registry.example/check@sha256:def456"
health = { command = ["pg_isready", "-U", "app"], interval = "10s", timeout = "2s", start_period = "1m" }

[component.probe]
image = "registry.example/probe@sha256:0789"
ports = { pg = { port = 5432, protocol = "tcp" } }
health = { tcp = "pg" }

[bucket.files]

[secret.smtp]
"#;

fn green() -> InstanceSpec {
    InstanceSpec {
        level: "production".into(),
        instance: "green".into(),
        version: "1.4.2".into(),
        host_port_base: 20000,
        env_file: Some("/run/celliary/production/crm/web-green.env".into()),
        network: Some("celliary-production".into()),
    }
}

#[test]
fn quadlet_export_snapshot_leaves_http_health_to_the_agent() {
    let app = parse(CRM).unwrap();
    let unit = quadlet_unit(&app, "web", &green()).unwrap();
    let expected = r#"[Unit]
Description=Celliary production/crm/web green 1.4.2

[Container]
Image=registry.example/crm-web@sha256:abc123
ContainerName=celliary-production-crm-web-green
Label=celliary.level=production
Label=celliary.app=crm
Label=celliary.component=web
Label=celliary.instance=green
Label=celliary.version=1.4.2
Exec=serve --listen 0.0.0.0:8080 --motd "it's \"live\""
Environment="GREETING=hello world"
Environment=LOG_LEVEL=info
Environment="PRICE=$$5 or 100%%"
EnvironmentFile=/run/celliary/production/crm/web-green.env
PublishPort=127.0.0.1:20000:8080
PublishPort=127.0.0.1:20001:4433/udp
Volume=celliary-production-crm-cache:/var/cache/crm
Network=celliary-production
PodmanArgs=--cpus=1.5 --memory=1073741824
StopTimeout=30

[Service]
Restart=always
TimeoutStopSec=40

[Install]
WantedBy=default.target
"#;
    assert_eq!(unit, expected);
    assert!(!unit.contains("HealthCmd") && !unit.contains("Notify"));
}

#[test]
fn quadlet_export_sets_health_cmd_and_notify_only_for_command_health() {
    let app = parse(CRM).unwrap();
    let spec = InstanceSpec {
        env_file: None,
        network: None,
        ..green()
    };
    let unit = quadlet_unit(&app, "db-check", &spec).unwrap();
    for line in [
        "HealthCmd=[\"pg_isready\",\"-U\",\"app\"]\n",
        "HealthInterval=10s\n",
        "HealthTimeout=2s\n",
        "HealthStartPeriod=1m\n",
        "Notify=healthy\n",
    ] {
        assert!(unit.contains(line), "{line} missing in\n{unit}");
    }
    for absent in [
        "EnvironmentFile=",
        "Network=",
        "PublishPort=",
        "StopTimeout=",
        "TimeoutStopSec=",
        "Exec=",
    ] {
        assert!(!unit.contains(absent), "{absent} present in\n{unit}");
    }
}

#[test]
fn quadlet_export_leaves_tcp_health_to_the_agent() {
    let app = parse(CRM).unwrap();
    let unit = quadlet_unit(&app, "probe", &green()).unwrap();
    assert!(unit.contains("PublishPort=127.0.0.1:20000:5432\n"));
    assert!(!unit.contains("HealthCmd") && !unit.contains("Notify"));
}

#[test]
fn quadlet_export_reimports_with_the_same_command_and_environment() {
    let app = parse(CRM).unwrap();
    let unit = quadlet_unit(&app, "web", &green()).unwrap();
    let back = from_quadlet(&[("web.container".into(), unit)])
        .unwrap()
        .manifest;
    let (original, imported) = (&app.components["web"], &back.components["web"]);
    assert_eq!(imported.command, original.command);
    assert_eq!(imported.env, original.env);
    assert_eq!(imported.drain, original.drain);
    assert_eq!(imported.image, original.image);
}

#[test]
fn instance_ports_count_up_from_the_base() {
    let app = parse(CRM).unwrap();
    assert_eq!(
        instance_ports(&app, "web", 20000),
        [
            ("http".to_owned(), 20000, 8080, Protocol::Http),
            ("quic".to_owned(), 20001, 4433, Protocol::Udp),
        ]
    );
    assert!(instance_ports(&app, "ghost", 20000).is_empty());
    assert_eq!(instance_ports(&app, "web", u16::MAX).len(), 1);
}

#[test]
fn quadlet_export_refuses_bad_input() {
    let app = parse(CRM).unwrap();
    assert_eq!(
        quadlet_unit(&app, "ghost", &green()),
        Err(Error::UnknownComponent("ghost".into()))
    );
    let overflow = InstanceSpec {
        host_port_base: u16::MAX,
        ..green()
    };
    assert!(matches!(
        quadlet_unit(&app, "web", &overflow),
        Err(Error::Export(_))
    ));
    let level = InstanceSpec {
        level: "Prod".into(),
        ..green()
    };
    assert!(matches!(
        quadlet_unit(&app, "web", &level),
        Err(Error::Export(_))
    ));
    let version = InstanceSpec {
        version: "1.0\n[Service]".into(),
        ..green()
    };
    assert!(matches!(
        quadlet_unit(&app, "web", &version),
        Err(Error::Export(_))
    ));
}
