//! Profile-local public native client registrations. The credential vault holds secrets separately.

use std::fs::{self, File};
use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::*;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Record {
    binding: String,
    client_id: String,
    loopback: IpAddr,
    // Older registrations lacked a revision. Their complete record is the first precondition.
    #[serde(default)]
    generation: Option<String>,
}

struct Location {
    binding: Binding,
    fingerprint: String,
    path: PathBuf,
}

impl Location {
    fn new(
        directory: &Path,
        selected: &ServerSpec,
        metadata: &ConnectorMetadata,
        token: &Url,
        registration: &Url,
    ) -> Result<Self, TokenError> {
        let binding = Binding::new(selected, metadata, token)?;
        let approved = approved_endpoint(
            metadata
                .registration_endpoint
                .as_ref()
                .ok_or(TokenError::Binding)?,
            registration,
        )?;
        let fingerprint = fingerprint(&[
            binding.server.as_str(),
            &binding.issuer,
            &binding.audience,
            binding.authorization.as_str(),
            binding.endpoint.as_str(),
            approved.as_str(),
        ]);
        let path = directory.join(format!("v1-{fingerprint}.json"));
        Ok(Self {
            binding,
            fingerprint,
            path,
        })
    }

    fn read(&self) -> Result<Option<Record>, TokenError> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(TokenError::Storage),
        };
        // The only variable-size field is the public client ID (up to 4096 visible ASCII bytes).
        const MAX_RECORD: usize = 16 * 1024;
        let mut bytes = Vec::new();
        file.take((MAX_RECORD + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| TokenError::Storage)?;
        if bytes.len() > MAX_RECORD {
            return Err(TokenError::Registration);
        }
        let record: Record =
            serde_json::from_slice(&bytes).map_err(|_| TokenError::Registration)?;
        if record.binding != self.fingerprint
            || !valid_client_id(&record.client_id)
            || record
                .generation
                .as_ref()
                .is_some_and(|g| Uuid::parse_str(g).is_err())
            || (record.loopback != Ipv4Addr::LOCALHOST && record.loopback != Ipv6Addr::LOCALHOST)
        {
            return Err(TokenError::Registration);
        }
        Ok(Some(record))
    }

    fn client(&self, record: Record) -> RegisteredClient {
        RegisteredClient {
            binding: self.binding.clone(),
            id: record.client_id,
            loopback: Some(record.loopback),
            registration_revision: Some(record.generation.unwrap_or(record.binding)),
        }
    }

    fn temporary(&self) -> Result<(File, PathBuf), TokenError> {
        let directory = self.path.parent().ok_or(TokenError::Storage)?;
        fs::create_dir_all(directory).map_err(|_| TokenError::Storage)?;
        let temp = directory.join(format!("{}.tmp", Uuid::new_v4()));
        let file = File::create_new(&temp).map_err(|_| TokenError::Storage)?;
        Ok((file, temp))
    }

    fn preflight(&self) -> Result<(), TokenError> {
        #[cfg(windows)]
        if fs::metadata(&self.path).is_ok_and(|metadata| metadata.permissions().readonly()) {
            return Err(TokenError::Storage);
        }
        let (file, temp) = self.temporary()?;
        drop(file);
        fs::remove_file(temp).map_err(|_| TokenError::Storage)
    }

    fn write(&self, record: &Record) -> Result<(), TokenError> {
        let json = serde_json::to_vec(record).map_err(|_| TokenError::Storage)?;
        let (mut file, temp) = self.temporary()?;
        let written = file.write_all(&json).and_then(|()| file.sync_all());
        drop(file);
        if written
            .and_then(|()| fs::rename(&temp, &self.path))
            .is_err()
        {
            let _ = fs::remove_file(temp);
            return Err(TokenError::Storage);
        }
        Ok(())
    }
}

pub(super) fn load(
    directory: &Path,
    selected: &ServerSpec,
    metadata: &ConnectorMetadata,
    token: &Url,
    registration: &Url,
) -> Result<Option<RegisteredClient>, TokenError> {
    let location = Location::new(directory, selected, metadata, token, registration)?;
    Ok(location.read()?.map(|record| location.client(record)))
}

/// An issued public client registration retained in memory until local publication succeeds.
pub struct PendingRegistration {
    location: Location,
    expected: Option<Record>,
    issued: Record,
    listener: CallbackListener,
}

impl std::fmt::Debug for PendingRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PendingRegistration([redacted])")
    }
}

impl PendingRegistration {
    pub(super) async fn retry(
        self: Box<Self>,
        owner: &TokenClient,
    ) -> Result<(RegisteredClient, CallbackListener), TokenError> {
        if self.location.path.parent() != Some(owner.registrations.as_path()) {
            return Err(TokenError::Binding);
        }
        let Ok(writer) = owner.vault.writer().await else {
            return Err(TokenError::RegistrationPending(self));
        };
        self.publish(&writer)
    }

    fn publish(
        self: Box<Self>,
        _writer: &vault::Writer,
    ) -> Result<(RegisteredClient, CallbackListener), TokenError> {
        match self.location.read() {
            Ok(current) if current == self.expected => {}
            Ok(_) => return Err(TokenError::Binding),
            Err(_) => return Err(TokenError::RegistrationPending(self)),
        }
        if self.location.write(&self.issued).is_err() {
            return Err(TokenError::RegistrationPending(self));
        }
        Ok((self.location.client(self.issued), self.listener))
    }
}

pub(super) async fn resolve<Fut>(
    owner: &TokenClient,
    selected: &ServerSpec,
    metadata: &ConnectorMetadata,
    token: &Url,
    registration: &Url,
    invalidated: Option<&RegisteredClient>,
    post: impl FnOnce(Request) -> Fut,
) -> Result<(RegisteredClient, CallbackListener), TokenError>
where
    Fut: Future<Output = Result<Response, TokenError>>,
{
    let location = Location::new(
        &owner.registrations,
        selected,
        metadata,
        token,
        registration,
    )?;
    let writer = owner.vault.writer().await?;
    let expected = match (invalidated, location.read()?) {
        (None, Some(record)) => {
            let listener = CallbackListener::bind_for(record.loopback)
                .await
                .map_err(|_| TokenError::Binding)?;
            return Ok((location.client(record), listener));
        }
        (Some(previous), Some(current))
            if previous.id == current.client_id
                && previous.registration_revision.as_deref()
                    == Some(current.generation.as_deref().unwrap_or(&current.binding)) =>
        {
            Some(current)
        }
        (Some(_), _) => return Err(TokenError::Binding),
        (None, None) => None,
    };
    location.preflight()?;
    let listener = CallbackListener::bind()
        .await
        .map_err(|_| TokenError::Binding)?;
    let client = register_with(selected, metadata, token, registration, &listener, post).await?;
    let issued = Record {
        binding: location.fingerprint.clone(),
        client_id: client.id,
        loopback: client.loopback.ok_or(TokenError::Registration)?,
        generation: Some(Uuid::new_v4().to_string()),
    };
    Box::new(PendingRegistration {
        location,
        expected,
        issued,
        listener,
    })
    .publish(&writer)
}
