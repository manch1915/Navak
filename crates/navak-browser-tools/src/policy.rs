//! Site policy: `allow`, `ask` or `deny` per site, with a default block list.
//!
//! The policy is data the owner edits in the window. Tools only read it (`&SitePolicy`),
//! so nothing a page says can change it. A page is checked before each action by its
//! current address, which catches redirects and script navigation as well.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use url::{Host, Url};

// URL path characters encoded on the wire. Preserve path separators and existing escapes.
const PATH_ENCODE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'}');

/// What the owner decided for a site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The agent may work on the site.
    Allow,
    /// The owner is asked first.
    Ask,
    /// The agent may not work on the site.
    Deny,
}

/// How long an owner's decision lasts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Until the owner changes it.
    Always,
    /// Only for one session.
    Session(String),
}

/// A site: a domain with its subdomains, optionally narrowed to a path prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitePattern {
    domain: String,
    path_prefix: Option<String>,
}

impl SitePattern {
    /// Parses `example.com`, `*.example.com` or `example.com/some/path`.
    ///
    /// Returns `None` for an invalid domain. Hosts follow URL normalization. Paths are case-sensitive.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().trim_start_matches("*.");
        let (domain, path) = match text.find('/') {
            Some(i) => (&text[..i], Some(&text[i..])),
            None => (text, None),
        };
        let domain = Host::parse(domain.trim_end_matches('.')).ok()?.to_string();
        Some(Self {
            domain,
            path_prefix: path.filter(|p| *p != "/").map(|p| {
                normalize_escape_case(utf8_percent_encode(p, PATH_ENCODE).into()).into_owned()
            }),
        })
    }

    fn matches(&self, host: &str, path: &str) -> bool {
        let host_ok = host == self.domain
            || host
                .strip_suffix(&self.domain)
                .is_some_and(|rest| rest.ends_with('.'));
        host_ok
            && self
                .path_prefix
                .as_deref()
                .is_none_or(|p| path.starts_with(p))
    }
}

// Only the hex digits of an escaped byte are case-insensitive. Keep encoded
// delimiters distinct from real separators, and leave ordinary letters untouched.
fn normalize_escape_case(mut path: Cow<'_, str>) -> Cow<'_, str> {
    let mut offset = 0;
    while let Some(next) = path[offset..].find('%') {
        let digits = offset + next + 1;
        if let Some(pair) = path.get(digits..digits + 2)
            && pair.bytes().all(|b| b.is_ascii_hexdigit())
            && pair.bytes().any(|b| b.is_ascii_lowercase())
        {
            path.to_mut()[digits..digits + 2].make_ascii_uppercase();
        }
        offset = digits;
    }
    path
}

/// One rule of the policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteRule {
    /// Which site.
    pub site: SitePattern,
    /// What to do there.
    pub decision: Decision,
    /// How long it lasts.
    pub scope: Scope,
}

/// The outcome of checking one address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Go on.
    Allow,
    /// Ask the owner about this origin first.
    Ask {
        /// Origin to show the owner, such as `https://example.com`.
        origin: String,
    },
    /// Refuse.
    Deny {
        /// Why, in words for the agent and the owner.
        reason: String,
    },
}

/// Sites blocked out of the box: money, government services, password managers,
/// account settings and extension stores. The owner can remove any of them.
pub const DEFAULT_BLOCKED: &[&str] = &[
    "paypal.com",
    "wise.com",
    "revolut.com",
    "stripe.com",
    "payoneer.com",
    "sberbank.ru",
    "tbank.ru",
    "tinkoff.ru",
    "gosuslugi.ru",
    "nalog.gov.ru",
    "1password.com",
    "bitwarden.com",
    "lastpass.com",
    "dashlane.com",
    "keepersecurity.com",
    "accounts.google.com",
    "myaccount.google.com",
    "account.microsoft.com",
    "chromewebstore.google.com",
    "chrome.google.com/webstore",
    "microsoftedge.microsoft.com/addons",
    "addons.mozilla.org",
];

