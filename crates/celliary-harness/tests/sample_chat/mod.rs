use async_trait::async_trait;
use celliary_sdk::client::{Change, Client, ClientError, Handler, Import, LostName, LostUnit};
use celliary_sdk::core::FeedOut;
use celliary_sdk::ids::{Recipient, UnitRef};
use celliary_sdk::merge::{self, MergeRule, rejoin, unite_by_id};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Msg {
    pub id: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Branch {
    pub id: String,
    pub followers: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Room {
    pub messages: Vec<Msg>,
    pub branch: Branch,
    pub rejoin: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum RoomChange {
    Msg(Msg),
    Branch(Branch),
}

pub struct RoomRule;

impl MergeRule for RoomRule {
    type State = Room;
    type Change = RoomChange;

    fn op(&self, c: &RoomChange) -> String {
        match c {
            RoomChange::Msg(m) => format!("msg/{}", m.id),
            RoomChange::Branch(b) => format!("branch/{}", b.id),
        }
    }

    fn divergent(&self, room: &Room, _lost_epoch: u64) -> Vec<RoomChange> {
        room.messages
            .iter()
            .cloned()
            .map(RoomChange::Msg)
            .chain([RoomChange::Branch(room.branch.clone())])
            .collect()
    }

    fn merge(&self, room: &mut Room, c: RoomChange) {
        match c {
            RoomChange::Msg(m) => {
                unite_by_id(&mut room.messages, [m], |m| m.id.clone());
            }
            RoomChange::Branch(b) => {
                if b.id != room.branch.id {
                    for who in rejoin(&room.branch.followers, &b.followers) {
                        if !room.rejoin.contains(&who) {
                            room.rejoin.push(who);
                        }
                    }
                }
            }
        }
    }
}

pub struct ChatApp {
    pub cell: String,
    pub client: Client,
    pub rooms: Mutex<BTreeMap<String, (u64, Room)>>,
    pub notices: Mutex<Vec<String>>,
    pub log: Mutex<Vec<String>>,
}

pub fn room(id: &str) -> UnitRef {
    UnitRef::new("room", id).unwrap()
}

pub fn account(id: &str) -> UnitRef {
    UnitRef::new("account", id).unwrap()
}

impl ChatApp {
    pub fn new(cell: &str, client: Client) -> Arc<Self> {
        Arc::new(Self {
            cell: cell.to_string(),
            client,
            rooms: Mutex::new(BTreeMap::new()),
            notices: Mutex::new(Vec::new()),
            log: Mutex::new(Vec::new()),
        })
    }

    pub fn worker(self: &Arc<Self>) -> celliary_sdk::client::Worker {
        celliary_sdk::client::Worker::new(self.client.clone())
            .kind("room", self.clone())
            .kind("account", self.clone())
            .cell_handler(self.clone())
    }

    pub async fn create_room(&self, id: &str, followers: &[&str]) -> Result<u64, ClientError> {
        let info = self.client.create(&room(id)).await?;
        let epoch = info.home.map(|h| h.epoch).unwrap_or(0);
        self.rooms.lock().insert(
            id.to_string(),
            (
                epoch,
                Room {
                    branch: Branch {
                        id: format!("{}-{epoch}", self.cell),
                        followers: followers.iter().map(|s| s.to_string()).collect(),
                    },
                    ..Room::default()
                },
            ),
        );
        Ok(epoch)
    }

    pub async fn adopt(
        &self,
        id: &str,
        snapshot: Room,
        followers: &[&str],
    ) -> Result<u64, ClientError> {
        let info = self.client.unit(&room(id)).await?;
        let epoch = info.home.map(|h| h.epoch).unwrap_or(0);
        let mut r = snapshot;
        r.branch = Branch {
            id: format!("{}-{epoch}", self.cell),
            followers: followers.iter().map(|s| s.to_string()).collect(),
        };
        self.rooms.lock().insert(id.to_string(), (epoch, r));
        Ok(epoch)
    }

    pub fn messages(&self, id: &str) -> Vec<String> {
        self.rooms
            .lock()
            .get(id)
            .map(|(_, r)| r.messages.iter().map(|m| m.id.clone()).collect())
            .unwrap_or_default()
    }

    pub fn holds(&self, id: &str) -> Option<u64> {
        self.rooms.lock().get(id).map(|(e, _)| *e)
    }

    pub async fn post(
        &self,
        id: &str,
        msg_id: &str,
        text: &str,
    ) -> Result<&'static str, ClientError> {
        let msg = Msg {
            id: msg_id.to_string(),
            text: text.to_string(),
        };
        if let Some(epoch) = self.holds(id) {
            match self.client.guard(&room(id), epoch).await {
                Ok(_) => {
                    if let Some((_, r)) = self.rooms.lock().get_mut(id) {
                        unite_by_id(&mut r.messages, [msg], |m| m.id.clone());
                    }
                    return Ok("local");
                }
                Err(ClientError::Moved { .. }) => {
                    self.rooms.lock().remove(id);
                }
                Err(e) => return Err(e),
            }
        }
        self.client
            .handoff(
                &Recipient::Unit(room(id)),
                &format!("msg/{msg_id}"),
                json!(msg),
            )
            .await?;
        Ok("handed off")
    }
}

#[async_trait]
impl Handler for ChatApp {
    async fn export(&self, unit: &UnitRef, epoch: u64) -> Result<Vec<u8>, String> {
        let rooms = self.rooms.lock();
        let (_, r) = rooms
            .get(&unit.unit)
            .ok_or_else(|| format!("{} does not hold {}", self.cell, unit.unit))?;
        self.log
            .lock()
            .push(format!("export {} at {epoch}", unit.unit));
        serde_json::to_vec(r).map_err(|e| e.to_string())
    }

    async fn import(&self, import: &Import, bundle: &[u8]) -> Result<(), String> {
        let r: Room = serde_json::from_slice(bundle).map_err(|e| e.to_string())?;
        self.log
            .lock()
            .push(format!("import {} at {}", import.unit.unit, import.epoch));
        self.rooms
            .lock()
            .insert(import.unit.unit.clone(), (import.epoch, r));
        Ok(())
    }

    async fn discard(&self, unit: &UnitRef, upto_epoch: u64) -> Result<(), String> {
        let mut rooms = self.rooms.lock();
        if rooms.get(&unit.unit).is_some_and(|(e, _)| *e <= upto_epoch) {
            rooms.remove(&unit.unit);
            self.log.lock().push(format!("discard {}", unit.unit));
        }
        Ok(())
    }

    async fn receive(&self, item: &FeedOut) -> Result<(), String> {
        let Recipient::Unit(u) = &item.recipient else {
            self.log.lock().push(format!("cell item {}", item.op));
            return Ok(());
        };
        let msg: Msg = serde_json::from_value(item.body.clone()).map_err(|e| e.to_string())?;
        let mut rooms = self.rooms.lock();
        let (_, r) = rooms
            .get_mut(&u.unit)
            .ok_or_else(|| format!("{} does not hold {} yet", self.cell, u.unit))?;
        unite_by_id(&mut r.messages, [msg], |m| m.id.clone());
        Ok(())
    }

    async fn diverged(&self, lost: &LostUnit) -> Result<Vec<Change>, String> {
        self.log.lock().push(format!(
            "lost {} at {} to {}",
            lost.unit.unit, lost.lost_epoch, lost.home.cell
        ));
        let rooms = self.rooms.lock();
        Ok(match rooms.get(&lost.unit.unit) {
            Some((e, r)) if *e <= lost.lost_epoch => merge::changes(&RoomRule, r, lost.lost_epoch),
            _ => Vec::new(),
        })
    }

    async fn merge(&self, item: &FeedOut) -> Result<(), String> {
        let Recipient::Unit(u) = &item.recipient else {
            return Ok(());
        };
        let mut rooms = self.rooms.lock();
        let (_, r) = rooms
            .get_mut(&u.unit)
            .ok_or_else(|| format!("{} does not hold {} yet", self.cell, u.unit))?;
        merge::apply(&RoomRule, r, &item.body)
    }

    async fn name_lost(&self, lost: &LostName) -> Result<(), String> {
        self.notices.lock().push(format!(
            "{} lost {}/{} to {}",
            lost.unit.unit, lost.space, lost.name, lost.winner.unit
        ));
        Ok(())
    }
}
