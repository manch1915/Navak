use std::io::{BufRead as _, Write as _};
use std::path::Path;

use navak_voice::wire::{Operation, Request};

use super::*;

const CHILD: &str = "local_voice::tests::voice_job_child";
const MODE: &str = "NAVAK_TEST_VOICE_JOB_MODE";
const FIRST: ConnectionId = ConnectionId(41);
const SECOND: ConnectionId = ConnectionId(42);

pub(super) struct Fixture {
    home: tempfile::TempDir,
    mode: &'static str,
    pub(super) idle: Duration,
    pub(super) recording: Duration,
    jobs: Mutex<Vec<Arc<navak_win::Job>>>,
}

impl Fixture {
    pub(super) fn spawn(&self) -> Result<process::Helper> {
        let exe = std::env::current_exe().unwrap();
        let mut command = tokio::process::Command::from(navak_win::spawn::command(&exe));
        command
            .args([
                "--exact",
                CHILD,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .current_dir(self.home.path())
            .env(MODE, self.mode);
        let helper = process::Helper::spawn(process::Prepared {
            command,
            _image: std::fs::File::open(exe).unwrap(),
        })?;
        self.jobs.lock().unwrap().push(helper.job.clone());
        Ok(helper)
    }

    async fn saw(&self, name: &str) {
        let path = self.home.path().join(name);
        timeout(Duration::from_secs(6), async {
            while !path.is_file() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    fn jobs(&self) -> Vec<Arc<navak_win::Job>> {
        self.jobs.lock().unwrap().clone()
    }

    fn assert_helper_running(&self, job: &navak_win::Job) {
        // Job accounting can include the console host. Check the exact worker that acknowledged Start.
        let pid = std::fs::read_to_string(self.home.path().join("helper.pid"))
            .unwrap()
            .parse()
            .unwrap();
        let process = navak_win::pipe_peer::PeerProcess::open(pid).unwrap();
        assert!(process.is_running().unwrap() && process.is_in(job).unwrap());
    }
}

#[test]
#[ignore = "inherited-pipe subprocess for local dictation tests"]
fn voice_job_child() {
    let Ok(mode) = std::env::var(MODE) else {
        return;
    };
    assert!(matches!(
        mode.as_str(),
        "normal" | "slow_start" | "slow_finish" | "slow_seal" | "exit"
    ));
    std::fs::write("helper.pid", std::process::id().to_string()).unwrap();
    let mut out = std::io::stdout().lock();
    writeln!(out, "\nVOICE-FIXTURE\n{{\"type\":\"ready\",\"version\":1}}").unwrap();
    out.flush().unwrap();
    for line in std::io::stdin().lock().lines() {
        let op = serde_json::from_str::<Request>(&line.unwrap()).unwrap().op;
        let (marker, reply) = match op {
            Operation::Start => ("start", r#"{"type":"started"}"#),
            Operation::Seal => ("seal", r#"{"type":"sealed"}"#),
            Operation::Finish => ("finish", r#"{"type":"finished","text":"fixture phrase"}"#),
            Operation::Cancel => ("cancel", r#"{"type":"cancelled"}"#),
        };
        std::fs::write(Path::new(marker), []).unwrap();
        if matches!(
            (mode.as_str(), op),
            ("slow_start", Operation::Start)
                | ("slow_finish", Operation::Finish)
                | ("slow_seal", Operation::Seal)
        ) {
            std::thread::sleep(Duration::from_secs(20));
        }
        if mode == "exit" && op == Operation::Finish {
            std::process::exit(24);
        }
        writeln!(out, "{reply}").unwrap();
        out.flush().unwrap();
    }
}

fn fixture(mode: &'static str) -> (LocalVoice, Arc<Fixture>) {
    fixture_with_limit(
        mode,
        Duration::from_secs(navak_voice::MAX_RECORDING_SECS.into()),
    )
}

fn fixture_with_limit(mode: &'static str, recording: Duration) -> (LocalVoice, Arc<Fixture>) {
    let fixture = Arc::new(Fixture {
        home: tempfile::tempdir().unwrap(),
        mode,
        idle: Duration::from_millis(500),
        recording,
        jobs: Mutex::default(),
    });
    let voice = LocalVoice {
        fixture: Some(fixture.clone()),
        ..LocalVoice::new(Paths::under(fixture.home.path()))
    };
    voice.state().peers.extend([(FIRST, 0), (SECOND, 0)]);
    (voice, fixture)
}

fn current(voice: &LocalVoice) -> Arc<Worker> {
    voice.state().slot.as_ref().unwrap().worker.clone()
}

#[tokio::test]
async fn a_release_after_the_capture_limit_recognizes_the_sealed_phrase_once() {
    let (voice, fixture) = fixture_with_limit("normal", Duration::from_millis(40));
    voice.begin(FIRST, 1, &MODELS[0]).await.unwrap();
    fixture.saw("seal").await;
    assert!(!fixture.home.path().join("finish").exists());
    assert_eq!(voice.release(FIRST, 1).await.unwrap(), "fixture phrase");
    assert_eq!(voice.release(FIRST, 1).await, Err(VoiceError::Stale));
    voice.shutdown().await;
}

#[tokio::test]
async fn a_held_phrase_expires_and_an_unconfirmed_seal_is_reaped() {
    for mode in ["normal", "slow_seal"] {
        let (voice, fixture) = fixture_with_limit(mode, Duration::from_millis(40));
        voice.begin(FIRST, 1, &MODELS[0]).await.unwrap();
        let worker = current(&voice);
        fixture.saw("seal").await;
        if mode == "slow_seal" {
            // A release cannot go on to recognition without knowing the mic has closed.
            assert_eq!(voice.release(FIRST, 1).await, Err(VoiceError::Stale));
        }
        worker.stopped().await.unwrap();
        assert_eq!(fixture.jobs()[0].accounting().unwrap().active_processes, 0);
        assert!(!fixture.home.path().join("finish").exists());
        assert_eq!(voice.release(FIRST, 1).await, Err(VoiceError::Stale));
    }
}

#[tokio::test]
async fn a_return_to_idle_starts_a_fresh_timeout_and_reaps_the_owned_job() {
    assert_eq!(navak_voice::DEFAULT_IDLE_EXIT, Duration::from_secs(60));
    let (voice, fixture) = fixture("normal");
    voice.begin(FIRST, 1, &MODELS[0]).await.unwrap();
    assert_eq!(voice.release(FIRST, 1).await.unwrap(), "fixture phrase");
    voice.begin(FIRST, 2, &MODELS[0]).await.unwrap();
    let worker = current(&voice);
    tokio::time::sleep(fixture.idle * 2).await;
    let jobs = fixture.jobs();
    assert_eq!(jobs.len(), 1);
    fixture.assert_helper_running(&jobs[0]);
    assert_eq!(voice.release(FIRST, 2).await.unwrap(), "fixture phrase");
    worker.stopped().await.unwrap();
    assert_eq!(jobs[0].accounting().unwrap().active_processes, 0);
}

#[tokio::test]
async fn release_during_startup_revokes_the_job_and_late_presses_stay_closed() {
    let (voice, fixture) = fixture("slow_start");
    let v = voice.clone();
    let starting = tokio::spawn(async move { v.begin(FIRST, 3, &MODELS[0]).await });
    fixture.saw("start").await;
    assert_eq!(voice.release(FIRST, 3).await.unwrap(), "");
    assert_eq!(starting.await.unwrap(), Err(VoiceError::Stale));
    assert_eq!(fixture.jobs()[0].accounting().unwrap().active_processes, 0);
    assert_eq!(
        voice.begin(FIRST, 3, &MODELS[0]).await,
        Err(VoiceError::Stale)
    );
    assert_eq!(voice.release(FIRST, 4).await, Err(VoiceError::Stale));
    assert_eq!(
        voice.begin(FIRST, 4, &MODELS[0]).await,
        Err(VoiceError::Stale)
    );
    voice.revoke(FIRST, 5).await.unwrap();
    voice.revoke(FIRST, 5).await.unwrap();
    assert_eq!(
        voice.begin(FIRST, 5, &MODELS[0]).await,
        Err(VoiceError::Stale)
    );
    assert_eq!(fixture.jobs().len(), 1);
}

#[tokio::test]
async fn only_the_owning_take_can_interrupt_a_pending_recognition() {
    let (voice, fixture) = fixture("slow_finish");
    voice.begin(FIRST, 1, &MODELS[0]).await.unwrap();
    let v = voice.clone();
    let answer = tokio::spawn(async move { v.release(FIRST, 1).await });
    fixture.saw("finish").await;
    assert_eq!(
        voice.begin(SECOND, 1, &MODELS[0]).await,
        Err(VoiceError::Busy)
    );
    assert_eq!(voice.release(SECOND, 1).await, Err(VoiceError::Stale));
    voice.revoke(SECOND, 1).await.unwrap();
    voice.revoke(FIRST, 2).await.unwrap();
    let jobs = fixture.jobs();
    assert_eq!(jobs.len(), 1);
    fixture.assert_helper_running(&jobs[0]);
    voice.revoke(FIRST, 1).await.unwrap();
    assert_eq!(answer.await.unwrap(), Err(VoiceError::Stale));
    assert_eq!(fixture.jobs()[0].accounting().unwrap().active_processes, 0);
    voice.begin(SECOND, 2, &MODELS[0]).await.unwrap();
    voice.shutdown().await;
    assert_eq!(fixture.jobs()[1].accounting().unwrap().active_processes, 0);
}

#[tokio::test]
async fn disconnect_and_unexpected_eof_end_their_own_worker() {
    for mode in ["slow_finish", "exit"] {
        let (voice, fixture) = fixture(mode);
        voice.begin(FIRST, 9, &MODELS[0]).await.unwrap();
        let worker = current(&voice);
        let v = voice.clone();
        let answer = tokio::spawn(async move { v.release(FIRST, 9).await });
        fixture.saw("finish").await;
        if mode == "slow_finish" {
            voice.disconnect(FIRST);
        }
        assert!(answer.await.unwrap().is_err());
        worker.stopped().await.unwrap();
        assert_eq!(fixture.jobs()[0].accounting().unwrap().active_processes, 0);
    }
}

#[tokio::test]
async fn a_cancel_before_the_release_rpc_wakes_discards_its_queued_text() {
    use std::future::Future as _;
    use std::task::{Context, Waker};

    let (voice, _) = fixture("normal");
    voice.begin(FIRST, 1, &MODELS[0]).await.unwrap();
    let mut answer = std::pin::pin!(voice.release(FIRST, 1));
    // Register this release, then leave the caller unscheduled until cancellation.
    assert!(
        answer
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    timeout(Duration::from_secs(3), async {
        while voice.state().delivery != Some((FIRST, 1)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    voice.revoke(FIRST, 1).await.unwrap();
    assert_eq!(answer.await, Err(VoiceError::Stale));
    voice.shutdown().await;
}