/// The whole site policy of one owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitePolicy {
    rules: Vec<SiteRule>,
    default: Decision,
    local_ports: BTreeSet<u16>,
    reviewed: Option<(String, url::Origin)>,
    revision: u64,
}

impl Default for SitePolicy {
    fn default() -> Self {
        Self::with_default_blocklist()
    }
}

impl SitePolicy {
    /// No rules; unknown sites get `default`.
    pub fn empty(default: Decision) -> Self {
        Self {
            rules: Vec::new(),
            default,
            local_ports: BTreeSet::new(),
            reviewed: None,
            revision: 0,
        }
    }

    /// An interactive session's reviewed HTTP(S) origin on this machine. A URL on that
    /// origin can change its path. Other origins and sessions stay outside the grant.
    pub fn for_reviewed_local_origin(session: &str, origin: &str) -> Option<Self> {
        let url = Url::parse(origin).ok()?;
        let port = url.port_or_known_default()?;
        let loopback = match url.host()? {
            Host::Domain(name) => name == "localhost" || name.ends_with(".localhost"),
            Host::Ipv4(ip) => ip == Ipv4Addr::LOCALHOST,
            Host::Ipv6(ip) => ip == Ipv6Addr::LOCALHOST,
        };
        if session.is_empty()
            || !matches!(url.scheme(), "http" | "https")
            || !loopback
            || port == 0
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let mut policy = Self::empty(Decision::Deny);
        policy.allow_local_port(port);
        policy.reviewed = Some((session.to_owned(), url.origin()));
        Some(policy)
    }

    /// `ask` for unknown sites and `deny` for [`DEFAULT_BLOCKED`].
    pub fn with_default_blocklist() -> Self {
        let mut p = Self::empty(Decision::Ask);
        for site in DEFAULT_BLOCKED.iter().filter_map(|s| SitePattern::parse(s)) {
            p.rules.push(SiteRule {
                site,
                decision: Decision::Deny,
                scope: Scope::Always,
            });
        }
        p
    }

    /// Adds or replaces the owner's rule for `site` in `scope`.
    pub fn set(&mut self, site: SitePattern, decision: Decision, scope: Scope) {
        self.revision = self.revision.saturating_add(1);
        self.rules.retain(|r| !(r.site == site && r.scope == scope));
        self.rules.push(SiteRule {
            site,
            decision,
            scope,
        });
    }

    /// Removes every rule for `site`, including a default block.
    pub fn remove(&mut self, site: &SitePattern) {
        self.revision = self.revision.saturating_add(1);
        self.rules.retain(|r| &r.site != site);
    }

    /// Drops the rules that only lived for `session`.
    pub fn end_session(&mut self, session: &str) {
        if self
            .reviewed
            .as_ref()
            .is_some_and(|(owner, _)| owner == session)
        {
            self.local_ports.clear();
        }
        self.revision = self.revision.saturating_add(1);
        self.rules
            .retain(|r| !matches!(&r.scope, Scope::Session(s) if s == session));
    }

    /// Opens a local port (a dev server of the project) to the agent.
    pub fn allow_local_port(&mut self, port: u16) {
        self.revision = self.revision.saturating_add(1);
        self.local_ports.insert(port);
    }

    /// The rules, in the order they were added.
    pub fn rules(&self) -> &[SiteRule] {
        &self.rules
    }

    /// Checks `address` for `session`. In autonomous runs (schedule, bot) a question
    /// cannot be answered, so `ask` becomes `deny`.
    pub fn check(&self, address: &str, session: &str, autonomous: bool) -> Verdict {
        let verdict = self.check_inner(address, session, autonomous);
        match verdict {
            Verdict::Ask { origin } if autonomous => Verdict::Deny {
                reason: format!("{origin} needs the owner's approval, and this run is unattended"),
            },
            v => v,
        }
    }

