use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use sha2::{Digest, Sha256};

// Bound only the observation of the first presented document while it is still loading.
// A ninth distinct concurrent replacement is ambiguous; the policy closes the controller.
const MAX_REPLACEMENTS: usize = 8;
type UrlDigest = [u8; 32];

fn url_digest(url: &str) -> UrlDigest {
    Sha256::digest(url.as_bytes()).into()
}

#[derive(Debug)]
pub(crate) struct LostOwnerDocument;

/// A one-time observation of the first Owner document. Capture and Agent operations
/// continue using their own full-navigation checks in the policy.
#[derive(Default)]
pub(crate) struct OwnerOpen(RefCell<Option<Document>>);

struct Document {
    resource: UrlDigest,
    navigation: Option<u64>,
    committed_source: Option<UrlDigest>,
    usable: bool,
    failed: bool,
    published: bool,
    completed: bool,
    replacements: HashMap<u64, UrlDigest>,
    changed: SyncSender<()>,
}

fn resource(url: &str) -> &str {
    url.split_once('#').map_or(url, |(base, _)| base)
}

impl Document {
    fn reject(&mut self) {
        if !self.failed {
            self.failed = true;
            let _ = self.changed.try_send(());
        }
    }

    fn start(&mut self, id: u64, uri: &str, allowed: bool) {
        let requested = url_digest(resource(uri));
        if self.navigation.is_none() && self.resource != requested {
            // A controller can report its initial about:blank before the requested GET.
            return;
        }
        if !allowed || self.navigation.is_some_and(|tracked| tracked != id) {
            self.reject();
            return;
        }
        self.navigation = Some(id);
        self.resource = requested;
        self.committed_source = None;
        self.usable = false;
    }

    fn content(&mut self, id: u64, source: &str, accepted: bool) {
        if self.navigation == Some(id) {
            if accepted && self.resource == url_digest(resource(source)) {
                self.committed_source = Some(url_digest(source));
            } else {
                self.reject();
            }
        }
    }

    fn dom(&mut self, id: u64, source: &str) {
        if self.navigation == Some(id) && self.committed_source.is_some() {
            self.usable = true;
            if self.valid(source) {
                let _ = self.changed.try_send(());
            }
        }
    }

    fn valid(&self, source: &str) -> bool {
        self.usable && !self.failed && self.committed_source == Some(url_digest(source))
    }
}

impl OwnerOpen {
    pub(crate) fn begin(&self, uri: &str) -> Receiver<()> {
        let (changed, rx) = sync_channel(1);
        self.0.replace(Some(Document {
            resource: url_digest(resource(uri)),
            navigation: None,
            committed_source: None,
            usable: false,
            failed: false,
            published: false,
            completed: false,
            replacements: HashMap::new(),
            changed,
        }));
        rx
    }

    pub(crate) fn start(&self, id: u64, uri: &str, allowed: bool) -> Result<(), LostOwnerDocument> {
        if let Some(d) = self.0.borrow_mut().as_mut() {
            if d.published {
                if d.navigation == Some(id) {
                    return Err(LostOwnerDocument);
                }
                if allowed {
                    if d.replacements.len() >= MAX_REPLACEMENTS && !d.replacements.contains_key(&id)
                    {
                        d.reject();
                        return Err(LostOwnerDocument);
                    }
                    d.replacements.insert(id, url_digest(resource(uri)));
                } else {
                    d.replacements.remove(&id);
                }
            } else {
                d.start(id, uri, allowed);
            }
        }
        Ok(())
    }

    /// The policy guard closes the controller synchronously if the original
    /// document fails after presentation and still owns the view.
    pub(crate) fn completed(&self, id: u64, success: bool) -> Result<(), LostOwnerDocument> {
        let mut tracking = self.0.borrow_mut();
        if let Some(d) = tracking.as_mut() {
            if d.navigation != Some(id) {
                d.replacements.remove(&id);
            } else if d.published {
                tracking.take();
                if !success {
                    return Err(LostOwnerDocument);
                }
            } else if success {
                d.completed = true;
                if d.committed_source.is_some() && !d.usable {
                    d.usable = true;
                    let _ = d.changed.try_send(());
                }
            } else {
                d.reject();
            }
        }
        Ok(())
    }

