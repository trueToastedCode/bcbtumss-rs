//! `bcmtool le-watch [secs]`: run a Windows BluetoothLEAdvertisementWatcher
//! (active scanning, no filter) and summarise what arrives. Checks that
//! LE discovery still works with the firmware's MSFT advertisement
//! filtering (Windows enables Set_Advertisement_Filter_Enable at start).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher, BluetoothLEScanningMode,
};
use windows::Foundation::TypedEventHandler;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

#[derive(Default)]
struct Seen {
    count: u32,
    rssi: i16,
    name: String,
}

pub fn run(secs: u64) -> Result<(), String> {
    let e = |e: windows::core::Error| e.to_string();
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let seen: Arc<Mutex<BTreeMap<u64, Seen>>> = Arc::default();
    let w = BluetoothLEAdvertisementWatcher::new().map_err(e)?;
    w.SetScanningMode(BluetoothLEScanningMode::Active).map_err(e)?;
    let s2 = seen.clone();
    w.Received(&TypedEventHandler::new(
        move |_: &Option<BluetoothLEAdvertisementWatcher>, a: &Option<BluetoothLEAdvertisementReceivedEventArgs>| {
            if let Some(a) = a {
                let addr = a.BluetoothAddress()?;
                let rssi = a.RawSignalStrengthInDBm()?;
                let name = a.Advertisement()?.LocalName().map(|h| h.to_string()).unwrap_or_default();
                let mut m = s2.lock().unwrap();
                let s = m.entry(addr).or_default();
                s.count += 1;
                s.rssi = rssi;
                if !name.is_empty() {
                    s.name = name;
                }
            }
            Ok(())
        },
    ))
    .map_err(e)?;
    w.Start().map_err(e)?;
    std::thread::sleep(Duration::from_secs(secs));
    let status = w.Status().map_err(e)?;
    w.Stop().map_err(e)?;
    let m = seen.lock().unwrap();
    let total: u32 = m.values().map(|s| s.count).sum();
    println!("watcher status {:?}: {} advertisements from {} devices in {} s", status.0, total, m.len(), secs);
    for (a, s) in m.iter() {
        println!("  {:012X}  {:>4} dBm  x{:<4} {}", a, s.rssi, s.count, s.name);
    }
    Ok(())
}
