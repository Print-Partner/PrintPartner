//! Expected-job print cancellation outcomes shared across printer drivers.
use crate::moonraker_driver::error_text;
use pp_net::outbound::{HttpReply, PostError};

/// Result of attempting to cancel the active print on a printer host.
#[derive(Clone, Debug, PartialEq)]
pub enum CancelOutcome {
    Cancelled {
        filename: String,
        printed_seconds: Option<u64>,
    },
    Refused(CancelRefusal),
    Unknown {
        filename: String,
        printed_seconds: Option<u64>,
        message: String,
    },
}

/// Reasons a cancel command was refused without sending (or before acting).
#[derive(Clone, Debug, PartialEq)]
pub enum CancelRefusal {
    ChangedJob {
        expected: String,
        actual: Option<String>,
    },
    NotPrinting {
        state: crate::State,
    },
    Offline(String),
    Unsupported(String),
    Rejected(String),
}

/// Compare `expected.trim()` against `actual.map(str::trim)`, requiring both to
/// be non-empty and equal.
pub fn filenames_match(expected: &str, actual: Option<&str>) -> bool {
    let expected = expected.trim();
    !expected.is_empty()
        && actual
            .map(str::trim)
            .is_some_and(|actual| !actual.is_empty() && actual == expected)
}

pub(crate) fn expected_name(expected_filename: &str) -> Result<&str, CancelOutcome> {
    let expected = expected_filename.trim();
    if expected.is_empty() {
        return Err(CancelOutcome::Refused(CancelRefusal::Rejected(
            "Expected print filename is required".into(),
        )));
    }
    Ok(expected)
}

pub(crate) fn check_printing_state(state: &crate::State) -> Result<(), CancelOutcome> {
    if !matches!(state, crate::State::Printing | crate::State::Paused) {
        return Err(CancelOutcome::Refused(CancelRefusal::NotPrinting {
            state: state.clone(),
        }));
    }
    Ok(())
}

pub(crate) fn check_expected_filename(
    expected: &str,
    actual: Option<String>,
) -> Result<String, CancelOutcome> {
    if !filenames_match(expected, actual.as_deref()) {
        return Err(CancelOutcome::Refused(CancelRefusal::ChangedJob {
            expected: expected.to_owned(),
            actual,
        }));
    }
    Ok(actual
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(expected)
        .to_owned())
}

const REJECTED_STATUSES: &[u16] = &[400, 401, 403, 404, 409, 422];

pub(crate) fn map_write_outcome(
    driver: &str,
    filename: String,
    printed_seconds: Option<u64>,
    result: Result<HttpReply, PostError>,
) -> CancelOutcome {
    match result {
        Err(PostError::Unsent(error) | PostError::SourceFailed(error)) => {
            CancelOutcome::Refused(CancelRefusal::Offline(format!("{error:#}")))
        }
        Err(PostError::Unknown(error)) => CancelOutcome::Unknown {
            filename,
            printed_seconds,
            message: format!("{error:#}"),
        },
        Ok(reply) if (200..300).contains(&reply.status) => CancelOutcome::Cancelled {
            filename,
            printed_seconds,
        },
        Ok(reply) if REJECTED_STATUSES.contains(&reply.status) => {
            CancelOutcome::Refused(CancelRefusal::Rejected(format!(
                "{driver} rejected cancel (HTTP {}){}",
                reply.status,
                error_text(&reply.body)
            )))
        }
        Ok(reply) => CancelOutcome::Unknown {
            filename,
            printed_seconds,
            message: format!("{driver} returned HTTP {}", reply.status),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::filenames_match;

    #[test]
    fn filenames_match_trims_and_requires_non_empty_equal_names() {
        assert!(filenames_match("benchy.gcode", Some("benchy.gcode")));
        assert!(filenames_match("  benchy.gcode ", Some(" benchy.gcode\n")));
        assert!(!filenames_match("", Some("")));
        assert!(!filenames_match("   ", Some("benchy.gcode")));
        assert!(!filenames_match("benchy.gcode", None));
        assert!(!filenames_match("benchy.gcode", Some("")));
        assert!(!filenames_match("benchy.gcode", Some("   ")));
        assert!(!filenames_match("benchy.gcode", Some("other.gcode")));
    }
}
