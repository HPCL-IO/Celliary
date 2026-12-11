use crate::config::Config;
use crate::naming;
use crate::quadlet::Unit;
use celliary_core::*;
use serde::{Deserialize, Serialize};

pub const UNIT: &str = "etcd";

pub fn container() -> String {
    naming::container(&[UNIT])
}

pub fn data_dir(cfg: &Config) -> String {
    format!("{}/etcd/data", cfg.data_root)
}

pub fn bootstrap_file(cfg: &Config) -> String {
    format!("{}/etcd/bootstrap.env", cfg.data_root)
}

pub fn peer_url(cfg: &Config, s: &ServerInfo) -> String {
    format!("http://{}:{}", s.address, cfg.ports.etcd_peer)
}

pub fn client_url(cfg: &Config, s: &ServerInfo) -> String {
    format!("http://{}:{}", s.address, cfg.ports.etcd_client)
}

pub fn endpoints(cfg: &Config, voters: &[ServerInfo]) -> Vec<String> {
    voters
        .iter()
        .map(|s| format!("{}:{}", s.address, cfg.ports.etcd_client))
        .collect()
}

pub fn unit(cfg: &Config, cell: &CellId, me: &ServerInfo) -> Unit {
    Unit {
        name: container(),
        unit: UNIT.into(),
        description: format!("Celliary etcd of cell {cell}"),
        image: cfg.images.etcd.clone(),
        host_network: true,
        entrypoint: Some("/usr/local/bin/etcd".into()),
        exec: vec![
            format!("--name={}", me.id),
            "--data-dir=/var/lib/etcd".into(),
            format!("--listen-peer-urls=http://0.0.0.0:{}", cfg.ports.etcd_peer),
            format!(
                "--listen-client-urls=http://0.0.0.0:{}",
                cfg.ports.etcd_client
            ),
            format!("--advertise-client-urls={}", client_url(cfg, me)),
            format!("--initial-advertise-peer-urls={}", peer_url(cfg, me)),
            format!("--initial-cluster-token=celliary-{cell}"),
            "--auto-compaction-retention=1h".into(),
            "--quota-backend-bytes=4294967296".into(),
        ],
        env_files: vec![bootstrap_file(cfg)],
        volumes: vec![format!("{}:/var/lib/etcd:Z", data_dir(cfg))],
        stop_timeout_s: 60,
        ..Unit::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClusterState {
    New,
    Existing,
}

pub fn bootstrap_env(initial: &[(String, String)], state: ClusterState) -> String {
    let cluster = initial
        .iter()
        .map(|(n, u)| format!("{n}={u}"))
        .collect::<Vec<_>>()
        .join(",");
    let st = match state {
        ClusterState::New => "new",
        ClusterState::Existing => "existing",
    };
    format!("ETCD_INITIAL_CLUSTER={cluster}\nETCD_INITIAL_CLUSTER_STATE={st}\n")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: u64,
    pub name: String,
    pub peer_urls: Vec<String>,
    pub client_urls: Vec<String>,
    pub learner: bool,
}

#[derive(Deserialize)]
struct ListJson {
    #[serde(default)]
    members: Vec<MemberJson>,
}

#[derive(Deserialize)]
struct MemberJson {
    #[serde(rename = "ID")]
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(rename = "peerURLs", default)]
    peer_urls: Vec<String>,
    #[serde(rename = "clientURLs", default)]
    client_urls: Vec<String>,
    #[serde(rename = "isLearner", default)]
    learner: bool,
}

pub fn parse_members(json: &str) -> Result<Vec<Member>, String> {
    let l: ListJson = serde_json::from_str(json).map_err(|e| format!("etcd member list: {e}"))?;
    Ok(l.members
        .into_iter()
        .map(|m| Member {
            id: m.id,
            name: m.name,
            peer_urls: m.peer_urls,
            client_urls: m.client_urls,
            learner: m.learner,
        })
        .collect())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberChanges {
    pub remove: Vec<Member>,
    pub add: Vec<(ServerId, String)>,
}

pub fn changes(cfg: &Config, voters: &[ServerInfo], members: &[Member]) -> MemberChanges {
    let mut out = MemberChanges::default();
    for m in members {
        let wanted = voters
            .iter()
            .any(|v| m.name == v.id.as_str() || m.peer_urls.iter().any(|u| u == &peer_url(cfg, v)));
        if !wanted {
            out.remove.push(m.clone());
        }
    }
    for v in voters {
        let present = members
            .iter()
            .any(|m| m.name == v.id.as_str() || m.peer_urls.iter().any(|u| u == &peer_url(cfg, v)));
        if !present {
            out.add.push((v.id.clone(), peer_url(cfg, v)));
        }
    }
    let live = members.len() - out.remove.len();
    if live == 0 {
        out.remove.clear();
    }
    out.remove.truncate(1);
    out.add.truncate(1);
    out
}

pub fn initial_from_members(
    cfg: &Config,
    me: &ServerInfo,
    members: &[Member],
) -> Vec<(String, String)> {
    let mine = peer_url(cfg, me);
    members
        .iter()
        .filter_map(|m| {
            let url = m.peer_urls.first()?.clone();
            let name = if url == mine {
                me.id.to_string()
            } else if m.name.is_empty() {
                return None;
            } else {
                m.name.clone()
            };
            Some((name, url))
        })
        .collect()
}

pub fn etcdctl(args: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = vec![
        "exec".into(),
        container(),
        "etcdctl".into(),
        "--endpoints=http://127.0.0.1:2379".into(),
    ];
    v.extend(args.iter().map(|s| s.to_string()));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn server(id: &str, addr: &str) -> ServerInfo {
        ServerInfo {
            id: ServerId::new(id).unwrap(),
            cell: CellId::new("madrid").unwrap(),
            site: SiteId::new("madrid-a").unwrap(),
            address: addr.into(),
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

    const LIST: &str = r#"{"header":{"cluster_id":1,"member_id":2,"raft_term":3},"members":[
      {"ID":10276657743932975437,"name":"a","peerURLs":["http://10.0.0.1:2380"],"clientURLs":["http://10.0.0.1:2379"]},
      {"ID":2,"name":"b","peerURLs":["http://10.0.0.2:2380"],"clientURLs":["http://10.0.0.2:2379"]},
      {"ID":3,"name":"dead","peerURLs":["http://10.0.0.3:2380"],"clientURLs":["http://10.0.0.3:2379"]}]}"#;

    #[test]
    fn member_lists_parse_with_large_ids() {
        let m = parse_members(LIST).unwrap();
        assert_eq!(m.len(), 3);
        assert_eq!(format!("{:x}", m[0].id), "8e9e05c52164694d");
    }

    #[test]
    fn replacing_a_dead_voter_removes_it_then_adds_the_spare() {
        let cfg = Config::default();
        let m = parse_members(LIST).unwrap();
        let voters = vec![
            server("a", "10.0.0.1"),
            server("b", "10.0.0.2"),
            server("spare", "10.0.0.4"),
        ];
        let c = changes(&cfg, &voters, &m);
        assert_eq!(c.remove.len(), 1);
        assert_eq!(c.remove[0].name, "dead");
        assert_eq!(
            c.add,
            vec![(
                ServerId::new("spare").unwrap(),
                "http://10.0.0.4:2380".into()
            )]
        );
        let after: Vec<Member> = m
            .into_iter()
            .filter(|x| x.name != "dead")
            .chain([Member {
                id: 9,
                name: String::new(),
                peer_urls: vec!["http://10.0.0.4:2380".into()],
                client_urls: vec![],
                learner: false,
            }])
            .collect();
        assert_eq!(changes(&cfg, &voters, &after), MemberChanges::default());
        let init = initial_from_members(&cfg, &voters[2], &after);
        assert_eq!(init.len(), 3);
        assert!(init.contains(&("spare".into(), "http://10.0.0.4:2380".into())));
        let env = bootstrap_env(&init, ClusterState::Existing);
        assert!(env.contains("ETCD_INITIAL_CLUSTER_STATE=existing"));
        assert!(env.contains("spare=http://10.0.0.4:2380"));
    }

    #[test]
    fn the_unit_keeps_bootstrap_flags_out_of_its_text() {
        let cfg = Config::default();
        let me = server("a", "10.0.0.1");
        let u = unit(&cfg, &CellId::new("madrid").unwrap(), &me).render();
        assert!(u.unit.contains("--name=a"));
        assert!(!u.unit.contains("initial-cluster="));
        assert!(
            u.unit
                .contains("EnvironmentFile=/var/lib/celliary/services/etcd/bootstrap.env")
        );
    }
}
