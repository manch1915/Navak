//! Correlation and ownership on one native connection. No page data enters this table.
use super::*;
use navak_browser_tools::TabRegistry;
use std::collections::{BTreeMap, VecDeque};

const MAX_GROUPS: usize = 32;
const MAX_OPENS: usize = 32;
const MAX_TABS: usize = 256;

pub(super) struct Group {
    pub(super) access: ArtifactSession,
    release: Option<(String, bool)>,
    announced: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Queued,
    Issued,
    Ready(u32),
    Release {
        tab: u32,
        delivery: String,
        sent: bool,
    },
}
struct Open {
    id: String,
    group: String,
    label: String,
    wake: Option<oneshot::Sender<OpenSignal>>,
    abandoned: bool,
    phase: Phase,
}

#[derive(Default)]
pub(in crate::browser_stop) struct PortTabs {
    pub(super) grant: Option<String>,
    pub(super) groups: BTreeMap<String, Group>,
    tabs: TabRegistry,
    opens: VecDeque<Open>,
}

impl std::fmt::Debug for PortTabs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortTabs")
            .field("groups", &self.groups.len())
            .field("opens", &self.opens.len())
            .finish_non_exhaustive()
    }
}

impl PortTabs {
    pub(in crate::browser_stop) fn negotiate(&mut self, grant: Option<&str>) {
        if self.grant.as_deref() != grant {
            *self = Self {
                grant: grant.map(str::to_owned),
                ..Self::default()
            };
        }
    }

    /// Only an owner stop supplies this reason. Revocation or a disconnected port
    /// still closes the channel without authorizing a reply.
    pub(in crate::browser_stop) fn stop(&mut self) {
        for open in &mut self.opens {
            if let Some(waiter) = open.wake.take() {
                let _ = waiter.send(Err(STOPPED_BY_USER));
            }
        }
        *self = Self::default();
    }

    pub(super) fn accepts(&self, report: &navak_ipc::BrowserTabReport) -> bool {
        self.grant.as_deref() == Some(report.grant.as_str()) && report.valid()
    }

    pub(super) fn group(&self, access: &ArtifactSession) -> Option<&str> {
        self.groups
            .iter()
            .find(|(_, g)| g.release.is_none() && g.access.same_epoch(access))
            .map(|(id, _)| id.as_str())
    }

    pub(super) fn tab_list(&self, group: &str) -> Vec<u32> {
        self.tabs
            .tabs_of(group)
            .into_iter()
            .filter_map(|id| id.parse().ok())
            .filter(|tab| {
                !self.opens.iter().any(|open| {
                    open.group == group
                        && matches!(open.phase,Phase::Release{tab:closing,..} if closing==*tab)
                })
            })
            .collect()
    }

    fn count(&self) -> usize {
        self.groups
            .keys()
            .map(|id| self.tabs.tabs_of(id).len())
            .sum()
    }

