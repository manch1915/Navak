//! No-op backend for platforms without Windows toasts, so the crate builds everywhere.

use crate::{Error, ToastContent};

pub(crate) fn ensure_registered() -> Result<(), Error> {
    Ok(())
}

pub(crate) fn show(_content: &ToastContent) -> Result<(), Error> {
    Ok(())
}

pub(crate) fn is_in_action_center(_tag: &str) -> Result<bool, Error> {
    Ok(false)
}
