use celliary_manifest::*;
use std::collections::BTreeSet;
use std::time::Duration;

fn spec_example() -> &'static str {
    let spec = include_str!("../../../docs/specification.md");
    let section = &spec[spec
        .find("### Describing an application")
        .expect("section 8")..];
    let fence = section.find("```toml").expect("toml example");
    let start = fence + section[fence..].find('\n').expect("fence line") + 1;
    let end = start + section[start..].find("```").expect("closing fence");
    &section[start..end]
}

const FULL: &str = r#"
[app]
name = "shop"
level = "staging"
cells = ["madrid", "lisbon"]

[component.web]
image = "registry.example/shop-web@sha256:0123abcd"
entrypoint = ["/usr/bin/tini", "--"]
command = ["shop", "serve"]
secrets = ["smtp"]
ports = { http = 8080, admin = { port = 9000, protocol = "tcp" }, quic = { port = 4433, protocol = "udp" } }
health = { http = "/readyz", port = "http", interval = "5s", timeout = "500ms", start_period = "2m" }
resources = { cpu = 0.5, memory = "512MiB" }
public = { domain = "shop.example.org", port = "http" }
drain = "1h"
migrations = { command = ["shop", "migrate"], compatible = true }
volumes = [{ name = "cache", path = "/var/cache/shop" }, { name = "files", path = "/srv/files", kind = "bucket" }]
depends_on = ["worker"]
unit = { kind = "cart", key = "header:x-cart-id" }

[component.web.env]
GREETING = "say \"hi\"\nand leave \\ quietly"
PORT = 8080
RATIO = 1.0
VERBOSE = true

[component.web.scale]
min = 0
max = 4
cpu_above = 0.8
memory_above = 0.9
latency_above_ms = 250
cells = ["madrid"]
database = "home"

[component.worker]
image = "registry.example/shop-worker@sha256:4567ef"
health = { command = ["shop", "ping"], interval = "1m30s" }

[component.probe]
image = "registry.example/probe@sha256:89ab"
ports = { pg = { port = 5432, protocol = "tcp" } }
health = { tcp = "pg" }

[database.main]
size = "1GB"

[bucket.files]

[cache.sessions]
kind = "rivet"

[queue.events]
replicas = 5

[secret.smtp]
shared = true
"#;

fn field_error(text: &str) -> (String, String) {
    match parse(text) {
        Err(Error::Field { path, message }) => (path, message),
        other => panic!("expected a field error, got {other:?}"),
    }
}

fn with_web(extra: &str) -> String {
    format!("[app]\nname = \"shop\"\n\n[component.web]\nimage = \"shop@sha256:01\"\n{extra}\n")
}

#[test]
fn spec_example_parses_and_validates() {
    let manifest = parse(spec_example()).expect("spec example parses");
    assert_eq!(manifest.app.name.as_str(), "crm");
    assert_eq!(
        manifest.app.level.as_ref().map(|l| l.as_str()),
        Some("production")
    );
    assert_eq!(manifest.app.cells.len(), 1);
    let web = &manifest.components["web"];
    assert_eq!(web.image, "registry.example/crm-web@sha256:...");
    assert_eq!(web.ports["http"], Port::http(8080));
    let health = web.health.as_ref().expect("health");
    assert_eq!(
        health.check,
        HealthCheck::Http {
            path: "/readyz".into(),
            port: None
        }
    );
    assert_eq!(health.interval, Some(Duration::from_secs(5)));
    assert_eq!(web.resources.cpu, Some(1.0));
    assert_eq!(web.resources.memory, Some(ByteSize(1 << 30)));
    assert_eq!(web.public.as_ref().map(|p| p.port.as_str()), Some("http"));
    assert_eq!(web.drain, Some(Duration::from_secs(30)));
    let scale = web.scale.as_ref().expect("scale");
    assert_eq!((scale.min, scale.max, scale.cpu_above), (2, 10, Some(0.75)));
    assert_eq!(scale.cells.len(), 2);
    assert_eq!(scale.database, Some(DatabaseAccess::LocalRead));
    assert_eq!(manifest.databases["main"].size, Some(ByteSize(50 << 30)));
    assert_eq!(manifest.databases["main"].kind, DatabaseKind::Postgresql);
    assert_eq!(manifest.buckets["files"].kind, BucketKind::S3);
    assert_eq!(manifest.caches["sessions"].kind, CacheKind::Rivet);
    assert_eq!(manifest.queues["events"].replicas, 3);
    assert!(!manifest.secrets["smtp"].shared);
    let report = validate(&manifest);
    assert_eq!(report, Report::default());
    assert_eq!(release_check(&manifest), Ok(()));
    assert_eq!(
        services_requested(&manifest),
        BTreeSet::from([
            ServiceKind::Postgres,
            ServiceKind::S3,
            ServiceKind::Cache,
            ServiceKind::Queue,
            ServiceKind::OpenBao
        ])
    );
}

