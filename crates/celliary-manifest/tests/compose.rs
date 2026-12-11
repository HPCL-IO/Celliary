use celliary_manifest::*;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

const SHOP: &str = r#"
version: "3.9"
x-defaults: &defaults
  restart: unless-stopped
  logging:
    driver: json-file
services:
  web:
    <<: *defaults
    image: registry.example/shop-web:1.4.2
    command: ["bundle", "exec", "puma", "-C", "config/puma.rb"]
    environment:
      RAILS_ENV: production
      PORT: 8080
      DATABASE_URL: postgres://shop@db/shop
      FROM_HOST:
    ports:
      - "80:8080"
      - target: 9090
        name: metrics
        app_protocol: http
      - "5000:5000/udp"
    healthcheck:
      test: ["CMD", "wget", "-qO-", "http://127.0.0.1:8080/up"]
      interval: 10s
      timeout: 3s
      start_period: 1m30s
      retries: 5
    deploy:
      replicas: 3
      resources:
        limits:
          cpus: "0.5"
          memory: 512M
        reservations:
          memory: 256M
    depends_on:
      db:
        condition: service_healthy
      cache:
        condition: service_started
    volumes:
      - uploads:/app/uploads
      - ./config:/app/config:ro
    secrets:
      - api_key
    stop_grace_period: 45s
    privileged: true
  job_runner:
    image: registry.example/shop-web:1.4.2
    entrypoint: /app/bin/worker
    command: --queue "high priority"
    environment:
      - RAILS_ENV=production
      - QUEUE=default
    expose:
      - "3000"
    healthcheck:
      test: pgrep -f worker
    depends_on: [db, cache, web]
    volumes:
      - type: volume
        source: uploads
        target: /app/uploads
      - type: tmpfs
        target: /tmp
  db:
    image: postgres:16
    environment:
      POSTGRES_PASSWORD: example
    volumes:
      - pgdata:/var/lib/postgresql/data
  cache:
    image: docker.io/library/redis:7-alpine
  storage:
    image: minio/minio:RELEASE.2024-01-01T00-00-00Z
    command: server /data
volumes:
  uploads:
  pgdata:
secrets:
  api_key:
    file: ./api_key.txt
networks:
  default:
"#;

fn noted(notes: &[String], fragment: &str) -> bool {
    notes.iter().any(|n| n.contains(fragment))
}

#[test]
fn compose_maps_services_to_components_and_bundled_services() {
    let Imported { manifest, notes } = from_compose(SHOP, "shop").expect("compose imports");
    assert_eq!(manifest.app.name.as_str(), "shop");
    let names: Vec<&str> = manifest.components.keys().map(String::as_str).collect();
    assert_eq!(names, ["job-runner", "web"]);
    assert!(manifest.databases.contains_key("db"));
    assert!(manifest.caches.contains_key("cache"));
    assert!(manifest.buckets.contains_key("storage"));
    assert_eq!(manifest.secrets.keys().collect::<Vec<_>>(), ["api-key"]);
    assert_eq!(
        services_requested(&manifest),
        BTreeSet::from([
            ServiceKind::Postgres,
            ServiceKind::S3,
            ServiceKind::Cache,
            ServiceKind::OpenBao
        ])
    );

    let web = &manifest.components["web"];
    assert_eq!(web.image, "registry.example/shop-web:1.4.2");
    assert_eq!(
        web.command,
        ["bundle", "exec", "puma", "-C", "config/puma.rb"]
    );
    assert_eq!(
        web.env,
        BTreeMap::from([
            (
                "DATABASE_URL".to_owned(),
                "postgres://shop@db/shop".to_owned()
            ),
            ("PORT".to_owned(), "8080".to_owned()),
            ("RAILS_ENV".to_owned(), "production".to_owned()),
        ])
    );
    assert_eq!(
        web.ports,
        BTreeMap::from([
            ("http".to_owned(), Port::http(8080)),
            ("metrics".to_owned(), Port::http(9090)),
            (
                "udp".to_owned(),
                Port {
                    port: 5000,
                    protocol: Protocol::Udp
                }
            ),
        ])
    );
    let health = web.health.as_ref().expect("health");
    assert_eq!(
        health.check,
        HealthCheck::Command(vec![
            "wget".into(),
            "-qO-".into(),
            "http://127.0.0.1:8080/up".into()
        ])
    );
    assert_eq!(health.interval, Some(Duration::from_secs(10)));
    assert_eq!(health.timeout, Some(Duration::from_secs(3)));
    assert_eq!(health.start_period, Some(Duration::from_secs(90)));
    let scale = web.scale.as_ref().expect("scale");
    assert_eq!((scale.min, scale.max), (3, 3));
    assert_eq!(web.resources.cpu, Some(0.5));
    assert_eq!(web.resources.memory, Some(ByteSize(512 << 20)));
    assert!(web.depends_on.is_empty());
    assert_eq!(
        web.volumes,
        [Volume {
            name: "uploads".into(),
            path: "/app/uploads".into(),
            kind: VolumeKind::Local
        }]
    );
    assert_eq!(web.secrets, ["api-key"]);
    assert_eq!(web.drain, Some(Duration::from_secs(45)));

    let worker = &manifest.components["job-runner"];
    assert_eq!(worker.entrypoint, ["/app/bin/worker"]);
    assert_eq!(worker.command, ["--queue", "high priority"]);
    assert_eq!(worker.env.len(), 2);
    assert_eq!(
        worker.ports,
        BTreeMap::from([("http".to_owned(), Port::http(3000))])
    );
    assert_eq!(
        worker.health.as_ref().map(|h| &h.check),
        Some(&HealthCheck::Command(vec![
            "/bin/sh".into(),
            "-c".into(),
            "pgrep -f worker".into()
        ]))
    );
    assert_eq!(worker.depends_on, ["web"]);
    assert_eq!(worker.volumes.len(), 1);

    for fragment in [
        "service db (postgres:16) becomes [database.db] with kind postgresql",
        "service cache (docker.io/library/redis:7-alpine) becomes [cache.cache] with kind rivet",
        "becomes [bucket.storage] with kind s3",
        "service job_runner is named job-runner",
        "service web: not imported: privileged, logging",
        "service web: not imported: deploy.resources.reservations",
        "service web: healthcheck.retries is not imported",
        "service web: environment variable FROM_HOST takes its value from the host",
        "service web: bind mount ./config -> /app/config is not imported",
        "service web: host ports are not imported",
        "service web: port 8080 is taken as http",
        "tmpfs mount at /tmp is not imported",
        "secret api_key becomes [secret.api-key]",
        "top-level networks is not imported",
    ] {
        assert!(noted(&notes, fragment), "{fragment} missing in {notes:#?}");
    }
    assert!(!noted(&notes, "restart"), "{notes:#?}");
    assert!(!noted(&notes, "interpolation"));
    assert!(!noted(&notes, "build is not imported"));
    assert!(
        !noted(&notes, "service job-runner"),
        "notes use the compose name: {notes:#?}"
    );
}

