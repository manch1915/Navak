//! Replace only segments with a mask match or with deleted documents still on disk.

use std::collections::HashSet;
use std::io;

use navak_redact::{KnownSecrets, Lang};
use tantivy::index::SegmentId;
use tantivy::merge_policy::NoMergePolicy;
use tantivy::query::{AllWeight, EmptyWeight, EnableScoring, Explanation, Query, Scorer, Weight};
use tantivy::schema::Value;
use tantivy::{DocId, Score, SegmentReader, TantivyDocument};

use super::{SearchIndex, WriterOptions};
use crate::{Result, SearchError};

/// Work performed while applying one batch of late masks.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RemaskStats {
    /// Latest commit stamp. A clean scan leaves it unchanged.
    pub opstamp: u64,
    /// Documents examined to classify their segments. A match ends that segment's scan.
    pub inspected: u64,
    /// Live documents copied to replacement segments.
    pub rewritten: u64,
    /// Segments replaced, including any carrying logically deleted documents.
    pub replaced_segments: usize,
}

/// Delete the old segments in the same commit that publishes their replacements.
/// Their ids are stable while this writer owns the lock with merging disabled.
#[derive(Clone, Debug)]
struct Segments(HashSet<SegmentId>);

impl Segments {
    fn weight_for(&self, reader: &SegmentReader) -> &dyn Weight {
        if self.0.contains(&reader.segment_id()) {
            &AllWeight
        } else {
            &EmptyWeight
        }
    }
}

impl Query for Segments {
    fn weight(&self, _: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(self.clone()))
    }
}

impl Weight for Segments {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        self.weight_for(reader).scorer(reader, boost)
    }

    fn explain(&self, reader: &SegmentReader, doc: DocId) -> tantivy::Result<Explanation> {
        self.weight_for(reader).explain(reader, doc)
    }
}

impl SearchIndex {
    fn possibly_cut_tool(&self, doc: &TantivyDocument, text: &str) -> bool {
        doc.get_first(self.fields.role).and_then(|v| v.as_str()) == Some("tool_output")
            && (text.len() >= crate::TOOL_OUTPUT_CAP.saturating_sub(3)
                || text.contains("‹secret:")
                || text.contains("‹секрет:"))
    }

    /// Inventory sessions whose existing stored text cannot honestly be regenerated from raw history.
    /// Used once when upgrading a cache written before the replay policy.
    pub fn previously_masked_sessions(&self) -> Result<HashSet<String>> {
        self.reader.reload()?;
        let searcher = self.reader.searcher();
        let labels = [
            Lang::En.label(navak_redact::KNOWN_SECRET),
            Lang::Ru.label(navak_redact::KNOWN_SECRET),
        ];
        let mut sessions = HashSet::new();
        for segment in searcher.segment_readers() {
            let store = segment.get_store_reader(1)?;
            for id in 0..segment.max_doc() {
                let doc: TantivyDocument = store.get(id)?;
                let text = doc
                    .get_first(self.fields.text)
                    .and_then(|v| v.as_str())
                    .ok_or(SearchError::Corrupt)?;
                // A legacy tool row at the byte cap could have cut even the opening
                // multi-byte label character. Its provenance cannot be reconstructed.
                if labels.iter().any(|label| text.contains(label))
                    || text.len() >= crate::TOOL_OUTPUT_CAP.saturating_sub(3)
                        && self.possibly_cut_tool(&doc, text)
                {
                    let session = doc
                        .get_first(self.fields.session)
                        .and_then(|v| v.as_str())
                        .ok_or(SearchError::Corrupt)?;
                    sessions.insert(session.to_owned());
                }
            }
        }
        Ok(sessions)
    }

    /// Applies newly learned masks to live stored text. A clean segment is reused
    /// byte-for-byte; a tombstone forces replacement even when its live text is clean.
    /// A nonempty change publishes a receipt for recovering the transcript offsets.
    pub fn remask_text(
        &self,
        options: WriterOptions,
        known: &KnownSecrets,
        lang: Lang,
        ticket: u128,
    ) -> Result<RemaskStats> {
        self.remask_text_protecting(options, known, lang, ticket, |_| Ok(()))
    }

