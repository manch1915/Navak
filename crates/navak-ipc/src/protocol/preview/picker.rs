//! A manual selection on the visible tab of an approved project preview.

use std::num::{NonZeroU32, NonZeroU64};

use serde::{Deserialize, Serialize};

#[cfg(windows)]
pub(crate) const SINCE_MINOR: u32 = 56;

/// Minor at which a desktop can show and send an owner's structural excerpt.
pub const PICK_FRAGMENT_SINCE_MINOR: u32 = 62;

/// Minor supporting masked selected markup and computed layout properties.
pub const PICK_DETAILS_SINCE_MINOR: u32 = 79;

/// Operation on one selection gesture. Only its owner can collect its result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewPickAction {
    /// Show the native element picker.
    Start,
    /// Check for one click without blocking the window.
    Read,
    /// Dismiss this particular picker.
    Cancel,
}

/// A separate ticket for each gesture, scoped to a tab, view and desktop connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewPickRequest {
    /// The instance opened by this desktop connection.
    pub view_id: NonZeroU64,
    /// The tab visible when the owner began the gesture.
    pub tab: NonZeroU32,
    /// Monotonic number issued by the view for this gesture.
    pub ticket: NonZeroU64,
    /// Explicit operation.
    pub action: PreviewPickAction,
    /// Occurrences still in this desktop's draft when starting a gesture (1.60).
    /// The engine may discard absent grants. These values cannot create a grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained: Option<Vec<PreviewPickedElement>>,
}

impl PreviewPickRequest {
    /// Track or poll the same gesture without repeating its draft snapshot.
    pub fn with_action(&self, action: PreviewPickAction) -> Self {
        Self {
            view_id: self.view_id,
            tab: self.tab,
            ticket: self.ticket,
            action,
            retained: None,
        }
    }
}

pub use navak_core::preview::PreviewPickedElement;

/// A picked layout element may include an attribute-free structural excerpt (1.62).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreviewPickReply {
    /// Waiting for the owner's click.
    Pending {
        /// The original tab.
        tab: NonZeroU32,
        /// The original gesture.
        ticket: NonZeroU64,
    },
    /// The document, tab or gesture ceased to be current.
    Cancelled {
        /// The original tab.
        tab: NonZeroU32,
        /// The original gesture.
        ticket: NonZeroU64,
    },
    /// A single result that can be added to the draft.
    Picked {
        /// The original tab.
        tab: NonZeroU32,
        /// The original gesture.
        ticket: NonZeroU64,
        /// The selected document element.
        element: PreviewPickedElement,
    },
}

impl PreviewPickReply {
    /// Produce the exact selection the connected desktop can show and grant.
    pub fn for_peer(mut self, minor: u32) -> Self {
        if let Self::Picked { element, .. } = &mut self {
            if minor < PICK_DETAILS_SINCE_MINOR {
                element.omit_details();
            }
            if minor < PICK_FRAGMENT_SINCE_MINOR {
                element.omit_fragment();
            }
        }
        self
    }

    /// Check identity and possible states for the operation that produced this reply.
    pub fn answers(&self, req: &PreviewPickRequest) -> bool {
        let (tab, ticket) = match self {
            Self::Pending { .. } if req.action == PreviewPickAction::Cancel => return false,
            Self::Picked { .. } if req.action != PreviewPickAction::Read => return false,
            Self::Pending { tab, ticket }
            | Self::Cancelled { tab, ticket }
            | Self::Picked { tab, ticket, .. } => (tab, ticket),
        };
        (*tab, *ticket) == (req.tab, req.ticket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_pre_fragment_desktop_sees_and_grants_exactly_the_legacy_element() {
        let mut plain = json!({"state":"picked", "tab":2, "ticket":7, "element":{"tag":"main", "selector":":root"}});
        let legacy = plain.clone();
        plain["element"]["inner"] = json!("<section>…");
        let reply: PreviewPickReply = serde_json::from_value(plain.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(reply.clone().for_peer(61)).unwrap(),
            legacy
        );
        assert_eq!(serde_json::to_value(reply.for_peer(62)).unwrap(), plain);
    }

    #[test]
    fn picked_markup_downgrades_to_the_exact_grant_on_earlier_desktops() {
        let legacy = json!({"state":"picked","tab":1,"ticket":2,"element":{"tag":"main","selector":":root","inner":"…"}});
        let mut current = legacy.clone();
        current["element"]["details"] = json!({"selector":"#item","html":"<main>…</main>","html_truncated":false,"computed":[["display","grid"]]});
        let reply: PreviewPickReply = serde_json::from_value(current.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(reply.clone().for_peer(79)).unwrap(),
            current
        );
        assert_eq!(serde_json::to_value(reply.for_peer(78)).unwrap(), legacy);
    }

    #[test]
    fn only_a_structural_path_and_known_tag_can_enter_a_draft() {
        let element = |tag: &str, selector: &str| {
            serde_json::from_value::<PreviewPickedElement>(json!({"tag":tag,"selector":selector}))
        };
        assert!(element("element", ":root").is_ok());
        assert!(element("button", ":root > :nth-child(2) > :nth-child(100000)").is_ok());
        for selector in [
            "",
            "#private",
            ":root input",
            ":root > :nth-child(01)",
            ":root > :nth-child(+1)",
            ":root > :nth-child(0)",
            ":root > :nth-child(100001)",
        ] {
            assert!(element("button", selector).is_err());
        }
        assert!(element("custom-tag", ":root").is_err());
        assert!(element("div", &format!(":root{}", " > :nth-child(1)".repeat(32))).is_err());
        assert!(
            serde_json::from_value::<PreviewPickedElement>(
                json!({"tag":"input", "selector":":root", "value":"sample"})
            )
            .is_err()
        );
    }

    #[test]
    fn a_pick_is_delivered_only_on_the_read_that_matches_its_ticket_and_tab() {
        let request: PreviewPickRequest =
            serde_json::from_value(json!({"view_id":1,"tab":2,"ticket":7,"action":"read"}))
                .unwrap();
        let picked: PreviewPickReply = serde_json::from_value(json!({"tab":2,"ticket":7,"state":"picked","element":{"tag":"main","selector":":root"}})).unwrap();
        assert!(picked.answers(&request));
        assert!(!picked.answers(&PreviewPickRequest {
            ticket: NonZeroU64::MIN,
            ..request.with_action(PreviewPickAction::Read)
        }));
        assert!(!picked.answers(&PreviewPickRequest {
            tab: NonZeroU32::MIN,
            ..request.with_action(PreviewPickAction::Read)
        }));
        assert!(!picked.answers(&request.with_action(PreviewPickAction::Start)));
        assert!(!picked.answers(&request.with_action(PreviewPickAction::Cancel)));
    }
}
