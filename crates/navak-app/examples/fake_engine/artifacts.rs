//! Small, versioned documents for window scenarios.

use navak_core::model::SessionId;
use navak_ipc::{
    ArtifactLibraryReply as View, ArtifactLibraryRequest as Request, ArtifactRow, Reply, RpcError,
};
use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};

const ITEMS: [(&str, &str, &str, &[&str]); 2] = [
    (
        "release",
        "План выпуска",
        "markdown",
        &[
            "# План выпуска\n\n1. Собрать приложение.",
            "# План выпуска\n\n1. Собрать приложение.\n2. Проверить обновление.",
            "# План выпуска\n\n1. Собрать приложение.\n2. Проверить обновление.\n3. Опубликовать журнал изменений.",
        ],
    ),
    (
        "metrics",
        "Запуск приложения",
        "mermaid",
        &[
            "flowchart LR\n  A[Запуск] --> B[Главное окно]",
            "flowchart LR\n  A[Запуск] --> B[Движок] --> C[Главное окно]",
        ],
    ),
];

pub(super) fn handle(
    bin: &Mutex<HashSet<String>>,
    owner: &SessionId,
    request: Request,
) -> Result<Reply, RpcError> {
    let mut bin = bin.lock().unwrap_or_else(PoisonError::into_inner);
    let view = match request {
        Request::List {
            session_id,
            trash,
            offset,
        } => {
            let items = ITEMS
                .iter()
                .filter(|(id, ..)| {
                    bin.contains(*id) == trash
                        && (session_id.is_none() || session_id.as_ref() == Some(owner))
                })
                .skip(offset as usize)
                .map(|(id, title, kind, versions)| ArtifactRow {
                    id: (*id).into(),
                    title: (*title).into(),
                    kind: (*kind).into(),
                    latest: versions.len() as u32,
                })
                .collect();
            View::Page { items, next: None }
        }
        Request::Trash { id } | Request::Restore { id }
            if !ITEMS.iter().any(|(key, ..)| *key == id) =>
        {
            return Err(RpcError::bad_request("unknown artifact"));
        }
        Request::Trash { id } => {
            bin.insert(id);
            View::Changed
        }
        Request::Restore { id } => {
            bin.remove(&id);
            View::Changed
        }
        Request::ExportSource { id, version } => {
            use base64::{Engine as _, engine::general_purpose::STANDARD};
            let (_, _, _, versions) = ITEMS
                .iter()
                .find(|(key, ..)| *key == id && !bin.contains(&id))
                .ok_or_else(|| RpcError::bad_request("unknown artifact"))?;
            View::ExportSource {
                id,
                version,
                base64: STANDARD.encode(version_text(versions, version)?),
            }
        }
        Request::Read { id, version } => {
            let (_, _, _, versions) = ITEMS
                .iter()
                .find(|(key, ..)| *key == id && !bin.contains(&id))
                .ok_or_else(|| RpcError::bad_request("unknown artifact"))?;
            let version = version.unwrap_or(versions.len() as u32);
            let text = version_text(versions, version)?.to_owned();
            View::Text {
                id,
                version,
                text,
                truncated: false,
            }
        }
        Request::ExportDiagram {
            id,
            version,
            format: navak_ipc::ArtifactDiagramFormat::Png,
        } if id == "metrics" && !bin.contains(&id) => {
            // Static fixture pictures of ITEMS' two-node and three-node flows. No renderer runs.
            let base64 = match version {
                1 => {
                    "iVBORw0KGgoAAAANSUhEUgAAARQAAABOAgMAAACcfAHPAAAADFBMVEX1+Pze6/01WIQYKT5+nP/ZAAABn0lEQVR42u2VsWrcQBCGPw9nIVS5CqqMKhPuIfISAWFcbelHcJdJd4+QcpscYtPkGfIQh0tx1eEqlTgOI1KsnEh3WskJh0mxfzNo99M/u7PaEURFRUVFvaUuAKmC0xv1cQYRIA0nKbo4gyyA4lsQ+fiCTiMCfAon+tHFGUSA5zDys4sziJzljKJLdPlXl6WdAJ19pUuzmmA25pUudR2A7N/VJbPLqhCxOnzPd5elOnGCZioWsWlWpFQjLnl735hdkhgZrkoUoGGjpcI7m6xI7rkGuTt1yczem5Hq76I65yre+wc/anZ5TX7gAZJWT6tbSbeT66N9P3aHiFMHZBaQOrOjdalvDBzy/lBZluWtz6hSUmoJNLc+qxmv7r6LW0aGa7Q/2BbjZ1QUvufv2A94zAC2eVqwS1jBQU7rkj08GWiN2H4eaP2stmucwpPZKocvbKFd//mrff0+yKy9hVx22BHS1+V67DaKnuNO35ylMzzGXvcfuizC01ddnEEE+BxGPnRxBlkAdfhrbV56xjQivX4wovqoZUwgUVFRUVFvp19ounGdQHNB0gAAAABJRU5ErkJggg=="
                }
                2 => {
                    "iVBORw0KGgoAAAANSUhEUgAAAaAAAABOAgMAAAAbYSqMAAAADFBMVEX1+Pze6/01WIQYKT5+nP/ZAAACFklEQVR42u2WsYrbQBCGvww+IVSlCqqMqiP4IfISARFSiVRHHuBwlUxcmTxByiVwxihNniEPYa4UqsxVqYwxiUixsq21JftyOlzt3wze/Tz/7Gq0K/Dy8vLy8vLyOq8XgMw7pxdqY39EgLC7jqSO/ZEBkPzoRN5u0d6IAJ+7a/lVx/6IAH+6kd917I/IpbrOG3kjb/S8RiNzls5PzebmkUar6Vnm3ak0i+yRRkXRAZnzO2P+7xlFZjRPRIy6/wubmyd8VzUjXMYiI80lFzRSMYgJoyRk3mIUVzerbBkEmbhrE92nS5UqkSJVl7HIioWmCq9MMCW4YQjy3gKD5noyDQHiIrzdPWAAXv+1vyqbM/wwrpKPt22ITgCyaVwQl8FYCdaqR80wl3o7hgcbfN9oLQ0ph8dMjYzINQciA0gR7fa3uSKK6yxm42RIAZnp3X5gMlu7Fg1Ey5R0kiqsbH+usvZm2KYoaR22GjMsjxiLFGhzsErauy5J7CfNkrXDsysrttnG60+auUzm5DNxmLAMmMKm7qSmUTR+yKDKxDRLqVsAgK9zzRUpqiRXh7FIpNWMXOEhK5XNN0qoZvsPyLufTv3aKPWqxmpEVfXwTTxA2nQ1aztURS90el+foBV9PqN7f/F5owsYDbqnX7advU9CBPjSjbypY39kABTdb+Fqe4H0RuToFnBUtF4UT0W8vLy8vLy8vM7pHx01rFPhC5MdAAAAAElFTkSuQmCC"
                }
                _ => return Err(RpcError::not_found("unknown fixture diagram version")),
            };
            View::ExportDiagram {
                id,
                version,
                format: navak_ipc::ArtifactDiagramFormat::Png,
                base64: base64.into(),
            }
        }
        Request::ExportDiagram { .. } | Request::RenderPage { .. } => {
            return Err(RpcError::new(
                navak_ipc::ErrorCode::Unavailable,
                "artifact renderer requires the local engine",
            ));
        }
        Request::Compare { id, from, to } => {
            let (_, _, _, versions) = ITEMS
                .iter()
                .find(|(key, ..)| *key == id && !bin.contains(&id))
                .ok_or_else(|| RpcError::bad_request("unknown artifact"))?;
            let before = version_text(versions, from)?;
            let after = version_text(versions, to)?;
            let same = before
                .lines()
                .zip(after.lines())
                .take_while(|(a, b)| a == b)
                .count();
            let mut lines = vec![format!(
                "--- v{from}\n+++ v{to}\n@@ -1,{} +1,{} @@",
                before.lines().count(),
                after.lines().count()
            )];
            lines.extend(before.lines().take(same).map(|line| format!(" {line}")));
            lines.extend(before.lines().skip(same).map(|line| format!("-{line}")));
            lines.extend(after.lines().skip(same).map(|line| format!("+{line}")));
            let text = lines.join("\n");
            View::Text {
                id,
                version: to,
                text,
                truncated: false,
            }
        }
    };
    Ok(Reply::ArtifactLibrary(Box::new(view)))
}

