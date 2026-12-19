//! Durable publication of late masks. Only an opaque batch id is journaled.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use navak_redact::{KnownSecrets, Lang};
use navak_search::{SearchError, SearchIndex, WriterOptions};

use super::history::{History, RECOVERY, replace};
use super::pass::WRITER_BUDGET;
use super::state::State;

#[derive(Clone, Copy)]
struct Journal {
    ticket: u128,
    clean_stamp: Option<u64>,
}

fn parse_journal(text: &str) -> Result<Journal, io::ErrorKind> {
    let text = text.trim_end();
    if let Some(rest) = text.strip_prefix("clean-v1/") {
        let (ticket, stamp) = rest.split_once('/').ok_or(io::ErrorKind::InvalidData)?;
        Ok(Journal {
            ticket: ticket.parse().map_err(|_| io::ErrorKind::InvalidData)?,
            clean_stamp: Some(stamp.parse().map_err(|_| io::ErrorKind::InvalidData)?),
        })
    } else {
        Ok(Journal {
            ticket: text.parse().map_err(|_| io::ErrorKind::InvalidData)?,
            clean_stamp: None,
        })
    }
}

pub(super) struct Remask {
    journal: PathBuf,
    pending: Mutex<Pending>,
}

#[derive(Default)]
struct Pending {
    /// Opaque ticket retained from a previous process. Its matcher is gone.
    interrupted: Option<Result<Journal, io::ErrorKind>>,
    ticket: Option<u128>,
    snapshots: Vec<Arc<KnownSecrets>>,
    recovery_only: bool,
}

