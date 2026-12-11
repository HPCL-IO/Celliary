use std::collections::BTreeSet;

pub const BASE: &str = include_str!("../openapi/panel.json");

pub const PARTS: [&str; 6] = [
    include_str!("../openapi/net.json"),
    include_str!("../openapi/secrets.json"),
    include_str!("../openapi/services.json"),
    include_str!("../openapi/ops.json"),
    include_str!("../openapi/sdk.json"),
    include_str!("../openapi/access.json"),
];

pub fn merged() -> String {
    let mut doc: serde_json::Value = serde_json::from_str(BASE).expect("panel.json is JSON");
    for part in PARTS {
        let part: serde_json::Value = serde_json::from_str(part).expect("OpenAPI parts are JSON");
        for (section, path) in [
            ("paths", vec!["paths"]),
            ("schemas", vec!["components", "schemas"]),
        ] {
            let _ = section;
            let mut src = &part;
            for k in &path {
                src = &src[*k];
            }
            if let Some(items) = src.as_object() {
                let mut dst = &mut doc;
                for k in &path {
                    dst = dst
                        .as_object_mut()
                        .expect("object")
                        .entry(k.to_string())
                        .or_insert_with(|| serde_json::json!({}));
                }
                let dst = dst.as_object_mut().expect("object");
                for (k, v) in items {
                    match (dst.get_mut(k), v) {
                        (Some(serde_json::Value::Object(old)), serde_json::Value::Object(new)) => {
                            for (m, op) in new {
                                old.insert(m.clone(), op.clone());
                            }
                        }
                        _ => {
                            dst.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
        }
    }
    serde_json::to_string_pretty(&doc).expect("spec serializes")
}

pub fn spec() -> &'static str {
    static SPEC: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SPEC.get_or_init(merged)
}

pub fn operations(routes: &[(axum::http::Method, &'static str)]) -> BTreeSet<(String, String)> {
    routes
        .iter()
        .map(|(m, p)| (m.as_str().to_lowercase(), p.to_string()))
        .collect()
}

pub fn spec_operations(spec: &str) -> BTreeSet<(String, String)> {
    let doc: serde_json::Value = serde_json::from_str(spec).expect("spec is JSON");
    let mut out = BTreeSet::new();
    if let Some(paths) = doc.get("paths").and_then(|p| p.as_object()) {
        for (path, item) in paths {
            if let Some(item) = item.as_object() {
                for method in item.keys() {
                    if ["get", "post", "put", "patch", "delete"].contains(&method.as_str()) {
                        out.insert((method.clone(), path.clone()));
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refs(v: &serde_json::Value, out: &mut BTreeSet<String>) {
        match v {
            serde_json::Value::Object(m) => {
                for (k, x) in m {
                    if k == "$ref"
                        && let Some(s) = x.as_str()
                    {
                        out.insert(s.trim_start_matches("#/components/schemas/").to_string());
                    }
                    refs(x, out);
                }
            }
            serde_json::Value::Array(a) => a.iter().for_each(|x| refs(x, out)),
            _ => {}
        }
    }

    #[test]
    fn every_route_is_documented_and_every_documented_route_exists() {
        let routes: Vec<_> = crate::routes()
            .into_iter()
            .map(|(m, p, _)| (m, p))
            .collect();
        assert_eq!(operations(&routes), spec_operations(spec()));
    }

    #[test]
    fn every_schema_reference_resolves() {
        let doc: serde_json::Value = serde_json::from_str(spec()).unwrap();
        let mut used = BTreeSet::new();
        refs(&doc, &mut used);
        let defined: BTreeSet<String> = doc["components"]["schemas"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        let missing: Vec<_> = used.difference(&defined).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }
}
