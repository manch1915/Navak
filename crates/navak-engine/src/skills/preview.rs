//! Revalidate precisely what was shown before accepting an installation.

use super::*;
use navak_redact::KnownSecrets;
use sha2::{Digest as _, Sha256};

pub(super) fn changed() -> RpcError {
    RpcError::new(
        ErrorCode::Changed,
        "the review changed; preview the skill again",
    )
}

pub(super) fn check_identity<'a>(
    known: &KnownSecrets,
    fields: impl IntoIterator<Item = &'a str>,
) -> Result<(), RpcError> {
    if fields.into_iter().any(|value| known.matches(value)) {
        return Err(RpcError::bad_request(
            "the skill identity cannot be shown safely",
        ));
    }
    Ok(())
}

pub(super) struct Review {
    generation: u64,
    digest: [u8; 32],
    replaces: Vec<String>,
}

impl Review {
    pub(super) fn new(generation: u64, view: &SkillPreview) -> Result<Self, RpcError> {
        Ok(Self {
            generation,
            digest: digest(view)?,
            replaces: view.replaces.clone(),
        })
    }

    pub(super) fn listed_replacement(&self, target: &Path) -> bool {
        self.replaces.iter().any(|shown| Path::new(shown) == target)
    }

    pub(super) fn check(
        &self,
        held: &Held,
        generation: u64,
        known: &Arc<KnownSecrets>,
    ) -> Result<(), RpcError> {
        if self.generation == generation {
            return Ok(());
        }
        let report = Scanner::builtin()
            .map_err(skills_error)?
            .with_known(known.clone())
            .scan(&held.staged.card().skill);
        let current = preview_view(&held.id, &held.staged, &report, known, &self.replaces)?;
        if digest(&current)? != self.digest {
            return Err(changed());
        }
        Ok(())
    }
}

fn digest(view: &SkillPreview) -> Result<[u8; 32], RpcError> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, view)
        .map_err(|_| RpcError::internal("could not encode the skill review"))?;
    Ok(hash.finalize().into())
}