#[test]
fn spec_example_round_trips() {
    let manifest = parse(spec_example()).unwrap();
    assert_eq!(parse(&to_toml(&manifest)).unwrap(), manifest);
}

#[test]
fn every_field_round_trips() {
    let manifest: AppManifest = FULL.parse().expect("full manifest parses");
    let web = &manifest.components["web"];
    assert_eq!(web.env["GREETING"], "say \"hi\"\nand leave \\ quietly");
    assert_eq!(web.env["PORT"], "8080");
    assert_eq!(web.env["VERBOSE"], "true");
    assert_eq!(web.env["RATIO"], "1.0");
    assert_eq!(web.ports["quic"].protocol, Protocol::Udp);
    assert_eq!(web.ports["admin"].protocol, Protocol::Tcp);
    assert_eq!(web.drain, Some(Duration::from_secs(3600)));
    assert_eq!(web.volumes[0].kind, VolumeKind::Local);
    assert_eq!(web.volumes[1].kind, VolumeKind::Bucket);
    assert_eq!(web.scale.as_ref().unwrap().latency_above_ms, Some(250));
    assert_eq!(
        manifest.components["worker"]
            .health
            .as_ref()
            .unwrap()
            .interval,
        Some(Duration::from_secs(90))
    );
    assert_eq!(
        manifest.databases["main"].size,
        Some(ByteSize(1_000_000_000))
    );
    assert_eq!(manifest.queues["events"].replicas, 5);
    let text = to_toml(&manifest);
    let again = parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    assert_eq!(again, manifest);
    assert_eq!(to_toml(&again), text);
    assert!(text.contains("[component.web.scale]\nmin = 0\nmax = 4\n"));
    assert!(text.contains("size = \"1GB\""));
    assert!(text.contains("drain = \"1h\""));
    assert!(text.contains("interval = \"1m30s\"") || text.contains("interval = \"90s\""));
    assert_eq!(validate(&manifest).errors, Vec::<String>::new());
}

#[test]
fn minimal_manifest_round_trips_with_defaults() {
    let manifest = parse(&with_web("")).unwrap();
    let web = &manifest.components["web"];
    assert!(web.ports.is_empty() && web.health.is_none() && web.scale.is_none());
    assert_eq!(manifest.app.level, None);
    assert_eq!(parse(&to_toml(&manifest)).unwrap(), manifest);
    assert_eq!(
        to_toml(&manifest),
        "[app]\nname = \"shop\"\n\n[component.web]\nimage = \"shop@sha256:01\"\n"
    );
}

#[test]
fn unknown_keys_are_rejected_with_their_path() {
    let cases = [
        (
            with_web("[component.web.scale]\nmaxx = 3"),
            "component.web.scale.maxx",
        ),
        (
            with_web("health = { http = \"/\", retries = 3 }"),
            "component.web.health.retries",
        ),
        (
            with_web("ports = { http = { port = 80, proto = \"tcp\" } }"),
            "component.web.ports.http.proto",
        ),
        (
            with_web("volumes = [{ name = \"a\", path = \"/a\", size = \"1GiB\" }]"),
            "component.web.volumes[0].size",
        ),
        (with_web("[components.api]\nimage = \"x\""), "components"),
        (
            with_web("[database.main]\nkind = \"postgresql\"\nversion = 16"),
            "database.main.version",
        ),
        (
            "[app]\nname = \"shop\"\nregion = \"eu\"\n".to_owned(),
            "app.region",
        ),
    ];
    for (text, path) in cases {
        assert_eq!(
            field_error(&text),
            (path.to_owned(), "unknown key".to_owned()),
            "{text}"
        );
    }
    assert_eq!(
        parse(&with_web("[component.web.scale]\nmaxx = 3"))
            .unwrap_err()
            .to_string(),
        "component.web.scale.maxx: unknown key"
    );
}

