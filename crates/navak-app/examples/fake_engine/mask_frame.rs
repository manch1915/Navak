//! One completed answer for the warm frame measurement. Both cases send the
//! very same transcript; only the set published to owner subscribers changes.

use navak_redact::{Fingerprints, KnownSecrets};

pub(super) struct Fixture {
    pub(super) answer: String,
    pub(super) prints: Fingerprints,
}

impl Fixture {
    pub(super) fn new(count: usize) -> Self {
        let mut rng = fastrand::Rng::with_seed(0x534b_4946_4606);
        let values: Vec<String> = (0..50)
            .map(|_| (0..32).map(|_| rng.alphanumeric()).collect())
            .collect();
        let known = KnownSecrets::from_values(values.iter().take(count));
        let prints = Fingerprints::build(&known, [0x56; 32]);

        // Put the values together at the tail of the only visible row.
        // The body is ordinary ASCII prose, so truncating it is byte-exact.
        let tail = format!("\n\n{}", values.join(" "));
        let sentence =
            "The sample records the current state of the project and its pending changes. ";
        let paragraph = sentence.repeat(12) + "\n\n";
        let bytes = 100 * 1024 - tail.len();
        let mut answer = paragraph.repeat(bytes.div_ceil(paragraph.len()));
        answer.truncate(bytes);
        answer.push_str(&tail);
        Self { answer, prints }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn identical_response_with_zero_or_fifty_distinct_matches_after_wire_roundtrip()
    -> Result<(), serde_json::Error> {
        let base = Fixture::new(0);
        let masked = Fixture::new(50);
        assert!(base.answer == masked.answer);
        assert_eq!(masked.answer.len(), 102_400);
        assert!(base.prints.find_ranges(&base.answer).is_empty());
        let wire = serde_json::to_string(&masked.prints)?;
        let prints: Fingerprints = serde_json::from_str(&wire)?;
        let matches = prints.find_ranges(&masked.answer);
        let values: HashSet<_> = matches.iter().map(|r| &masked.answer[r.clone()]).collect();
        assert_eq!((matches.len(), values.len()), (50, 50));
        assert!(values.iter().all(|v| v.len() == 32 && !wire.contains(v)));
        Ok(())
    }
}
