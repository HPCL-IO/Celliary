use crate::NetError;
use crate::overlay::{
    NODE_ATTRIBUTE, NodeBook, SSH_ATTRIBUTE, SSH_PORT, agent_port, node_service, ssh_host,
    ssh_service,
};
use celliary_core::{
    AdminId, AdminRole, AppId, CombState, LevelId, Scope, ServerId, ServerState, valid,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const PANEL_SERVICE: &str = "celliary.panel";
const LEVEL: &str = "level-";
const PUBLIC: &str = "public";
const ADMIN: &str = "admin";
const ENTRY: &str = "role-entry";
const VOTER: &str = "role-voter";
const SSH_ADMIN: &str = "ssh";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentPlacement {
    pub level: LevelId,
    pub app: AppId,
    pub component: String,
    pub servers: BTreeSet<ServerId>,
    pub ports: BTreeSet<u16>,
    pub public: bool,
    #[serde(default)]
    pub book: BTreeMap<u16, u16>,
}

impl ComponentPlacement {
    pub fn service_name(&self) -> String {
        format!("{}.{}.{}", self.level, self.app, self.component)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZitiOptions {
    pub panel_port: u16,
    pub dns_suffix: String,
    #[serde(default = "default_agent_port")]
    pub agent_port: u16,
}

fn default_agent_port() -> u16 {
    crate::DEFAULT_AGENT_PORT
}

impl Default for ZitiOptions {
    fn default() -> Self {
        Self {
            panel_port: 7400,
            dns_suffix: "celliary".into(),
            agent_port: crate::DEFAULT_AGENT_PORT,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PolicyType {
    Dial,
    Bind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Semantic {
    #[default]
    AnyOf,
    AllOf,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZitiIdentity {
    pub role_attributes: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZitiEdgeRouter {
    pub role_attributes: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ZitiConfig {
    pub config_type: String,
    pub data: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZitiService {
    pub role_attributes: BTreeSet<String>,
    pub configs: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServicePolicy {
    pub policy_type: PolicyType,
    pub semantic: Semantic,
    pub identity_roles: BTreeSet<String>,
    pub service_roles: BTreeSet<String>,
}

impl ServicePolicy {
    pub fn new(
        policy_type: PolicyType,
        identity_roles: impl IntoIterator<Item: Into<String>>,
        service_roles: impl IntoIterator<Item: Into<String>>,
    ) -> Self {
        Self {
            policy_type,
            semantic: Semantic::AnyOf,
            identity_roles: set(identity_roles),
            service_roles: set(service_roles),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeRouterPolicy {
    pub semantic: Semantic,
    pub identity_roles: BTreeSet<String>,
    pub edge_router_roles: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceEdgeRouterPolicy {
    pub semantic: Semantic,
    pub service_roles: BTreeSet<String>,
    pub edge_router_roles: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ZitiState {
    pub identities: BTreeMap<String, ZitiIdentity>,
    pub edge_routers: BTreeMap<String, ZitiEdgeRouter>,
    pub configs: BTreeMap<String, ZitiConfig>,
    pub services: BTreeMap<String, ZitiService>,
    pub service_policies: BTreeMap<String, ServicePolicy>,
    pub edge_router_policies: BTreeMap<String, EdgeRouterPolicy>,
    pub service_edge_router_policies: BTreeMap<String, ServiceEdgeRouterPolicy>,
}

impl ZitiState {
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("the OpenZiti state has string keys only")
    }

    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    fn add_service(
        &mut self,
        name: &str,
        role_attributes: BTreeSet<String>,
        address: &str,
        ports: &BTreeSet<u16>,
        target: Option<u16>,
    ) {
        let ranges: Vec<Value> = ports
            .iter()
            .map(|p| json!({ "low": p, "high": p }))
            .collect();
        let (host, intercept) = (format!("{name}.host"), format!("{name}.intercept"));
        let data = match target {
            Some(port) => json!({
                "address": "127.0.0.1",
                "port": port,
                "protocol": "tcp",
            }),
            None => json!({
                "address": "127.0.0.1",
                "forwardProtocol": true,
                "allowedProtocols": ["tcp", "udp"],
                "forwardPort": true,
                "allowedPortRanges": ranges,
            }),
        };
        self.configs.insert(
            host.clone(),
            ZitiConfig {
                config_type: "host.v1".into(),
                data,
            },
        );
        self.configs.insert(
            intercept.clone(),
            ZitiConfig {
                config_type: "intercept.v1".into(),
                data: json!({ "protocols": ["tcp", "udp"], "addresses": [address], "portRanges": ranges }),
            },
        );
        self.services.insert(
            name.into(),
            ZitiService {
                role_attributes,
                configs: set([host, intercept]),
            },
        );
    }
}

pub fn server_identity(server: &ServerId) -> String {
    format!("server.{server}")
}

pub fn admin_identity(admin: &AdminId) -> String {
    format!("admin.{admin}")
}

pub fn router_name(server: &ServerId) -> String {
    format!("router.{server}")
}

pub fn level_attribute(level: &LevelId) -> String {
    format!("{LEVEL}{level}")
}

pub fn desired_state(
    comb: &CombState,
    placements: &[ComponentPlacement],
    options: &ZitiOptions,
) -> Result<ZitiState, NetError> {
    let mut state = ZitiState::default();
    let mut placed: BTreeMap<&ServerId, BTreeSet<&LevelId>> = BTreeMap::new();
    for p in placements {
        if !comb.levels.contains_key(&p.level) {
            return Err(NetError::UnknownLevel(p.level.clone()));
        }
        if !valid(&p.component) {
            return Err(NetError::InvalidComponent(p.component.clone()));
        }
        let name = p.service_name();
        if p.ports.is_empty() {
            return Err(NetError::NoPorts(name));
        }
        if state.services.contains_key(&name) {
            return Err(NetError::DuplicateService(name));
        }
        for server in &p.servers {
            if !comb
                .servers
                .get(server)
                .is_some_and(|s| s.state != ServerState::Removed)
            {
                return Err(NetError::UnknownServer(server.clone()));
            }
            placed.entry(server).or_default().insert(&p.level);
        }
        let level = level_attribute(&p.level);
        let mut attributes = set([level.clone()]);
        if p.public {
            attributes.insert(PUBLIC.into());
        }
        let address = format!(
            "{}.{}.{}.{}",
            p.component, p.app, p.level, options.dns_suffix
        );
        let services: Vec<String> = if p.book.is_empty() {
            state.add_service(&name, attributes.clone(), &address, &p.ports, None);
            vec![name.clone()]
        } else {
            p.book
                .iter()
                .map(|(port, target)| {
                    let one = format!("{name}.{port}");
                    state.add_service(
                        &one,
                        attributes.clone(),
                        &address,
                        &BTreeSet::from([*port]),
                        Some(*target),
                    );
                    one
                })
                .collect()
        };
        let binders: Vec<String> = p
            .servers
            .iter()
            .map(|s| format!("@{}", server_identity(s)))
            .collect();
        state.service_policies.insert(
            format!("bind.{name}"),
            ServicePolicy::new(
                PolicyType::Bind,
                binders,
                services.iter().map(|s| format!("@{s}")),
            ),
        );
        state.service_policies.insert(
            format!("dial.level.{}", p.level),
            ServicePolicy::new(
                PolicyType::Dial,
                [format!("#{level}")],
                [format!("#{level}")],
            ),
        );
        if p.public {
            state.service_policies.insert(
                format!("dial.{name}.entry"),
                ServicePolicy::new(
                    PolicyType::Dial,
                    [format!("#{ENTRY}")],
                    services.iter().map(|s| format!("@{s}")),
                ),
            );
        }
    }
    let nodes = NodeBook::build(comb);
    for server in comb
        .servers
        .values()
        .filter(|s| s.state != ServerState::Removed)
    {
        if let Some(ip) = nodes.address(&server.id) {
            let port = agent_port(server, options.agent_port);
            let node = node_service(&server.id);
            let ssh = ssh_service(&server.id);
            state.add_service(
                &node,
                set([NODE_ATTRIBUTE]),
                &ip.to_string(),
                &BTreeSet::from([port]),
                Some(port),
            );
            state.add_service(
                &ssh,
                set([SSH_ATTRIBUTE]),
                &ssh_host(&server.id, &options.dns_suffix),
                &BTreeSet::from([SSH_PORT]),
                Some(SSH_PORT),
            );
            state.service_policies.insert(
                format!("bind.node.{}", server.id),
                ServicePolicy::new(
                    PolicyType::Bind,
                    [format!("@{}", server_identity(&server.id))],
                    [format!("@{node}"), format!("@{ssh}")],
                ),
            );
        }
        let mut router = set([
            format!("cell-{}", server.cell),
            format!("site-{}", server.site),
        ]);
        router.extend(server.roles.iter().map(|r| format!("role-{}", r.as_str())));
        let mut identity = router.clone();
        identity.insert("server".into());
        identity.extend(
            placed
                .get(&server.id)
                .into_iter()
                .flatten()
                .map(|l| level_attribute(l)),
        );
        state.identities.insert(
            server_identity(&server.id),
            ZitiIdentity {
                role_attributes: identity,
            },
        );
        state.edge_routers.insert(
            router_name(&server.id),
            ZitiEdgeRouter {
                role_attributes: router,
            },
        );
    }
    for admin in comb.admins.values().filter(|a| a.revoked.is_none()) {
        let scope = match &admin.scope {
            Scope::Comb => "scope-comb".to_string(),
            Scope::Zone(zone) => format!("scope-zone-{zone}"),
            Scope::Level(level) => format!("scope-level-{level}"),
        };
        let mut attributes = set([ADMIN.to_string(), scope]);
        if admin.role == AdminRole::Admin && admin.scope == Scope::Comb {
            attributes.insert(SSH_ADMIN.into());
        }
        state.identities.insert(
            admin_identity(&admin.id),
            ZitiIdentity {
                role_attributes: attributes,
            },
        );
    }
    state.add_service(
        PANEL_SERVICE,
        set(["celliary"]),
        &format!("panel.{}", options.dns_suffix),
        &BTreeSet::from([options.panel_port]),
        None,
    );
    state.service_policies.insert(
        "dial.node".into(),
        ServicePolicy::new(
            PolicyType::Dial,
            ["#server"],
            [format!("#{NODE_ATTRIBUTE}")],
        ),
    );
    state.service_policies.insert(
        "dial.ssh".into(),
        ServicePolicy::new(
            PolicyType::Dial,
            [format!("#{SSH_ADMIN}")],
            [format!("#{SSH_ATTRIBUTE}")],
        ),
    );
    let panel = format!("@{PANEL_SERVICE}");
    state.service_policies.insert(
        "bind.panel".into(),
        ServicePolicy::new(PolicyType::Bind, [format!("#{VOTER}")], [panel.clone()]),
    );
    state.service_policies.insert(
        "dial.panel".into(),
        ServicePolicy::new(PolicyType::Dial, [format!("#{ADMIN}")], [panel]),
    );
    for cell in comb.cells.keys() {
        let attr = format!("#cell-{cell}");
        state.edge_router_policies.insert(
            format!("erp.cell.{cell}"),
            EdgeRouterPolicy {
                semantic: Semantic::AnyOf,
                identity_roles: set([attr.clone()]),
                edge_router_roles: set([attr]),
            },
        );
    }
    state.edge_router_policies.insert(
        "erp.admins".into(),
        EdgeRouterPolicy {
            semantic: Semantic::AnyOf,
            identity_roles: set([format!("#{ADMIN}")]),
            edge_router_roles: set([format!("#{ENTRY}")]),
        },
    );
    state.service_edge_router_policies.insert(
        "serp.all".into(),
        ServiceEdgeRouterPolicy {
            semantic: Semantic::AnyOf,
            service_roles: set(["#all"]),
            edge_router_roles: set(["#all"]),
        },
    );
    Ok(state)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViolationKind {
    CrossLevel,
    UnscopedRole,
    AmbiguousService,
    PanelAccess,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationViolation {
    pub policy: String,
    pub service: String,
    pub grantee: String,
    pub kind: ViolationKind,
}

enum Guard<'a> {
    Level(&'a str),
    Panel,
}

pub fn check_level_isolation(state: &ZitiState) -> Result<(), Vec<IsolationViolation>> {
    let mut found = Vec::new();
    for (policy_name, policy) in &state.service_policies {
        let dial = policy.policy_type == PolicyType::Dial;
        for (service_name, service) in &state.services {
            if !selects(
                &policy.service_roles,
                policy.semantic,
                service_name,
                &service.role_attributes,
            ) {
                continue;
            }
            let mut flag = |grantee: &str, kind| {
                found.push(IsolationViolation {
                    policy: policy_name.clone(),
                    service: service_name.clone(),
                    grantee: grantee.to_string(),
                    kind,
                })
            };
            let levels: Vec<&str> = service
                .role_attributes
                .iter()
                .filter(|a| a.starts_with(LEVEL))
                .map(String::as_str)
                .collect();
            let guard = match (service_name == PANEL_SERVICE, levels.as_slice()) {
                (false, []) => continue,
                (false, [level]) => Guard::Level(level),
                (true, []) => Guard::Panel,
                _ => {
                    flag("", ViolationKind::AmbiguousService);
                    continue;
                }
            };
            let public = dial && service.role_attributes.contains(PUBLIC);
            let required = match guard {
                Guard::Level(level) => level,
                Guard::Panel if dial => ADMIN,
                Guard::Panel => VOTER,
            };
            let scoped = |role: &str| {
                role.starts_with('@')
                    || role
                        .strip_prefix('#')
                        .is_some_and(|a| a == required || (public && a == ENTRY))
            };
            let admits = |attrs: &BTreeSet<String>| {
                attrs.contains(required) || (public && attrs.contains(ENTRY))
            };
            let unscoped: Vec<&String> = policy
                .identity_roles
                .iter()
                .filter(|r| !scoped(r))
                .collect();
            let leaky = match policy.semantic {
                Semantic::AnyOf => !unscoped.is_empty(),
                Semantic::AllOf => unscoped.len() == policy.identity_roles.len(),
            };
            if leaky {
                for role in unscoped {
                    flag(role, ViolationKind::UnscopedRole);
                }
            }
            let kind = match guard {
                Guard::Level(_) => ViolationKind::CrossLevel,
                Guard::Panel => ViolationKind::PanelAccess,
            };
            for (identity_name, identity) in &state.identities {
                let attrs = &identity.role_attributes;
                if selects(
                    &policy.identity_roles,
                    policy.semantic,
                    identity_name,
                    attrs,
                ) && !admits(attrs)
                {
                    flag(identity_name, kind);
                }
            }
        }
    }
    if found.is_empty() { Ok(()) } else { Err(found) }
}

fn selects(
    roles: &BTreeSet<String>,
    semantic: Semantic,
    name: &str,
    attrs: &BTreeSet<String>,
) -> bool {
    let hit = |role: &String| {
        role == "#all"
            || role.strip_prefix('#').is_some_and(|a| attrs.contains(a))
            || role.strip_prefix('@').is_some_and(|n| n == name)
    };
    match semantic {
        Semantic::AnyOf => roles.iter().any(hit),
        Semantic::AllOf => !roles.is_empty() && roles.iter().all(hit),
    }
}

trait Entity: PartialEq {
    const KIND: &'static str;
    fn create(&self) -> Vec<String>;
    fn update(&self) -> Vec<String>;
    fn recreate(&self, _current: &Self) -> bool {
        false
    }
}

impl Entity for ZitiIdentity {
    const KIND: &'static str = "identity";
    fn create(&self) -> Vec<String> {
        list("--role-attributes", &self.role_attributes)
    }
    fn update(&self) -> Vec<String> {
        self.create()
    }
}

impl Entity for ZitiEdgeRouter {
    const KIND: &'static str = "edge-router";
    fn create(&self) -> Vec<String> {
        list("--role-attributes", &self.role_attributes)
    }
    fn update(&self) -> Vec<String> {
        self.create()
    }
}

impl Entity for ZitiConfig {
    const KIND: &'static str = "config";
    fn create(&self) -> Vec<String> {
        vec![self.config_type.clone(), self.data.to_string()]
    }
    fn update(&self) -> Vec<String> {
        vec!["--data".into(), self.data.to_string()]
    }
    fn recreate(&self, current: &Self) -> bool {
        self.config_type != current.config_type
    }
}

impl Entity for ZitiService {
    const KIND: &'static str = "service";
    fn create(&self) -> Vec<String> {
        [
            list("--role-attributes", &self.role_attributes),
            list("--configs", &self.configs),
        ]
        .concat()
    }
    fn update(&self) -> Vec<String> {
        self.create()
    }
}

impl Entity for ServicePolicy {
    const KIND: &'static str = "service-policy";
    fn create(&self) -> Vec<String> {
        [
            vec![
                format!("{:?}", self.policy_type),
                "--semantic".into(),
                format!("{:?}", self.semantic),
            ],
            self.update(),
        ]
        .concat()
    }
    fn update(&self) -> Vec<String> {
        [
            list("--identity-roles", &self.identity_roles),
            list("--service-roles", &self.service_roles),
        ]
        .concat()
    }
    fn recreate(&self, current: &Self) -> bool {
        (self.policy_type, self.semantic) != (current.policy_type, current.semantic)
    }
}

impl Entity for EdgeRouterPolicy {
    const KIND: &'static str = "edge-router-policy";
    fn create(&self) -> Vec<String> {
        [
            vec!["--semantic".into(), format!("{:?}", self.semantic)],
            self.update(),
        ]
        .concat()
    }
    fn update(&self) -> Vec<String> {
        [
            list("--identity-roles", &self.identity_roles),
            list("--edge-router-roles", &self.edge_router_roles),
        ]
        .concat()
    }
    fn recreate(&self, current: &Self) -> bool {
        self.semantic != current.semantic
    }
}

impl Entity for ServiceEdgeRouterPolicy {
    const KIND: &'static str = "service-edge-router-policy";
    fn create(&self) -> Vec<String> {
        [
            vec!["--semantic".into(), format!("{:?}", self.semantic)],
            self.update(),
        ]
        .concat()
    }
    fn update(&self) -> Vec<String> {
        [
            list("--service-roles", &self.service_roles),
            list("--edge-router-roles", &self.edge_router_roles),
        ]
        .concat()
    }
    fn recreate(&self, current: &Self) -> bool {
        self.semantic != current.semantic
    }
}

#[derive(Default)]
struct Plan {
    replace: Vec<Vec<Vec<String>>>,
    apply: Vec<Vec<String>>,
    remove: Vec<Vec<Vec<String>>>,
}

impl Plan {
    fn kind<T: Entity>(&mut self, current: &BTreeMap<String, T>, desired: &BTreeMap<String, T>) {
        let (mut replace, mut remove) = (Vec::new(), Vec::new());
        for (name, want) in desired {
            match current.get(name) {
                Some(have) if have == want => {}
                Some(have) if !want.recreate(have) => {
                    self.apply
                        .push(command("update", T::KIND, name, want.update()))
                }
                Some(_) => {
                    replace.push(command("delete", T::KIND, name, Vec::new()));
                    self.apply
                        .push(command("create", T::KIND, name, want.create()));
                }
                None => self
                    .apply
                    .push(command("create", T::KIND, name, want.create())),
            }
        }
        for name in current.keys().filter(|name| !desired.contains_key(*name)) {
            remove.push(command("delete", T::KIND, name, Vec::new()));
        }
        self.replace.push(replace);
        self.remove.push(remove);
    }

    fn finish(self) -> Vec<Vec<String>> {
        let replace = self.replace.into_iter().rev().flatten();
        let remove = self.remove.into_iter().rev().flatten();
        replace.chain(self.apply).chain(remove).collect()
    }
}

pub fn ziti_commands(current: &ZitiState, desired: &ZitiState) -> Vec<Vec<String>> {
    let mut plan = Plan::default();
    plan.kind(&current.configs, &desired.configs);
    plan.kind(&current.services, &desired.services);
    plan.kind(&current.identities, &desired.identities);
    plan.kind(&current.edge_routers, &desired.edge_routers);
    plan.kind(&current.service_policies, &desired.service_policies);
    plan.kind(&current.edge_router_policies, &desired.edge_router_policies);
    plan.kind(
        &current.service_edge_router_policies,
        &desired.service_edge_router_policies,
    );
    plan.finish()
}

fn command(verb: &str, kind: &str, name: &str, args: Vec<String>) -> Vec<String> {
    ["ziti", "edge", verb, kind, name]
        .into_iter()
        .map(String::from)
        .chain(args)
        .collect()
}

fn list(flag: &str, values: &BTreeSet<String>) -> Vec<String> {
    vec![
        flag.into(),
        values
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(","),
    ]
}

fn set(items: impl IntoIterator<Item: Into<String>>) -> BTreeSet<String> {
    items.into_iter().map(Into::into).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::fixture::Fixture;
    use celliary_core::{Action, AdminRole, LevelKind};

    fn level(id: &str) -> LevelId {
        LevelId::new(id).unwrap()
    }

    fn comb() -> CombState {
        let mut f = Fixture::new("test");
        f.standard_cell("mad", "es", "Madrid", 40.4, -3.7);
        f.standard_cell("lis", "pt", "Lisbon", 38.7, -9.1);
        for id in ["production", "staging"] {
            f.root_write(Action::LevelCreate {
                level: level(id),
                name: id.into(),
                kind: LevelKind::Production,
                priority: 0,
                servers: None,
                domain_prefix: None,
                resource_share: 100,
            });
        }
        for (id, revoke) in [("alice", false), ("mallory", true)] {
            f.root_write(Action::AdminGrant {
                admin: AdminId::new(id).unwrap(),
                name: id.into(),
                role: AdminRole::Operator,
                scope: Scope::Level(level("staging")),
                public_key: None,
                adapters: BTreeSet::new(),
            });
            if revoke {
                f.root_write(Action::AdminRevoke {
                    admin: AdminId::new(id).unwrap(),
                });
            }
        }
        f.state()
    }

    fn place(
        lvl: &str,
        component: &str,
        servers: &[&str],
        port: u16,
        public: bool,
    ) -> ComponentPlacement {
        ComponentPlacement {
            level: level(lvl),
            app: AppId::new("crm").unwrap(),
            component: component.into(),
            servers: servers.iter().map(|s| ServerId::new(*s).unwrap()).collect(),
            ports: BTreeSet::from([port]),
            public,
            book: BTreeMap::new(),
        }
    }

    #[test]
    fn booked_ports_become_one_service_each_aimed_at_the_comb_wide_port() {
        let mut web = place("production", "web", &["mad-a-2", "mad-b-2"], 8080, true);
        web.ports.insert(9090);
        web.book = BTreeMap::from([(8080, 31_234), (9090, 30_007)]);
        let s = desired_state(&comb(), &[web], &ZitiOptions::default()).unwrap();
        let name = "production.crm.web";
        assert!(!s.services.contains_key(name));
        for (port, target) in [(8080, 31_234), (9090, 30_007)] {
            let one = format!("{name}.{port}");
            assert!(s.services.contains_key(&one));
            let host = &s.configs[&format!("{one}.host")].data;
            assert_eq!(host["port"], target);
            assert_eq!(host["address"], "127.0.0.1");
            assert!(host.get("forwardPort").is_none());
            let intercept = &s.configs[&format!("{one}.intercept")].data;
            assert_eq!(intercept["portRanges"][0]["low"], port);
        }
        let bind = &s.service_policies[&format!("bind.{name}")];
        assert_eq!(bind.service_roles.len(), 2);
        let entry = &s.service_policies[&format!("dial.{name}.entry")];
        assert_eq!(entry.service_roles, bind.service_roles);
    }

    fn placements() -> Vec<ComponentPlacement> {
        vec![
            place("production", "web", &["mad-a-2", "mad-b-2"], 8080, true),
            place("production", "api", &["mad-a-2"], 9000, false),
            place("staging", "web", &["mad-c-2"], 8080, true),
        ]
    }

    fn desired() -> ZitiState {
        desired_state(&comb(), &placements(), &ZitiOptions::default()).unwrap()
    }

    fn attrs(state: &ZitiState, identity: &str) -> Vec<String> {
        state.identities[identity]
            .role_attributes
            .iter()
            .cloned()
            .collect()
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn builds_identities_services_and_policies_from_the_comb() {
        let state = desired();
        assert_eq!(
            attrs(&state, "server.mad-a-2"),
            [
                "cell-mad",
                "level-production",
                "role-worker",
                "server",
                "site-mad-a"
            ]
        );
        assert_eq!(
            attrs(&state, "server.mad-a-1"),
            [
                "cell-mad",
                "role-entry",
                "role-voter",
                "role-worker",
                "server",
                "site-mad-a"
            ]
        );
        assert!(attrs(&state, "server.mad-c-2").contains(&"level-staging".into()));
        assert_eq!(
            attrs(&state, "admin.alice"),
            ["admin", "scope-level-staging"]
        );
        assert_eq!(attrs(&state, "admin.owner"), ["admin", "scope-comb", "ssh"]);
        assert!(!state.identities.contains_key("admin.mallory"));
        assert_eq!(
            state.edge_routers["router.lis-a-1"].role_attributes,
            set([
                "cell-lis",
                "site-lis-a",
                "role-entry",
                "role-voter",
                "role-worker"
            ])
        );
        assert_eq!(
            state.services["production.crm.web"],
            ZitiService {
                role_attributes: set(["level-production", "public"]),
                configs: set(["production.crm.web.host", "production.crm.web.intercept"]),
            }
        );
        assert_eq!(
            state.configs["production.crm.api.intercept"].data,
            json!({ "protocols": ["tcp", "udp"], "addresses": ["api.crm.production.celliary"], "portRanges": [{ "low": 9000, "high": 9000 }] })
        );
        assert_eq!(
            state.configs["production.crm.api.host"].data["allowedPortRanges"][0]["low"],
            9000
        );
        let bind = &state.service_policies["bind.production.crm.web"];
        assert_eq!(bind.policy_type, PolicyType::Bind);
        assert_eq!(
            bind.identity_roles,
            set(["@server.mad-a-2", "@server.mad-b-2"])
        );
        assert_eq!(
            state.service_policies["dial.level.production"].identity_roles,
            set(["#level-production"])
        );
        assert_eq!(
            state.service_policies["dial.level.production"].service_roles,
            set(["#level-production"])
        );
        assert!(
            state
                .service_policies
                .contains_key("dial.production.crm.web.entry")
        );
        assert!(
            !state
                .service_policies
                .contains_key("dial.production.crm.api.entry")
        );
        assert_eq!(
            state.service_policies["dial.panel"],
            ServicePolicy::new(PolicyType::Dial, ["#admin"], ["@celliary.panel"])
        );
        assert_eq!(
            state.service_policies["bind.panel"].identity_roles,
            set(["#role-voter"])
        );
        assert_eq!(
            state.configs["celliary.panel.host"].data["allowedPortRanges"][0]["low"],
            7400
        );
        assert!(state.edge_router_policies.contains_key("erp.cell.lis"));
        assert_eq!(
            state.edge_router_policies["erp.admins"].edge_router_roles,
            set(["#role-entry"])
        );
        assert_eq!(state.service_edge_router_policies.len(), 1);
    }

    #[test]
    fn every_server_hosts_its_node_api_and_ssh_as_services() {
        let comb = comb();
        let state = desired();
        let book = NodeBook::build(&comb);
        for server in comb.servers.values() {
            let node = node_service(&server.id);
            let ip = book.address(&server.id).unwrap().to_string();
            assert_eq!(state.services[&node].role_attributes, set([NODE_ATTRIBUTE]));
            let host = &state.configs[&format!("{node}.host")].data;
            assert_eq!(host["address"], "127.0.0.1");
            assert_eq!(host["port"], 7401);
            let intercept = &state.configs[&format!("{node}.intercept")].data;
            assert_eq!(intercept["addresses"], json!([ip]));
            assert_eq!(
                intercept["portRanges"],
                json!([{ "low": 7401, "high": 7401 }])
            );
            let ssh = ssh_service(&server.id);
            assert_eq!(
                state.configs[&format!("{ssh}.intercept")].data["addresses"],
                json!([format!("ssh.{}.celliary", server.id)])
            );
            assert_eq!(state.configs[&format!("{ssh}.host")].data["port"], 22);
            assert_eq!(
                state.service_policies[&format!("bind.node.{}", server.id)],
                ServicePolicy::new(
                    PolicyType::Bind,
                    [format!("@server.{}", server.id)],
                    [format!("@{node}"), format!("@{ssh}")]
                )
            );
        }
        assert_eq!(
            state.service_policies["dial.node"],
            ServicePolicy::new(PolicyType::Dial, ["#server"], ["#celliary-node"])
        );
        assert_eq!(
            state.service_policies["dial.ssh"],
            ServicePolicy::new(PolicyType::Dial, ["#ssh"], ["#celliary-ssh"])
        );
        assert!(!attrs(&state, "admin.alice").contains(&"ssh".to_string()));
        assert!(check_level_isolation(&state).is_ok());
        let mut moved = comb.clone();
        moved
            .servers
            .get_mut(&ServerId::new("mad-b-1").unwrap())
            .unwrap()
            .address = "10.0.0.99:7402".into();
        let state = desired_state(&moved, &placements(), &ZitiOptions::default()).unwrap();
        assert_eq!(
            state.configs["celliary.node.mad-b-1.host"].data["port"],
            7402
        );
    }

    #[test]
    fn rejects_bad_placements() {
        let comb = comb();
        let options = ZitiOptions::default();
        let check = |p: ComponentPlacement| desired_state(&comb, &[p], &options).unwrap_err();
        assert_eq!(
            check(place("qa", "web", &[], 80, false)),
            NetError::UnknownLevel(level("qa"))
        );
        assert_eq!(
            check(place("staging", "Web", &[], 80, false)),
            NetError::InvalidComponent("Web".into())
        );
        assert_eq!(
            check(place("staging", "web", &["nowhere"], 80, false)),
            NetError::UnknownServer(ServerId::new("nowhere").unwrap())
        );
        let portless = ComponentPlacement {
            ports: BTreeSet::new(),
            ..place("staging", "web", &[], 80, false)
        };
        assert_eq!(check(portless), NetError::NoPorts("staging.crm.web".into()));
        let twice = [
            place("staging", "web", &[], 80, false),
            place("staging", "web", &[], 81, false),
        ];
        assert_eq!(
            desired_state(&comb, &twice, &options),
            Err(NetError::DuplicateService("staging.crm.web".into()))
        );
    }

    #[test]
    fn the_desired_state_keeps_levels_apart() {
        assert_eq!(check_level_isolation(&desired()), Ok(()));
    }

    #[test]
    fn a_crafted_cross_level_dial_policy_is_caught() {
        let mut state = desired();
        state.service_policies.insert(
            "dial.leak".into(),
            ServicePolicy::new(
                PolicyType::Dial,
                ["#level-staging"],
                ["@production.crm.web"],
            ),
        );
        let found = check_level_isolation(&state).unwrap_err();
        let seen: Vec<(&str, &str, ViolationKind)> = found
            .iter()
            .map(|v| (v.policy.as_str(), v.grantee.as_str(), v.kind))
            .collect();
        assert_eq!(
            seen,
            [
                ("dial.leak", "#level-staging", ViolationKind::UnscopedRole),
                ("dial.leak", "server.mad-c-2", ViolationKind::CrossLevel)
            ]
        );
        assert!(found.iter().all(|v| v.service == "production.crm.web"));
    }

    #[test]
    fn wide_or_misdirected_policies_are_caught() {
        let cases = [
            ServicePolicy::new(PolicyType::Dial, ["#all"], ["#all"]),
            ServicePolicy::new(PolicyType::Dial, ["#cell-mad"], ["#level-production"]),
            ServicePolicy::new(PolicyType::Dial, ["#role-entry"], ["@production.crm.api"]),
            ServicePolicy::new(
                PolicyType::Dial,
                ["@server.mad-c-2"],
                ["@production.crm.api"],
            ),
            ServicePolicy::new(
                PolicyType::Bind,
                ["@server.mad-c-2"],
                ["@production.crm.web"],
            ),
            ServicePolicy::new(PolicyType::Bind, ["#role-entry"], ["@production.crm.web"]),
            ServicePolicy::new(PolicyType::Dial, ["#role-worker"], ["@celliary.panel"]),
        ];
        for policy in cases {
            let mut state = desired();
            state
                .service_policies
                .insert("crafted".into(), policy.clone());
            let found = check_level_isolation(&state).expect_err(&format!("{policy:?}"));
            assert!(found.iter().all(|v| v.policy == "crafted"), "{found:?}");
        }
        let mut narrowed = desired();
        narrowed.service_policies.insert(
            "crafted".into(),
            ServicePolicy {
                semantic: Semantic::AllOf,
                ..ServicePolicy::new(
                    PolicyType::Dial,
                    ["#level-production", "#cell-mad"],
                    ["#level-production"],
                )
            },
        );
        assert_eq!(check_level_isolation(&narrowed), Ok(()));
        let mut ambiguous = desired();
        ambiguous
            .services
            .get_mut("production.crm.api")
            .unwrap()
            .role_attributes
            .insert("level-staging".into());
        let found = check_level_isolation(&ambiguous).unwrap_err();
        assert!(
            found
                .iter()
                .any(|v| v.kind == ViolationKind::AmbiguousService)
        );
    }

    #[test]
    fn round_trips_through_json() {
        let state = desired();
        let json = state.to_json();
        assert!(json.contains("\"service_policies\""));
        assert!(json.contains("\"policy_type\": \"Dial\""));
        assert_eq!(ZitiState::from_json(&json).unwrap(), state);
    }

    #[test]
    fn creates_everything_from_scratch_in_dependency_order() {
        let state = desired();
        let commands = ziti_commands(&ZitiState::default(), &state);
        let count = state.configs.len()
            + state.services.len()
            + state.identities.len()
            + state.edge_routers.len()
            + state.service_policies.len()
            + state.edge_router_policies.len()
            + state.service_edge_router_policies.len();
        assert_eq!(commands.len(), count);
        assert!(
            commands
                .iter()
                .all(|c| c[..3] == args(&["ziti", "edge", "create"]))
        );
        let first = |kind: &str| commands.iter().position(|c| c[3] == kind).unwrap();
        assert!(first("config") < first("service") && first("service") < first("service-policy"));
        assert!(commands.contains(&args(&[
            "ziti",
            "edge",
            "create",
            "service-policy",
            "dial.level.production",
            "Dial",
            "--semantic",
            "AnyOf",
            "--identity-roles",
            "#level-production",
            "--service-roles",
            "#level-production",
        ])));
        assert!(commands.contains(&args(&[
            "ziti",
            "edge",
            "create",
            "identity",
            "admin.alice",
            "--role-attributes",
            "admin,scope-level-staging",
        ])));
        assert!(commands.contains(&args(&[
            "ziti",
            "edge",
            "create",
            "service",
            "production.crm.api",
            "--role-attributes",
            "level-production",
            "--configs",
            "production.crm.api.host,production.crm.api.intercept",
        ])));
        let host = commands
            .iter()
            .find(|c| c[3] == "config" && c[4] == "production.crm.api.host")
            .unwrap();
        assert_eq!(host[5], "host.v1");
        assert_eq!(
            serde_json::from_str::<Value>(&host[6]).unwrap(),
            state.configs["production.crm.api.host"].data
        );
        assert!(ziti_commands(&state, &state).is_empty());
    }

    #[test]
    fn updates_and_deletes_from_a_diff() {
        let current = desired();
        let moved = vec![
            place("production", "web", &["mad-a-2", "lis-a-2"], 8080, true),
            place("staging", "web", &["mad-c-2"], 8080, true),
        ];
        let target = desired_state(&comb(), &moved, &ZitiOptions::default()).unwrap();
        let commands = ziti_commands(&current, &target);
        let at = |c: &[&str]| {
            commands
                .iter()
                .position(|x| *x == args(c))
                .unwrap_or_else(|| panic!("{c:?} in {commands:#?}"))
        };
        at(&[
            "ziti",
            "edge",
            "update",
            "service-policy",
            "bind.production.crm.web",
            "--identity-roles",
            "@server.lis-a-2,@server.mad-a-2",
            "--service-roles",
            "@production.crm.web",
        ]);
        at(&[
            "ziti",
            "edge",
            "update",
            "identity",
            "server.lis-a-2",
            "--role-attributes",
            "cell-lis,level-production,role-worker,server,site-lis-a",
        ]);
        at(&[
            "ziti",
            "edge",
            "update",
            "identity",
            "server.mad-b-2",
            "--role-attributes",
            "cell-mad,role-worker,server,site-mad-b",
        ]);
        let policy = at(&[
            "ziti",
            "edge",
            "delete",
            "service-policy",
            "bind.production.crm.api",
        ]);
        let service = at(&["ziti", "edge", "delete", "service", "production.crm.api"]);
        let config = at(&[
            "ziti",
            "edge",
            "delete",
            "config",
            "production.crm.api.host",
        ]);
        assert!(policy < service && service < config);
        assert!(commands.iter().all(|c| c[2] != "create"));
        assert!(ziti_commands(&target, &target).is_empty());
    }

    #[test]
    fn a_changed_policy_type_is_deleted_before_it_is_created() {
        let current = desired();
        let mut target = current.clone();
        target
            .service_policies
            .get_mut("dial.panel")
            .unwrap()
            .policy_type = PolicyType::Bind;
        let commands = ziti_commands(&current, &target);
        assert_eq!(
            commands,
            [
                args(&["ziti", "edge", "delete", "service-policy", "dial.panel"]),
                args(&[
                    "ziti",
                    "edge",
                    "create",
                    "service-policy",
                    "dial.panel",
                    "Bind",
                    "--semantic",
                    "AnyOf",
                    "--identity-roles",
                    "#admin",
                    "--service-roles",
                    "@celliary.panel"
                ]),
            ]
        );
    }
}