#[test]
fn wrong_values_name_their_path() {
    let cases = [
        (
            with_web("[component.web.scale]\nmax = \"ten\""),
            "component.web.scale.max",
            "whole number",
        ),
        (
            with_web("[component.web.scale]\ncpu_above = 75"),
            "component.web.scale.cpu_above",
            "fraction",
        ),
        (
            with_web("ports = { http = 0 }"),
            "component.web.ports.http",
            "port number",
        ),
        (
            with_web("ports = { http = { port = 80, protocol = \"sctp\" } }"),
            "component.web.ports.http.protocol",
            "\"http\", \"tcp\" or \"udp\"",
        ),
        (
            with_web("drain = \"5 seconds\""),
            "component.web.drain",
            "duration",
        ),
        (
            with_web("resources = { memory = \"1.5GiB\" }"),
            "component.web.resources.memory",
            "size",
        ),
        (
            with_web("resources = { cpu = 0 }"),
            "component.web.resources.cpu",
            "positive",
        ),
        (
            with_web("command = [\"run\", 1]"),
            "component.web.command[1]",
            "string",
        ),
        (
            with_web("health = { http = \"/\", tcp = \"http\" }"),
            "component.web.health",
            "exactly one",
        ),
        (
            with_web("health = { tcp = \"pg\", port = \"pg\" }"),
            "component.web.health.port",
            "http",
        ),
        (
            with_web("[component.web.env]\n\"1BAD\" = \"x\""),
            "component.web.env.1BAD",
            "environment variable",
        ),
        (
            with_web("[component.Api]\nimage = \"x\""),
            "component.Api",
            "invalid name",
        ),
        (
            with_web("[database.main]\nkind = \"mysql\""),
            "database.main.kind",
            "\"postgresql\"",
        ),
        (
            with_web("[queue.events]\nkind = \"iggy\"\nreplicas = 0"),
            "queue.events.replicas",
            "at least 1",
        ),
        (
            with_web("[component.web.scale]\ncells = [\"Madrid\"]"),
            "component.web.scale.cells[0]",
            "invalid cell id",
        ),
        (
            "[app]\nname = \"shop\"\n\n[component.web]\ncommand = [\"x\"]\n".to_owned(),
            "component.web.image",
            "missing",
        ),
        (
            "[component.web]\nimage = \"x\"\n".to_owned(),
            "app",
            "missing",
        ),
    ];
    for (text, path, fragment) in cases {
        let (got_path, message) = field_error(&text);
        assert_eq!(got_path, path, "{text}");
        assert!(message.contains(fragment), "{message:?} lacks {fragment:?}");
    }
    assert!(matches!(parse("[app"), Err(Error::Syntax(_))));
}

#[test]
fn durations_and_sizes() {
    let cases = [
        ("500ms", 500),
        ("5s", 5_000),
        ("2m", 120_000),
        ("1h", 3_600_000),
        ("1m30s", 90_000),
        ("0s", 0),
    ];
    for (text, ms) in cases {
        assert_eq!(
            parse_duration(text),
            Some(Duration::from_millis(ms)),
            "{text}"
        );
        assert_eq!(
            parse_duration(&format_duration(Duration::from_millis(ms))),
            Some(Duration::from_millis(ms))
        );
    }
    for bad in ["", "5", "s", "5x", "-1s", "1.5s", "5 s"] {
        assert_eq!(parse_duration(bad), None, "{bad}");
    }
    assert_eq!(format_duration(Duration::from_secs(7200)), "2h");
    assert_eq!(format_duration(Duration::from_secs(90)), "90s");
    assert_eq!(format_duration(Duration::from_millis(1500)), "1500ms");
    let sizes = [
        ("512MiB", 512 << 20),
        ("1GiB", 1 << 30),
        ("50GiB", 50 << 30),
        ("1GB", 1_000_000_000),
        ("1kB", 1_000),
        ("64B", 64),
    ];
    for (text, bytes) in sizes {
        let size = ByteSize::parse(text).unwrap_or_else(|| panic!("{text}"));
        assert_eq!(size.bytes(), bytes);
        assert_eq!(size.to_string(), text);
    }
    assert_eq!(ByteSize(1536 << 20).to_string(), "1536MiB");
    assert_eq!(ByteSize(2_048).to_string(), "2KiB");
    for bad in [
        "",
        "GiB",
        "1.5GiB",
        "10 parsecs",
        "1gib",
        "99999999999999999999B",
    ] {
        assert_eq!(ByteSize::parse(bad), None, "{bad}");
    }
}

fn errors_of(text: &str) -> Vec<String> {
    validate(&parse(text).unwrap_or_else(|e| panic!("{e}"))).errors
}

fn has(errors: &[String], prefix: &str) -> bool {
    errors.iter().any(|e| e.starts_with(prefix))
}

