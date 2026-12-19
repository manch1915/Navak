use crate::common::TestEnv;
use navak_remote::{Device, DeviceId, DeviceKey, DeviceStore, Scopes, TokenHash};

#[tokio::test]
async fn local_device_requests_revoke_only_the_selected_public_id()
-> Result<(), Box<dyn std::error::Error>> {
    let mut env = TestEnv::new("paired-devices");
    let database = env.db_path();
    std::fs::create_dir_all(database.parent().unwrap())?;
    let store = navak_store::Store::open(&database)?;
    let ids = [format!("{:032x}", 1), format!("{:032x}", 2)];
    for (i, id) in ids.iter().enumerate() {
        store.insert(Device {
            id: DeviceId::parse(id).unwrap(),
            name: "Same name".into(),
            key: DeviceKey::from_bytes(&[3; 32]).unwrap(),
            token_hash: TokenHash::of(&format!("fixture-{i}")),
            scopes: Scopes::all(),
            created_at: 100,
            last_seen_at: 100,
            revoked_at: None,
        })?;
    }
    drop(store);
    env.start_engine().await;
    let client = env.client().await;
    let before = client.devices_list(None).await?;
    assert_eq!(before.devices.len(), 2);
    assert!(
        before
            .devices
            .iter()
            .all(|device| device.revoked_at.is_none())
    );
    assert!(client.devices_revoke(&ids[1]).await?.revoked);
    assert!(!client.devices_revoke(&ids[1]).await?.revoked);
    let after = env.client().await.devices_list(None).await?;
    assert_eq!(after.devices.len(), 2);
    assert_eq!(after.devices[0].id, ids[0]);
    assert!(after.devices[0].revoked_at.is_none());
    assert_eq!(after.devices[1].id, ids[1]);
    assert!(after.devices[1].revoked_at.is_some());
    Ok(())
}
