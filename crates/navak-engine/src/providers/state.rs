//! Whether a provider can take a session now, worked out from what the engine already
//! knows: whether the agent's CLI is there, the last sign-in check, a limit hold, the
//! stored key's address and the last connection check. Nothing here starts a process,
//! reads the credential store or goes to the network.

use navak_core::model::Timestamp;
use navak_core::provider::{CheckOutcome, ProviderProblem, ProviderState, ProviderStatus};
use navak_ipc::CliProblem;

use crate::agent_cli::login::LoginState;

/// What is known of a custom provider's key without handing it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyState {
    /// No key is stored.
    Missing,
    /// A key is stored for this origin (`scheme://host:port`).
    Stored {
        /// The origin the key was entered for.
        origin: String,
        /// Version of the exact credential record observed at that origin.
        revision: u64,
    },
    /// The stored record cannot be read (damaged, or the store failed).
    Unreadable,
}

/// The state of a built-in provider: its CLI's availability (`None`: found), the last
/// sign-in check with its time, and the limit hold of its subscription.
pub(crate) fn builtin(
    cli_missing: Option<CliProblem>,
    login: Option<(LoginState, Timestamp)>,
    hold: Option<Option<Timestamp>>,
) -> ProviderState {
    if let Some(problem) = cli_missing {
        return ProviderState::with_problem(
            ProviderStatus::NotInstalled,
            match problem {
                CliProblem::ConfiguredPathMissing => ProviderProblem::CliPathMissing,
                CliProblem::NotFound | CliProblem::Other => ProviderProblem::CliNotFound,
            },
        );
    }
    let checked_at = login.map(|(_, at)| at);
    if let Some((LoginState::SignedOut, _)) = login {
        return ProviderState {
            checked_at,
            ..ProviderState::with_problem(ProviderStatus::SignedOut, ProviderProblem::NotSignedIn)
        };
    }
    if let Some(resume_at) = hold {
        return ProviderState {
            status: ProviderStatus::LimitReached,
            problem: Some(ProviderProblem::RateLimited),
            checked_at,
            resume_at,
        };
    }
    if let Some((LoginState::Unknown, _)) = login {
        return ProviderState {
            status: ProviderStatus::Unknown,
            checked_at,
            ..ProviderState::connected()
        };
    }
    ProviderState {
        checked_at,
        ..ProviderState::connected()
    }
}

/// A custom provider's state from its agent's CLI (`None`: found), whether its
/// address is still usable with the origin it has now, its key, and the last
/// connection check with its time.
pub(crate) fn custom(
    cli_missing: Option<CliProblem>,
    origin: Option<&str>,
    key: &KeyState,
    last_check: Option<(CheckOutcome, Timestamp)>,
) -> ProviderState {
    if cli_missing.is_some() {
        return builtin(cli_missing, None, None);
    }
    let Some(origin) = origin else {
        return ProviderState::with_problem(ProviderStatus::Unavailable, ProviderProblem::Other);
    };
    match key {
        KeyState::Missing => {
            return ProviderState::with_problem(
                ProviderStatus::SignedOut,
                ProviderProblem::KeyMissing,
            );
        }
        KeyState::Unreadable => {
            return ProviderState::with_problem(ProviderStatus::SignedOut, ProviderProblem::Other);
        }
        KeyState::Stored { origin: stored, .. } if stored != origin => {
            return ProviderState::with_problem(
                ProviderStatus::SignedOut,
                ProviderProblem::KeyAddressMismatch,
            );
        }
        KeyState::Stored { .. } => {}
    }
    match last_check {
        None => ProviderState::connected(),
        Some((outcome, at)) => match outcome.problem() {
            None => ProviderState {
                checked_at: Some(at),
                ..ProviderState::connected()
            },
            // No time is known for the end of a custom provider's limit: never guessed.
            Some(ProviderProblem::RateLimited) => ProviderState {
                checked_at: Some(at),
                ..ProviderState::with_problem(
                    ProviderStatus::LimitReached,
                    ProviderProblem::RateLimited,
                )
            },
            Some(problem) => ProviderState {
                checked_at: Some(at),
                ..ProviderState::with_problem(ProviderStatus::Unavailable, problem)
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://api.x.test:443";

    fn stored(origin: &str) -> KeyState {
        KeyState::Stored {
            origin: origin.to_owned(),
            revision: 1,
        }
    }

    #[test]
    fn a_builtin_provider_should_report_the_cli_the_sign_in_and_the_hold_in_that_order() {
        let missing = builtin(Some(CliProblem::ConfiguredPathMissing), None, Some(None));
        let signed_out = builtin(None, Some((LoginState::SignedOut, 5)), Some(Some(9)));
        let held = builtin(None, Some((LoginState::SignedIn, 5)), Some(Some(9)));
        let unknown = builtin(None, Some((LoginState::Unknown, 5)), None);
        let fine = builtin(None, Some((LoginState::SignedIn, 5)), None);

        assert_eq!(
            (missing.status, missing.problem),
            (
                ProviderStatus::NotInstalled,
                Some(ProviderProblem::CliPathMissing)
            )
        );
        assert_eq!(
            (signed_out.status, signed_out.problem, signed_out.checked_at),
            (
                ProviderStatus::SignedOut,
                Some(ProviderProblem::NotSignedIn),
                Some(5)
            )
        );
        assert_eq!(
            (held.status, held.resume_at),
            (ProviderStatus::LimitReached, Some(9))
        );
        assert_eq!(unknown.status, ProviderStatus::Unknown);
        assert_eq!(fine.status, ProviderStatus::Connected);
    }

    #[test]
    fn a_custom_provider_without_a_key_for_its_address_should_be_signed_out() {
        let missing = custom(None, Some(ORIGIN), &KeyState::Missing, None);
        let moved = custom(None, Some(ORIGIN), &stored("https://evil.test:443"), None);
        let fine = custom(None, Some(ORIGIN), &stored(ORIGIN), None);

        assert_eq!(missing.problem, Some(ProviderProblem::KeyMissing));
        assert_eq!(
            (moved.status, moved.problem),
            (
                ProviderStatus::SignedOut,
                Some(ProviderProblem::KeyAddressMismatch)
            )
        );
        assert_eq!(fine, ProviderState::connected());
    }

    #[test]
    fn the_last_check_should_decide_between_unavailable_and_a_limit_without_a_resume_time() {
        let key = stored(ORIGIN);

        let limited = custom(
            None,
            Some(ORIGIN),
            &key,
            Some((CheckOutcome::RateLimited, 7)),
        );
        let refused = custom(None, Some(ORIGIN), &key, Some((CheckOutcome::BadKey, 7)));
        let fine = custom(None, Some(ORIGIN), &key, Some((CheckOutcome::Ok, 7)));

        assert_eq!(
            (limited.status, limited.resume_at, limited.checked_at),
            (ProviderStatus::LimitReached, None, Some(7))
        );
        assert_eq!(
            (refused.status, refused.problem),
            (ProviderStatus::Unavailable, Some(ProviderProblem::BadKey))
        );
        assert_eq!(
            (fine.status, fine.checked_at),
            (ProviderStatus::Connected, Some(7))
        );
    }

    #[test]
    fn a_custom_provider_needs_its_runtime_and_a_usable_address() {
        let no_cli = custom(
            Some(CliProblem::NotFound),
            Some(ORIGIN),
            &stored(ORIGIN),
            None,
        );
        let bad_address = custom(None, None, &stored(ORIGIN), None);

        assert_eq!(no_cli.status, ProviderStatus::NotInstalled);
        assert_eq!(bad_address.status, ProviderStatus::Unavailable);
    }
}
