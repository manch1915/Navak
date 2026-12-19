//! Forward-only schema migrations keyed by `PRAGMA user_version`.
//!
//! Step `i` of [`MIGRATIONS`] brings the schema from version `i` to `i + 1`.
//! Adding a change later means appending one SQL string; existing steps are
//! never edited, because databases in the field have already run them.

use rusqlite::Connection;

use crate::error::{Error, Result};

/// Every schema step, oldest first.
pub(crate) const MIGRATIONS: &[&str] = &[
    // 1: projects, sessions, the message queue and settings.
    r#"
    CREATE TABLE projects (
        id   INTEGER PRIMARY KEY,
        -- Windows paths compare case-insensitively; NOCASE keeps `c:\x` and `C:\x`
        -- from becoming two projects.
        path TEXT NOT NULL UNIQUE COLLATE NOCASE,
        name TEXT NOT NULL
    );

    CREATE TABLE sessions (
        id               TEXT PRIMARY KEY,
        agent            TEXT NOT NULL,
        agent_session_id TEXT,
        project_id       INTEGER NOT NULL REFERENCES projects(id),
        cwd              TEXT NOT NULL,
        title            TEXT NOT NULL,
        state            TEXT NOT NULL,
        class            TEXT NOT NULL,
        origin           TEXT NOT NULL,
        model            TEXT,
        effort           TEXT,
        permission_mode  TEXT,
        transcript_path  TEXT,
        last_error       TEXT,
        created_at       INTEGER NOT NULL,
        last_activity_at INTEGER NOT NULL,
        -- Size and modification time of the transcript when it was last indexed,
        -- so a rescan can skip unchanged files without opening them.
        transcript_mtime INTEGER,
        transcript_size  INTEGER
    );

    -- One row per agent conversation; Navak sessions without an agent id yet are exempt.
    CREATE UNIQUE INDEX sessions_agent_session
        ON sessions(agent, agent_session_id) WHERE agent_session_id IS NOT NULL;
    CREATE INDEX sessions_activity ON sessions(last_activity_at DESC);
    CREATE INDEX sessions_project_activity ON sessions(project_id, last_activity_at DESC);
    -- Crash recovery looks only for sessions that claim a live process.
    CREATE INDEX sessions_live ON sessions(state) WHERE state IN ('waking', 'active', 'idle');

    CREATE TABLE queue_items (
        id         INTEGER PRIMARY KEY,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        position   INTEGER NOT NULL,
        text       TEXT NOT NULL,
        status     TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );

    -- Serves the queued count, "next queued" and the per-session listing.
    CREATE INDEX queue_session_status ON queue_items(session_id, status, position);
    CREATE INDEX queue_sending ON queue_items(status) WHERE status = 'sending';

    CREATE TABLE settings (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    ) WITHOUT ROWID;
    "#,
    // 2: the MCP profile of a session; NULL means the engine's default profile.
    r#"
    ALTER TABLE sessions ADD COLUMN mcp_profile TEXT;
    "#,
    // 3: what the session list needs, and a revision of the list.
    r#"
    ALTER TABLE sessions ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE sessions ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
    -- The user's own title; `title` keeps the automatic one underneath.
    ALTER TABLE sessions ADD COLUMN custom_title TEXT;
    -- Since when the session wants the user, and why; NULL once seen.
    ALTER TABLE sessions ADD COLUMN unread_since INTEGER;
    ALTER TABLE sessions ADD COLUMN unread_reason TEXT;
    -- First line of the last finished answer, for the list row.
    ALTER TABLE sessions ADD COLUMN last_result TEXT;
    -- The list revision of the row's last visible change.
    ALTER TABLE sessions ADD COLUMN list_rev INTEGER NOT NULL DEFAULT 0;

    -- The list pages by (key, id) within a view; ids break ties.
    CREATE INDEX sessions_list_activity ON sessions(archived, last_activity_at DESC, id DESC);
    CREATE INDEX sessions_list_created ON sessions(archived, created_at DESC, id DESC);
    -- The view with the archive orders by creation without the archived column.
    CREATE INDEX sessions_created ON sessions(created_at DESC, id DESC);
    -- Changes since a revision, in revision order.
    CREATE INDEX sessions_list_rev ON sessions(list_rev);

    -- One row: how many times the list has changed. Kept by triggers, so no
    -- writer can forget it, and in the database, so it survives restarts and
    -- a client can tell after reconnecting whether its copy is stale.
    CREATE TABLE list_revision (
        id       INTEGER PRIMARY KEY CHECK (id = 1),
        revision INTEGER NOT NULL
    );
    INSERT INTO list_revision (id, revision) VALUES (1, 0);

    -- The revision at which a session was deleted, so its removal can be
    -- announced in revision order like any other change.
    CREATE TABLE list_tombstones (
        session_id TEXT PRIMARY KEY,
        revision   INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE INDEX list_tombstones_revision ON list_tombstones(revision);

    UPDATE list_revision SET revision = (SELECT COUNT(*) FROM sessions);
    UPDATE sessions SET list_rev = (SELECT revision FROM list_revision);

    CREATE TRIGGER sessions_list_insert AFTER INSERT ON sessions
    BEGIN
        UPDATE list_revision SET revision = revision + 1;
        UPDATE sessions SET list_rev = (SELECT revision FROM list_revision)
         WHERE rowid = NEW.rowid;
        DELETE FROM list_tombstones WHERE session_id = NEW.id;
    END;
    CREATE TRIGGER sessions_list_delete AFTER DELETE ON sessions
    BEGIN
        UPDATE list_revision SET revision = revision + 1;
        INSERT OR REPLACE INTO list_tombstones (session_id, revision)
        SELECT OLD.id, revision FROM list_revision;
    END;
    -- Only what a list row shows: the automatic title while no title of the
    -- user's hides it, the error while the session is failed. The trigger's
    -- own write to `list_rev` does not fire it again (recursive triggers
    -- are off, and `list_rev` is not in the condition).
    CREATE TRIGGER sessions_list_update AFTER UPDATE ON sessions
    WHEN OLD.custom_title IS NOT NEW.custom_title
      OR (NEW.custom_title IS NULL AND OLD.title IS NOT NEW.title)
      OR OLD.state IS NOT NEW.state
      OR (NEW.state = 'failed' AND OLD.last_error IS NOT NEW.last_error)
      OR OLD.last_activity_at IS NOT NEW.last_activity_at
      OR OLD.created_at IS NOT NEW.created_at
      OR OLD.pinned IS NOT NEW.pinned
      OR OLD.archived IS NOT NEW.archived
      OR OLD.unread_since IS NOT NEW.unread_since
      OR OLD.unread_reason IS NOT NEW.unread_reason
      OR OLD.last_result IS NOT NEW.last_result
      OR OLD.project_id IS NOT NEW.project_id
      OR OLD.agent IS NOT NEW.agent
    BEGIN
        UPDATE list_revision SET revision = revision + 1;
        UPDATE sessions SET list_rev = (SELECT revision FROM list_revision)
         WHERE rowid = NEW.rowid;
    END;
    "#,
    // 4: attachments of a message, a JSON array of references; NULL when none.
    "ALTER TABLE queue_items ADD COLUMN attachments TEXT;",
    // 5: how a message is delivered (`after_turn` when NULL, as before), when
    // it was written to the agent and when the agent took it in.
    r#"
    ALTER TABLE queue_items ADD COLUMN delivery TEXT;
    ALTER TABLE queue_items ADD COLUMN delivered_at INTEGER;
    ALTER TABLE queue_items ADD COLUMN taken_at INTEGER;
    "#,
    // 6: the client's own id of a message, so a repeated send finds the first.
    r#"
    ALTER TABLE queue_items ADD COLUMN client_message_id TEXT;
    CREATE INDEX queue_items_client_message
        ON queue_items (session_id, client_message_id)
        WHERE client_message_id IS NOT NULL;
    "#,
    // 7: walks a session's queue newest first, so a listing of recent
    // history stops early instead of reading and sorting all of it.
    "CREATE INDEX queue_session_id ON queue_items(session_id, id);",
    // 8: the account profile a session's agent runs under; NULL means the user's own
    // folders (`default`). A numbered step, not a column added at open: an older engine
    // must refuse the database rather than start such a session under another sign-in.
    "ALTER TABLE sessions ADD COLUMN account TEXT;",
    // 9: account profiles are gone; every session runs under the user's own folders.
    // A session of a profile keeps its row, title, queue and settings. Its agent's
    // conversation stays in the profile's folder, where the user's own sign-in cannot
    // resume it, so the conversation id and transcript are forgotten, as moving a
    // session between profiles did: the next message starts a new conversation. The
    // folders on disk are left alone. The profiles' table goes with them; the limits and
    // scheduled tasks of profiles are dealt with where those tables are made.
    r#"
    UPDATE sessions
       SET agent_session_id = NULL, transcript_path = NULL,
           transcript_mtime = NULL, transcript_size = NULL
     WHERE account IS NOT NULL;
    ALTER TABLE sessions DROP COLUMN account;
    DROP TABLE IF EXISTS account_profiles;
    "#,
    // 10: the custom provider a session runs on; NULL means the built-in provider of its
    // agent (the user's own sign-in). A numbered step, not a column added at open: an
    // older engine must refuse the database rather than resume such a session on the
    // user's subscription and send the conversation to another company. The list
    // trigger also fires on it, because a row shows its provider.
    r#"
    ALTER TABLE sessions ADD COLUMN provider TEXT;
    DROP TRIGGER sessions_list_update;
    CREATE TRIGGER sessions_list_update AFTER UPDATE ON sessions
    WHEN OLD.custom_title IS NOT NEW.custom_title
      OR (NEW.custom_title IS NULL AND OLD.title IS NOT NEW.title)
      OR OLD.state IS NOT NEW.state
      OR (NEW.state = 'failed' AND OLD.last_error IS NOT NEW.last_error)
      OR OLD.last_activity_at IS NOT NEW.last_activity_at
      OR OLD.created_at IS NOT NEW.created_at
      OR OLD.pinned IS NOT NEW.pinned
      OR OLD.archived IS NOT NEW.archived
      OR OLD.unread_since IS NOT NEW.unread_since
      OR OLD.unread_reason IS NOT NEW.unread_reason
      OR OLD.last_result IS NOT NEW.last_result
      OR OLD.project_id IS NOT NEW.project_id
      OR OLD.agent IS NOT NEW.agent
      OR OLD.provider IS NOT NEW.provider
    BEGIN
        UPDATE list_revision SET revision = revision + 1;
        UPDATE sessions SET list_rev = (SELECT revision FROM list_revision)
         WHERE rowid = NEW.rowid;
    END;
    "#,
    // 11: keep each Telegram bot's update cursor and pending actions together.
    r#"
    CREATE TABLE telegram_updates (
        bot_id INTEGER NOT NULL,
        update_id INTEGER NOT NULL,
        received_at INTEGER NOT NULL,
        pending TEXT,
        PRIMARY KEY (bot_id, update_id)
    ) WITHOUT ROWID;
    CREATE INDEX telegram_pending ON telegram_updates(bot_id, update_id)
        WHERE pending IS NOT NULL;
    CREATE INDEX telegram_received ON telegram_updates(bot_id, received_at);
    CREATE TABLE telegram_owners (
        bot_id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, chat_id INTEGER NOT NULL
    );
    CREATE TABLE telegram_prompts (
        bot_id INTEGER NOT NULL, generation INTEGER NOT NULL, chat_id INTEGER NOT NULL,
        message_id INTEGER NOT NULL, PRIMARY KEY (bot_id, chat_id, message_id)
    ) WITHOUT ROWID;
    CREATE TABLE telegram_buttons (
        bot_id INTEGER NOT NULL, key TEXT NOT NULL, action TEXT NOT NULL, chat_id INTEGER NOT NULL,
        generation INTEGER NOT NULL, expires_at_ms INTEGER NOT NULL, used INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (bot_id, key)
    ) WITHOUT ROWID;
    "#,
    // 12: bind each accepted text to its destination and keep owner-scoped reply routes.
    r#"
    ALTER TABLE telegram_owners ADD COLUMN selected_session TEXT;
    ALTER TABLE telegram_updates ADD COLUMN target_session TEXT;
    ALTER TABLE telegram_updates ADD COLUMN delivery_key TEXT;
    CREATE INDEX telegram_delivery_key ON telegram_updates(delivery_key) WHERE delivery_key IS NOT NULL;
    -- The queue may eventually forget its idempotency window. Finish accepted input
    -- in the same transaction as its queue insert, even if the worker never replies.
    CREATE TRIGGER telegram_input_queued AFTER INSERT ON queue_items
    WHEN NEW.client_message_id GLOB 'telegram:*'
    BEGIN
        UPDATE telegram_updates SET pending=NULL, target_session=NULL, delivery_key=NULL
         WHERE delivery_key=NEW.client_message_id AND target_session=NEW.session_id
           AND json_extract(pending,'$.Owner.inbound.Text.text')=NEW.text;
    END;
    CREATE TABLE telegram_reply_routes (
        bot_id INTEGER NOT NULL, user_id INTEGER NOT NULL, chat_id INTEGER NOT NULL,
        message_id INTEGER NOT NULL, session_id TEXT NOT NULL,
        PRIMARY KEY (bot_id,user_id,chat_id,message_id)
    ) WITHOUT ROWID;
    "#,
    // 13: consent to transfer voice belongs to one active private chat link.
    "ALTER TABLE telegram_owners ADD COLUMN voice_consent TEXT;",
    // 14: invalidate open local forms when a private account links again.
    r#"
    ALTER TABLE telegram_owners ADD COLUMN link_id TEXT;
    UPDATE telegram_owners SET link_id=lower(hex(randomblob(16)));
    CREATE TRIGGER telegram_new_link AFTER INSERT ON telegram_owners
    BEGIN
        UPDATE telegram_owners SET link_id=lower(hex(randomblob(16))) WHERE bot_id=NEW.bot_id;
    END;
    "#,
    // 15: protect draft input across a crash between accepting a text and displaying it.
    r#"
    ALTER TABLE telegram_owners ADD COLUMN voice_edit_message INTEGER;
    ALTER TABLE telegram_owners ADD COLUMN voice_edit_until INTEGER;
    "#,
    // 16: a displayed branch proof belongs to one private link and one outbox revision.
    r#"
    CREATE TABLE telegram_branch_grants (
        entry_seq INTEGER PRIMARY KEY REFERENCES outbox(seq) ON DELETE CASCADE,
        revision INTEGER NOT NULL,
        bot_id INTEGER NOT NULL REFERENCES telegram_owners(bot_id) ON DELETE CASCADE,
        user_id INTEGER NOT NULL,
        link_id TEXT NOT NULL,
        push_pin TEXT NOT NULL,
        github_user_id INTEGER NOT NULL CHECK (github_user_id > 0),
        github_repository_id INTEGER NOT NULL CHECK (github_repository_id > 0),
        approval_log_id INTEGER REFERENCES outbox_log(id) ON DELETE CASCADE
    );
    "#,
    // 17: an outbox review can grant only the preview target sealed at creation.
    r#"
    CREATE TABLE preview_launch_cards (
        entry_seq INTEGER PRIMARY KEY REFERENCES outbox(seq) ON DELETE CASCADE,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        root_hash BLOB NOT NULL CHECK (typeof(root_hash)='blob' AND length(root_hash)=32),
        server_hash BLOB NOT NULL CHECK (typeof(server_hash)='blob' AND length(server_hash)=32),
        fingerprint BLOB NOT NULL CHECK (typeof(fingerprint)='blob' AND length(fingerprint)=32),
        revision INTEGER NOT NULL CHECK (revision>=0),
        approval_log_id INTEGER REFERENCES outbox_log(id) ON DELETE CASCADE,
        revoked INTEGER NOT NULL DEFAULT 0 CHECK (revoked IN (0,1))
    );
    CREATE INDEX preview_launch_targets ON preview_launch_cards(project_id,root_hash,server_hash,fingerprint)
        WHERE revoked=0;
    "#,
    // 18: a reviewed artifact publication binds one outbox row to an exact version and destination.
    r#"
    CREATE TABLE outbox_artifact_publications (
        entry_seq INTEGER PRIMARY KEY REFERENCES outbox(seq) ON DELETE CASCADE,
        artifact_id TEXT NOT NULL CHECK (length(artifact_id)=20 AND substr(artifact_id,1,4)='art-'
            AND substr(artifact_id,5) NOT GLOB '*[^0-9a-f]*'),
        version INTEGER NOT NULL CHECK (typeof(version)='integer' AND version BETWEEN 1 AND 4294967295),
        size INTEGER NOT NULL CHECK (typeof(size)='integer' AND size BETWEEN 0 AND 2097152),
        sha256 BLOB NOT NULL CHECK (typeof(sha256)='blob' AND length(sha256)=32),
        url TEXT NOT NULL,
        public_url TEXT NOT NULL,
        credential_version BLOB NOT NULL CHECK (typeof(credential_version)='blob' AND length(credential_version)=8),
        revision INTEGER NOT NULL CHECK (revision>=0)
    );
    CREATE TRIGGER outbox_artifact_target_immutable BEFORE UPDATE ON outbox_artifact_publications
    BEGIN
        SELECT RAISE(ABORT, 'artifact publication target is immutable');
    END;
    "#,
    // 19: persistent paired devices. SQLite only receives the digest of a bearer token.
    r#"
    CREATE TABLE remote_devices (
        id TEXT PRIMARY KEY NOT NULL CHECK (length(id)=32 AND id NOT GLOB '*[^0-9a-f]*'),
        name TEXT NOT NULL CHECK (length(CAST(name AS BLOB)) BETWEEN 1 AND 64),
        public_key BLOB NOT NULL CHECK (length(public_key) BETWEEN 32 AND 133),
        token_sha256 BLOB NOT NULL UNIQUE CHECK (length(token_sha256)=32),
        scopes INTEGER NOT NULL CHECK (scopes BETWEEN 0 AND 7),
        created_at INTEGER NOT NULL CHECK (created_at>=0),
        last_seen_at INTEGER NOT NULL CHECK (last_seen_at>=0),
        revoked_at INTEGER CHECK (revoked_at>=0)
    ) STRICT;
    "#,
    // 20: only explicit desktop sends populate this metadata. Keep the original selection
    // for repeat checks even after a queued edit or cancellation invalidates it.
    r#"
    ALTER TABLE queue_items ADD COLUMN picked_elements TEXT CHECK (picked_elements IS NULL OR
        (length(CAST(picked_elements AS BLOB)) <= 4608 AND json_valid(picked_elements)
         AND json_type(picked_elements) = 'array' AND json_array_length(picked_elements) BETWEEN 1 AND 8));
    ALTER TABLE queue_items ADD COLUMN picks_invalidated INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE queue_items ADD COLUMN picked_request_hash BLOB CHECK (
        (picked_elements IS NULL AND picked_request_hash IS NULL) OR
        (picked_elements IS NOT NULL AND picked_request_hash IS NOT NULL AND length(picked_request_hash) = 32));
    CREATE UNIQUE INDEX queue_pick_operation ON queue_items(session_id, client_message_id)
        WHERE picked_elements IS NOT NULL AND client_message_id IS NOT NULL;
    CREATE INDEX queue_delivered_picks ON queue_items(session_id, delivered_at DESC, id DESC)
        WHERE picked_elements IS NOT NULL AND picks_invalidated = 0 AND delivered_at IS NOT NULL;
    "#,
    // 21: remember accepted phone sends even after a queue edit, a restart, or expiry of
    // the desktop retry window. The message itself stays in the ordinary queue.
    r#"
    CREATE TABLE phone_send_receipts (
        device_id TEXT NOT NULL REFERENCES remote_devices(id) ON DELETE CASCADE,
        operation BLOB NOT NULL CHECK (length(operation)=16),
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        text_hash BLOB NOT NULL CHECK (length(text_hash)=32),
        queue_id INTEGER NOT NULL REFERENCES queue_items(id),
        PRIMARY KEY (device_id,operation)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX phone_send_session ON phone_send_receipts(session_id);
    CREATE INDEX phone_send_queue ON phone_send_receipts(queue_id);
    CREATE TRIGGER phone_send_device_revoked AFTER UPDATE OF revoked_at ON remote_devices
    WHEN NEW.revoked_at IS NOT NULL
    BEGIN DELETE FROM phone_send_receipts WHERE device_id=NEW.id; END;
    "#,
    // 22: an older scheduler cannot enforce execution ownership and must refuse this database.
    // Existing schedules are assigned inside this migration's transaction by migrate_on.
    r#"
    CREATE TABLE schedule_owners (
        task_id INTEGER PRIMARY KEY REFERENCES schedule_tasks(id) ON DELETE CASCADE,
        sync_id TEXT NOT NULL UNIQUE CHECK(length(sync_id)=36),
        owner TEXT NOT NULL CHECK(length(owner)=36)
    ) STRICT;
    CREATE INDEX schedule_owner_machine ON schedule_owners(owner);
    "#,
    // 23: owner-approved theme peers have their own credentials and replay counters.
    r#"
    CREATE TABLE theme_peers (
        link TEXT PRIMARY KEY CHECK(length(link)=64),
        local_id TEXT NOT NULL,
        peer_id TEXT NOT NULL CHECK(peer_id != local_id),
        local_card TEXT NOT NULL,
        peer_card TEXT NOT NULL,
        issued INTEGER NOT NULL DEFAULT 0 CHECK(issued>=0),
        seen INTEGER NOT NULL DEFAULT 0 CHECK(seen>=0),
        revoked INTEGER NOT NULL DEFAULT 0 CHECK(revoked IN (0,1))
    ) STRICT;
    CREATE UNIQUE INDEX active_theme_peer ON theme_peers(local_id,peer_id) WHERE revoked=0;
    CREATE TABLE theme_peer_key_cleanup (
        local_id TEXT NOT NULL,
        link TEXT NOT NULL CHECK(length(link)=64 AND link NOT GLOB '*[^0-9a-f]*'),
        PRIMARY KEY(local_id,link)
    ) STRICT, WITHOUT ROWID;
    "#,
    // 24: retain the signed archive and its reviewed state in the same commit.
    r#"
    CREATE TABLE installed_plugins (
        id TEXT PRIMARY KEY,
        revision TEXT NOT NULL,
        digest TEXT NOT NULL CHECK(length(digest)=64 AND digest NOT GLOB '*[^0-9a-f]*'),
        -- A 64 KiB signed manifest can produce a larger record once the grant is included.
        record TEXT NOT NULL CHECK(length(record)<=131072),
        archive BLOB NOT NULL CHECK(length(archive)<=50331648)
    ) STRICT, WITHOUT ROWID;
    "#,
    // 25: private storage follows the signed publisher identity across approved updates.
    r#"
    CREATE TABLE plugin_kv (
        id TEXT NOT NULL REFERENCES installed_plugins(id) ON DELETE CASCADE,
        publisher TEXT NOT NULL,
        signing_key TEXT NOT NULL,
        key TEXT NOT NULL,
        value TEXT NOT NULL,
        PRIMARY KEY (id, publisher, signing_key, key)
    ) STRICT, WITHOUT ROWID;
    "#,
    // 26: durable attribution for negative phone decisions.
    "CREATE TABLE phone_rejections (id INTEGER PRIMARY KEY, device_id TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('permission','outbox')), locator TEXT NOT NULL, card_ref TEXT NOT NULL, decided_at INTEGER NOT NULL, delivered INTEGER NOT NULL DEFAULT 0 CHECK(delivered IN(0,1))) STRICT;
     CREATE UNIQUE INDEX phone_permission_decision ON phone_rejections(locator) WHERE kind='permission';",
    // 27: retain the unique claim, attribution and delivery state of every v26 denial.
    "ALTER TABLE phone_rejections ADD COLUMN decision TEXT NOT NULL DEFAULT 'deny'
     CHECK(decision='deny' OR (kind='permission' AND decision='allow_once'));",
    // 28: preserve every existing claim and allow affirmative owner-outbox audit records.
    "ALTER TABLE phone_rejections RENAME TO phone_decisions_v27;
     CREATE TABLE phone_rejections (id INTEGER PRIMARY KEY, device_id TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('permission','outbox')), locator TEXT NOT NULL, card_ref TEXT NOT NULL, decided_at INTEGER NOT NULL, delivered INTEGER NOT NULL DEFAULT 0 CHECK(delivered IN(0,1)), decision TEXT NOT NULL DEFAULT 'deny'
        CHECK(decision='deny' OR (kind='permission' AND decision='allow_once') OR (kind='outbox' AND decision='approve'))) STRICT;
     INSERT INTO phone_rejections(id,device_id,kind,locator,card_ref,decided_at,delivered,decision)
        SELECT id,device_id,kind,locator,card_ref,decided_at,delivered,decision FROM phone_decisions_v27;
     DROP TABLE phone_decisions_v27;
     CREATE UNIQUE INDEX phone_permission_decision ON phone_rejections(locator) WHERE kind='permission';",
    // 29: a guest failure belongs to the installation revision that ran it.
    "ALTER TABLE installed_plugins ADD COLUMN guest_failures INTEGER NOT NULL DEFAULT 0
     CHECK(guest_failures BETWEEN 0 AND 3);",
    // 30: retain the rich selection beside the bounded legacy receipt and its indexes.
    "ALTER TABLE queue_items ADD COLUMN picked_details TEXT CHECK (picked_details IS NULL OR
       (picked_elements IS NOT NULL AND length(CAST(picked_details AS BLOB)) <= 131072 AND json_valid(picked_details)
        AND json_type(picked_details) = 'array' AND json_array_length(picked_details) = json_array_length(picked_elements)));",
    // 31: bind page-supplied selector names to the engine and masks that approved them.
    "ALTER TABLE queue_items ADD COLUMN picked_mask_revision TEXT;",
];

