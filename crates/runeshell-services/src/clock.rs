//! Local wall-clock snapshot formatting for shell bars and status panels.

use chrono::Local;

/// Formatted local clock values updated reactively by [`crate::ServiceHub`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockSnapshot {
    /// Compact 24-hour time (`HH:MM`).
    pub time_short: String,
    /// Full 24-hour time with seconds (`HH:MM:SS`).
    pub time_seconds: String,
    /// Compact weekday + date (`Thu Dec 3`).
    pub date_short: String,
}

impl ClockSnapshot {
    /// Captures the current local wall-clock time.
    #[must_use]
    pub fn now() -> Self {
        let now = Local::now();
        Self {
            time_short: now.format("%H:%M").to_string(),
            time_seconds: now.format("%H:%M:%S").to_string(),
            date_short: now.format("%a %b %-d").to_string(),
        }
    }
}
