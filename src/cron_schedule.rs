//! Cron schedules (HDIR-326): parsing with a reason for what is wrong, the
//! words for them and the next run times. Pure: the time zone is a function
//! the caller passes in.

use crate::clock::{LocalTime, civil_to_unix};
use crate::i18n::t;

/// The local time of a unix time, in whichever zone the runs are for.
pub type Zone<'a> = &'a dyn Fn(i64) -> Option<LocalTime>;

/// What the cron daemon does when the clock jumps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dst {
    /// cronie and Debian cron: a job at a fixed time that fell in the gap
    /// runs right after it, and one in the repeated hour runs once.
    CatchUp,
    /// macOS cron (started without `-s`): it follows the clock.
    Clock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Minute,
    Hour,
    Day,
    Month,
    Weekday,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleError {
    Empty,
    FieldCount(usize),
    UnknownAt(String),
    Bad(Field, String),
    OutOfRange(Field, String),
    Reversed(Field, String),
    Step(Field, String),
}

impl ScheduleError {
    pub fn message(&self) -> String {
        use ScheduleError as E;
        match self {
            E::Empty => crate::tr!("일정이 비어 있음", "The schedule is empty"),
            E::FieldCount(n) => crate::tr!(
                "필드는 5개(분 시 일 월 요일)여야 함: {n}개",
                "Five fields are needed (minute hour day month weekday): got {n}"
            ),
            E::UnknownAt(w) => crate::tr!("알 수 없는 단어 '{w}'", "Unknown word '{w}'"),
            E::Bad(f, v) => {
                let f = f.name();
                crate::tr!(
                    "{f}: hdir가 미리 볼 수 없음 '{v}'",
                    "{f}: hdir cannot preview '{v}'"
                )
            }
            E::OutOfRange(f, v) => {
                let (lo, hi) = f.range();
                let f = f.name();
                crate::tr!(
                    "{f}: 범위를 벗어남 '{v}' ({lo}-{hi})",
                    "{f}: out of range '{v}' ({lo}-{hi})"
                )
            }
            E::Reversed(f, v) => {
                let f = f.name();
                crate::tr!(
                    "{f}: 거꾸로 된 범위는 hdir가 미리 볼 수 없음 '{v}'",
                    "{f}: hdir cannot preview a backwards range '{v}'"
                )
            }
            E::Step(f, v) => {
                let f = f.name();
                crate::tr!(
                    "{f}: 간격은 *나 범위 뒤에 1 이상으로 '{v}'",
                    "{f}: a step follows * or a range and is at least 1: '{v}'"
                )
            }
        }
    }
}

impl Field {
    fn name(self) -> &'static str {
        match self {
            Field::Minute => t("분", "minute"),
            Field::Hour => t("시", "hour"),
            Field::Day => t("일", "day"),
            Field::Month => t("월", "month"),
            Field::Weekday => t("요일", "weekday"),
        }
    }

    fn range(self) -> (u32, u32) {
        match self {
            Field::Minute => (0, 59),
            Field::Hour => (0, 23),
            Field::Day => (1, 31),
            Field::Month => (1, 12),
            Field::Weekday => (0, 7),
        }
    }

    fn names(self) -> &'static [&'static str] {
        match self {
            Field::Month => &[
                "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
            ],
            Field::Weekday => &["sun", "mon", "tue", "wed", "thu", "fri", "sat"],
            _ => &[],
        }
    }

    fn value(self, word: &str) -> Result<u32, ScheduleError> {
        let (lo, hi) = self.range();
        if !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()) {
            return word
                .parse()
                .ok()
                .filter(|v| (lo..=hi).contains(v))
                .ok_or_else(|| ScheduleError::OutOfRange(self, word.into()));
        }
        self.names()
            .iter()
            .position(|n| n.eq_ignore_ascii_case(word))
            .map(|i| i as u32 + lo)
            .ok_or_else(|| ScheduleError::Bad(self, word.into()))
    }

    /// The bits of one field.
    fn parse(self, text: &str) -> Result<u64, ScheduleError> {
        let mut bits = 0u64;
        for item in text.split(',') {
            let (range, step) = match item.split_once('/') {
                Some((r, s)) => (r, Some(s)),
                None => (item, None),
            };
            let ((first, last), stepped) = if range == "*" {
                (self.range(), true)
            } else if let Some((a, b)) = range.split_once('-') {
                ((self.value(a)?, self.value(b)?), true)
            } else {
                let v = self.value(range)?;
                ((v, v), false)
            };
            if first > last {
                return Err(ScheduleError::Reversed(self, item.into()));
            }
            let step = match step {
                None => 1,
                Some(s) => s
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0 && stepped && s.bytes().all(|b| b.is_ascii_digit()))
                    .ok_or_else(|| ScheduleError::Step(self, item.into()))?,
            };
            for v in (first..=last).step_by(step) {
                bits |= 1 << v;
            }
        }
        // 7 is Sunday too
        if self == Field::Weekday && bits & (1 << 7) != 0 {
            bits = (bits | 1) & !(1 << 7);
        }
        Ok(bits)
    }
}