fn version_text<'a>(versions: &[&'a str], version: u32) -> Result<&'a str, RpcError> {
    version
        .checked_sub(1)
        .and_then(|n| versions.get(n as usize))
        .copied()
        .ok_or_else(|| RpcError::bad_request("unknown version"))
}

/// The fixture holds only synthetic entries in memory. It has no upload transport.
#[derive(Default)]
pub(super) struct Publications(Mutex<PublicationState>);

#[derive(Default)]
struct PublicationState {
    destination: Option<(String, Option<String>)>,
    cards: Vec<navak_ipc::OutboxEntry>,
}

impl Publications {
    pub(super) fn handle(
        &self,
        bin: &Mutex<HashSet<String>>,
        owner: &SessionId,
        request: navak_ipc::PublicationRequest,
    ) -> Result<Reply, RpcError> {
        use navak_core::outbox::{OutboxState, TextSource, is_outbox_key};
        use navak_ipc::{PublicationReply, PublicationRequest as Call, PublicationStatus};
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match request {
            Call::Status => {}
            Call::Configure {
                url,
                public_url,
                token,
            } => {
                let folder = |raw: String| {
                    let target = navak_artifacts::PublishTarget::WebdavPut { url: raw.clone() };
                    if target.validate().is_err()
                        || token
                            .as_ref()
                            .is_some_and(|t| !t.expose().is_empty() && raw.contains(t.expose()))
                    {
                        return Err(RpcError::bad_request("invalid fixture address"));
                    }
                    Ok(format!("{}/", raw.trim_end_matches('/')))
                };
                let url = folder(url)?;
                let public = public_url.map(folder).transpose()?;
                if token.as_ref().is_none_or(|t| t.expose().is_empty())
                    && state
                        .destination
                        .as_ref()
                        .is_none_or(|(old, _)| old != &url)
                {
                    return Err(RpcError::bad_request("fixture credential required"));
                }
                state.destination = Some((url, public));
            }
            Call::Disable => state.destination = None,
            Call::Hold {
                session_id,
                id,
                version,
                operation_id,
            } => {
                let Some((url, public)) = &state.destination else {
                    return Err(RpcError::conflict("fixture destination unavailable"));
                };
                if &session_id != owner
                    || bin
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .contains(&id)
                    || !is_outbox_key(&operation_id)
                {
                    return Err(RpcError::not_found("fixture artifact unavailable"));
                }
                let (_, title, kind, versions) = ITEMS
                    .iter()
                    .find(|(key, ..)| *key == id)
                    .ok_or_else(|| RpcError::not_found("fixture artifact unavailable"))?;
                let text = version_text(versions, version)?;
                let kind = navak_artifacts::ArtifactKind::parse(kind)
                    .map_err(|_| RpcError::bad_request("unknown fixture kind"))?;
                let leaf = format!("{id}-v{version}.{}", kind.source_extension());
                let recipient = format!("{url}{leaf}");
                let link = format!("{}{leaf}", public.as_ref().unwrap_or(url));
                let target = navak_artifacts::PublishTarget::WebdavPut {
                    url: recipient.clone(),
                };
                let review = navak_artifacts::PublishRequest::new(
                    &id,
                    version,
                    title,
                    kind,
                    text.as_bytes(),
                    target,
                    &str::to_owned,
                )
                .map_err(|_| RpcError::bad_request("invalid fixture publication"))?;
                let review = serde_json::to_string(&navak_artifacts::PublicationReview {
                    publication: review,
                    public_url: link,
                })
                .map_err(|_| RpcError::internal("fixture review unavailable"))?;
                let card_id = if let Some(old) = state
                    .cards
                    .iter()
                    .find(|c| c.idempotency_key == operation_id)
                {
                    if old.text != review {
                        return Err(RpcError::conflict("operation reused"));
                    }
                    old.id.clone()
                } else {
                    let card_id = format!("fixture-artifact-publication-{}", state.cards.len() + 1);
                    state.cards.push(navak_ipc::OutboxEntry {
                        id: card_id.clone(),
                        session_id,
                        class: navak_core::outbox::ARTIFACT_PUBLISH_CLASS.into(),
                        recipient,
                        text: review,
                        source: TextSource::AgentFile,
                        translation: None,
                        idempotency_key: operation_id,
                        state: OutboxState::Pending,
                        cwd: None,
                        edited: false,
                        revision: 0,
                        failure: None,
                        created_at: super::now_ms(),
                        decided_at: None,
                        finished_at: None,
                        result: None,
                        mcp: None,
                    });
                    card_id
                };
                return Ok(Reply::ArtifactPublication(PublicationReply::Held(
                    navak_ipc::PublicationHeld {
                        id: card_id,
                        revision: 0,
                    },
                )));
            }
        }
        let dest = state.destination.as_ref();
        Ok(Reply::ArtifactPublication(PublicationReply::Settings(
            PublicationStatus {
                url: dest.map(|d| d.0.clone()),
                public_url: dest.and_then(|d| d.1.clone()),
                has_token: dest.is_some(),
            },
        )))
    }