    fn check_inner(&self, address: &str, session: &str, autonomous: bool) -> Verdict {
        if address == "about:blank" && self.reviewed.is_none() {
            return Verdict::Allow;
        }
        let Ok(url) = Url::parse(address) else {
            return deny("the address cannot be parsed");
        };
        if !matches!(url.scheme(), "http" | "https") {
            return deny("only HTTP and HTTPS pages are available to the agent");
        }
        let Some(host) = url.host() else {
            return deny("the address has no host");
        };
        if let Some((owner, origin)) = &self.reviewed
            && (session != owner
                || autonomous
                || url.origin() != *origin
                || !url.username().is_empty()
                || url.password().is_some())
        {
            return deny("the address or session is outside the reviewed preview");
        }
        let local = is_local(&host);
        if local {
            let port = url.port_or_known_default().unwrap_or(0);
            if !self.local_ports.contains(&port) {
                return deny("the port does not belong to a project dev server");
            }
        }
        let host = url.host_str().unwrap_or_default().trim_end_matches('.');
        let path = normalize_escape_case(Cow::Borrowed(url.path()));
        let applies = |r: &&SiteRule| {
            r.site.matches(host, &path)
                && match &r.scope {
                    Scope::Always => true,
                    Scope::Session(s) => s == session,
                }
        };
        let decisions: Vec<Decision> = self
            .rules
            .iter()
            .filter(applies)
            .map(|r| r.decision)
            .collect();
        let decision = if decisions.contains(&Decision::Deny) {
            Decision::Deny
        } else if decisions.contains(&Decision::Allow) {
            Decision::Allow
        } else if decisions.contains(&Decision::Ask) {
            Decision::Ask
        } else if local {
            Decision::Allow
        } else {
            self.default
        };
        match decision {
            Decision::Allow => Verdict::Allow,
            Decision::Ask => Verdict::Ask {
                origin: url.origin().ascii_serialization(),
            },
            Decision::Deny => deny("the owner has blocked this site"),
        }
    }
}

fn deny(reason: &str) -> Verdict {
    Verdict::Deny {
        reason: reason.to_owned(),
    }
}

fn is_local(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(d) => {
            let d = d.trim_end_matches('.');
            d == "localhost" || d.ends_with(".localhost")
        }
        Host::Ipv4(ip) => is_local_ip(IpAddr::V4(*ip)),
        Host::Ipv6(ip) => is_local_ip(IpAddr::V6(*ip)),
    }
}

fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_local_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_local_v4(v4);
            }
            v6 == Ipv6Addr::LOCALHOST
                || v6.is_unspecified()
                // fc00::/7 unique local, fe80::/10 link local
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

