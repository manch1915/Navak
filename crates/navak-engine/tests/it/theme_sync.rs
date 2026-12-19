//! Two independent installations exchange only their saved theme on owner IPC.

use crate::common::TestEnv;
use navak_core::appearance::UiTheme;
use navak_ipc::ThemeExchange;
use navak_remote::{
    Clock as _, SystemClock,
    theme::{LookEdit, appearance_path, edit},
};
use serde_json::{Value, json};

#[tokio::test]
async fn two_offline_edits_converge_and_keep_their_stamp_across_restart()
-> Result<(), Box<dyn std::error::Error>> {
    let mut left = TestEnv::new("theme-a");
    let mut right = TestEnv::new("theme-b");
    left.signed_in_test_profiles();
    right.signed_in_test_profiles();
    let path_a = appearance_path(&left.home().join("data"));
    let path_b = appearance_path(&right.home().join("data"));
    std::fs::create_dir_all(path_a.parent().unwrap())?;
    std::fs::write(
        &path_a,
        serde_json::to_vec(&json!({
            "version": 1, "accent": "rose", "private_future_field": "fixture-canary"
        }))?,
    )?;
    let at = SystemClock.now();
    edit(
        &path_a,
        LookEdit {
            theme: Some(UiTheme::Light),
            ..Default::default()
        },
        at,
    )?;
    edit(
        &path_b,
        LookEdit {
            theme: Some(UiTheme::Dark),
            ..Default::default()
        },
        at,
    )?;
    let first = left.start_engine().await;
    right.start_engine().await;
    let a = left.client().await;
    let b = right.client().await;
    let a1 = a.sync_theme(Default::default()).await?.current.unwrap();
    let b1 = b.sync_theme(Default::default()).await?.current.unwrap();
    assert_ne!(a1.stamp.machine, b1.stamp.machine);
    assert_eq!(a1.stamp.wall, b1.stamp.wall);
    let winner = [a1, b1].into_iter().max_by_key(|r| r.stamp).unwrap();
    let exchange = |incoming| ThemeExchange {
        incoming: Some(incoming),
    };
    assert_eq!(a.sync_theme(exchange(b1)).await?.current, Some(winner));
    assert_eq!(b.sync_theme(exchange(a1)).await?.current, Some(winner));

    // Another local choice follows the imported clock even after a wall clock rollback.
    edit(
        &path_a,
        LookEdit {
            theme: Some(UiTheme::System),
            ..Default::default()
        },
        at - 1,
    )?;
    let latest = a.sync_theme(exchange(b1)).await?.current.unwrap();
    assert_eq!(latest.theme, UiTheme::System);
    assert!(latest.stamp > winner.stamp);
    let response = b.sync_theme(exchange(latest)).await?;
    assert_eq!(response.current, Some(latest));
    assert_eq!(
        serde_json::to_value(response)?,
        json!({"current":{
            "theme":"system","stamp":{"wall":latest.stamp.wall,"counter":latest.stamp.counter,
            "machine":a1.stamp.machine}
        }})
    );
    let local: Value = serde_json::from_slice(&std::fs::read(&path_a)?)?;
    let peer: Value = serde_json::from_slice(&std::fs::read(&path_b)?)?;
    assert_eq!(local["private_future_field"], "fixture-canary");
    assert_eq!(local["accent"], "rose");
    assert!(peer.get("private_future_field").is_none() && peer.get("accent").is_none());

    let before_restart = std::fs::read(&path_a)?;
    drop(a);
    left.kill_engine(first);
    left.start_engine().await;
    let restored = left.client().await.sync_theme(exchange(winner)).await?;
    assert_eq!(restored, response);
    assert_eq!(std::fs::read(&path_a)?, before_restart);
    Ok(())
}
