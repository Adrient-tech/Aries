//! End-to-end check against a live server:
//!   cargo run -p aries-sync --example live -- [server]
//! Creates a throwaway chain, joins two devices, syncs, conflicts, uploads a
//! blob, removes a device, then deletes the chain.

use aries_sync::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = std::env::args().nth(1).unwrap_or_else(|| DEFAULT_SERVER.to_owned());
    let code = SyncCode::generate();
    println!("chain words: {} words", code.words().split(' ').count());

    let a = SyncClient::new(&server, ChainKeys::derive(&code), new_device_id())?;
    println!("ping: {}", a.ping()?);
    let info = |n: &str| DeviceInfo { name: n.into(), platform: "Linux".into(), app_version: "0.1.0".into() };
    let st = a.register(&info("Test laptop"))?;
    println!("registered chain {} devices={}", &st.chain[..12], st.devices.len());

    // Second device joins with the QR payload.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
    let joined = SyncCode::from_qr_payload(&code.qr_payload(now), now)?;
    let b = SyncClient::new(&server, ChainKeys::derive(&joined), new_device_id())?;
    let st = b.register(&info("Test phone"))?;
    assert_eq!(st.devices.len(), 2);

    let k = a.keys();
    let key = k.record_key("bookmarks", "https://adrient.com/");
    let sealed = k.seal("bookmarks", &key, br#"{"title":"Adrient","url":"https://adrient.com/"}"#)?;
    let put = a.put(&[Upload { collection: "bookmarks".into(), key: key.clone(), ciphertext: Some(sealed), base_version: Some(0) }])?;
    println!("put: version {} applied {}", put.version, put.applied.len());

    let ch = b.changes(0, 100, None)?;
    let rec = &ch.records[0];
    let plain = b.keys().open(&rec.collection, &rec.key, &rec.ciphertext().unwrap())?;
    println!("device B read: {}", String::from_utf8_lossy(&plain));

    // Stale write is refused.
    let stale = b.put(&[Upload { collection: "bookmarks".into(), key: key.clone(), ciphertext: Some(b.keys().seal("bookmarks", &key, b"x")?), base_version: Some(0) }])?;
    println!("conflicts on stale write: {}", stale.conflicts.len());
    assert_eq!(stale.conflicts.len(), 1);

    // Large record through the blob endpoint (300 KB).
    let big = vec![7u8; 300 * 1024];
    let bkey = k.record_key("files", "wallpaper.webp");
    let sealed = k.seal("files", &bkey, &big)?;
    a.put_blob("files", &bkey, &sealed, None)?;
    let back = b.get_blob("files", &bkey)?;
    assert_eq!(&*b.keys().open("files", &bkey, &back)?, big.as_slice());
    println!("blob round trip ok ({} bytes)", back.len());

    // Delete, then device removal.
    a.put(&[Upload { collection: "bookmarks".into(), key: key.clone(), ciphertext: None, base_version: None }])?;
    println!("removed B: {}", a.remove_device(b.device_id())?);
    match b.status() {
        Err(SyncError::Server { code, .. }) => println!("B after removal: {code}"),
        other => panic!("removed device still works: {other:?}"),
    }

    // Wrong code cannot touch the chain.
    let intruder = SyncClient::new(&server, ChainKeys::derive(&SyncCode::generate()), new_device_id())?;
    println!("intruder status: {:?}", intruder.status().err().map(|e| e.to_string()));

    let st = a.status()?;
    println!("status: records={} bytes={} quota={}", st.records, st.bytes_used, st.quota_bytes);
    a.destroy_chain()?;
    println!("chain deleted");
    Ok(())
}
