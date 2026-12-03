//! Why the audio engine could not start, in the shape the frontend reads.
//!
//! Serialised as `{ kind: "driver_missing" }` or
//! `{ kind: "sample_rate_mismatch", message: "…" }`; the kinds are the
//! frontend's `EngineError` types, so it can `switch` on `kind` instead of
//! searching error strings.

use serde::{Deserialize, Serialize};

/// Why the audio engine could not start, as the backend sends it. The
/// frontend turns it into its banner state with `toEngineError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[cfg_attr(test, derive(ts_rs::TS))]
// The frontend's own `EngineError` is the banner state; keep the names apart.
#[cfg_attr(test, ts(rename = "EngineErrorPayload"))]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub enum EngineError {
    /// Input and output run at different nominal sample rates.
    #[error("sample_rate_mismatch: {0}")]
    SampleRateMismatch(String),
    /// CoreAudio refused the input unit in a way that means no mic access.
    #[error("microphone_permission_denied")]
    MicrophonePermissionDenied,
    /// The proactive TCC check found mic access denied or restricted.
    #[error("microphone_permission_denied_persistent")]
    MicrophonePermissionDeniedPersistent,
    /// The Klaar virtual output device is not present.
    #[error("driver_missing")]
    DriverMissing,
    /// Anything else, with a human-readable description.
    #[error("{0}")]
    Generic(String),
}

impl From<String> for EngineError {
    fn from(message: String) -> Self {
        EngineError::Generic(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn serialises_with_the_frontend_kinds() {
        let cases = [
            (
                EngineError::MicrophonePermissionDenied,
                json!({ "kind": "microphone_permission_denied" }),
            ),
            (
                EngineError::MicrophonePermissionDeniedPersistent,
                json!({ "kind": "microphone_permission_denied_persistent" }),
            ),
            (
                EngineError::DriverMissing,
                json!({ "kind": "driver_missing" }),
            ),
            (
                EngineError::SampleRateMismatch("input 44100 Hz ≠ output 48000 Hz".into()),
                json!({ "kind": "sample_rate_mismatch", "message": "input 44100 Hz ≠ output 48000 Hz" }),
            ),
            (
                EngineError::Generic("boom".into()),
                json!({ "kind": "generic", "message": "boom" }),
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(serde_json::to_value(&error).unwrap(), expected);
            assert_eq!(
                serde_json::from_value::<EngineError>(expected).unwrap(),
                error
            );
        }
    }

    #[test]
    fn display_keeps_the_log_wording() {
        assert_eq!(EngineError::DriverMissing.to_string(), "driver_missing");
        assert_eq!(
            EngineError::SampleRateMismatch("input 1 Hz ≠ output 2 Hz".into()).to_string(),
            "sample_rate_mismatch: input 1 Hz ≠ output 2 Hz"
        );
        assert_eq!(EngineError::from("x".to_string()).to_string(), "x");
    }
}