/// The five fields as bit sets (bit `n`: the value `n` matches). Sunday is
/// bit 0 whether it was written 0 or 7.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Times {
    pub minute: u64,
    pub hour: u64,
    pub day: u64,
    pub month: u64,
    pub weekday: u64,
    /// The field begins with `*`, as the cron daemons look at it.
    pub minute_star: bool,
    pub hour_star: bool,
    pub day_star: bool,
    pub weekday_star: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    Reboot,
    Times(Times),
}

/// The values a bit set holds, in order.
fn values(bits: u64) -> Vec<u32> {
    (0..64).filter(|n| bits >> n & 1 == 1).collect()
}

/// `1, 3-5`.
fn runs_text(bits: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut it = values(bits).into_iter().peekable();
    while let Some(first) = it.next() {
        let mut last = first;
        while it.peek() == Some(&(last + 1)) {
            last += 1;
            it.next();
        }
        out.push(if first == last {
            first.to_string()
        } else {
            format!("{first}-{last}")
        });
    }
    out.join(", ")
}

/// The step `n > 1` when the bits are every `n`th value from 0.
fn step_of(bits: u64, count: u32) -> Option<u32> {
    let v = values(bits);
    let n = *v.get(1)?;
    (n > 1 && v == (0..count).step_by(n as usize).collect::<Vec<_>>()).then_some(n)
}

fn all(first: u32, last: u32) -> u64 {
    (first..=last).fold(0, |a, v| a | 1 << v)
}

impl Times {
    fn weekday_words(&self) -> String {
        if self.weekday == all(1, 5) {
            return t("평일", "weekdays").into();
        }
        if self.weekday == (1 | 1 << 6) {
            return t("주말", "weekends").into();
        }
        const KO: [&str; 7] = ["일", "월", "화", "수", "목", "금", "토"];
        const EN: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let names: Vec<&str> = values(self.weekday)
            .into_iter()
            .map(|d| t(KO[d as usize], EN[d as usize]))
            .collect();
        names.join(t("·", ", "))
    }

    /// Which days, in words.
    fn day_words(&self) -> String {
        const EN: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let any_month = self.month == all(1, 12);
        let any_day = self.day == all(1, 31);
        let any_weekday = self.weekday == all(0, 6);
        let months = (!any_month).then(|| {
            let names: Vec<String> = values(self.month)
                .into_iter()
                .map(|m| {
                    let en = EN[m as usize - 1];
                    crate::tr!("{m}월", "{en}")
                })
                .collect();
            names.join(", ")
        });
        let days = runs_text(self.day);
        let week = self.weekday_words();
        let either = !self.day_star && !self.weekday_star;
        // "either" with one side matching all days is every day
        let (no_day, no_weekday) = if either && (any_day || any_weekday) {
            (true, true)
        } else {
            (any_day, any_weekday)
        };
        let core = match (no_day, no_weekday) {
            (true, true) => String::new(),
            (true, false) => week,
            (false, true) if months.is_some() => crate::tr!("{days}일", "day {days}"),
            (false, true) => crate::tr!("매월 {days}일", "monthly on day {days}"),
            (false, false) => {
                let ko = if months.is_none() { "매월 " } else { "" };
                let of = if months.is_none() {
                    " of the month"
                } else {
                    ""
                };
                if either {
                    crate::tr!("{ko}{days}일 또는 {week}", "day {days}{of} or {week}")
                } else {
                    crate::tr!("{ko}{days}일이 {week}인 날", "{week} on day {days}{of}")
                }
            }
        };
        match (months, core.is_empty()) {
            (None, true) => t("매일", "daily").into(),
            (None, false) => core,
            (Some(m), true) => crate::tr!("{m} 매일", "{m} daily"),
            (Some(m), false) => format!("{m} {core}"),
        }
    }

