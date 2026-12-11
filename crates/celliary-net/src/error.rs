use celliary_core::{LevelId, ServerId};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NetError {
    #[error("level {0} does not exist")]
    UnknownLevel(LevelId),
    #[error("server {0} is not a member of the comb")]
    UnknownServer(ServerId),
    #[error("component name {0:?} is not a valid id")]
    InvalidComponent(String),
    #[error("service {0} is placed twice")]
    DuplicateService(String),
    #[error("service {0} has no ports")]
    NoPorts(String),
    #[error("invalid WireGuard key")]
    InvalidKey,
    #[error("invalid WireGuard endpoint host {0:?}")]
    InvalidEndpoint(String),
    #[error("a tunnel needs two different servers, got {0} twice")]
    SelfTunnel(ServerId),
    #[error("the tunnel network 10.77.0.0/16 is full")]
    TunnelSpaceFull,
    #[error("server {0} has no free WireGuard port")]
    TunnelPortsFull(ServerId),
    #[error("server {0} is not an end of this tunnel")]
    NotTunnelEnd(ServerId),
    #[error("invalid tunnel book: {0}")]
    InvalidTunnelBook(String),
    #[error("server {server} has address {address:?}, which is not an IP address")]
    NotAnIp { server: ServerId, address: String },
    #[error("sealed answer: {0}")]
    Seal(String),
    #[error("OpenZiti: {0}")]
    Ziti(String),
    #[error("invalid Envoy route {name:?}: {reason}")]
    InvalidRoute { name: String, reason: String },
}