    pub(crate) fn tracks(&self, id: u64) -> bool {
        self.0
            .borrow()
            .as_ref()
            .is_some_and(|d| d.navigation == Some(id) || d.replacements.contains_key(&id))
    }

    pub(crate) fn content(
        &self,
        id: u64,
        source: &str,
        accepted: bool,
    ) -> Result<(), LostOwnerDocument> {
        let mut tracking = self.0.borrow_mut();
        if let Some(d) = tracking.as_mut() {
            if d.published
                && accepted
                && d.replacements
                    .get(&id)
                    .is_some_and(|s| *s == url_digest(resource(source)))
            {
                // A different, permitted top-level document has actually committed.
                tracking.take();
            } else {
                d.content(id, source, accepted);
                if d.published && d.failed {
                    return Err(LostOwnerDocument);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn ready(&self, source: &str) -> bool {
        self.0.borrow().as_ref().is_some_and(|d| d.valid(source))
    }

    pub(crate) fn refused(&self) -> bool {
        self.0.borrow().as_ref().is_none_or(|d| d.failed)
    }

    pub(crate) fn awaiting_source(&self) -> bool {
        self.0
            .borrow()
            .as_ref()
            .is_some_and(|d| !d.published && !d.failed && d.committed_source.is_some())
    }

    pub(crate) fn source_changed(&self, new_document: bool, source: &str, allowed: bool) {
        if let Some(d) = self.0.borrow_mut().as_mut()
            && !d.published
            && !d.failed
            && d.committed_source.is_some()
        {
            if new_document || !allowed {
                d.reject();
            } else {
                d.committed_source = Some(url_digest(source));
                if d.usable {
                    let _ = d.changed.try_send(());
                }
            }
        }
    }

    pub(crate) fn published(&self) {
        let mut tracking = self.0.borrow_mut();
        if let Some(d) = tracking.as_mut() {
            if d.completed {
                tracking.take();
            } else {
                d.published = true;
            }
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.0.borrow().is_some()
    }
    pub(crate) fn dom(&self, id: u64, source: &str) {
        if let Some(d) = self.0.borrow_mut().as_mut() {
            d.dom(id, source);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: &str = "http://127.0.0.1:8100/";
    const LAST: &str = "http://127.0.0.1:8100/project?build=1";

    #[test]
    fn only_the_committed_top_level_document_can_finish_the_initial_open() {
        let watch = OwnerOpen::default();
        assert!(!watch.ready(ENTRY));
        let result = watch.begin(ENTRY);
        assert!(watch.active());
        watch.start(11, "about:blank", false).unwrap();
        watch.start(17, ENTRY, true).unwrap();
        watch.start(17, LAST, true).unwrap();
        watch.content(11, LAST, true).unwrap();
        watch.dom(17, LAST);
        assert!(result.try_recv().is_err());
        watch.content(17, LAST, true).unwrap();
        watch.dom(11, LAST);
        assert!(result.try_recv().is_err());
        watch.dom(17, LAST);
        assert_eq!(result.try_recv(), Ok(()));
        assert!(watch.ready(LAST));
        assert!(!watch.ready(&format!("{LAST}#local")));
        watch.source_changed(false, &format!("{LAST}#local"), true);
        assert!(watch.ready(&format!("{LAST}#local")));
        assert!(!watch.ready(ENTRY));
        watch.start(18, LAST, true).unwrap();
        assert!(!watch.ready(LAST));
    }

    #[test]
    fn an_error_page_a_denied_redirect_or_a_failed_navigation_cannot_approve_open() {
        for reason in [
            "error page",
            "denied redirect",
            "failed navigation",
            "wrong source",
        ] {
            let watch = OwnerOpen::default();
            let _result = watch.begin(ENTRY);
            watch.start(21, ENTRY, true).unwrap();
            match reason {
                "denied redirect" => watch.start(21, LAST, false).unwrap(),
                "failed navigation" => watch.completed(21, false).unwrap(),
                _ => {}
            }
            watch
                .content(
                    21,
                    if reason == "wrong source" {
                        LAST
                    } else {
                        ENTRY
                    },
                    reason != "error page",
                )
                .unwrap();
            watch.dom(21, ENTRY);
            assert!(!watch.ready(ENTRY), "{reason}");
        }
    }

    fn published_owner() -> OwnerOpen {
        let watch = OwnerOpen::default();
        let _wake = watch.begin(ENTRY);
        watch.start(17, ENTRY, true).unwrap();
        watch.content(17, ENTRY, true).unwrap();
        watch.dom(17, ENTRY);
        assert!(watch.ready(ENTRY));
        watch.published();
        watch
    }

    #[test]
    fn only_a_confirmed_same_document_route_can_update_the_committed_owner_source() {
        let spa = "http://127.0.0.1:8100/router?screen=2#current";
        for dom_first in [false, true] {
            let watch = OwnerOpen::default();
            let event = watch.begin(ENTRY);
            watch.start(17, ENTRY, true).unwrap();
            assert!(!watch.awaiting_source());
            watch.source_changed(false, spa, true);
            watch.content(17, ENTRY, true).unwrap();
            assert!(watch.awaiting_source());
            if dom_first {
                watch.dom(17, spa);
                assert!(event.try_recv().is_err());
            }
            watch.source_changed(false, spa, true);
            if !dom_first {
                watch.dom(17, spa);
            }
            assert_eq!(event.try_recv(), Ok(()));
            assert!(watch.ready(spa));
            assert!(!watch.ready(ENTRY));
            assert!(!watch.refused());
        }
        for (new_document, source, allowed) in [
            (true, spa, true),
            (false, "http://127.0.0.1:8101/foreign", false),
        ] {
            let watch = OwnerOpen::default();
            let _event = watch.begin(ENTRY);
            watch.start(17, ENTRY, true).unwrap();
            watch.content(17, ENTRY, true).unwrap();
            watch.source_changed(new_document, source, allowed);
            watch.dom(17, source);
            assert!(watch.refused());
            assert!(!watch.ready(source));
        }
        let watch = OwnerOpen::default();
        let _event = watch.begin(ENTRY);
        watch.start(17, ENTRY, true).unwrap();
        watch.content(17, ENTRY, true).unwrap();
        watch.start(18, spa, true).unwrap();
        watch.source_changed(false, spa, true);
        watch.dom(17, spa);
        assert!(watch.refused());
        assert!(!watch.ready(spa));
    }

    #[test]
    fn an_original_navigation_failure_after_ready_closes_the_current_owner_document() {
        let watch = published_owner();
        assert!(watch.completed(17, false).is_err());
        let watch = published_owner();
        watch.start(18, LAST, true).unwrap();
        watch.completed(18, false).unwrap();
        assert!(watch.completed(17, false).is_err());
        let watch = published_owner();
        watch.start(18, LAST, false).unwrap();
        watch.content(18, LAST, true).unwrap();
        assert!(watch.completed(17, false).is_err());
    }

    #[test]
    fn a_late_failure_of_a_replaced_document_cannot_close_the_new_owner_document() {
        let watch = published_owner();
        watch.start(18, LAST, true).unwrap();
        watch.content(18, LAST, true).unwrap();
        assert!(!watch.tracks(17));
        watch.completed(17, false).unwrap();
        let watch = published_owner();
        watch.completed(17, true).unwrap();
        assert!(!watch.tracks(17));
    }

    #[test]
    fn concurrent_replacements_keep_their_own_identity_and_route_at_the_memory_limit() {
        let first = format!("{LAST}&q={}", "a".repeat(65536));
        let second = format!("{LAST}&route=other");
        let watch = published_owner();
        watch.start(40, &first, true).unwrap();
        watch.start(41, &second, true).unwrap();
        watch.content(40, &second, true).unwrap();
        assert!(watch.tracks(17));
        watch.completed(41, false).unwrap();
        assert!(watch.tracks(40));
        watch.content(40, &first, true).unwrap();
        watch.completed(17, false).unwrap();

        let watch = published_owner();
        for n in 0..MAX_REPLACEMENTS {
            watch.start(40 + n as u64, &first, true).unwrap();
        }
        watch.start(40, &second, true).unwrap();
        let extra = 40 + MAX_REPLACEMENTS as u64;
        assert!(watch.start(extra, &second, true).is_err());
        assert!(watch.refused() && watch.tracks(17));
        let owner = watch.0.borrow();
        let doc = owner.as_ref().unwrap();
        assert_eq!(doc.replacements.len(), MAX_REPLACEMENTS);
        assert_eq!(std::mem::size_of_val(&doc.replacements[&40]), 32);
        assert!(!doc.replacements.contains_key(&extra));
    }
}
