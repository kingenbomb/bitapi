//! Business days use a fixed UTC+8 offset. Calendar quotas reset at local
//! midnight, on Monday, and on the first day of the month. Rolling windows
//! and subscription anniversaries have different boundaries.
use crate::now;
use time::{OffsetDateTime, UtcOffset};
pub(crate) const DAY: i64 = 86_400;
pub(crate) const ZONE: UtcOffset = time::macros::offset!(+8);
pub(crate) const OFFSET: i64 = ZONE.whole_seconds() as i64;

pub(crate) fn today() -> i64 {
    day_start(now())
}
pub(crate) fn day_start(at: i64) -> i64 {
    slot_start(at, DAY)
}

pub(crate) fn slot_start(at: i64, seconds: i64) -> i64 {
    (at + OFFSET) / seconds * seconds - OFFSET
}
pub(crate) fn local(epoch: i64) -> Option<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp(epoch)
        .ok()?
        .checked_to_offset(ZONE)
}
pub(crate) fn date(epoch: i64) -> String {
    local(epoch)
        .map(|dt| dt.date().to_string())
        .unwrap_or_default()
}
pub(crate) fn periods(at: i64) -> [(&'static str, i64); 3] {
    let d = day_start(at);
    let t = local(d).expect("current day must fit the calendar");
    [
        ("daily_limit", d),
        (
            "weekly_limit",
            d - i64::from(t.weekday().number_days_from_monday()) * DAY,
        ),
        ("monthly_limit", d - (t.day() as i64 - 1) * DAY),
    ]
}

#[test]
fn midnight_resets_calendar_limits_together_on_monday_january_first() {
    let monday = 1_704_038_400; // 2024-01-01 00:00:00 +08:00
    assert_eq!(date(monday - 1), "2023-12-31");
    assert_eq!(date(monday), "2024-01-01");
    assert_eq!(
        periods(monday - 1),
        [
            ("daily_limit", monday - DAY),
            ("weekly_limit", monday - 7 * DAY),
            ("monthly_limit", monday - 31 * DAY),
        ]
    );
    assert!(periods(monday).iter().all(|(_, start)| *start == monday));
    assert_eq!(date(i64::MAX), "");
}
