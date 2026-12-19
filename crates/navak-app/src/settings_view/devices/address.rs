//! One anonymous request for the public phone manifest, initiated by the owner.
use std::time::Duration;

use gpui_kit::{AppContext as _, Context, Task};
use reqwest::{StatusCode, Url, header};

use super::{Labels, Page};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Checking,
    Responded,
    SignIn,
    Unexpected,
    Unreachable,
}

pub(super) struct Check {
    pub(super) origin: String,
    status: Status,
    _task: Task<()>,
}

impl Page {
    pub(in crate::settings_view) fn address_label(&self, s: &Labels) -> Option<&'static str> {
        Some(match self.address.as_ref()?.status {
            Status::Checking => s.checking,
            Status::Responded => s.responded,
            Status::SignIn => s.sign_in,
            Status::Unexpected => s.unexpected,
            Status::Unreachable => s.unreachable,
        })
    }

    pub(super) fn check_address(&mut self, origin: String, cx: &mut Context<Self>) {
        if self
            .address
            .as_ref()
            .is_some_and(|check| check.status == Status::Checking)
        {
            return;
        }
        // The action carries the exact origin shown at the time of the click.
        // Page::activate first checks it against the current owner's pairing.list.
        let target = manifest_url(&origin);
        #[cfg(test)]
        let port = self.http_fixture_port;
        let probe = cx.background_spawn(async move {
            let Some(url) = target else {
                return Status::Unreachable;
            };
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return Status::Unreachable;
            };
            let result = runtime.block_on(async {
                let builder = navak_update::http_client_builder(&Default::default());
                #[cfg(test)]
                let (url, builder) = loopback_fixture(url, builder, port);
                inspect(url, builder).await
            });
            runtime.shutdown_background();
            result
        });
        let task = cx.spawn(async move |page, cx| {
            let result = probe.await;
            let _ = page.update(cx, |page, cx| {
                if let Some(check) = &mut page.address {
                    check.status = result;
                    cx.notify();
                }
            });
        });
        self.address = Some(Check {
            origin,
            status: Status::Checking,
            _task: task,
        });
        cx.notify();
    }
}

fn manifest_url(origin: &str) -> Option<Url> {
    if origin.len() > 270 || !origin.starts_with("https://") {
        return None;
    }
    let mut url = Url::parse(origin).ok()?;
    if url.origin().ascii_serialization() != origin || url.port() == Some(0) {
        return None;
    }
    url.set_path("/manifest.webmanifest");
    Some(url)
}

async fn inspect(url: Url, builder: reqwest::ClientBuilder) -> Status {
    let Ok(client) = builder
        .no_proxy()
        .user_agent("Navak")
        .referer(false)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(6))
        .build()
    else {
        return Status::Unreachable;
    };
    let Ok(mut reply) = client
        .get(url)
        .header(header::CACHE_CONTROL, "no-cache")
        .send()
        .await
    else {
        return Status::Unreachable;
    };
    let status = reply.status();
    if matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::PROXY_AUTHENTICATION_REQUIRED
    ) {
        return Status::SignIn;
    }
    if status.is_redirection()
        && reply
            .headers()
            .get(header::LOCATION)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|location| access_login(reply.url(), location))
    {
        return Status::SignIn;
    }
    let mime = reply
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.split(';').next());
    if status != StatusCode::OK
        || !mime.is_some_and(|s| s.trim().eq_ignore_ascii_case("application/manifest+json"))
    {
        return Status::Unexpected;
    }
    let mut bytes = Vec::new();
    loop {
        match reply.chunk().await {
            Ok(Some(chunk)) if chunk.len() <= 4096 - bytes.len() => bytes.extend_from_slice(&chunk),
            Ok(Some(_)) => return Status::Unexpected,
            Ok(None) => break,
            Err(_) => return Status::Unreachable,
        }
    }
    if serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|manifest| {
        manifest["name"] == "Navak"
            && manifest["short_name"] == "Navak"
            && manifest["start_url"] == "/"
            && manifest["scope"] == "/"
    }) {
        Status::Responded
    } else {
        Status::Unexpected
    }
}

fn access_login(origin: &Url, location: &str) -> bool {
    origin.join(location).is_ok_and(|url| {
        url.scheme() == "https"
            && (url.origin() == origin.origin()
                || url
                    .host_str()
                    .is_some_and(|h| h.ends_with(".cloudflareaccess.com")))
            && url.path().starts_with("/cdn-cgi/access/login/")
    })
}

#[cfg(test)]
fn loopback_fixture(
    mut url: Url,
    builder: reqwest::ClientBuilder,
    port: Option<u16>,
) -> (Url, reqwest::ClientBuilder) {
    if let Some(port) = port {
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        assert_eq!(url.port(), Some(port));
        url.set_scheme("http").expect("loopback fixture");
        return (url, builder.https_only(false));
    }
    (url, builder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_check_requires_an_exact_https_origin() {
        for invalid in [
            "http://127.0.0.1",
            "https://owner@desk.test",
            "https://desk.test/",
            "https://desk.test/pair",
            "https://desk.test?code=private",
            "https://desk.test#code",
            "https://desk.test:0",
            "https://desk.test:443",
        ] {
            assert!(manifest_url(invalid).is_none());
        }
        assert_eq!(
            manifest_url("https://desk.test:8443").unwrap().as_str(),
            "https://desk.test:8443/manifest.webmanifest"
        );
    }

    #[test]
    fn address_check_recognizes_an_access_login_redirect_without_visiting_it() {
        let origin = manifest_url("https://desk.test").unwrap();
        assert!(access_login(&origin, "/cdn-cgi/access/login/desk.test"));
        assert!(access_login(
            &origin,
            "https://team.cloudflareaccess.com/cdn-cgi/access/login/desk.test"
        ));
        assert!(!access_login(
            &origin,
            "https://another.test/cdn-cgi/access/login/desk.test"
        ));
        assert!(!access_login(&origin, "/other"));
    }
}
