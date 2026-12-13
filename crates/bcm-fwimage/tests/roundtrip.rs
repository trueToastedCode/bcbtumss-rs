//! Round-trip against the real Broadcom image (set BCM_HEX to its path).

use bcm_fwimage::*;

#[test]
fn broadcom_image_roundtrip() {
    let Ok(path) = std::env::var("BCM_HEX") else {
        eprintln!("BCM_HEX not set, skipping");
        return;
    };
    let hex = std::fs::read(&path).unwrap();
    let orig_ram = ram_from_commands(&bcm_patchram::write_ram_commands(&hex).unwrap());

    let img = FwImage::parse_hex(&hex).unwrap();
    let patches: Vec<_> = img.patches().collect();
    eprintln!(
        "{} entries ({} patches), {} blobs, name {:?}",
        img.entries.len(),
        patches.len(),
        img.blobs.len(),
        img.device_name()
    );
    assert_eq!(patches.len(), 118);
    assert_eq!(img.device_name().as_deref(), Some("Broadcom Bluetooth Device"));

    // model -> RAM is identical to the original RAM
    assert_eq!(img.to_ram(), orig_ram);

    // model -> hex -> model is identical
    let hex2 = img.to_hex(0xF0);
    let img2 = FwImage::parse_hex(hex2.as_bytes()).unwrap();
    assert_eq!(img2, img);

    // every patch with code is a BL/B.W into its own code
    for p in &patches {
        if !p.code.is_empty() {
            let b = p.branch_target().expect("branch");
            assert_eq!(b.target, p.code_addr, "slot {}", p.slot);
        }
    }
}