    /// The days and the time of day, in words.
    fn words(&self) -> String {
        let days = self.day_words();
        let daily = days == t("매일", "daily");
        let minutes = values(self.minute);
        let hours = values(self.hour);
        let any_hour = self.hour == all(0, 23);
        // a clock time, or a few of them
        if !any_hour && minutes.len() * hours.len() <= 6 && step_of(self.hour, 24).is_none() {
            let times: Vec<String> = hours
                .iter()
                .flat_map(|h| minutes.iter().map(move |m| format!("{h:02}:{m:02}")))
                .collect();
            return format!("{days} {}", times.join(", "));
        }
        let every_minute = self.minute == all(0, 59);
        let step = step_of(self.minute, 60);
        let phrase = if let (true, &[m]) = (any_hour, &minutes[..]) {
            crate::tr!("매시 {m:02}분", "hourly at :{m:02}")
        } else if let (Some(n), &[m]) = (step_of(self.hour, 24), &minutes[..]) {
            crate::tr!("{n}시간마다 {m:02}분", "every {n} hours at :{m:02}")
        } else if every_minute || step.is_some() {
            let every = match step {
                Some(n) => crate::tr!("{n}분마다", "every {n} minutes"),
                None => t("매분", "every minute").into(),
            };
            if any_hour {
                every
            } else {
                let h = runs_text(self.hour);
                crate::tr!("{h}시 {every}", "{every} in hours {h}")
            }
        } else {
            let m = runs_text(self.minute);
            let h = if any_hour {
                "*".to_string()
            } else {
                runs_text(self.hour)
            };
            return crate::tr!("{days} 분 {m} · 시 {h}", "{days} minute {m}, hour {h}");
        };
        if daily {
            phrase
        } else {
            crate::tr!("{days} {phrase}", "{days}, {phrase}")
        }
    }
}

impl Schedule {
    pub fn parse(text: &str) -> Result<Schedule, ScheduleError> {
        let words: Vec<&str> = text.split([' ', '\t']).filter(|w| !w.is_empty()).collect();
        let Some(first) = words.first() else {
            return Err(ScheduleError::Empty);
        };
        if first.starts_with('@') && words.len() == 1 {
            let same = match *first {
                "@reboot" => return Ok(Schedule::Reboot),
                "@yearly" | "@annually" => "0 0 1 1 *",
                "@monthly" => "0 0 1 * *",
                "@weekly" => "0 0 * * 0",
                "@daily" | "@midnight" => "0 0 * * *",
                "@hourly" => "0 * * * *",
                _ => return Err(ScheduleError::UnknownAt(first.to_string())),
            };
            return Schedule::parse(same);
        }
        let &[minute, hour, day, month, weekday] = &words[..] else {
            return Err(ScheduleError::FieldCount(words.len()));
        };
        Ok(Schedule::Times(Times {
            minute: Field::Minute.parse(minute)?,
            hour: Field::Hour.parse(hour)?,
            day: Field::Day.parse(day)?,
            month: Field::Month.parse(month)?,
            weekday: Field::Weekday.parse(weekday)?,
            minute_star: minute.starts_with('*'),
            hour_star: hour.starts_with('*'),
            day_star: day.starts_with('*'),
            weekday_star: weekday.starts_with('*'),
        }))
    }

    pub fn describe(&self) -> String {
        match self {
            Schedule::Reboot => t("부팅할 때", "at startup").into(),
            Schedule::Times(times) => times.words(),
        }
    }