    pub(super) fn page(
        &self,
        q: &navak_ipc::OutboxQuery,
        mut base: navak_ipc::OutboxPage,
    ) -> navak_ipc::OutboxPage {
        if q.before.is_none() && q.state.is_none_or(|s| s == navak_ipc::OutboxState::Pending) {
            let rows = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            base.entries.splice(
                0..0,
                rows.cards
                    .iter()
                    .rev()
                    .filter(|c| q.session_id.as_ref().is_none_or(|sid| sid == &c.session_id))
                    .cloned(),
            );
            base.entries
                .truncate(q.limit.unwrap_or(navak_ipc::DEFAULT_OUTBOX_LIMIT) as usize);
        }
        base
    }

    pub(super) fn detail(&self, id: &str) -> Option<navak_ipc::OutboxDetail> {
        let entry = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .cards
            .iter()
            .find(|c| c.id == id)?
            .clone();
        let log = vec![navak_ipc::OutboxLogRecord {
            at: entry.created_at,
            actor: navak_ipc::OutboxActor::Engine,
            telegram_user_id: None,
            step: navak_ipc::OutboxStep::Create,
            from: None,
            to: entry.state,
        }];
        Some(navak_ipc::OutboxDetail { entry, log })
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;
    use navak_ipc::{
        OutboxPage, OutboxQuery, PublicationReply, PublicationRequest as Call, SecretValue,
    };

    #[test]
    fn configured_fixture_places_one_selected_version_in_the_visible_queue() {
        let fake = Publications::default();
        let bin = Mutex::default();
        let owner = SessionId("session".into());
        let put = |call| fake.handle(&bin, &owner, call);
        let hold = |session_id: SessionId| Call::Hold {
            session_id,
            id: "release".into(),
            version: 2,
            operation_id: "click".into(),
        };
        assert!(put(hold(owner.clone())).is_err());
        put(Call::Configure {
            url: "https://example.test/dav/".into(),
            public_url: Some("https://example.test/view/".into()),
            token: Some(SecretValue::new("test-input")),
        })
        .unwrap();
        assert!(put(hold(SessionId("other".into()))).is_err());
        let Ok(Reply::ArtifactPublication(PublicationReply::Held(card))) = put(hold(owner.clone()))
        else {
            panic!("expected fixture card")
        };
        put(hold(owner.clone())).unwrap();
        let queue = fake.page(
            &OutboxQuery {
                state: Some(navak_ipc::OutboxState::Pending),
                session_id: Some(owner.clone()),
                before: None,
                limit: None,
            },
            OutboxPage::default(),
        );
        assert_eq!(queue.entries.len(), 1);
        let detail = fake.detail(&card.id).unwrap();
        assert_eq!(queue.entries[0], detail.entry);
        let review: navak_artifacts::PublicationReview =
            serde_json::from_str(&detail.entry.text).unwrap();
        assert_eq!(review.publication.version, 2);
        assert_eq!(review.public_url, "https://example.test/view/release-v2.md");
        assert!(!detail.entry.text.contains("test-input"));
        put(Call::Disable).unwrap();
        assert!(put(hold(owner.clone())).is_err());
    }
}
