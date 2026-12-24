//! Absolute local times. Unlike "5 minutes ago", they never go stale, so an idle window never has to redraw.

use jiff::{Timestamp, ToSpan, Zoned, civil::Date, tz::TimeZone};

/// `14:32` today, `Mon 14:32` within a week, `3 Dec` this year, else `3 Dec 2025`.
pub fn short(ms: i64) -> String {
    short_at(ms, &Zoned::now())
}

/// `14:32`, below a line that names the day.
pub fn clock(ms: i64) -> String {
    zoned(ms, TimeZone::system()).strftime("%H:%M").to_string()
}

/// `Monday 3 December 2026, 14:32`
pub fn long(ms: i64) -> String {
    zoned(ms, TimeZone::system())
        .strftime("%A %-d %B %Y, %H:%M")
        .to_string()
}

/// The name of a day above its events: `Today`, `Yesterday`, `Monday 3 December`, `Monday 3 December 2025`.
pub fn day(ms: i64) -> String {
    day_at(ms, &Zoned::now())
}

/// Whether two times fall on the same local day, so that one `day` names both.
pub fn same_day(a: i64, b: i64) -> bool {
    same_day_at(a, b, &Zoned::now())
}

fn same_day_at(a: i64, b: i64, now: &Zoned) -> bool {
    let day = |ms| day_of(&zoned(ms, now.time_zone().clone()), now);
    day(a) == day(b)
}

fn short_at(ms: i64, now: &Zoned) -> String {
    let at = zoned(ms, now.time_zone().clone());
    let format = match days_before(&at, now) {
        0 => "%H:%M",
        1..=6 => "%a %H:%M",
        _ if at.year() == now.year() => "%-d %b",
        _ => "%-d %b %Y",
    };
    at.strftime(format).to_string()
}

fn day_at(ms: i64, now: &Zoned) -> String {
    let at = zoned(ms, now.time_zone().clone());
    let format = match days_before(&at, now) {
        0 => return "Today".into(),
        1 => return "Yesterday".into(),
        _ if at.year() == now.year() => "%A %-d %B",
        _ => "%A %-d %B %Y",
    };
    at.strftime(format).to_string()
}

/// Calendar days, so 23:59 is "yesterday" two minutes later.
fn days_before(at: &Zoned, now: &Zoned) -> i32 {
    day_of(at, now)
        .until(now.date())
        .map_or(i32::MAX, |span| span.get_days())
}

/// A clock that runs ahead counts as today.
fn day_of(at: &Zoned, now: &Zoned) -> Date {
    let tomorrow = now.date().saturating_add(1.day());
    if at.date() == tomorrow {
        now.date()
    } else {
        at.date()
    }
}

fn zoned(ms: i64, tz: TimeZone) -> Zoned {
    Timestamp::from_millisecond(ms)
        .unwrap_or_default()
        .to_zoned(tz)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precision_falls_with_distance() {
        let now: Zoned = "2026-12-23T00:05:00-08:00[America/Los_Angeles]"
            .parse()
            .unwrap();
        let ago = |span: jiff::Span| now.checked_sub(span).unwrap().timestamp().as_millisecond();
        let cases = [
            (ago(1.minute()), "00:04", "Today"),
            (ago(10.minutes()), "Tue 23:55", "Yesterday"),
            (ago(3.days()), "Sun 00:05", "Sunday 20 December"),
            (ago(20.days()), "3 Dec", "Thursday 3 December"),
            (ago(400.days()), "18 Nov 2025", "Tuesday 18 November 2025"),
            // The server's clock can be ahead of this one.
            (now.timestamp().as_millisecond() + 90_000, "00:06", "Today"),
        ];
        for (ms, short, day) in cases {
            assert_eq!(
                (short_at(ms, &now).as_str(), day_at(ms, &now).as_str()),
                (short, day)
            );
        }
    }

    #[test]
    fn a_day_has_one_name() {
        let now: Zoned = "2026-12-23T23:59:00-08:00[America/Los_Angeles]"
            .parse()
            .unwrap();
        let from_now = |minutes: i64| now.timestamp().as_millisecond() + minutes * 60_000;
        assert!(same_day_at(from_now(-23 * 60), from_now(0), &now));
        assert!(!same_day_at(from_now(-24 * 60), from_now(0), &now));
        // The server is already past midnight. That must not become a second "Today".
        assert_eq!(day_at(from_now(2), &now), "Today");
        assert!(same_day_at(from_now(0), from_now(2), &now));
    }
}
