//! Two replicas edit, exchange and converge; secrets stay put; schedules run on their owner.

#![allow(clippy::unwrap_used)]

use navak_remote::sync::{MAX_DRIFT, Stamp};
use navak_remote::{MachineId, Replica, SyncEntry, SyncError};
use serde_json::{Value, json};

fn pair() -> (Replica, Replica) {
    (
        Replica::new(MachineId("desk".into())),
        Replica::new(MachineId("laptop".into())),
    )
}

fn exchange(a: &mut Replica, b: &mut Replica, now: u64) {
    let from_a = a.export();
    let from_b = b.export();
    b.merge(from_a, now);
    a.merge(from_b, now);
}

fn snapshot(r: &Replica) -> Vec<(String, Option<Value>)> {
    r.export().into_iter().map(|e| (e.key, e.value)).collect()
}

#[test]
fn edits_on_both_machines_should_converge() {
    let (mut a, mut b) = pair();
    a.set("ui.theme", json!("dark"), 1_000).unwrap();
    b.set("ui.theme", json!("light"), 2_000).unwrap();
    a.set("agents.claude.model", json!("opus"), 1_500).unwrap();
    b.set("ui.font_size", json!(14), 1_200).unwrap();
    exchange(&mut a, &mut b, 3_000);

    assert_eq!(snapshot(&a), snapshot(&b));
    assert_eq!(a.get("ui.theme"), Some(&json!("light")));
    assert_eq!(b.get("agents.claude.model"), Some(&json!("opus")));
    assert_eq!(a.get("ui.font_size"), Some(&json!(14)));
}

#[test]
fn the_same_millisecond_should_break_ties_the_same_way_on_both_sides() {
    let (mut a, mut b) = pair();
    a.set("ui.theme", json!("dark"), 5_000).unwrap();
    b.set("ui.theme", json!("light"), 5_000).unwrap();
    exchange(&mut a, &mut b, 5_000);
    assert_eq!(a.get("ui.theme"), b.get("ui.theme"));
    // "laptop" sorts after "desk".
    assert_eq!(a.get("ui.theme"), Some(&json!("light")));
}

#[test]
fn a_later_delete_should_win_over_an_older_value() {
    let (mut a, mut b) = pair();
    a.set("rules.extra", json!(true), 1_000).unwrap();
    exchange(&mut a, &mut b, 1_000);
    b.delete("rules.extra", 2_000).unwrap();
    exchange(&mut a, &mut b, 2_000);
    assert_eq!(a.get("rules.extra"), None);
    assert_eq!(snapshot(&a), snapshot(&b));
}

#[test]
fn a_write_after_a_sync_should_beat_the_synced_value_even_with_a_slow_clock() {
    let (mut a, mut b) = pair();
    // The laptop's clock is far ahead (within the allowed drift).
    b.set("ui.theme", json!("light"), 100_000).unwrap();
    exchange(&mut a, &mut b, 1_000);
    // The desk edits after seeing it; its own clock still says 1 000, but the hybrid clock
    // has moved past the laptop's stamp, so the newer edit wins.
    a.set("ui.theme", json!("dark"), 1_001).unwrap();
    exchange(&mut a, &mut b, 1_002);
    assert_eq!(b.get("ui.theme"), Some(&json!("dark")));
}

#[test]
fn secrets_should_never_sync() {
    let (mut a, mut b) = pair();
    assert_eq!(
        a.set("mcp.secret.GITHUB_TOKEN", json!("x"), 1).unwrap_err(),
        SyncError::NotSyncable("mcp.secret.GITHUB_TOKEN".into())
    );
    assert!(a.set("providers.openai.api_key", json!("x"), 1).is_err());
    assert!(a.set("remote.listener.enabled", json!(true), 1).is_err());
    a.set("ui.theme", json!("dark"), 1).unwrap();
    assert!(a.export().iter().all(|e| e.key == "ui.theme"));

    // A peer that sends secret keys anyway has them dropped.
    let hostile = vec![
        SyncEntry {
            key: "telegram.bot_token".into(),
            value: Some(json!("123:abc")),
            stamp: Stamp {
                wall: 10,
                counter: 0,
                machine: MachineId("evil".into()),
            },
        },
        SyncEntry {
            key: "ui.theme".into(),
            value: Some(json!("light")),
            stamp: Stamp {
                wall: 10,
                counter: 0,
                machine: MachineId("evil".into()),
            },
        },
    ];
    let report = b.merge(hostile, 20);
    assert_eq!(report.refused, 1);
    assert_eq!(report.applied, ["ui.theme"]);
    assert_eq!(b.get("telegram.bot_token"), None);
    assert!(b.export().iter().all(|e| e.key != "telegram.bot_token"));
}

