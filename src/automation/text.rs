use similar::{Algorithm, DiffTag, capture_diff_slices_deadline};
use std::time::Duration;
use web_time::Instant;

/// Match an occurrence that is not wholly retained from the pre-input viewport.
/// State cannot distinguish identical redraws from unchanged text. Diff work has
/// a CPU deadline; an incomplete comparison never authorizes a match.
pub(super) fn contains_fresh(before: &str, text: &str, needle: &str, timeout: Instant) -> bool {
    if !text.contains(needle) {
        return false;
    }
    if needle.is_empty() || !before.contains(needle) {
        return true;
    }
    if before == text {
        return false;
    }
    // Small comparisons have a fixed input bound and need no clock checks.
    // Larger comparisons cannot monopolize the scheduler owner thread.
    // This bounds computation, not discovery; no timer or retry is armed.
    let deadline = (before.len().saturating_add(text.len()) > 4096)
        .then(|| (Instant::now() + Duration::from_millis(2)).min(timeout));
    let ops = capture_diff_slices_deadline(
        Algorithm::Myers,
        before.as_bytes(),
        text.as_bytes(),
        deadline,
    );
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return false;
    }
    let mut unchanged = ops
        .iter()
        .filter(|op| op.tag() == DiffTag::Equal)
        .map(|op| op.new_range())
        .peekable();
    // Advance by one character after each match to include overlapping matches.
    let advance = needle.chars().next().unwrap().len_utf8();
    let mut offset = 0;
    while let Some(relative) = text[offset..].find(needle) {
        let start = offset + relative;
        let end = start + needle.len();
        while unchanged.peek().is_some_and(|range| range.end <= start) {
            unchanged.next();
        }
        if !unchanged
            .peek()
            .is_some_and(|range| range.start <= start && end <= range.end)
        {
            return true;
        }
        offset = start + advance;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_occurrences_survive_unrelated_edits_without_matching() {
        let timeout = Instant::now() + Duration::from_secs(1);
        assert!(!contains_fresh("ready", "ready\nlog", "ready", timeout));
        assert!(!contains_fresh("a ready z", "b ready x", "ready", timeout));
        assert!(contains_fresh("ready", "ready\nready", "ready", timeout));
        assert!(contains_fresh(
            "ready reaXXdy",
            "ready ready",
            "ready",
            timeout
        ));
        assert!(contains_fresh("aba", "ababa", "aba", timeout));
        assert!(contains_fresh("été", "été été", "été", timeout));
        assert!(!contains_fresh("été", "été fin", "été", timeout));
    }
}
