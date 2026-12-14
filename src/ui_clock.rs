//! Local time in the workbench chrome. Only a painted clock needs an idle wakeup.
use std::{cell::Cell, time::Duration};

use chrono::{DateTime, Local, Timelike, Utc};

use crate::settings::ClockPosition;

const TIME_WIDTH: usize = "00:00".len();
const DATE_TIME_WIDTH: usize = "2000-01-01 00:00".len();

#[derive(Default)]
pub(crate) struct Clock {
    pub position: ClockPosition,
    pub show_date: bool,
    shown_minute: Cell<Option<i64>>,
}

impl Clock {
    pub(crate) fn hide(&self) {
        self.shown_minute.set(None);
    }

    /// Include a space on each side, as for other bar items.
    pub(crate) fn width(&self, available: usize) -> usize {
        if self.show_date && available >= DATE_TIME_WIDTH + 2 {
            DATE_TIME_WIDTH + 2
        } else if available >= TIME_WIDTH + 2 {
            TIME_WIDTH + 2
        } else {
            0
        }
    }

    pub(crate) fn label(&self, width: usize) -> String {
        self.label_at(width, Local::now())
    }

    fn label_at(&self, width: usize, now: DateTime<Local>) -> String {
        self.shown_minute.set(Some(now.timestamp().div_euclid(60)));
        if width >= DATE_TIME_WIDTH + 2 {
            now.format(" %Y-%m-%d %H:%M ").to_string()
        } else {
            now.format(" %H:%M ").to_string()
        }
    }

    pub(crate) fn shown_minute(&self) -> Option<i64> {
        self.shown_minute.get()
    }
}

pub(crate) fn next_wait<'a>(mut minutes: impl Iterator<Item = &'a i64>) -> Option<Duration> {
    let first = *minutes.next()?;
    // Two windows can be painted on opposite sides of the minute boundary.
    if minutes.any(|&minute| minute != first) {
        return Some(Duration::ZERO);
    }
    Some(wait_for_minute_change(first, Utc::now()))
}

fn wait_for_minute_change(shown: i64, now: DateTime<Utc>) -> Duration {
    if now.timestamp().div_euclid(60) != shown {
        return Duration::ZERO;
    }
    Duration::from_secs(60) - Duration::new(now.second().into(), now.nanosecond())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn clock_fits_whole_labels_and_rolls_over_at_midnight() {
        let clock = Clock {
            show_date: true,
            ..Default::default()
        };
        let now = Local.with_ymd_and_hms(2026, 12, 31, 23, 59, 59).unwrap();
        assert_eq!(clock.width(6), 0);
        assert_eq!(clock.label_at(clock.width(17), now), " 23:59 ");
        assert_eq!(clock.label_at(clock.width(18), now), " 2026-12-31 23:59 ");
        assert_eq!(
            clock.label_at(clock.width(18), now + Duration::from_secs(1)),
            " 2027-01-01 00:00 "
        );
    }

    #[test]
    fn clock_wait_tracks_the_wall_minute_including_clock_changes() {
        let now = DateTime::from_timestamp(119, 750_000_000).unwrap();
        assert_eq!(wait_for_minute_change(1, now), Duration::from_millis(250));
        assert_eq!(wait_for_minute_change(0, now), Duration::ZERO);
        assert_eq!(wait_for_minute_change(2, now), Duration::ZERO);
    }
}
