//! Manual recording of the owner's visible local preview (1.58).
use serde::{Deserialize, Serialize};
use std::num::{NonZeroU32, NonZeroU64};

#[cfg(windows)]
pub(crate) const SINCE_MINOR: u32 = 58;
/// Operation explicitly selected in one registered desktop view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewRecordAction {
    /// Prepare an empty take without capturing pixels.
    Start,
    /// Check the enrolled document without capturing an image.
    Check,
    /// Add one screenshot of the currently visible tab.
    Add,
    /// Publish the accepted frames as one local GIF.
    Save,
    /// Forget the take.
    Cancel,
}
/// Identity and last acknowledged length of the take; never carries pixels or a destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewRecordRequest {
    /// Owning desktop view.
    pub view_id: NonZeroU64,
    /// Selected tab of that view.
    pub tab: NonZeroU32,
    /// Monotonic take identifier within the view.
    pub ticket: NonZeroU64,
    /// Last acknowledged frame count, to reject a repeated add or save.
    pub frames: u16,
    /// Owner's explicit action.
    pub action: PreviewRecordAction,
}
/// Recording status returned only to the initiating desktop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreviewRecordReply {
    /// A recording is waiting for an explicit next action.
    Active {
        /// Number of accepted frames.
        frames: u16,
    },
    /// A complete file was published.
    Saved {
        /// Path chosen by the engine, displayed locally.
        path: String,
    },
    /// The save deadline elapsed before publication could start.
    SaveExpired,
    /// Publication started but its final result is unknown. Do not retry automatically.
    SaveUncertain,
    /// No frame data is retained.
    Cancelled,
}
impl PreviewRecordReply {
    /// Check that this is a possible acknowledgement for the exact operation.
    pub fn answers(&self, request: PreviewRecordRequest) -> bool {
        match (request.action, self) {
            (PreviewRecordAction::Start, Self::Active { frames: 0 }) => request.frames == 0,
            (PreviewRecordAction::Add, Self::Active { frames }) => {
                request.frames.checked_add(1) == Some(*frames)
            }
            (PreviewRecordAction::Save, Self::SaveExpired | Self::SaveUncertain) => {
                request.frames > 0
            }
            (PreviewRecordAction::Save, Self::Saved { path }) => {
                request.frames > 0 && !path.is_empty() && path.len() <= 32768
            }
            (PreviewRecordAction::Check, Self::Active { frames }) => request.frames == *frames,
            (PreviewRecordAction::Check | PreviewRecordAction::Cancel, Self::Cancelled) => true,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recording_commands_reject_image_bytes_paths_and_zero_targets() {
        let valid = serde_json::json!({"view_id":1,"ticket":4,"tab":2,"frames":0,"action":"start"});
        let req: PreviewRecordRequest = serde_json::from_value(valid.clone()).unwrap();
        assert!(PreviewRecordReply::Active { frames: 0 }.answers(req));
        assert!(!PreviewRecordReply::Cancelled.answers(req));
        for (key, value) in [
            ("png", serde_json::json!("YQ==")),
            ("path", serde_json::json!("outside")),
            ("tab", serde_json::json!(0)),
            ("view_id", serde_json::json!(0)),
        ] {
            let mut bad = valid.clone();
            bad[key] = value;
            assert!(serde_json::from_value::<PreviewRecordRequest>(bad).is_err());
        }
    }
}
