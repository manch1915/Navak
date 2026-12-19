//! The existing Windows target API and the selectable Linux store.
#[cfg(target_os = "linux")]
pub(super) use navak_credentials::{Error, MAX_SECRET_LEN, Store};

#[cfg(windows)]
pub(super) use navak_win::{Error, credential::MAX_SECRET_LEN};

#[cfg(windows)]
#[derive(Debug, Clone, Default)]
pub(super) struct Store {}

#[cfg(windows)]
impl Store {
    pub(super) fn write(&self, target: &str, secret: &crate::Secret) -> Result<(), Error> {
        navak_win::credential::write(target, secret)
    }
    pub(super) fn read_versioned(
        &self,
        target: &str,
    ) -> Result<Option<(crate::Secret, u64)>, Error> {
        navak_win::credential::read_versioned(target)
    }
    pub(super) fn delete(&self, target: &str) -> Result<bool, Error> {
        navak_win::credential::delete(target)
    }
    pub(super) fn list(&self, prefix: &str) -> Result<Vec<String>, Error> {
        navak_win::credential::list(prefix)
    }
    pub(super) fn records(&self, prefix: &str) -> Result<Vec<(String, crate::Secret)>, Error> {
        self.list(prefix)?
            .into_iter()
            .map(|target| {
                let value =
                    navak_win::credential::read(&target)?.ok_or(Error::InvalidArgument {
                        reason: "credential changed during enumeration",
                    })?;
                Ok((target, value))
            })
            .collect()
    }
}
