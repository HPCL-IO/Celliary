use crate::naming::{DUTY, short_hash};
use celliary_duty::{UnitSpec, system_labels};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unit {
    pub name: String,
    pub unit: String,
    pub description: String,
    pub image: String,
    pub host_network: bool,
    pub entrypoint: Option<String>,
    pub exec: Vec<String>,
    pub env: Vec<(String, String)>,
    pub env_files: Vec<String>,
    pub secrets: Vec<(String, String)>,
    pub volumes: Vec<String>,
    pub publish: Vec<String>,
    pub user: Option<String>,
    pub extra: Vec<String>,
    pub stop_timeout_s: u32,
}

pub fn quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.chars().all(|c| {
            !c.is_whitespace() && c != '"' && c != '\'' && c != '\\' && c != '%' && c != '$'
        })
    {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl Unit {
    pub fn render(&self) -> UnitSpec {
        let mut c = vec![
            format!("Image={}", self.image),
            format!("ContainerName={}", self.name),
        ];
        if self.host_network {
            c.push("Network=host".into());
        }
        if let Some(e) = &self.entrypoint {
            c.push(format!("Entrypoint={e}"));
        }
        if let Some(u) = &self.user {
            c.push(format!("User={u}"));
        }
        for v in &self.volumes {
            c.push(format!("Volume={v}"));
        }
        for p in &self.publish {
            c.push(format!("PublishPort={p}"));
        }
        for f in &self.env_files {
            c.push(format!("EnvironmentFile={f}"));
        }
        for (k, v) in &self.env {
            c.push(format!("Environment={}", quote(&format!("{k}={v}"))));
        }
        for (secret, target) in &self.secrets {
            c.push(format!("Secret={secret},type=env,target={target}"));
        }
        if !self.exec.is_empty() {
            c.push(format!(
                "Exec={}",
                self.exec
                    .iter()
                    .map(|a| quote(a))
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
        c.extend(self.extra.iter().cloned());
        c.push(format!("Label=celliary.system={DUTY}"));
        c.push(format!("Label=celliary.unit={}", self.unit));
        let body = c.join("\n");
        let hash = short_hash(&body);
        let text = format!(
            "[Unit]\nDescription={}\nAfter=network-online.target\nWants=network-online.target\n\n[Container]\n{body}\nLabel=celliary.hash={hash}\n\n[Service]\nRestart=always\nRestartSec=5\nTimeoutStopSec={}\n\n[Install]\nWantedBy=multi-user.target\n",
            self.description,
            self.stop_timeout_s.max(30)
        );
        let mut labels = system_labels(DUTY, &self.unit);
        labels.insert("celliary.hash".into(), hash);
        UnitSpec {
            name: self.name.clone(),
            unit: text,
            labels,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_carry_the_system_label_and_a_hash_of_their_content() {
        let u = Unit {
            name: "celliary-services-etcd".into(),
            unit: "etcd".into(),
            description: "etcd".into(),
            image: "quay.io/coreos/etcd:v3.6.5".into(),
            host_network: true,
            exec: vec!["--name".into(), "a b".into(), "100%".into()],
            env: vec![("A".into(), "x y".into())],
            secrets: vec![("s1".into(), "PASSWORD".into())],
            ..Unit::default()
        };
        let s = u.render();
        assert!(s.unit.contains("ContainerName=celliary-services-etcd\n"));
        assert!(s.unit.contains("Exec=--name \"a b\" \"100%%\"\n"));
        assert!(s.unit.contains("Environment=\"A=x y\"\n"));
        assert!(s.unit.contains("Secret=s1,type=env,target=PASSWORD\n"));
        assert!(s.unit.contains("Label=celliary.system=services\n"));
        assert_eq!(s.labels["celliary.system"], "services");
        let mut v = u.clone();
        v.exec.push("--more".into());
        assert_ne!(
            v.render().labels["celliary.hash"],
            s.labels["celliary.hash"]
        );
        assert_eq!(u.render(), s);
    }
}
