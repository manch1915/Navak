use navak_ipc::ListSessions;
use navak_store::SessionFilter;

pub(crate) fn session_filter(params: ListSessions) -> SessionFilter {
    SessionFilter {
        project: params.project_id,
        agent: None,
        state: params.state,
        class: params.class,
        origin: params.origin,
        query: params.query,
        // Ids are lower-case UUIDs; a prefix typed in capitals still matches.
        id_prefix: params
            .id_prefix
            .map(|prefix| prefix.trim().to_ascii_lowercase()),
        archived: params.archived,
        agent_session_id: params.agent_session_id,
        limit: if params.limit == 0 {
            u32::MAX
        } else {
            params.limit
        },
        offset: params.offset,
    }
}
