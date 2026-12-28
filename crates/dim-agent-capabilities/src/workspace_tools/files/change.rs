use super::super::file_reads::TextEncoding;
use serde::Serialize;
use std::{fmt::Write, path::Path, time::Duration};

pub(super) const DIFF_MAX_BYTES: usize = 64 * 1024;

#[derive(Serialize)]
pub(super) struct FileChange<'a> {
    pub(super) path: &'a Path,
    pub(super) operation: Operation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) hunks: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Operation {
    Add,
    Modify,
}

pub(super) fn exact_hunks(encoding: &TextEncoding, before: &[u8], after: &[u8]) -> Option<String> {
    if !matches!(encoding, TextEncoding::Utf8) {
        return None;
    }
    if before.len() > DIFF_MAX_BYTES || after.len() > DIFF_MAX_BYTES || before == after {
        return None;
    }
    if before.contains(&0) || after.contains(&0) {
        return None;
    }
    let before: Vec<_> = str::from_utf8(before).ok()?.split_inclusive('\n').collect();
    let after: Vec<_> = str::from_utf8(after).ok()?.split_inclusive('\n').collect();
    let diff = similar::TextDiff::configure()
        .timeout(Duration::from_millis(100))
        .diff_slices(&before, &after);
    let mut hunks = String::new();
    for hunk in diff.unified_diff().iter_hunks() {
        writeln!(hunks, "{}", hunk.header()).unwrap();
        for change in hunk.iter_changes() {
            write!(hunks, "{}{}", change.tag(), change.value()).unwrap();
            if !change.value().ends_with('\n') {
                hunks.push_str("\n\\ No newline at end of file\n");
            }
            if hunks.len() > DIFF_MAX_BYTES {
                return None;
            }
        }
    }
    Some(hunks)
}