    /// Up to `n` run times after `from` (unix seconds), earliest first.
    /// `@reboot` and a date that never comes have none.
    pub fn next_runs(&self, from: i64, n: usize, zone: Zone, dst: Dst) -> Vec<i64> {
        let Schedule::Times(s) = self else {
            return Vec::new();
        };
        let mut out: Vec<i64> = Vec::new();
        let Some(start) = wall_at(zone, from) else {
            return out;
        };
        let mut day = start.div_euclid(86_400) - 1;
        // days since the last one that had a run: 29 February can be eight
        // years away
        let mut idle = 0;
        while out.len() < n && idle < 366 * 9 {
            let found = s.runs_on(day, zone, dst);
            let before = out.len();
            out.extend(found.into_iter().filter(|ts| *ts > from));
            // a clock change at midnight can put a run before the last day's
            out.sort_unstable();
            out.dedup();
            idle = if out.len() == before { idle + 1 } else { 0 };
            day += 1;
        }
        out.truncate(n);
        out
    }
}

/// The wall-clock time at `ts`, as unix seconds read as UTC.
fn wall_at(zone: Zone, ts: i64) -> Option<i64> {
    let l = zone(ts)?;
    Some(civil_to_unix(
        l.year.into(),
        l.month.into(),
        l.day.into(),
        l.hour.into(),
        l.minute.into(),
        0,
    ))
}

/// The zone's offset from UTC at `ts`.
fn offset_at(zone: Zone, ts: i64) -> Option<i64> {
    Some(wall_at(zone, ts)? - ts.div_euclid(60) * 60)
}

impl Times {
    fn day_matches(&self, day: i64) -> bool {
        let (_, month, date) = civil_from_days(day);
        if self.month >> month & 1 == 0 {
            return false;
        }
        let d = self.day >> date & 1 == 1;
        let w = self.weekday >> (day + 4).rem_euclid(7) & 1 == 1;
        if self.day_star || self.weekday_star {
            d && w
        } else {
            d || w
        }
    }

    /// The instants of this civil day (in no order).
    fn runs_on(&self, day: i64, zone: Zone, dst: Dst) -> Vec<i64> {
        let mut out = Vec::new();
        if !self.day_matches(day) {
            return out;
        }
        let midnight = day * 86_400;
        // the offsets a day before and after: equal means no change today
        let (Some(a), Some(b)) = (
            offset_at(zone, midnight - 86_400),
            offset_at(zone, midnight + 2 * 86_400),
        ) else {
            return out;
        };
        let catch_up = dst == Dst::CatchUp && !self.minute_star && !self.hour_star;
        for h in values(self.hour) {
            for m in values(self.minute) {
                let wall = midnight + i64::from(h) * 3600 + i64::from(m) * 60;
                if a == b {
                    out.push(wall - a);
                    continue;
                }
                let mut at: Vec<i64> = [wall - a, wall - b]
                    .into_iter()
                    .filter(|ts| wall_at(zone, *ts) == Some(wall))
                    .collect();
                at.sort_unstable();
                at.dedup();
                match (at.first(), catch_up) {
                    (Some(&first), true) => out.push(first),
                    (Some(_), false) => out.extend(at),
                    (None, true) => out.extend(change_after(zone, wall - a.max(b), b)),
                    (None, false) => {}
                }
            }
        }
        out
    }
}

/// The first minute from `from` on where the offset is `new`.
fn change_after(zone: Zone, from: i64, new: i64) -> Option<i64> {
    (0..=24 * 60)
        .map(|i| from + i * 60)
        .find(|ts| offset_at(zone, *ts) == Some(new))
}

/// (year, month, day) of a day counted from 1970-01-01.
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// `+0900` (what `date +%z` prints) as seconds east of UTC.
pub fn parse_offset(text: &str) -> Option<i64> {
    let text = text.trim();
    let (sign, digits) = match text.split_at_checked(1)? {
        ("+", d) => (1, d),
        ("-", d) => (-1, d),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i64 = digits.parse().ok()?;
    let (h, m) = (n / 100, n % 100);
    (h <= 23 && m <= 59).then_some(sign * (h * 3600 + m * 60))
}

/// `UTC+09:00`.
pub fn offset_label(offset: i64) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    let a = offset.unsigned_abs();
    format!("UTC{sign}{:02}:{:02}", a / 3600, a % 3600 / 60)
}

