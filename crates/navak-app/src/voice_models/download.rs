//! A model stays in a unique sibling file until its exact length and digest match.

use std::fs::{self, File};
use std::io::{Read as _, Seek as _, Write as _};
use std::path::Path;

use navak_voice::{ModelSpec, model_path, models_dir};
use reqwest::{StatusCode, Url, redirect::Policy};
use tempfile::NamedTempFile;
use tokio::sync::watch;

use super::{Failure, State};

pub(super) trait Transport: Send + Sync {
    fn fetch(
        &self,
        spec: ModelSpec,
        sink: &mut Staging<'_>,
        cancel: &mut watch::Receiver<()>,
    ) -> Result<(), Failure>;
}

pub(super) struct Official;

fn allowed_hop(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(443)
        && url.host_str().is_some_and(|host| {
            host == "huggingface.co"
                || host.ends_with(".huggingface.co")
                || host.ends_with(".hf.co")
        })
}

impl Transport for Official {
    fn fetch(
        &self,
        spec: ModelSpec,
        sink: &mut Staging<'_>,
        cancel: &mut watch::Receiver<()>,
    ) -> Result<(), Failure> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| Failure::Network)?;
        runtime.block_on(async {
            let client = navak_update::http_client_builder(&Default::default())
                .no_proxy()
                .referer(false)
                .redirect(Policy::custom(|hop| {
                    if hop.previous().len() < 8 && allowed_hop(hop.url()) {
                        hop.follow()
                    } else {
                        hop.error("refused model redirect")
                    }
                }))
                .build()
                .map_err(|_| Failure::Network)?;
            // The caller takes the URL exclusively from the built-in catalog.
            let receive = async {
                let mut response = client
                    .get(spec.url)
                    .send()
                    .await
                    .map_err(|_| Failure::Network)?;
                if response.status() != StatusCode::OK {
                    return Err(Failure::Network);
                }
                if response
                    .content_length()
                    .is_some_and(|len| len != spec.size)
                {
                    return Err(Failure::Integrity);
                }
                while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Network)? {
                    sink.write(&chunk)?;
                }
                Ok(())
            };
            tokio::select! {
                biased;
                _ = cancel.changed() => Err(Failure::Cancelled),
                result = receive => result,
            }
        })
    }
}

pub(super) fn inspect(data: &Path, spec: ModelSpec) -> Result<State, Failure> {
    let path = model_path(data, &spec);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(State::Missing),
        Err(_) => return Err(Failure::Disk),
    };
    if !metadata.is_file() || metadata.len() != spec.size {
        return Err(Failure::Integrity);
    }
    let file = File::open(path).map_err(|_| Failure::Disk)?;
    verify(&file, spec)?;
    Ok(State::Installed)
}

fn verify(file: &File, spec: ModelSpec) -> Result<(), Failure> {
    let digest = navak_update::sha256_of(file.take(spec.size + 1)).map_err(|_| Failure::Disk)?;
    if digest != spec.sha256 {
        return Err(Failure::Integrity);
    }
    Ok(())
}

pub(super) struct Staging<'a> {
    file: NamedTempFile,
    written: u64,
    size: u64,
    state: &'a watch::Sender<State>,
}

impl Staging<'_> {
    pub(super) fn write(&mut self, chunk: &[u8]) -> Result<(), Failure> {
        if chunk.len() as u64 > self.size - self.written {
            return Err(Failure::Integrity);
        }
        self.file.write_all(chunk).map_err(|_| Failure::Disk)?;
        let previous_percent = self.written * 100 / self.size;
        self.written += chunk.len() as u64;
        let percent = self.written * 100 / self.size;
        if percent != previous_percent {
            self.state.send_replace(State::Downloading(percent));
        }
        Ok(())
    }
}

pub(super) fn install(
    data: &Path,
    spec: ModelSpec,
    transport: &dyn Transport,
    state: &watch::Sender<State>,
    mut cancel: watch::Receiver<()>,
) -> Result<State, Failure> {
    if cancel.has_changed().unwrap_or(true) {
        return Err(Failure::Cancelled);
    }
    let dir = models_dir(data);
    fs::create_dir_all(&dir).map_err(|_| Failure::Disk)?;
    let mut sink = Staging {
        file: NamedTempFile::new_in(dir).map_err(|_| Failure::Disk)?,
        written: 0,
        size: spec.size,
        state,
    };
    transport.fetch(spec, &mut sink, &mut cancel)?;
    if sink.written != spec.size {
        return Err(Failure::Integrity);
    }
    sink.file.rewind().map_err(|_| Failure::Disk)?;
    verify(sink.file.as_file(), spec)?;
    sink.file.as_file().sync_all().map_err(|_| Failure::Disk)?;
    if cancel.has_changed().unwrap_or(true) {
        return Err(Failure::Cancelled);
    }
    sink.file
        .persist(model_path(data, &spec))
        .map_err(|_| Failure::Disk)?;
    Ok(State::Installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_require_official_https_hosts_and_no_user_information() {
        for url in [
            "http://huggingface.co/file",
            "https://huggingface.co:444/file",
            "https://a.hf.co.example.test/file",
            "https://name:password@huggingface.co/file",
            "https://name@a.hf.co/file",
        ] {
            assert!(!allowed_hop(&Url::parse(url).unwrap()));
        }
        for url in [
            "https://huggingface.co/file",
            "https://cas-bridge.xethub.hf.co/file?sig=x",
        ] {
            assert!(allowed_hop(&Url::parse(url).unwrap()));
        }
    }
}
