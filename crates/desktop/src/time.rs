//! Absolute local times. Unlike "5 minutes ago", they never go stale, so an idle window never has to redraw.

use jiff::{Timestamp, ToSpan, Zoned, tz::TimeZone};

/// `14:32` today, `Mon 14:32` within a week, `3 Dec` this year, else `3 Dec 2025`.
pub fn short(ms: i64) -> String {
    short_at(ms, &Zoned::now())
}

/// `14:32`, below a heading that names the day.
pub fn clock(ms: i64) -> String {
    zoned(ms, TimeZone::system()).strftime("%H:%M").to_string()
}

/// `Monday 3 December 2026, 14:32`
pub fn long(ms: i64) -> String {
    zoned(ms, TimeZone::system()).strftime("%A %-d %B %Y, %H:%M").to_string()
}

/// A heading for all events of one day: `Today`, `Yesterday`, `Monday`, `Monday 3 December`.
pub fn day(ms: i64) -> String {
    day_at(ms, &Zoned::now())
}

/// Whether two times fall on the same local day.
pub fn same_day(a: i64, b: i64) -> bool {
    let tz = TimeZone::system();
    zoned(a, tz.clone()).date() == zoned(b, tz).date()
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
        2..=6 => "%A",
        _ if at.year() == now.year() => "%A %-d %B",
        _ => "%A %-d %B %Y",
    };
    at.strftime(format).to_string()
}

/// Calendar days, so 23:59 is "yesterday" two minutes later. A clock that runs ahead counts as today.
fn days_before(at: &Zoned, now: &Zoned) -> i32 {
    let tomorrow = now.date().saturating_add(1.day());
    if at.date() >= now.date() && at.date() <= tomorrow {
        return 0;
    }
    at.date().until(now.date()).map_or(i32::MAX, |span| span.get_days())
}

fn zoned(ms: i64, tz: TimeZone) -> Zoned {
    Timestamp::from_millisecond(ms).unwrap_or_default().to_zoned(tz)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precision_falls_with_distance() {
        let now: Zoned = "2026-12-23T00:05:00-08:00[America/Los_Angeles]".parse().unwrap();
        let ago = |span: jiff::Span| now.checked_sub(span).unwrap().timestamp().as_millisecond();
        let cases = [
            (ago(1.minute()), "00:04", "Today"),
            (ago(10.minutes()), "Tue 23:55", "Yesterday"),
            (ago(3.days()), "Sun 00:05", "Sunday"),
            (ago(20.days()), "3 Dec", "Thursday 3 December"),
            (ago(400.days()), "18 Nov 2025", "Tuesday 18 November 2025"),
            // The server's clock can be ahead of this one.
            (now.timestamp().as_millisecond() + 90_000, "00:06", "Today"),
        ];
        for (ms, short, day) in cases {
            assert_eq!((short_at(ms, &now).as_str(), day_at(ms, &now).as_str()), (short, day));
        }
    }
}