fn is_local_v4(v4: Ipv4Addr) -> bool {
    v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allow(p: &mut SitePolicy, site: &str) {
        let Some(s) = SitePattern::parse(site) else {
            panic!("bad pattern")
        };
        p.set(s, Decision::Allow, Scope::Always);
    }

    #[test]
    fn closed_schemes_are_denied() {
        let p = SitePolicy::empty(Decision::Allow);
        for a in [
            "file:///C:/Users/x/secret.txt",
            "data:text/html,<b>x</b>",
            "javascript:alert(1)",
            "edge://settings",
            "chrome://settings",
            "devtools://devtools/bundled/inspector.html",
            "chrome-extension://abc/popup.html",
            "view-source:https://example.com",
            "about:config",
        ] {
            assert!(
                matches!(p.check(a, "s", false), Verdict::Deny { .. }),
                "{a}"
            );
        }
        assert_eq!(p.check("about:blank", "s", false), Verdict::Allow);
    }

    #[test]
    fn default_blocklist_covers_subdomains_and_paths() {
        let p = SitePolicy::with_default_blocklist();
        assert!(matches!(
            p.check("https://www.paypal.com/signin", "s", false),
            Verdict::Deny { .. }
        ));
        assert!(matches!(
            p.check("https://chrome.google.com/webstore/detail/x", "s", false),
            Verdict::Deny { .. }
        ));
        // Another path of the same host is not the store.
        assert!(matches!(
            p.check("https://chrome.google.com/other", "s", false),
            Verdict::Ask { .. }
        ));
        // A look-alike domain is not a subdomain.
        assert!(matches!(
            p.check("https://notpaypal.com/", "s", false),
            Verdict::Ask { .. }
        ));
    }

    #[test]
    fn site_patterns_fold_domain_names_and_preserve_the_path_case() {
        let mut p = SitePolicy::empty(Decision::Ask);
        allow(&mut p, "*.Bücher.TEST/Manual/");
        for address in [
            "https://docs.bücher.test/Manual/start",
            "https://DOCS.XN--BCHER-KVA.TEST/Manual/start",
        ] {
            assert_eq!(p.check(address, "fixture", false), Verdict::Allow);
        }
        assert!(matches!(
            p.check("https://docs.bücher.test/manual/start", "fixture", false),
            Verdict::Ask { .. }
        ));
    }

    #[test]
    fn typed_and_encoded_unicode_paths_select_the_same_section() {
        let mut p = SitePolicy::empty(Decision::Ask);
        allow(&mut p, "example.test/Мои файлы/");
        for page in [
            "https://example.test/Мои файлы/a",
            "https://example.test/%D0%9C%D0%BE%D0%B8%20%D1%84%D0%B0%D0%B9%D0%BB%D1%8B/a",
        ] {
            assert_eq!(p.check(page, "fixture", false), Verdict::Allow);
        }
        allow(&mut p, "example.test/Doc%2fGroup/");
        assert_eq!(
            p.check("https://example.test/Doc%2FGroup/a", "fixture", false),
            Verdict::Allow
        );
        assert!(matches!(
            p.check("https://example.test/doc%2FGroup/a", "fixture", false),
            Verdict::Ask { .. }
        ));
        assert_eq!(
            p.check(
                "https://example.test/%d0%9c%d0%be%d0%b8%20%d1%84%d0%b0%d0%b9%d0%bb%d1%8b/a",
                "fixture",
                false
            ),
            Verdict::Allow
        );
        allow(&mut p, "example.test/Keep%20Case/");
        assert_eq!(
            p.check("https://example.test/Keep Case/a", "fixture", false),
            Verdict::Allow
        );
        allow(&mut p, "example.test/Slash%2FHere/");
        assert!(matches!(
            p.check("https://example.test/Slash/Here/a", "fixture", false),
            Verdict::Ask { .. }
        ));
    }

    #[test]
    fn reviewed_local_origins_limit_the_session_and_keep_public_port_rules() {
        let origin = "https://app.localhost:8443/";
        let Some(mut policy) = SitePolicy::for_reviewed_local_origin("one", origin) else {
            panic!("a reviewed local origin")
        };
        assert_eq!(
            policy.check("https://app.localhost:8443/inside?r=1#part", "one", false),
            Verdict::Allow
        );
        for (address, session) in [
            (origin, "two"),
            ("http://app.localhost:8443/", "one"),
            ("https://nested.app.localhost:8443/", "one"),
            ("https://app.localhost:8444/", "one"),
            ("https://owner@app.localhost:8443/", "one"),
            ("about:blank", "one"),
        ] {
            assert!(matches!(
                policy.check(address, session, false),
                Verdict::Deny { .. }
            ));
        }
        assert!(matches!(
            policy.check(origin, "one", true),
            Verdict::Deny { .. }
        ));
        assert!(
            SitePolicy::for_reviewed_local_origin("one", "https://192.168.1.8:8443/").is_none()
        );
        assert!(
            SitePolicy::for_reviewed_local_origin("one", "https://app.localhost:8443/path")
                .is_none()
        );
        policy.end_session("two");
        assert_eq!(policy.check(origin, "one", false), Verdict::Allow);
        policy.end_session("one");
        assert!(matches!(
            policy.check(origin, "one", false),
            Verdict::Deny { .. }
        ));
        let mut ordinary = SitePolicy::empty(Decision::Deny);
        ordinary.allow_local_port(8443);
        assert_eq!(ordinary.check(origin, "two", false), Verdict::Allow);
        assert_eq!(ordinary.check("about:blank", "two", false), Verdict::Allow);
    }

    #[test]
    fn unknown_site_asks_and_autonomous_denies() {
        let p = SitePolicy::with_default_blocklist();
        assert_eq!(
            p.check("https://example.com/a?b", "s", false),
            Verdict::Ask {
                origin: "https://example.com".into()
            }
        );
        assert!(matches!(
            p.check("https://example.com/", "s", true),
            Verdict::Deny { .. }
        ));
    }

    #[test]
    fn deny_wins_over_allow_and_session_scope_is_per_session() {
        let mut p = SitePolicy::with_default_blocklist();
        let Some(site) = SitePattern::parse("paypal.com") else {
            panic!()
        };
        // A session-wide allow does not lift a standing block.
        p.set(site.clone(), Decision::Allow, Scope::Session("s".into()));
        assert!(matches!(
            p.check("https://paypal.com/", "s", false),
            Verdict::Deny { .. }
        ));
        // The owner editing the standing rule does.
        p.remove(&site);
        allow(&mut p, "paypal.com");
        assert_eq!(p.check("https://paypal.com/", "s", false), Verdict::Allow);
        // A block on a subdomain wins over an allow of the whole domain.
        let Some(sub) = SitePattern::parse("pay.example.org") else {
            panic!()
        };
        allow(&mut p, "example.org");
        p.set(sub, Decision::Deny, Scope::Always);
        assert!(matches!(
            p.check("https://pay.example.org/", "s", false),
            Verdict::Deny { .. }
        ));
        assert_eq!(
            p.check("https://www.example.org/", "s", false),
            Verdict::Allow
        );

        let Some(ex) = SitePattern::parse("example.com") else {
            panic!()
        };
        p.set(ex, Decision::Allow, Scope::Session("a".into()));
        assert_eq!(p.check("https://example.com/", "a", false), Verdict::Allow);
        assert!(matches!(
            p.check("https://example.com/", "b", false),
            Verdict::Ask { .. }
        ));
        p.end_session("a");
        assert!(matches!(
            p.check("https://example.com/", "a", false),
            Verdict::Ask { .. }
        ));
    }

    #[test]
    fn project_ports_respect_the_owners_rules_for_the_selected_session() {
        let mut policy = SitePolicy::empty(Decision::Ask);
        policy.allow_local_port(5173);
        let site =
            SitePattern::parse("localhost/settings").unwrap_or_else(|| panic!("fixture host"));
        policy.set(site.clone(), Decision::Deny, Scope::Session("one".into()));
        let settings = "http://localhost:5173/settings";
        assert!(matches!(
            policy.check(settings, "one", false),
            Verdict::Deny { .. }
        ));
        assert_eq!(policy.check(settings, "two", false), Verdict::Allow);
        policy.set(site.clone(), Decision::Ask, Scope::Session("one".into()));
        assert!(matches!(
            policy.check(settings, "one", false),
            Verdict::Ask { .. }
        ));
        assert!(matches!(
            policy.check(settings, "one", true),
            Verdict::Deny { .. }
        ));
        policy.set(site, Decision::Allow, Scope::Always);
        assert!(matches!(
            policy.check("http://localhost:5174/settings", "one", false),
            Verdict::Deny { .. }
        ));
    }

    #[test]
    fn local_addresses_only_on_dev_ports() {
        let mut p = SitePolicy::empty(Decision::Allow);
        p.allow_local_port(5173);
        assert_eq!(
            p.check("http://localhost:5173/", "s", false),
            Verdict::Allow
        );
        assert_eq!(
            p.check("http://app.localhost:5173/", "s", false),
            Verdict::Allow
        );
        for a in [
            "http://localhost:8080/",
            "http://127.0.0.1:9222/json",
            "http://192.168.1.1/",
            "http://10.23.42.17:5174/",
            "http://172.16.0.1/",
            "http://[::1]:3000/",
            "http://[::ffff:127.0.0.1]:3000/",
            "http://169.254.169.254/latest/meta-data",
            "http://0.0.0.0:3000/",
        ] {
            assert!(
                matches!(p.check(a, "s", false), Verdict::Deny { .. }),
                "{a}"
            );
        }
        // 172.32/16 is public.
        assert_eq!(p.check("http://172.32.0.1/", "s", false), Verdict::Allow);
    }
}