#[test]
fn validation_reports_broken_references() {
    let errors = errors_of(
        r#"
[app]
name = "shop"

[component.web]
image = "shop@sha256:01"
secrets = ["smtp"]
ports = { http = 8080, other = 8080 }
public = { domain = "shop.example.org", port = "https" }
depends_on = ["web", "ghost"]
volumes = [{ name = "files", path = "/srv", kind = "bucket" }, { name = "tmp", path = "tmp" }]
unit = { kind = "cart", key = "x-cart-id" }

[component.web.scale]
min = 5
max = 2
database = "local-read"

[component.api]
image = "api@sha256:02"
ports = { grpc = { port = 9000, protocol = "udp" } }
health = { http = "/up" }
depends_on = ["jobs"]

[component.jobs]
image = "jobs@sha256:03"
health = { tcp = "missing" }
depends_on = ["api"]
"#,
    );
    for prefix in [
        "component.web.secrets:",
        "component.web.ports:",
        "component.web.public.port:",
        "component.web.depends_on: a component cannot depend on itself",
        "component.web.depends_on: no component named \"ghost\"",
        "component.web.volumes: files is a bucket volume",
        "component.web.volumes: path \"tmp\"",
        "component.web.unit.key:",
        "component.web.scale.min: 5 is greater than max 2",
        "component.web.scale.database: local-read needs a [database.<name>]",
        "component.api.health: an http check needs an http port",
        "component.jobs.health.tcp: no port named \"missing\"",
        "depends_on: components api, jobs wait on each other",
    ] {
        assert!(has(&errors, prefix), "{prefix} missing in {errors:#?}");
    }
    assert_eq!(errors.len(), 13, "{errors:#?}");
}

#[test]
fn image_without_digest_is_a_warning() {
    let report = validate(
        &parse("[app]\nname = \"shop\"\n\n[component.web]\nimage = \"nginx:1.27\"\n").unwrap(),
    );
    assert!(report.is_ok());
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.starts_with("component.web.image: nginx:1.27 has no digest"))
    );
    let pinned = validate(&parse(&with_web("")).unwrap());
    assert_eq!(pinned, Report::default());
}

#[test]
fn public_domain_and_scale_bounds_are_checked() {
    let errors = errors_of(&with_web(
        "ports = { http = 80 }\npublic = { domain = \"https://Shop\", port = \"http\" }\n[component.web.scale]\nmin = 0\nmax = 0",
    ));
    assert!(has(&errors, "component.web.public.domain:"));
    assert!(has(&errors, "component.web.scale.max: must be at least 1"));
    assert!(
        errors_of(&with_web(
            "ports = { http = 80 }\npublic = { domain = \"*.shop.example.org\", port = \"http\" }"
        ))
        .is_empty()
    );
}

#[test]
fn release_check_requires_compatible_migrations_when_the_app_has_databases() {
    let app = |compatible: bool, database: bool| {
        let mut text = with_web(&format!(
            "migrations = {{ command = [\"migrate\"], compatible = {compatible} }}"
        ));
        if database {
            text.push_str("\n[database.main]\nkind = \"postgresql\"\n");
        }
        parse(&text).unwrap()
    };
    let refused = release_check(&app(false, true)).unwrap_err();
    assert_eq!(refused.len(), 1);
    assert!(refused[0].starts_with("component.web.migrations:"));
    assert!(refused[0].contains("compatible = true"));
    assert!(
        validate(&app(false, true))
            .warnings
            .iter()
            .any(|w| w.starts_with("component.web.migrations:"))
    );
    assert!(validate(&app(false, true)).is_ok());
    assert_eq!(release_check(&app(true, true)), Ok(()));
    assert_eq!(release_check(&app(false, false)), Ok(()));
    let broken = parse(&with_web("depends_on = [\"ghost\"]")).unwrap();
    assert!(release_check(&broken).unwrap_err()[0].contains("ghost"));
}

#[test]
fn services_are_requested_only_when_asked() {
    let bare = parse(&with_web("")).unwrap();
    assert_eq!(
        services_requested(&bare),
        BTreeSet::from([ServiceKind::OpenBao])
    );
    let queue = parse(&with_web("[queue.events]\nkind = \"iggy\"")).unwrap();
    assert_eq!(
        services_requested(&queue),
        BTreeSet::from([ServiceKind::Queue, ServiceKind::OpenBao])
    );
}

#[test]
fn health_port_follows_the_check() {
    let manifest: AppManifest = FULL.parse().unwrap();
    assert_eq!(
        manifest.components["web"].health_port().map(|(n, _)| n),
        Some("http")
    );
    assert_eq!(
        manifest.components["probe"]
            .health_port()
            .map(|(n, p)| (n, p.port)),
        Some(("pg", 5432))
    );
    assert_eq!(manifest.components["worker"].health_port(), None);
}
