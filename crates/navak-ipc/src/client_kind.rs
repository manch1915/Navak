//! Server-assigned client origins and the read projections implemented by the phone transport.

pub use navak_core::devices::ClientKind;

/// An authenticated phone can request one of these bounded projections.
/// Each call must also pass the remote gate's method and scope policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneRead {
    /// A page of visible session titles and states.
    List,
    /// A page of masked user and assistant messages.
    Transcript,
    /// The open messages of a visible session, in delivery order.
    Queue,
    /// Pending user permissions and outgoing actions of visible interactive sessions.
    Pending,
    /// Latest completed tool text explicitly shared with this device.
    ToolResult,
}

impl PhoneRead {
    /// Select a bounded projection before the listener reads the request body.
    pub fn parse(method: &str) -> Option<Self> {
        [
            Self::List,
            Self::Transcript,
            Self::Queue,
            Self::Pending,
            Self::ToolResult,
        ]
        .into_iter()
        .find(|op| op.method() == method)
    }

    /// The method name to check against the current device grant in the remote gate.
    pub fn method(self) -> &'static str {
        match self {
            Self::List => "sessions.list",
            Self::Transcript => "sessions.transcript",
            Self::Queue => "queue.list",
            Self::Pending => "phone.pending",
            Self::ToolResult => "phone.tool_result",
        }
    }

    /// Grant required for both admission and publication of this projection.
    pub fn scope(self) -> navak_core::devices::Scope {
        use navak_core::devices::Scope;
        match self {
            Self::Pending => Scope::Approve,
            Self::List | Self::Transcript | Self::Queue | Self::ToolResult => Scope::Read,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_read_transport_only_selects_the_bounded_projections() {
        for method in crate::Call::METHODS {
            let expected = match *method {
                "sessions.list" => Some(PhoneRead::List),
                "sessions.transcript" => Some(PhoneRead::Transcript),
                "queue.list" => Some(PhoneRead::Queue),
                _ => None,
            };
            assert_eq!(PhoneRead::parse(method), expected, "{method}");
        }
        assert_eq!(
            PhoneRead::parse("phone.tool_result"),
            Some(PhoneRead::ToolResult)
        );
        assert_eq!(PhoneRead::parse("engine.future_method"), None);
        assert_eq!(PhoneRead::parse("phone.pending"), Some(PhoneRead::Pending));
    }
}