impl Remask {
    pub(super) fn new(data: &Path) -> Self {
        let journal = data.join("index-remask.pending");
        let interrupted = match super::local::read_file(&journal, Some(128)) {
            Ok(Some(bytes)) => Some(
                std::str::from_utf8(&bytes)
                    .map_err(|_| io::ErrorKind::InvalidData)
                    .and_then(parse_journal),
            ),
            Ok(None) => None,
            Err(e) => Some(Err(e.kind())),
        };
        Self {
            journal,
            pending: Mutex::new(Pending {
                interrupted,
                ..Pending::default()
            }),
        }
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Called outside the shared secret lock. A separate ticket per addition also
    /// distinguishes an addition concurrent with publication from the batch committed.
    pub(super) fn add(&self, known: Arc<KnownSecrets>) {
        let mut pending = self.pending();
        let ticket = uuid::Uuid::new_v4().as_u128();
        pending.ticket = Some(ticket);
        if !pending.recovery_only {
            pending.snapshots.push(known);
        }
        // Supersede even an interrupted ticket: its matching receipt covers only
        // the old registration. Another crash must leave the newer registration pending.
        if let Err(e) = self.mark(ticket) {
            // If replacement failed (for example on a full volume), invalidate any
            // older receipt before returning. An empty marker fails closed on restart.
            let _ = super::local::overwrite_plain(&self.journal, b"");
            tracing::warn!(kind = ?e.kind(), "search: could not journal a change of masking");
        }
    }

    fn mark(&self, ticket: u128) -> io::Result<()> {
        replace(&self.journal, ticket.to_string().as_bytes())
    }

    pub(super) fn require_owner_recovery(&self) {
        let mut pending = self.pending();
        pending.recovery_only = true;
        pending.snapshots.clear();
    }

    pub(super) fn needed(&self) -> bool {
        let pending = self.pending();
        pending.ticket.is_some() || pending.interrupted.is_some()
    }

    /// Discard just the derived documents under explicit owner consent. The replay
    /// fence is durable first. The consent is removed last so another crash resumes.
    pub(super) fn reset_for_future_appends(
        &self,
        index: &SearchIndex,
        state_file: &Path,
        history: &History,
        permit: navak_files::PinnedLocalFile,
    ) -> Result<(), SearchError> {
        let mut pending = self.pending();
        let options = WriterOptions {
            memory_budget: WRITER_BUDGET,
            threads: 1,
        };
        let mut writer = index.writer(options)?;
        writer.clear()?;
        let mut state = State::new();
        state.opstamp = writer.finish()?;
        state.save(state_file)?;
        index.collect_obsolete_files(options)?;
        match super::local::remove_reserved(&self.journal) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        history.finish_recovery(permit)?;
        *pending = Pending::default();
        Ok(())
    }

    /// Called with the engine's writer mutex held. Each retry starts from the
    /// committed index, which already contains all previously applied labels.
    pub(super) fn run(
        &self,
        index: &SearchIndex,
        state_file: &Path,
        history: &History,
    ) -> Result<(), SearchError> {
        let options = WriterOptions {
            memory_budget: WRITER_BUDGET,
            threads: 1,
        };
        if self.pending().recovery_only {
            return Err(SearchError::MaskingIncomplete(RECOVERY));
        }
        let interrupted = self.pending().interrupted;
        if let Some(previous) = interrupted {
            let previous = previous.map_err(|_| SearchError::MaskingIncomplete(RECOVERY))?;
            if let Some(stamp) = previous
                .clean_stamp
                .filter(|s| index.committed_opstamp().ok() == Some(*s))
            {
                finish(index, state_file, options, (stamp, stamp))?;
            } else if let Some((_, before, after)) = index
                .remask_receipt()?
                .filter(|(ticket, _, _)| *ticket == previous.ticket)
            {
                finish(index, state_file, options, (before, after))?;
                // Also supports receipts written by an earlier engine without replay fences.
                for session in index.previously_masked_sessions()? {
                    history.protect(&session)?;
                }
            } else {
                return Err(SearchError::MaskingIncomplete(RECOVERY));
            }
            let mut pending = self.pending();
            if let Some(ticket) = pending.ticket {
                self.mark(ticket)?;
            } else {
                super::local::remove_reserved(&self.journal)?;
            }
            pending.interrupted = None;
        }
        let (ticket, snapshots) = {
            let pending = self.pending();
            let Some(ticket) = pending.ticket else {
                return Ok(());
            };
            self.mark(ticket)?;
            (ticket, pending.snapshots.clone())
        };
        let last = index.remask_receipt()?;
        let receipt = match last {
            Some((id, before, after)) if id == ticket => (before, after),
            _ => {
                let before = index.committed_opstamp()?;
                if State::load(state_file).opstamp != before {
                    if let Some((_, prior, current)) = last {
                        finish(index, state_file, options, (prior, current))?;
                    } else {
                        return Err(SearchError::MaskingIncomplete(RECOVERY));
                    }
                }
                let known = match snapshots.as_slice() {
                    [one] => Arc::clone(one),
                    many => Arc::new(KnownSecrets::union(many.iter().map(Arc::as_ref))),
                };
                let result =
                    index.remask_text_protecting(options, &known, Lang::En, ticket, |session| {
                        history.protect(session)
                    })?;
                if before == result.opstamp {
                    let pending = self.pending();
                    if pending.ticket == Some(ticket) {
                        replace(
                            &self.journal,
                            format!("clean-v1/{ticket}/{before}").as_bytes(),
                        )?;
                    }
                }
                tracing::info!(
                    inspected = result.inspected,
                    rewritten = result.rewritten,
                    segments = result.replaced_segments,
                    "search: remasked stored text"
                );
                (before, result.opstamp)
            }
        };
        finish(index, state_file, options, receipt)?;
        let mut pending = self.pending();
        if pending.ticket != Some(ticket) {
            // This prefix has a committed mask, replay fences and completed GC. Only
            // registrations appended while the writer ran still need their matchers.
            drop(pending.snapshots.drain(..snapshots.len()));
            return Err(SearchError::Io(io::ErrorKind::WouldBlock));
        }
        super::local::remove_reserved(&self.journal)?;
        pending.ticket = None;
        pending.snapshots.clear();
        Ok(())
    }
}

fn finish(
    index: &SearchIndex,
    path: &Path,
    options: WriterOptions,
    (before, after): (u64, u64),
) -> Result<(), SearchError> {
    let mut state = State::load(path);
    if state.opstamp != after {
        if state.opstamp != before {
            return Err(SearchError::MaskingIncomplete(RECOVERY));
        }
        state.opstamp = after;
        state.save(path)?;
    }
    index.collect_obsolete_files(options)
}