    /// Calls `protect` before publishing any newly masked session. A failed checkpoint
    /// leaves the prior commit intact.
    pub fn remask_text_protecting(
        &self,
        options: WriterOptions,
        known: &KnownSecrets,
        lang: Lang,
        ticket: u128,
        mut protect: impl FnMut(&str) -> Result<()>,
    ) -> Result<RemaskStats> {
        let mut writer = self.writer(options)?.writer;
        writer.set_merge_policy(Box::new(NoMergePolicy));
        let before = self.committed_opstamp()?;
        self.reader.reload()?;
        let searcher = self.reader.searcher();
        let mut stats = RemaskStats {
            opstamp: before,
            ..RemaskStats::default()
        };
        let mut replace = Segments(HashSet::new());
        for segment in searcher.segment_readers() {
            if segment.has_deletes() {
                replace.0.insert(segment.segment_id());
                continue;
            }
            let store = segment.get_store_reader(1)?;
            for id in segment.doc_ids_alive() {
                let doc: TantivyDocument = store.get(id)?;
                stats.inspected += 1;
                let text = doc
                    .get_first(self.fields.text)
                    .and_then(|v| v.as_str())
                    .ok_or(SearchError::Corrupt)?;
                if known.matches(text)
                    || self.possibly_cut_tool(&doc, text) && known.incomplete_suffix(text).is_some()
                {
                    replace.0.insert(segment.segment_id());
                    break;
                }
            }
        }
        if replace.0.is_empty() {
            return Ok(stats);
        }
        stats.replaced_segments = replace.0.len();
        writer.delete_query(Box::new(replace.clone()))?;
        for segment in searcher
            .segment_readers()
            .iter()
            .filter(|s| replace.0.contains(&s.segment_id()))
        {
            let store = segment.get_store_reader(1)?;
            for id in segment.doc_ids_alive() {
                let source: TantivyDocument = store.get(id)?;
                let mut copy = TantivyDocument::default();
                for (field, value) in source.field_values() {
                    if field == self.fields.text {
                        let text = value.as_str().ok_or(SearchError::Corrupt)?;
                        let masked = if self.possibly_cut_tool(&source, text) {
                            known.redact_prefix(text, lang)
                        } else {
                            known.redact(text, lang)
                        };
                        if !masked.spans.is_empty() {
                            let session = source
                                .get_first(self.fields.session)
                                .and_then(|v| v.as_str())
                                .ok_or(SearchError::Corrupt)?;
                            protect(session)?;
                        }
                        let rendered =
                            if source.get_first(self.fields.role).and_then(|v| v.as_str())
                                == Some("tool_output")
                            {
                                crate::document::bound_tool_text(masked.text)
                            } else {
                                masked.text
                            };
                        copy.add_text(field, rendered);
                    } else {
                        copy.add_field_value(field, value);
                    }
                }
                writer.add_document(copy)?;
                stats.rewritten += 1;
            }
        }
        drop(searcher);
        let mut commit = writer.prepare_commit()?;
        commit.set_payload(&format!("skiff-remask/{ticket}/{before}"));
        stats.opstamp = commit.commit()?;
        writer.wait_merging_threads()?;
        Ok(stats)
    }

    /// Ticket, previous stamp and current stamp of the last masking commit, if any.
    pub fn remask_receipt(&self) -> Result<Option<(u128, u64, u64)>> {
        let meta = self.index.load_metas()?;
        let receipt = meta
            .payload
            .as_deref()
            .and_then(|payload| payload.strip_prefix("skiff-remask/"))
            .and_then(|payload| payload.split_once('/'))
            .and_then(|(id, before)| Some((id.parse().ok()?, before.parse().ok()?, meta.opstamp)));
        Ok(receipt)
    }

    /// Releases old reader maps and checks that all managed files belong to the
    /// published commit. A pinned Windows segment keeps masking pending.
    pub fn collect_obsolete_files(&self, options: WriterOptions) -> Result<()> {
        let writer = self.writer(options)?;
        self.reader.reload()?;
        let result = writer.writer.garbage_collect_files().wait()?;
        let mut live = self.index.load_metas()?.list_segment_files();
        live.insert("meta.json".into());
        if !result.failed_to_delete_files.is_empty()
            || !self.index.directory().list_managed_files().is_subset(&live)
        {
            return Err(SearchError::Io(io::ErrorKind::WouldBlock));
        }
        Ok(())
    }
}
