//! An installed command can propose a version of a selected-session artifact.
//! The existing publication route constructs the address, review and sealed target.
use super::session_feed::{CancelPublication, SessionChannel, hold_publisher};
use super::*;
use navak_plugins::outbox_propose::{InputError, Proposal, ProposalAnswer};
use navak_store::Error::PluginSendDenied;
use std::sync::Mutex;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    artifact_id: String,
    version: u32,
    operation: String,
}

#[cfg(test)]
mod tests;

fn publication(p: &Proposal) -> Result<Publication, ProposalAnswer> {
    p.validate().map_err(|error| match error {
        InputError::Limit => ProposalAnswer::Limit,
        InputError::Denied => ProposalAnswer::Denied,
    })?;
    if p.kind != navak_store::ARTIFACT_PUBLISH_CLASS {
        return Err(ProposalAnswer::Denied);
    }
    let v: Publication =
        serde_json::from_str(&p.payload_json).map_err(|_| ProposalAnswer::Denied)?;
    if !v.artifact_id.strip_prefix("art-").is_some_and(|hex| {
        hex.len() == 16
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) || v.version == 0
        || !uuid::Uuid::parse_str(&v.operation).is_ok_and(|u| u.to_string() == v.operation)
    {
        return Err(ProposalAnswer::Denied);
    }
    Ok(v)
}

impl SessionChannel {
    pub(super) async fn propose(&self, request: &Proposal) -> ProposalAnswer {
        let Some(call) = self.write_call.as_ref().map(Arc::clone) else {
            return ProposalAnswer::Denied;
        };
        let parsed = match publication(request) {
            Ok(p) => p,
            Err(answer) => return answer,
        };
        let Ok((expected, grant)) = self.service.panel_grant(&self.package, &self.review).await
        else {
            return ProposalAnswer::Denied;
        };
        if !grant.granted.outbox_propose || self.session != call.source().id {
            return ProposalAnswer::Denied;
        }
        let Some(publications) = &self.service.publications else {
            return ProposalAnswer::Unavailable;
        };
        let lifetime = CancelPublication(Arc::new(Mutex::new(true)));
        let active = Arc::clone(&lifetime.0);
        let pin = Arc::clone(&self.pin);
        let owner = self.owner.clone();
        let package = self.package.clone();
        let config = self.service.config.clone();
        let masking = self.service.masking.clone();
        let generation = masking.known().generation();
        let held = publications
            .hold_checked(
                self.session.clone(),
                parsed.artifact_id,
                parsed.version,
                parsed.operation,
                move |db, card, target| {
                    let _pin = pin;
                    let commit = db.prepare_plugin_artifact_publication(
                        card,
                        target,
                        &package,
                        &expected,
                        call.source(),
                    )?;
                    let _publisher = hold_publisher(&config, &grant).ok_or(PluginSendDenied)?;
                    masking
                        .known()
                        .at_generation(generation, |_| call.commit(&owner, &active, commit))
                        .unwrap_or(Err(PluginSendDenied))
                },
            )
            .await;
        match held {
            Ok(card) => ProposalAnswer::Held { id: card.id },
            Err(e)
                if matches!(
                    e.code,
                    ErrorCode::BadRequest | ErrorCode::NotFound | ErrorCode::Conflict
                ) =>
            {
                ProposalAnswer::Denied
            }
            Err(e) if e.code == ErrorCode::TooLarge => ProposalAnswer::Limit,
            Err(_) => ProposalAnswer::Unavailable,
        }
    }
}