#[test]
fn a_stamp_far_in_the_future_should_be_ignored() {
    let (_, mut b) = pair();
    let report = b.merge(
        vec![SyncEntry {
            key: "ui.theme".into(),
            value: Some(json!("dark")),
            stamp: Stamp {
                wall: 1_000 + MAX_DRIFT + 1,
                counter: 0,
                machine: MachineId("broken-clock".into()),
            },
        }],
        1_000,
    );
    assert_eq!(report.from_the_future, 1);
    assert_eq!(b.get("ui.theme"), None);
}

#[test]
fn a_schedule_should_run_only_on_its_owner() {
    let (mut a, mut b) = pair();
    a.own_schedule("nightly", 1_000).unwrap();
    exchange(&mut a, &mut b, 1_000);
    assert!(a.runs_schedule_here("nightly"));
    assert!(!b.runs_schedule_here("nightly"));
    assert_eq!(b.schedule_owner("nightly"), Some(MachineId("desk".into())));

    // Moving it to the laptop moves the run there, and only there.
    b.own_schedule("nightly", 2_000).unwrap();
    exchange(&mut a, &mut b, 2_000);
    assert!(!a.runs_schedule_here("nightly"));
    assert!(b.runs_schedule_here("nightly"));

    // A schedule without an owner runs nowhere.
    assert!(!a.runs_schedule_here("unknown") && !b.runs_schedule_here("unknown"));
}

#[test]
fn a_restored_replica_should_not_reuse_old_stamps() {
    let (mut a, _) = pair();
    a.set("ui.theme", json!("dark"), 9_000).unwrap();
    let saved = a.export();
    let mut restored = Replica::restore(MachineId("desk".into()), saved.clone());
    restored.set("ui.theme", json!("light"), 1).unwrap();
    let new = restored.export();
    assert!(new[0].stamp > saved[0].stamp);
}

fn saved_theme(machine: MachineId, wall: u64, counter: u32) -> Replica {
    let entry = SyncEntry {
        key: "ui.theme".into(),
        value: Some(json!("system")),
        stamp: Stamp {
            wall,
            counter,
            machine: machine.clone(),
        },
    };
    Replica::restore(machine, vec![entry])
}

#[test]
fn an_edit_after_receiving_a_full_counter_should_win_on_both_machines() {
    let (mut desk, laptop) = pair();
    let mut laptop = saved_theme(laptop.machine().clone(), 1_000, u32::MAX - 1);
    laptop.set("ui.theme", json!("light"), 1_000).unwrap();
    let last = laptop.export();
    assert_eq!(last[0].stamp.counter, u32::MAX);
    desk.merge(last.clone(), 1_000);

    desk.set("ui.theme", json!("dark"), 999).unwrap();
    assert!(desk.export()[0].stamp > last[0].stamp);
    exchange(&mut desk, &mut laptop, 1_000);
    assert_eq!(laptop.get("ui.theme"), Some(&json!("dark")));
    assert_eq!(desk.export(), laptop.export());
}

#[test]
fn an_exhausted_clock_keeps_the_last_write_and_refuses_to_reuse_its_stamp() {
    let (desk, mut laptop) = pair();
    let mut desk = saved_theme(desk.machine().clone(), u64::MAX, u32::MAX - 1);
    desk.set("ui.theme", json!("dark"), u64::MAX).unwrap();
    let last = desk.export();
    assert_eq!(last[0].stamp.counter, u32::MAX);
    assert_eq!(desk.delete("ui.theme", 0), Err(SyncError::ClockExhausted));
    assert_eq!(desk.export(), last);

    laptop.merge(last.clone(), u64::MAX);
    assert_eq!(
        laptop.set("ui.theme", json!("light"), u64::MAX),
        Err(SyncError::ClockExhausted)
    );
    assert_eq!(laptop.export(), last);
}