    pub(super) fn begin(
        &mut self,
        access: ArtifactSession,
        id: String,
        wake: oneshot::Sender<OpenSignal>,
    ) -> Result<(), &'static str> {
        if self.opens.len() >= MAX_OPENS || self.count() + self.opens.len() >= MAX_TABS {
            return Err("browser tab limit reached");
        }
        let label = access
            .current()
            .ok_or(UNAVAILABLE)?
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(8)
            .collect::<String>();
        let label = if label.is_empty() {
            "session".to_owned()
        } else {
            label
        };
        let group = match self.group(&access) {
            Some(id) => id.to_owned(),
            None if self.groups.len() < MAX_GROUPS => {
                let name = token();
                self.groups.insert(
                    name.clone(),
                    Group {
                        access,
                        release: None,
                        announced: false,
                    },
                );
                name
            }
            None => return Err("browser group limit reached"),
        };
        self.opens.push_back(Open {
            id,
            group,
            label,
            wake: Some(wake),
            abandoned: false,
            phase: Phase::Queued,
        });
        Ok(())
    }

    pub(super) fn owns_ready(&self, access: &ArtifactSession, id: &str) -> Option<u32> {
        let group = self.group(access)?;
        let open = self
            .opens
            .iter()
            .find(|op| op.id == id && op.group == group && !op.abandoned)?;
        let Phase::Ready(tab) = open.phase else {
            return None;
        };
        self.tabs.check(&tab.to_string(), group, false).ok()?;
        Some(tab)
    }

    pub(super) fn accepted(&mut self, id: &str) {
        self.opens.retain(|op| op.id != id);
    }

    pub(super) fn cancel(&mut self, id: &str) {
        let Some(pos) = self.opens.iter().position(|op| op.id == id) else {
            return;
        };
        let op = &mut self.opens[pos];
        let group = op.group.clone();
        op.wake.take();
        op.abandoned = true;
        match op.phase {
            Phase::Queued => {
                self.opens.remove(pos);
            }
            Phase::Issued | Phase::Release { .. } => {}
            Phase::Ready(tab) => {
                if self.tabs.check(&tab.to_string(), &op.group, false).is_ok() {
                    op.phase = Phase::Release {
                        tab,
                        delivery: token(),
                        sent: false,
                    };
                } else {
                    self.opens.remove(pos);
                }
            }
        }
        if self.groups.get(&group).is_some_and(|g| !g.announced)
            && !self.opens.iter().any(|open| open.group == group)
        {
            self.groups.remove(&group);
        }
    }

    pub(super) fn retire(&mut self, group: &str) {
        let Some(g) = self.groups.get_mut(group) else {
            return;
        };
        if g.release.is_some() {
            return;
        }
        g.release = Some((token(), false));
        for tab in self.tabs.release_session(group) {
            self.tabs.forget(&tab);
        }
        self.opens.retain_mut(|op| {
            if op.group != group {
                return true;
            }
            op.wake.take();
            op.abandoned = true;
            // An already delivered creation must finish before the group is released.
            op.phase == Phase::Issued || matches!(op.phase, Phase::Release { sent: true, .. })
        });
    }

    pub(super) fn destination(&self, event: &BrowserTabEvent) -> Option<(String, ArtifactSession)> {
        let group = match event {
            BrowserTabEvent::Opened { delivery, .. } => {
                &self
                    .opens
                    .iter()
                    .find(|op| &op.id == delivery && op.phase == Phase::Issued)?
                    .group
            }
            BrowserTabEvent::Moved {
                to: Some(group), ..
            } => group,
            _ => return None,
        };
        self.groups
            .get(group)
            .map(|g| (group.clone(), g.access.clone()))
    }
    pub(super) fn apply(&mut self, event: BrowserTabEvent) {
        use BrowserTabEvent::{Applied, Closed, Failed, Moved, Opened};
        let failed = matches!(&event, BrowserTabEvent::Failed { .. });
        match event {
            Opened { delivery, tab } => {
                let Some(pos) = self
                    .opens
                    .iter()
                    .position(|op| op.id == delivery && op.phase == Phase::Issued)
                else {
                    return;
                };
                let group = self.opens[pos].group.clone();
                if self.groups.get(&group).is_none_or(|g| g.release.is_some()) {
                    self.opens.remove(pos);
                    return;
                }
                let key = tab.to_string();
                if self.tabs.register_owner_tab(&key).is_err() {
                    self.opens.remove(pos);
                    return;
                }
                if self.tabs.share_owner_tab(&key, &group, false).is_err() {
                    self.tabs.forget(&key);
                    self.opens.remove(pos);
                    return;
                }
                let op = &mut self.opens[pos];
                op.phase = Phase::Ready(tab);
                if op.abandoned
                    || op
                        .wake
                        .take()
                        .is_none_or(|reply| reply.send(Ok(())).is_err())
                {
                    self.cancel(&delivery);
                }
            }
            Applied { delivery } | Failed { delivery } => {
                if let Some(pos)=self.opens.iter().position(|op|
                    (failed && op.id==delivery && op.phase==Phase::Issued) ||
                    matches!(&op.phase,Phase::Release{delivery:current,sent:true,..} if *current==delivery)) {
                    if failed && matches!(&self.opens[pos].phase,Phase::Release{..}) {
                        if let Phase::Release{delivery,sent,..}=&mut self.opens[pos].phase { *delivery=token();*sent=false; }
                    } else if let Some(op)=self.opens.remove(pos)
                        && let Phase::Release{tab,..}=op.phase
                        && self.tabs.check(&tab.to_string(),&op.group,false).is_ok(){
                            self.tabs.forget(&tab.to_string());
                    }
                    return
                }
                if let Some(id) = self
                    .groups
                    .iter()
                    .find(|(_, g)| matches!(&g.release,Some((current,true)) if *current==delivery))
                    .map(|(id, _)| id.clone())
                {
                    if failed {
                        if let Some(group) = self.groups.get_mut(&id) {
                            group.release = Some((token(), false));
                        }
                    } else {
                        self.groups.remove(&id);
                        self.opens.retain(|op| op.group != id);
                    }
                }
            }
            Moved { tab, from, to } => {
                let key = tab.to_string();
                let current = self
                    .tabs
                    .get(&key)
                    .and_then(|record| record.session.as_deref());
                if current != from.as_deref() {
                    return;
                }
                self.membership_changed(tab);
                self.tabs.forget(&key);
                if let Some(dest) = to
                    && self.groups.get(&dest).is_some_and(|g| g.release.is_none())
                    && self.count() < MAX_TABS
                    && self.tabs.register_owner_tab(&key).is_ok()
                {
                    let _ = self.tabs.share_owner_tab(&key, &dest, false);
                }
            }
            Closed { tab } => {
                self.membership_changed(tab);
                self.tabs.forget(&tab.to_string());
            }
        }
    }

    fn membership_changed(&mut self, tab: u32) {
        // A later move back into the same group must not revive a cancelled release.
        self.opens.retain(
            |op| !matches!(op.phase, Phase::Ready(id) | Phase::Release{tab:id,..} if id==tab),
        );
    }

    pub(super) fn next(&mut self) -> Option<BrowserTabCommand> {
        let grant = self.grant.clone()?;
        // A lost result for an abandoned open retains its bounded correlation slot.
        // It cannot block cleanup or work in a different live group.
        for (group, g) in &mut self.groups {
            if let Some((delivery, sent)) = &mut g.release
                && !*sent
            {
                *sent = true;
                return Some(BrowserTabCommand {
                    grant,
                    delivery: delivery.clone(),
                    group: group.clone(),
                    action: BrowserTabAction::ReleaseGroup,
                });
            }
        }
        self.opens.retain(|op| !matches!(&op.phase,Phase::Release{tab,sent:false,..} if self.tabs.check(&tab.to_string(),&op.group,false).is_err()));
        for op in &mut self.opens {
            let (action, delivery) = match &mut op.phase {
                Phase::Release {
                    tab,
                    delivery,
                    sent,
                } => {
                    if *sent {
                        continue;
                    }
                    *sent = true;
                    (BrowserTabAction::ReleaseTab { tab: *tab }, delivery.clone())
                }
                Phase::Queued => {
                    op.phase = Phase::Issued;
                    if let Some(group) = self.groups.get_mut(&op.group) {
                        group.announced = true;
                    }
                    (
                        BrowserTabAction::OpenBlank {
                            label: op.label.clone(),
                        },
                        op.id.clone(),
                    )
                }
                _ => continue,
            };
            return Some(BrowserTabCommand {
                grant,
                delivery,
                group: op.group.clone(),
                action,
            });
        }
        None
    }
}