/// The wall clock of a zone with one offset.
pub fn fixed_local(ts: i64, offset: i64) -> Option<LocalTime> {
    let wall = ts.checked_add(offset)?;
    let days = wall.div_euclid(86_400);
    let secs = wall.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    Some(LocalTime {
        year: i32::try_from(year).ok()?,
        month,
        day,
        hour: (secs / 3600) as u32,
        minute: (secs % 3600 / 60) as u32,
        weekday: (days + 4).rem_euclid(7) as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::civil_to_unix;
    use crate::i18n::{Lang, with_lang};

    fn times(s: &str) -> Times {
        match Schedule::parse(s) {
            Ok(Schedule::Times(t)) => t,
            other => panic!("{s:?}: {other:?}"),
        }
    }

    fn bits(v: &[u32]) -> u64 {
        v.iter().fold(0, |a, b| a | 1 << b)
    }

    #[test]
    fn fields_take_values_ranges_steps_and_lists() {
        let t = times("*/15 9-17/4 1,15,20-22 * *");
        assert_eq!(t.minute, bits(&[0, 15, 30, 45]));
        assert_eq!(t.hour, bits(&[9, 13, 17]));
        assert_eq!(t.day, bits(&[1, 15, 20, 21, 22]));
        assert_eq!(t.month, bits(&(1..=12).collect::<Vec<_>>()));
        assert_eq!(t.weekday, bits(&[0, 1, 2, 3, 4, 5, 6]));
        assert_eq!(
            times("1-30/5 0 1 1 0").minute,
            bits(&[1, 6, 11, 16, 21, 26])
        );
        assert!(t.minute_star && !t.hour_star && t.weekday_star);
    }

    #[test]
    fn names_are_case_insensitive_and_seven_is_sunday() {
        assert_eq!(times("0 0 * JAN,Dec Mon-fri").month, bits(&[1, 12]));
        assert_eq!(
            times("0 0 * JAN,Dec Mon-fri").weekday,
            bits(&[1, 2, 3, 4, 5])
        );
        assert_eq!(times("0 0 * * 7").weekday, bits(&[0]));
        assert_eq!(times("0 0 * * 0").weekday, times("0 0 * * sUn").weekday);
        assert_eq!(times("0 0 * * 5-7").weekday, bits(&[5, 6, 0]));
    }

    #[test]
    fn the_at_words() {
        for (word, same) in [
            ("@yearly", "0 0 1 1 *"),
            ("@annually", "0 0 1 1 *"),
            ("@monthly", "0 0 1 * *"),
            ("@weekly", "0 0 * * 0"),
            ("@daily", "0 0 * * *"),
            ("@midnight", "0 0 * * *"),
            ("@hourly", "0 * * * *"),
        ] {
            assert_eq!(Schedule::parse(word), Schedule::parse(same), "{word}");
            assert!(matches!(Schedule::parse(word), Ok(Schedule::Times(_))));
        }
        assert_eq!(Schedule::parse("@reboot"), Ok(Schedule::Reboot));
    }

    #[test]
    fn what_is_wrong_is_said() {
        use Field::*;
        use ScheduleError as E;
        let s = |x: &str| x.to_string();
        for (text, want) in [
            ("", E::Empty),
            ("   ", E::Empty),
            ("* * * *", E::FieldCount(4)),
            ("* * * * * *", E::FieldCount(6)),
            ("@sometimes", E::UnknownAt(s("@sometimes"))),
            ("@Daily", E::UnknownAt(s("@Daily"))),
            ("60 * * * *", E::OutOfRange(Minute, s("60"))),
            ("* 24 * * *", E::OutOfRange(Hour, s("24"))),
            ("* * 0 * *", E::OutOfRange(Day, s("0"))),
            ("* * * 13 *", E::OutOfRange(Month, s("13"))),
            ("* * * * 8", E::OutOfRange(Weekday, s("8"))),
            ("5-1 * * * *", E::Reversed(Minute, s("5-1"))),
            ("* * * * fri-sun", E::Reversed(Weekday, s("fri-sun"))),
            ("*/0 * * * *", E::Step(Minute, s("*/0"))),
            ("5/10 * * * *", E::Step(Minute, s("5/10"))),
            ("*/x * * * *", E::Step(Minute, s("*/x"))),
            ("~ * * * *", E::Bad(Minute, s("~"))),
            ("1,,2 * * * *", E::Bad(Minute, s(""))),
            ("* mon * * *", E::Bad(Hour, s("mon"))),
            ("+1 * * * *", E::Bad(Minute, s("+1"))),
            (
                "99999999999 * * * *",
                E::OutOfRange(Minute, s("99999999999")),
            ),
        ] {
            assert_eq!(Schedule::parse(text), Err(want), "{text:?}");
        }
    }

    #[test]
    fn errors_have_words_in_both_languages() {
        let e = Schedule::parse("60 * * * *").unwrap_err();
        let ko = with_lang(Lang::Ko, || e.message());
        let en = with_lang(Lang::En, || e.message());
        assert_eq!(ko, "분: 범위를 벗어남 '60' (0-59)");
        assert_eq!(en, "minute: out of range '60' (0-59)");
    }

    #[test]
    fn schedules_in_words() {
        for (text, ko, en) in [
            ("@reboot", "부팅할 때", "at startup"),
            ("* * * * *", "매분", "every minute"),
            ("*/15 * * * *", "15분마다", "every 15 minutes"),
            ("5 * * * *", "매시 05분", "hourly at :05"),
            ("0 */2 * * *", "2시간마다 00분", "every 2 hours at :00"),
            ("30 9 * * 1-5", "평일 09:30", "weekdays 09:30"),
            ("30 9 * * 6,0", "주말 09:30", "weekends 09:30"),
            ("0 0 * * *", "매일 00:00", "daily 00:00"),
            ("0 9,18 * * *", "매일 09:00, 18:00", "daily 09:00, 18:00"),
            ("0 4 * * mon,wed", "월·수 04:00", "Mon, Wed 04:00"),
            (
                "0 4 1,15 * *",
                "매월 1, 15일 04:00",
                "monthly on day 1, 15 04:00",
            ),
            ("0 0 1 1 *", "1월 1일 00:00", "Jan day 1 00:00"),
            ("0 4 * 3 1-5", "3월 평일 04:00", "Mar weekdays 04:00"),
            (
                "30 4 1,15 * 5",
                "매월 1, 15일 또는 금 04:30",
                "day 1, 15 of the month or Fri 04:30",
            ),
            (
                "0 0 */16 * 1",
                "매월 1, 17일이 월인 날 00:00",
                "Mon on day 1, 17 of the month 00:00",
            ),
            (
                "*/5 9-17 * * 1-5",
                "평일 9-17시 5분마다",
                "weekdays, every 5 minutes in hours 9-17",
            ),
            (
                "1,2 * * * *",
                "매일 분 1-2 · 시 *",
                "daily minute 1-2, hour *",
            ),
        ] {
            let s = Schedule::parse(text).unwrap();
            assert_eq!(with_lang(Lang::Ko, || s.describe()), ko, "{text}");
            assert_eq!(with_lang(Lang::En, || s.describe()), en, "{text}");
        }
    }

    // ---- next runs

    fn split(wall: i64) -> LocalTime {
        let days = wall.div_euclid(86_400);
        let secs = wall.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        LocalTime {
            year: year as i32,
            month,
            day,
            hour: (secs / 3600) as u32,
            minute: (secs % 3600 / 60) as u32,
            weekday: (days + 4).rem_euclid(7) as u32,
        }
    }

    fn utc(ts: i64) -> Option<LocalTime> {
        Some(split(ts))
    }

    /// New York in 2025: UTC-5, UTC-4 from Mar 9 07:00Z to Nov 2 06:00Z.
    fn new_york(ts: i64) -> Option<LocalTime> {
        let spring = civil_to_unix(2025, 3, 9, 7, 0, 0);
        let fall = civil_to_unix(2025, 11, 2, 6, 0, 0);
        let off = if ts >= spring && ts < fall { -4 } else { -5 };
        Some(split(ts + off * 3600))
    }

    fn at(y: i64, mo: i64, d: i64, h: i64, mi: i64) -> i64 {
        civil_to_unix(y, mo, d, h, mi, 0)
    }

    fn runs(s: &str, from: i64, n: usize, zone: Zone, dst: Dst) -> Vec<String> {
        Schedule::parse(s)
            .unwrap()
            .next_runs(from, n, zone, dst)
            .into_iter()
            .map(|ts| zone(ts).unwrap().long())
            .collect()
    }

    fn in_utc(s: &str, from: i64, n: usize) -> Vec<String> {
        runs(s, from, n, &utc, Dst::CatchUp)
    }

    #[test]
    fn next_runs_are_strictly_after_from() {
        let from = at(2025, 1, 1, 9, 30);
        assert_eq!(
            in_utc("30 9 * * *", from, 2),
            ["2025-01-02 09:30", "2025-01-03 09:30"]
        );
        assert_eq!(in_utc("30 9 * * *", from - 1, 1), ["2025-01-01 09:30"]);
        assert_eq!(
            in_utc("*/15 * * * *", from + 1, 3),
            ["2025-01-01 09:45", "2025-01-01 10:00", "2025-01-01 10:15"]
        );
    }

    #[test]
    fn day_of_month_and_weekday_are_either_when_both_are_restricted() {
        // 2025-01-01 is a Wednesday
        assert_eq!(
            in_utc("0 0 15 * fri", at(2025, 1, 1, 0, 0), 4),
            [
                "2025-01-03 00:00",
                "2025-01-10 00:00",
                "2025-01-15 00:00",
                "2025-01-17 00:00"
            ]
        );
    }

    #[test]
    fn a_field_beginning_with_a_star_does_not_make_it_either() {
        // */16 is days 1 and 17; with a Monday only the Mondays among them
        assert_eq!(
            in_utc("0 0 */16 * mon", at(2025, 1, 1, 0, 0), 2),
            ["2025-02-17 00:00", "2025-03-17 00:00"]
        );
    }

    #[test]
    fn rare_and_impossible_dates_end() {
        assert_eq!(
            in_utc("0 0 29 2 *", at(2096, 3, 1, 0, 0), 2),
            ["2104-02-29 00:00", "2108-02-29 00:00"]
        );
        assert!(in_utc("0 0 31 2 *", at(2025, 1, 1, 0, 0), 3).is_empty());
        assert!(in_utc("0 0 30 2 *", at(2025, 1, 1, 0, 0), 3).is_empty());
        assert!(in_utc("@reboot", at(2025, 1, 1, 0, 0), 3).is_empty());
        assert!(in_utc("* * * * *", at(2025, 1, 1, 0, 0), 0).is_empty());
    }

    #[test]
    fn spring_forward_a_fixed_time_runs_right_after_the_gap_once() {
        let from = at(2025, 3, 8, 12, 0);
        assert_eq!(
            runs("30 2 * * *", from, 2, &new_york, Dst::CatchUp),
            ["2025-03-09 03:00", "2025-03-10 02:30"]
        );
        // several in the gap are one catch-up moment
        assert_eq!(
            runs("15,45 2 * * *", from, 2, &new_york, Dst::CatchUp),
            ["2025-03-09 03:00", "2025-03-10 02:15"]
        );
    }

    #[test]
    fn spring_forward_a_wildcard_or_macos_job_skips_the_gap() {
        let from = at(2025, 3, 9, 6, 0); // 01:00 EST
        assert_eq!(
            runs("*/30 * * * *", from, 3, &new_york, Dst::CatchUp),
            ["2025-03-09 01:30", "2025-03-09 03:00", "2025-03-09 03:30"]
        );
        assert_eq!(
            runs(
                "30 2 * * *",
                at(2025, 3, 8, 12, 0),
                1,
                &new_york,
                Dst::Clock
            ),
            ["2025-03-10 02:30"]
        );
    }

    #[test]
    fn fall_back_a_fixed_time_runs_once_the_others_twice() {
        let from = at(2025, 11, 2, 4, 0); // 00:00 EDT
        let s = Schedule::parse("30 1 * * *").unwrap();
        assert_eq!(
            s.next_runs(from, 2, &new_york, Dst::CatchUp),
            [at(2025, 11, 2, 5, 30), at(2025, 11, 3, 6, 30)]
        );
        assert_eq!(
            s.next_runs(from, 2, &new_york, Dst::Clock),
            [at(2025, 11, 2, 5, 30), at(2025, 11, 2, 6, 30)]
        );
        let h = Schedule::parse("*/30 * * * *").unwrap();
        assert_eq!(
            h.next_runs(at(2025, 11, 2, 4, 45), 5, &new_york, Dst::CatchUp),
            [
                at(2025, 11, 2, 5, 0),
                at(2025, 11, 2, 5, 30),
                at(2025, 11, 2, 6, 0),
                at(2025, 11, 2, 6, 30),
                at(2025, 11, 2, 7, 0)
            ]
        );
    }

    #[test]
    fn here_every_run_reads_back_as_a_matching_time() {
        // the machine's own zone, whichever it is
        let zone: Zone = &crate::clock::local;
        let s = Schedule::parse("17 5 * * 1-5").unwrap();
        let from = 1_700_000_000;
        let got = s.next_runs(from, 300, zone, Dst::CatchUp);
        assert_eq!(got.len(), 300);
        assert!(got.windows(2).all(|w| w[0] < w[1]) && got[0] > from);
        for ts in got {
            let l = crate::clock::local(ts).unwrap();
            assert!((1..=5).contains(&l.weekday), "{l:?}");
            // 05:17, except where this zone's clock change swallowed it
            assert!(
                (l.hour, l.minute) == (5, 17) || (l.hour, l.minute) == (6, 0),
                "{l:?}"
            );
        }
    }

    /// A year and more of the machine's own clock changes (run with `TZ` set
    /// to a zone that has them): a fixed time runs once every date.
    #[test]
    fn here_a_fixed_time_in_the_small_hours_runs_once_a_date() {
        let zone: Zone = &crate::clock::local;
        let from = 1_735_000_000;
        for (text, hour) in [("30 1 * * *", 1), ("30 2 * * *", 2)] {
            let s = Schedule::parse(text).unwrap();
            let got = s.next_runs(from, 400, zone, Dst::CatchUp);
            assert_eq!(got.len(), 400);
            let dates: Vec<i64> = got
                .iter()
                .map(|&ts| wall_at(zone, ts).unwrap().div_euclid(86_400))
                .collect();
            assert!(dates.windows(2).all(|w| w[1] == w[0] + 1), "{text}");
            for ts in s.next_runs(from, 400, zone, Dst::Clock) {
                let l = zone(ts).unwrap();
                assert_eq!((l.hour, l.minute), (hour, 30), "{text} {ts}");
            }
        }
    }

    #[test]
    fn civil_days_round_trip() {
        for days in (-800_000..800_000).step_by(997) {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(civil_to_unix(y, m.into(), d.into(), 0, 0, 0), days * 86_400);
        }
    }

    #[test]
    fn the_spellings_every_cron_takes_are_read() {
        for ok in ["@reboot", "0 0 * * mon-fri", "0 0 * jan,FEB *"] {
            assert!(Schedule::parse(ok).is_ok(), "{ok}");
        }
        // cron takes these, hdir cannot say when they run: it says that, and
        // does not call them wrong
        for odd in ["1~5 * * * *", "5-1 * * * *", "-5 * * * *"] {
            let e = Schedule::parse(odd).unwrap_err();
            let en = with_lang(Lang::En, || e.message());
            let ko = with_lang(Lang::Ko, || e.message());
            assert!(en.contains("hdir cannot preview"), "{odd}: {en}");
            assert!(ko.contains("hdir가 미리 볼 수 없음"), "{odd}: {ko}");
        }
    }

    #[test]
    fn a_servers_offset() {
        assert_eq!(parse_offset("+0900\n"), Some(32_400));
        assert_eq!(parse_offset("-0330"), Some(-12_600));
        assert_eq!(parse_offset("+0000"), Some(0));
        for bad in ["", "0900", "+9", "+09:00", "+2500", "+0970", "UTC"] {
            assert_eq!(parse_offset(bad), None, "{bad}");
        }
        assert_eq!(offset_label(32_400), "UTC+09:00");
        assert_eq!(offset_label(-12_600), "UTC-03:30");
        assert_eq!(fixed_local(0, 32_400).unwrap().long(), "1970-01-01 09:00");
        assert_eq!(fixed_local(0, -3600).unwrap().long(), "1969-12-31 23:00");
    }
}