#[test]
fn compose_import_round_trips_and_validates() {
    let imported = from_compose(SHOP, "shop").unwrap();
    let text = to_toml(&imported.manifest);
    assert_eq!(
        parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}")),
        imported.manifest
    );
    let report = validate(&imported.manifest);
    assert!(report.is_ok(), "{report:#?}");
    assert!(report.warnings.iter().any(|w| w.contains("has no digest")));
}

#[test]
fn compose_edge_cases_become_notes() {
    let yaml = r#"
services:
  api:
    build: .
    environment:
      - "TOKEN=${TOKEN:-dev}"
      - "bad.name=1"
    ports:
      - "8000-8005:8000-8005"
      - "9000:9000/sctp"
    healthcheck:
      test: ["CMD-SHELL", "curl -f http://localhost:8000/ || exit 1"]
  cron:
    image: alpine
    healthcheck:
      disable: true
    depends_on:
      - api
    mem_limit: 1g
    cpus: 2
configs:
  app:
    file: ./app.conf
"#;
    let Imported { manifest, notes } = from_compose(yaml, "tools").unwrap();
    let api = &manifest.components["api"];
    assert_eq!(api.image, "tools-api");
    assert_eq!(api.env["TOKEN"], "${TOKEN:-dev}");
    assert!(api.ports.is_empty());
    assert_eq!(
        api.health.as_ref().map(|h| &h.check),
        Some(&HealthCheck::Command(vec![
            "/bin/sh".into(),
            "-c".into(),
            "curl -f http://localhost:8000/ || exit 1".into()
        ]))
    );
    let cron = &manifest.components["cron"];
    assert!(cron.health.is_none());
    assert_eq!(cron.depends_on, ["api"]);
    assert_eq!(cron.resources.memory, Some(ByteSize(1 << 30)));
    assert_eq!(cron.resources.cpu, Some(2.0));
    for fragment in [
        "interpolation",
        "service api: has no image and build is not imported",
        "\"bad.name\" has a name Celliary does not accept",
        "port range 8000-8005:8000-8005 is not supported",
        "protocol sctp is not supported",
        "top-level configs is not imported",
    ] {
        assert!(noted(&notes, fragment), "{fragment} missing in {notes:#?}");
    }
}

#[test]
fn compose_rejects_what_it_cannot_read() {
    assert!(matches!(
        from_compose("services: [", "shop"),
        Err(Error::Syntax(_))
    ));
    assert!(matches!(
        from_compose("name: shop\n", "shop"),
        Err(Error::Syntax(_))
    ));
    assert!(matches!(
        from_compose("services:\n  web:\n    image: x\n", "Shop"),
        Err(Error::Field { path, .. }) if path == "app.name"
    ));
    assert!(matches!(
        from_compose("services:\n  my_web:\n    image: x\n  my-web:\n    image: y\n", "shop"),
        Err(Error::Syntax(message)) if message.contains("my-web")
    ));
}
