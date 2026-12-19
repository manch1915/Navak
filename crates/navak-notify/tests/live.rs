//! Shows a real toast. Ignored by default: it changes the screen and writes the
//! AppUserModelID registration. Run with `cargo test -p navak-notify -- --ignored`.

#[test]
#[ignore = "shows a real Windows notification"]
fn notify_should_deliver_a_toast_to_the_action_center() -> Result<(), navak_notify::Error> {
    let key = "live-test-session";
    navak_notify::notify(&navak_notify::Notification {
        title: "Navak live test".to_owned(),
        body: "If you see this, notifications work. <&> \"quotes\"".to_owned(),
        kind: navak_notify::Kind::TurnCompleted,
        session_key: key.to_owned(),
        session_title: "navak-notify".to_owned(),
    })?;
    if cfg!(windows) {
        assert!(navak_notify::is_in_action_center(key)?);
    }
    Ok(())
}
