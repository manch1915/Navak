//! Owner-selected branches are checked when showing the card, accepting it and dispatching.

use crate::outbox_exec::{OwnerBranch, OwnerPush, VerifiedOwner};
use navak_store::{Store, TelegramBranchGrant, TelegramOwnerLink};

#[derive(Clone, Default)]
pub(crate) struct Branches(Option<OwnerPush>);

impl Branches {
    pub(crate) fn new(policy: OwnerPush) -> Self {
        Self(Some(policy))
    }

    pub(super) async fn for_card(
        &self,
        store: &Store,
        link: TelegramOwnerLink,
        entry_id: &str,
        revision: u32,
        push_pin: String,
    ) -> navak_store::Result<Option<OwnerBranch>> {
        let Some(policy) = &self.0 else {
            return Ok(None);
        };
        let Some((branch, owner)) = policy.verify_pin(&push_pin, None).await else {
            return Ok(None);
        };
        let grant = TelegramBranchGrant {
            link,
            entry_id: entry_id.to_owned(),
            revision,
            push_pin,
            github_user_id: owner.user_id,
            github_repository_id: owner.repository_id,
        };
        let current = store
            .call(move |db| db.record_telegram_branch_card(&grant, crate::providers::ops::now_ms()))
            .await?;
        Ok(current.then_some(branch))
    }

    pub(super) async fn for_press(
        &self,
        store: &Store,
        user: i64,
        id: &str,
        revision: u32,
        masking: &crate::secrets::Masking,
    ) -> navak_store::Result<Option<TelegramBranchGrant>> {
        let entry = id.to_owned();
        let Some(grant) = store
            .call(move |db| db.telegram_branch_card(user, &entry, revision))
            .await?
        else {
            return Ok(None);
        };
        Ok(self
            .recheck(&grant)
            .await
            .filter(|branch| Self::visible(branch, masking))
            .map(|_| grant))
    }

    pub(crate) fn visible(branch: &OwnerBranch, masking: &crate::secrets::Masking) -> bool {
        use navak_telegram::TextFilter as _;
        let target = format!(
            "{}\n{}\n{}",
            branch.repository, branch.branch, branch.commit
        );
        target.len() <= 1024 && super::Filter(masking.clone()).filter(&target) == target
    }

    async fn recheck(&self, grant: &TelegramBranchGrant) -> Option<OwnerBranch> {
        Some(
            self.0
                .as_ref()?
                .verify_pin(&grant.push_pin, Some(identity(grant)))
                .await?
                .0,
        )
    }

    pub(crate) async fn dispatch_target(
        &self,
        grant: &TelegramBranchGrant,
    ) -> Option<(OwnerBranch, String)> {
        let (target, _, tip) = self
            .0
            .as_ref()?
            .verify_dispatch(&grant.push_pin, identity(grant))
            .await?;
        Some((target, tip))
    }

    pub(crate) fn still_allowed(&self, grant: &TelegramBranchGrant, target: &OwnerBranch) -> bool {
        self.0
            .as_ref()
            .and_then(|p| p.candidate(&grant.push_pin))
            .as_ref()
            == Some(target)
    }
}

fn identity(grant: &TelegramBranchGrant) -> VerifiedOwner {
    VerifiedOwner {
        user_id: grant.github_user_id,
        repository_id: grant.github_repository_id,
    }
}