/// The schema version this build writes.
#[cfg(test)]
pub(crate) fn current_version() -> i64 {
    // The list is tiny and fixed at compile time; the cast cannot truncate.
    MIGRATIONS.len() as i64
}

/// Brings the database up to the newest version in `steps`.
///
/// All pending steps run in one transaction, so a failure leaves the database
/// at its old version instead of half-migrated.
#[cfg(test)]
pub(crate) fn migrate(conn: &mut Connection, steps: &[&str]) -> Result<()> {
    migrate_on(conn, steps, &crate::installation::fresh())
}

pub(crate) fn migrate_on(
    conn: &mut Connection,
    steps: &[&str],
    machine: &navak_remote::MachineId,
) -> Result<()> {
    let supported = steps.len() as i64;
    let found: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if found > supported {
        return Err(Error::SchemaTooNew { found, supported });
    }
    if found == supported {
        return Ok(());
    }

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // Another opening connection may have completed the migration while this one waited.
    let found: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if found > supported {
        return Err(Error::SchemaTooNew { found, supported });
    }
    for (index, sql) in steps.iter().enumerate().skip(found as usize) {
        tx.execute_batch(sql)?;
        if index + 1 == 22 {
            crate::schedule::ownership::migrate_legacy(&tx, machine)?;
        }
        tx.pragma_update(None, "user_version", index as i64 + 1)?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use navak_core::model::SessionId;

    use super::*;

    fn version(conn: &Connection) -> i64 {
        conn.pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn version_15_keeps_the_pairing_and_pin_without_inventing_a_branch_grant() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v15.db");
        let mut old = Connection::open(&path).unwrap();
        migrate(&mut old, &MIGRATIONS[..15]).unwrap();
        crate::outbox::ensure_tables(&old).unwrap();
        old.execute_batch("INSERT INTO settings(key,value) VALUES ('telegram.verified_bot','1');
            INSERT INTO telegram_owners(bot_id,user_id,chat_id) VALUES (1,7,7);
            INSERT INTO outbox(seq,id,session_id,class,recipient,body,source,idempotency_key,state,created_at,shell)
                VALUES (4,'item','s','git_push','branch','git push','agent','fixture','approved',100,'posix');
            INSERT INTO outbox_push_pin(entry_seq,pin) VALUES (4,'legacy-pin');
            INSERT INTO outbox_log(entry_seq,at,actor,step,from_state,to_state,telegram_user_id)
                VALUES (4,101,'telegram','approve','pending','approved',7);").unwrap();
        let pairing: String = old
            .query_row("SELECT link_id FROM telegram_owners", [], |r| r.get(0))
            .unwrap();
        drop(old);
        let db = crate::Db::open(path).unwrap();
        assert_eq!(db.telegram_owner_link(7).unwrap().unwrap().link_id, pairing);
        assert_eq!(
            db.outbox_push_pin("item").unwrap().as_deref(),
            Some("legacy-pin")
        );
        assert_eq!(
            db.telegram_push_dispatch("item", 0).unwrap(),
            crate::TelegramPushDispatch::Denied
        );
    }

    #[test]
    fn v11_pending_text_has_no_invented_session_after_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.db");
        let mut old = Connection::open(&path).unwrap();
        migrate(&mut old, &MIGRATIONS[..11]).unwrap();
        let payload = r#"{"Owner":{"owner":{"user_id":7,"chat_id":7},"inbound":{"Text":{"message_id":1,"date":1,"text":"legacy","reply_to":null}}}}"#;
        old.execute("INSERT INTO telegram_owners VALUES(8,7,7)", [])
            .unwrap();
        old.execute("INSERT INTO telegram_updates VALUES(8,1,1,?1)", [payload])
            .unwrap();
        drop(old);
        let db = crate::Db::open(&path).unwrap();
        db.select_telegram_session(8, 7, 7, Some("later")).unwrap();
        assert_eq!(
            db.next_telegram_action(8).unwrap(),
            Some((1, payload.to_owned()))
        );
        assert_eq!(db.telegram_text_target(8, 1, 7, 7).unwrap(), None);
    }

    #[test]
    fn fresh_database_should_reach_the_current_version() {
        let mut conn = Connection::open_in_memory().unwrap();

        migrate(&mut conn, MIGRATIONS).unwrap();

        assert_eq!(version(&conn), current_version());
    }

    #[test]
    fn older_database_should_be_upgraded_and_keep_its_rows() {
        let mut conn = Connection::open_in_memory().unwrap();
        let v1 = "CREATE TABLE t (a TEXT NOT NULL);";
        let v2 = "ALTER TABLE t ADD COLUMN b INTEGER NOT NULL DEFAULT 7;";
        migrate(&mut conn, &[v1]).unwrap();
        conn.execute("INSERT INTO t (a) VALUES ('kept')", [])
            .unwrap();

        migrate(&mut conn, &[v1, v2]).unwrap();

        let row: (String, i64) = conn
            .query_row("SELECT a, b FROM t", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((version(&conn), row), (2, ("kept".to_owned(), 7)));
    }

    #[test]
    fn a_version_1_database_should_gain_the_profile_column_and_keep_its_sessions() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &MIGRATIONS[..1]).unwrap();
        conn.execute_batch(
            r"INSERT INTO projects (id, path, name) VALUES (1, 'C:\p', 'p');
             INSERT INTO sessions (id, agent, project_id, cwd, title, state, class, origin,
                                   created_at, last_activity_at)
             VALUES ('s1', 'claude', 1, 'C:\p', 'old', 'asleep', 'interactive', 'navak', 1, 2);",
        )
        .unwrap();

        migrate(&mut conn, MIGRATIONS).unwrap();

        let row: (String, Option<String>) = conn
            .query_row(
                "SELECT title, mcp_profile FROM sessions WHERE id = 's1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (version(&conn), row),
            (current_version(), ("old".to_owned(), None))
        );
    }

    #[test]
    fn a_version_2_database_should_open_with_list_defaults_and_keep_its_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            migrate(&mut conn, &MIGRATIONS[..2]).unwrap();
            conn.execute_batch(
                r"INSERT INTO projects (id, path, name) VALUES (1, 'C:\p', 'p');
                 INSERT INTO sessions (id, agent, project_id, cwd, title, state, class, origin,
                                       created_at, last_activity_at, mcp_profile)
                 VALUES ('s1', 'claude', 1, 'C:\p', 'old', 'asleep', 'interactive', 'navak',
                         1, 2, 'web');",
            )
            .unwrap();
        }

        let mut db = crate::Db::open(&path).unwrap();
        let session = db
            .session(&navak_core::model::SessionId("s1".to_owned()))
            .unwrap();
        let revision = db.list_revision().unwrap();
        let summaries = db
            .session_summaries(&crate::SummaryFilter::default())
            .unwrap();
        db.set_session_pinned(&session.id, true).unwrap();

        assert_eq!(
            (
                db.schema_version().unwrap(),
                session.title.as_str(),
                session.mcp_profile.as_deref(),
                (session.pinned, session.archived, session.unread_since),
                summaries.rows.len(),
                db.list_revision().unwrap() > revision,
            ),
            (
                current_version(),
                "old",
                Some("web"),
                (false, false, None),
                1,
                true
            )
        );
    }

    #[test]
    fn sessions_of_account_profiles_should_stay_under_the_users_own_folders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            migrate(&mut conn, &MIGRATIONS[..8]).unwrap();
            conn.execute_batch(
                r"CREATE TABLE account_profiles (
                      name TEXT PRIMARY KEY, agent TEXT NOT NULL, created_at INTEGER NOT NULL
                  ) WITHOUT ROWID;
                 INSERT INTO account_profiles VALUES ('work', 'claude', 1);
                 INSERT INTO projects (id, path, name) VALUES (1, 'C:\p', 'p');
                 INSERT INTO sessions (id, agent, agent_session_id, project_id, cwd, title,
                                       state, class, origin, created_at, last_activity_at,
                                       transcript_path, account)
                 VALUES ('own', 'claude', 'conv-own', 1, 'C:\p', 'own', 'asleep',
                         'interactive', 'navak', 1, 2, 'C:\t\own.jsonl', NULL),
                        ('work', 'claude', 'conv-work', 1, 'C:\p', 'work', 'asleep',
                         'interactive', 'navak', 1, 3, 'C:\t\work.jsonl', 'work');
                 INSERT INTO queue_items (session_id, position, text, status, created_at)
                 VALUES ('work', 1, 'next', 'queued', 4);",
            )
            .unwrap();
        }

        let db = crate::Db::open(&path).unwrap();

        let own = db.session(&SessionId("own".to_owned())).unwrap();
        let work = db.session(&SessionId("work".to_owned())).unwrap();
        let profiles: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'account_profiles'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(db.schema_version().unwrap(), current_version());
        assert_eq!(
            (
                own.agent_session_id.as_deref(),
                own.transcript_path.as_deref()
            ),
            (Some("conv-own"), Some(r"C:\t\own.jsonl"))
        );
        assert_eq!(
            (
                work.title.as_str(),
                work.queued,
                work.agent_session_id,
                work.transcript_path
            ),
            ("work", 1, None, None)
        );
        assert_eq!(profiles, 0);
    }

    #[test]
    fn a_version_9_database_should_gain_the_provider_column_and_keep_its_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            migrate(&mut conn, &MIGRATIONS[..9]).unwrap();
            conn.execute_batch(
                r"INSERT INTO projects (id, path, name) VALUES (1, 'C:\p', 'p');
                 INSERT INTO sessions (id, agent, agent_session_id, project_id, cwd, title,
                                       state, class, origin, created_at, last_activity_at,
                                       mcp_profile)
                 VALUES ('s1', 'claude', 'conv-1', 1, 'C:\p', 'old', 'asleep',
                         'interactive', 'navak', 1, 2, 'web');",
            )
            .unwrap();
        }

        let mut db = crate::Db::open(&path).unwrap();
        let id = SessionId("s1".to_owned());
        let session = db.session(&id).unwrap();
        let revision = db.list_revision().unwrap();
        let provider = navak_core::provider::ProviderId::parse("p-deepseek").unwrap();
        db.set_session_provider(&id, Some(&provider)).unwrap();

        assert_eq!(db.schema_version().unwrap(), current_version());
        assert_eq!(
            (
                session.title.as_str(),
                session.agent_session_id.as_deref(),
                session.mcp_profile.as_deref(),
                session.provider,
            ),
            ("old", Some("conv-1"), Some("web"), None)
        );
        assert!(
            db.list_revision().unwrap() > revision,
            "the list trigger fired"
        );
        assert_eq!(db.session(&id).unwrap().provider, Some(provider));
    }

    #[test]
    fn an_engine_of_schema_9_should_refuse_a_database_with_providers() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &MIGRATIONS[..10]).unwrap();

        let older = migrate(&mut conn, &MIGRATIONS[..9]);

        assert!(
            matches!(
                older,
                Err(Error::SchemaTooNew {
                    found: 10,
                    supported: 9
                })
            ),
            "{older:?}"
        );
    }

    #[test]
    fn newer_database_should_be_rejected() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", current_version() + 1)
            .unwrap();

        let result = migrate(&mut conn, MIGRATIONS);

        assert!(matches!(result, Err(Error::SchemaTooNew { .. })));
    }

    #[test]
    fn failed_step_should_leave_the_old_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &["CREATE TABLE t (a TEXT);"]).unwrap();

        let result = migrate(
            &mut conn,
            &[
                "CREATE TABLE t (a TEXT);",
                "CREATE TABLE u (a TEXT);",
                "THIS IS NOT SQL;",
            ],
        );

        assert!(result.is_err());
        assert_eq!(version(&conn), 1);
    }

    /// A database at `version` with one session and two queued messages,
    /// written the way that version wrote them.
    fn queue_at(version: usize, path: &std::path::Path) {
        let mut conn = Connection::open(path).unwrap();
        migrate(&mut conn, &MIGRATIONS[..version]).unwrap();
        conn.execute_batch(
            r"INSERT INTO projects (id, path, name) VALUES (1, 'C:\p', 'p');
             INSERT INTO sessions (id, agent, project_id, cwd, title, state, class, origin,
                                   created_at, last_activity_at)
             VALUES ('s1', 'claude', 1, 'C:\p', 'old', 'asleep', 'interactive', 'navak', 1, 2);
             INSERT INTO queue_items (session_id, position, text, status, created_at)
             VALUES ('s1', 0, 'first', 'queued', 3), ('s1', 0, 'sent', 'done', 4);",
        )
        .unwrap();
        if version >= 4 {
            conn.execute(
                "UPDATE queue_items SET attachments = '[]' WHERE text = 'first'",
                [],
            )
            .unwrap();
        }
    }

    #[test]
    fn phone_decisions_preserve_v26_claims_and_uncertain_delivery() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &MIGRATIONS[..26]).unwrap();
        conn.execute_batch("INSERT INTO phone_rejections(device_id,kind,locator,card_ref,decided_at,delivered)
            VALUES('fixture','permission','request','reference',123,0),('fixture','outbox','1','ref2',124,1)").unwrap();
        migrate(&mut conn, MIGRATIONS).unwrap();
        let kept: i64 = conn.query_row("SELECT count(*) FROM phone_rejections WHERE decision='deny' AND device_id='fixture' AND
            ((locator='request' AND card_ref='reference' AND decided_at=123 AND delivered=0) OR
             (locator='1' AND card_ref='ref2' AND decided_at=124 AND delivered=1))", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, 2);
        assert!(
            conn.execute(
                "INSERT INTO phone_rejections(device_id,kind,locator,card_ref,decided_at,decision)
            VALUES('fixture','permission','request','reference',125,'allow_once')",
                []
            )
            .is_err()
        );
    }

    #[test]
    fn phone_outgoing_preserves_v27_audit_and_rejects_cross_kind_decisions() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &MIGRATIONS[..27]).unwrap();
        let insert = "INSERT INTO phone_rejections(device_id,kind,locator,card_ref,decided_at,delivered,decision)
            VALUES('first',?1,'locator','reference',123,1,?2)";
        conn.execute(insert, ["permission", "allow_once"]).unwrap();
        migrate(&mut conn, MIGRATIONS).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM phone_rejections WHERE id=1 AND device_id='first'
            AND kind='permission' AND locator='locator' AND card_ref='reference' AND decided_at=123 AND delivered=1 AND decision='allow_once'", [], |r| r.get::<_, i64>(0)).unwrap(),1);
        assert!(conn.execute(insert, ["permission", "allow_once"]).is_err());
        assert!(conn.execute(insert, ["outbox", "allow_once"]).is_err());
        assert!(conn.execute(insert, ["permission", "approve"]).is_err());
        conn.execute(insert, ["outbox", "approve"]).unwrap();
    }

    #[test]
    fn phone_rejection_migrates_existing_v25_private_storage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.db");
        let mut conn = Connection::open(&path).unwrap();
        migrate(&mut conn, &MIGRATIONS[..25]).unwrap();
        conn.execute("INSERT INTO installed_plugins(id,revision,digest,record,archive) VALUES('demo','r',?1,'{}',X'00')", ["a".repeat(64)]).unwrap();
        conn.execute(
            "INSERT INTO plugin_kv VALUES('demo','publisher','signing','key','fixture')",
            [],
        )
        .unwrap();
        drop(conn);
        let mut db = crate::Db::open(&path).unwrap();
        assert_eq!(db.schema_version().unwrap(), current_version());
        let scope = crate::plugins::PluginStorageScope {
            id: "demo".into(),
            revision: "r".into(),
            publisher: "publisher".into(),
            signing_key: "signing".into(),
        };
        assert_eq!(
            db.plugin_storage_get(&scope, "key", || true)
                .unwrap()
                .as_deref(),
            Some("fixture")
        );
        assert!(matches!(
            db.plugin_storage_get(&scope, "key", || false),
            Err(crate::Error::PluginStorageDenied)
        ));
        let conn = Connection::open(path).unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM phone_rejections", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn version_24_keeps_the_installed_revision_and_starts_with_empty_private_storage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let mut conn = Connection::open(&path).unwrap();
        migrate(&mut conn, &MIGRATIONS[..24]).unwrap();
        conn.execute(
            "INSERT INTO installed_plugins(id,revision,digest,record,archive) VALUES('demo','r',?1,'{}',X'00')",
            ["a".repeat(64)],
        ).unwrap();
        drop(conn);
        let mut db = crate::Db::open(path).unwrap();
        let row = db.plugin_record("demo").unwrap().unwrap();
        assert_eq!(row.revision, "r");
        assert_eq!(db.plugin_archive("demo", "r").unwrap(), Some(vec![0]));
        let scope = crate::plugins::PluginStorageScope {
            id: "demo".into(),
            revision: row.revision,
            publisher: "synthetic".into(),
            signing_key: "fixture".into(),
        };
        assert_eq!(db.plugin_storage_get(&scope, "key", || true).unwrap(), None);
    }

    #[test]
    fn version_19_queue_text_stays_intact_without_becoming_a_picked_element() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        queue_at(19, &path);
        let text = "[<button> :root > :nth-child(2)]";
        Connection::open(&path)
            .unwrap()
            .execute(
                "UPDATE queue_items SET text = ?1, delivered_at = 20 WHERE status = 'done'",
                [text],
            )
            .unwrap();

        let db = crate::Db::open(&path).unwrap();
        let session = SessionId("s1".to_owned());
        assert_eq!(db.queue(&session).unwrap()[0].text, text);
        assert_eq!(db.latest_delivered_pick(&session).unwrap(), None);
    }

    #[test]
    fn queued_messages_from_before_attachments_should_survive_with_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        queue_at(3, &path);

        let db = crate::Db::open(&path).unwrap();
        let queue = db
            .queue(&navak_core::model::SessionId("s1".to_owned()))
            .unwrap();

        let rows: Vec<_> = queue
            .iter()
            .map(|item| (item.text.as_str(), item.status, item.attachments.len()))
            .collect();
        assert_eq!(
            rows,
            [
                ("sent", navak_core::model::QueueStatus::Done, 0),
                ("first", navak_core::model::QueueStatus::Queued, 0)
            ]
        );
    }

    #[test]
    fn queued_messages_from_before_delivery_modes_should_wait_for_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        queue_at(4, &path);

        let mut db = crate::Db::open(&path).unwrap();
        let session = navak_core::model::SessionId("s1".to_owned());
        let before: Vec<_> = db
            .queue(&session)
            .unwrap()
            .into_iter()
            .map(|item| (item.text, item.delivery, item.delivered_at, item.taken_at))
            .collect();
        let next = db.next_queued(&session).unwrap().unwrap();
        let steered = db.steer_queue_item(next.id).unwrap();

        use navak_core::model::DeliveryMode::{AfterTurn, Steer};
        assert_eq!(
            (db.schema_version().unwrap(), before, steered.delivery),
            (
                current_version(),
                vec![
                    ("sent".to_owned(), AfterTurn, None, None),
                    ("first".to_owned(), AfterTurn, None, None)
                ],
                Steer
            )
        );
    }
}
