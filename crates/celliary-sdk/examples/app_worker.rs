use async_trait::async_trait;
use celliary_sdk::client::{Client, ClientError, Handler, Import};
use celliary_sdk::core::FeedOut;
use celliary_sdk::ids::{Recipient, UnitRef};
use parking_lot::Mutex;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

#[derive(Default)]
struct Notes {
    units: Mutex<BTreeMap<String, (u64, Vec<String>)>>,
}

#[async_trait]
impl Handler for Notes {
    async fn export(&self, unit: &UnitRef, _epoch: u64) -> Result<Vec<u8>, String> {
        let units = self.units.lock();
        let (_, notes) = units.get(&unit.unit).ok_or("not held here")?;
        serde_json::to_vec(notes).map_err(|e| e.to_string())
    }

    async fn import(&self, import: &Import, bundle: &[u8]) -> Result<(), String> {
        let notes: Vec<String> = serde_json::from_slice(bundle).map_err(|e| e.to_string())?;
        self.units
            .lock()
            .insert(import.unit.unit.clone(), (import.epoch, notes));
        Ok(())
    }

    async fn discard(&self, unit: &UnitRef, upto_epoch: u64) -> Result<(), String> {
        let mut units = self.units.lock();
        if units.get(&unit.unit).is_some_and(|(e, _)| *e <= upto_epoch) {
            units.remove(&unit.unit);
        }
        Ok(())
    }

    async fn receive(&self, item: &FeedOut) -> Result<(), String> {
        let Recipient::Unit(u) = &item.recipient else {
            return Ok(());
        };
        let mut units = self.units.lock();
        let (_, notes) = units.get_mut(&u.unit).ok_or("not imported yet")?;
        notes.push(item.body["text"].as_str().unwrap_or_default().to_string());
        Ok(())
    }
}

async fn write(
    client: &Client,
    notes: &Notes,
    unit: &UnitRef,
    text: &str,
) -> Result<(), ClientError> {
    let held = notes.units.lock().get(&unit.unit).map(|(e, _)| *e);
    if let Some(epoch) = held {
        match client.guard(unit, epoch).await {
            Ok(_) => {
                if let Some((_, list)) = notes.units.lock().get_mut(&unit.unit) {
                    list.push(text.to_string());
                }
                return Ok(());
            }
            Err(ClientError::Moved { .. }) => {
                notes.units.lock().remove(&unit.unit);
            }
            Err(e) => return Err(e),
        }
    }
    let op = format!("note/{}", uuid::Uuid::now_v7().simple());
    client
        .handoff(&Recipient::Unit(unit.clone()), &op, json!({ "text": text }))
        .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::from_env()?;
    let me = client.whoami().await?;
    println!(
        "{}/{} in cell {} via {}",
        me.level, me.app, me.cell, me.server
    );
    let notes = Arc::new(Notes::default());
    let unit = UnitRef::new("notebook", format!("{}-demo", me.cell))?;
    match client.create(&unit).await {
        Ok(info) => {
            let epoch = info.home.map(|h| h.epoch).unwrap_or(0);
            notes
                .units
                .lock()
                .insert(unit.unit.clone(), (epoch, Vec::new()));
        }
        Err(ClientError::Exists { home }) => println!("{} already lives in {}", unit, home.cell),
        Err(e) => return Err(e.into()),
    }
    write(&client, &notes, &unit, "hello from the example").await?;
    let worker = celliary_sdk::client::Worker::new(client.clone()).kind("notebook", notes.clone());
    loop {
        match worker.step().await {
            Ok(r) if !r.failed.is_empty() => eprintln!("failed: {:?}", r.failed),
            Ok(_) => {}
            Err(e) if e.retryable() => eprintln!("agent busy: {e}"),
            Err(e) => return Err(e.into()),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
