use celliary_sdk::cellmap::{CellMap, EntryChooser, Pins, probe_tcp, verify};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(map_file), Some(root)) = (args.next(), args.next()) else {
        eprintln!("usage: device_entry <cellmap.json> <root public key> [port]");
        std::process::exit(2);
    };
    let port: u16 = args.next().map(|p| p.parse()).transpose()?.unwrap_or(443);
    let map: CellMap = serde_json::from_str(&std::fs::read_to_string(map_file)?)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let mut pins = Pins::default();
    let trusted = verify(&map, &root, &mut pins, now)?;
    for c in &trusted.cells {
        match &c.problem {
            Some(p) => println!("{} ({}): not used: {p}", c.cell, c.city),
            None => println!("{} ({}): {} entry servers", c.cell, c.city, c.entries.len()),
        }
    }
    let mut chooser = EntryChooser::new();
    chooser
        .measure(&trusted, now, |e| async move {
            probe_tcp(&e.address, port, Duration::from_secs(2)).await
        })
        .await;
    match chooser.choose(&trusted, now) {
        Some(e) => println!(
            "entry: {} in {} ({:.1} ms)",
            e.address,
            e.cell,
            chooser.rtt_ms(&e.address).unwrap_or(f64::NAN)
        ),
        None => println!("no entry server answered"),
    }
    Ok(())
}
