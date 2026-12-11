use celliary_net::*;
use std::path::PathBuf;

#[test]
#[ignore = "writes sample Envoy files to CELLIARY_ENVOY_SAMPLE_DIR for validation by a real Envoy"]
fn write_sample_envoy_configuration() {
    let Some(dir) = std::env::var_os("CELLIARY_ENVOY_SAMPLE_DIR").map(PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let routes = vec![
        EnvoyRoute {
            name: "prod-shop-web-s0".into(),
            listen: "127.0.0.1:30000".parse().unwrap(),
            protocol: EnvoyProtocol::Http,
            active: Upstream {
                instance: "celliary-prod-shop-web-s0-a".into(),
                port: 20000,
            },
            health_path: Some("/health".into()),
            drain_ms: 30_000,
        },
        EnvoyRoute {
            name: "prod-shop-db-s0".into(),
            listen: "127.0.0.1:30001".parse().unwrap(),
            protocol: EnvoyProtocol::Tcp,
            active: Upstream {
                instance: "celliary-prod-shop-db-s0-b".into(),
                port: 20016,
            },
            health_path: None,
            drain_ms: 0,
        },
    ];
    write_atomic(&dir, LDS_FILE, &lds_json(&routes).unwrap()).unwrap();
    write_atomic(&dir, CDS_FILE, &cds_json(&routes).unwrap()).unwrap();
    write_atomic(
        &dir,
        BOOTSTRAP_FILE,
        &bootstrap_json(
            "madrid-a-1",
            "madrid",
            "/etc/celliary-envoy",
            "127.0.0.1:9901".parse().unwrap(),
        ),
    )
    .unwrap();
}
