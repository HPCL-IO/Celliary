use crate::cellmap::{Section, SignedSection, VoterSig};
use crate::handoff::FeedRecord;
use crate::ids::{AppRef, UnitRef};
use crate::names::Holder;
use crate::relocation::{Fence, Incoming, Relocation};
use celliary_core::{CellId, Entry};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub mod call {
    pub const FENCE: &str = "fence";
    pub const UNFENCE: &str = "unfence";
    pub const OFFER: &str = "offer";
    pub const RSTATUS: &str = "rstatus";
    pub const CANCEL: &str = "cancel";
    pub const BUNDLE: &str = "bundle";
    pub const IMPORTED: &str = "imported";
    pub const RGET: &str = "rget";
    pub const ABORT: &str = "abort";
    pub const DELIVER: &str = "deliver";
    pub const HSTATUS: &str = "hstatus";
    pub const PULL: &str = "pull";
    pub const ACK: &str = "ack";
    pub const CLAIM: &str = "claim";
    pub const RELEASE: &str = "release";
    pub const SECTION: &str = "section";
    pub const SIGN: &str = "sign";
    pub const PROOFS: &str = "proofs";
    pub const QUEUES: &str = "queues";
    pub const RELOCATE: &str = "relocate";
    pub const FAILOVER: &str = "failover";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteUnit {
    pub app: AppRef,
    pub unit: UnitRef,
    pub to: Option<CellId>,
    #[serde(default)]
    pub force: bool,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Remote {
    Ok { value: serde_json::Value },
    Error { code: String, message: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FenceReq {
    pub fence: Fence,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnfenceReq {
    pub app: AppRef,
    pub unit: UnitRef,
    pub relocation: String,
    pub moved_to: Option<CellId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferReq {
    pub incoming: Incoming,
    pub bundle: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum OfferReply {
    Accepted,
    Active,
    Cancelled,
    Refused { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdReq {
    pub id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RStatus {
    Importing,
    Active,
    Cancelled,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleReq {
    pub id: String,
    pub bundle: String,
    pub digest: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum BundleReply {
    Stored,
    WrongState { state: String },
    BadDigest,
    TooLarge { limit: usize },
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum RGetReply {
    Found { relocation: Box<Relocation> },
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliverReply {
    pub accepted_upto: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullReq {
    pub app: AppRef,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PullReply {
    pub items: Vec<FeedRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckReq {
    pub app: AppRef,
    pub ids: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckReply {
    pub acked: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimReq {
    pub app: AppRef,
    pub space: String,
    pub name: String,
    pub unit: UnitRef,
    pub cell: CellId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum ClaimReply {
    Granted,
    AlreadyYours,
    Taken { holder: Holder },
    NotController,
    Failed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum ReleaseReply {
    Released,
    Absent,
    NotHolder { holder: Holder },
    NotController,
    Failed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionReq {
    pub cell: CellId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SectionReply {
    pub section: Option<SignedSection>,
    pub proof: Option<Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignReq {
    pub section: Section,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignReply {
    pub signature: Option<VoterSig>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProofsReply {
    pub proofs: BTreeMap<CellId, Entry>,
}
