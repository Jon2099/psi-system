use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, TimeZone, Utc, Weekday};
use chrono_tz::Tz;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub start_inclusive: DateTime<Utc>,
    pub end_exclusive: DateTime<Utc>,
    pub timezone: Tz,
    pub received_at: DateTime<Utc>,
    pub expression: String,
    pub turn: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calendar_revision: Option<i64>,
}
#[derive(Debug, PartialEq)]
pub enum Resolution {
    Resolved(Window),
    Absent,
    Clarify(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AccountingPeriod {
    pub start: NaiveDate,
    pub end: NaiveDate,
}

impl AccountingPeriod {
    pub fn window(
        self,
        anchor: DateTime<Utc>,
        timezone: Tz,
        turn: i64,
        revision: i64,
        expression: &str,
    ) -> Option<Window> {
        let start_inclusive = local_to_utc(timezone, self.start.and_hms_opt(0, 0, 0)?)?;
        let end_exclusive = local_to_utc(timezone, self.end.and_hms_opt(0, 0, 0)?)?;
        (start_inclusive < end_exclusive && end_exclusive <= anchor).then(|| Window {
            start_inclusive,
            end_exclusive,
            timezone,
            received_at: anchor,
            expression: expression.into(),
            turn,
            calendar_revision: Some(revision),
        })
    }
}

pub fn previous_accounting_period(
    periods: &[AccountingPeriod],
    date: NaiveDate,
) -> Option<AccountingPeriod> {
    periods.windows(2).find_map(|pair| {
        let [previous, current] = [pair[0], pair[1]];
        (previous.end == current.start && current.start <= date && date < current.end)
            .then_some(previous)
    })
}

static DATES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}(?:[ T][0-9]{1,2}:[0-9]{2}",
        r"(?::[0-9]{2}(?:\.[0-9]{1,9})?)?(?:Z|[+-][0-9:]+)?)?",
        r"|(?:(?P<year>[0-9]{4})\s*年\s*)?(?P<month>[0-9]{1,2})\s*月\s*(?P<day>[0-9]{1,2})\s*[日号]",
        r"|(?P<short_day>[0-9]{1,2})\s*[日号]"
    ))
    .unwrap()
});
static HOURS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"过去\s*(\d{1,4})\s*小时").unwrap());
static WEEKDAY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(上周|本周|这周)\s*([一二三四五六日天])").unwrap());
static ZONES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:Africa|America|Antarctica|Arctic|Asia|Atlantic|Australia|Europe|Indian|Pacific)/[a-zA-Z_+-]+(?:/[a-zA-Z_+-]+)?").unwrap()
});
static COMPARE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"和|与|相比|对照|比起").unwrap());

pub fn compare(
    text: &str,
    anchor: DateTime<Utc>,
    timezone: Tz,
    week_start: Weekday,
    turn: i64,
) -> Option<Result<[Window; 2], &'static str>> {
    if !["对比", "比较", "相比"]
        .iter()
        .any(|word| text.contains(word))
    {
        return None;
    }
    let timezone = match calendar_timezone(text, timezone) {
        Ok(zone) => zone,
        Err(reason) => return Some(Err(reason)),
    };
    let mut found = None;
    for join in COMPARE.find_iter(text) {
        let first = resolve(
            &text[..join.start()],
            anchor,
            timezone,
            week_start,
            turn,
            None,
        );
        let second = resolve(
            &text[join.end()..],
            anchor,
            timezone,
            week_start,
            turn,
            None,
        );
        if let (Resolution::Resolved(first), Resolution::Resolved(second)) = (first, second) {
            if first.start_inclusive == second.start_inclusive
                && first.end_exclusive == second.end_exclusive
            {
                return Some(Err("请选择两个不同且明确的比较期间。"));
            }
            let periods = [first, second];
            if found.as_ref().is_some_and(|previous| previous != &periods) {
                return Some(Err("请选择两个明确的比较期间。"));
            }
            found = Some(periods);
        }
    }
    Some(found.ok_or("请指定两个要比较的期间，例如对比本周和上周。"))
}

fn calendar_timezone(text: &str, default: Tz) -> Result<Tz, &'static str> {
    if text.contains("显示") && !text.contains("划分") {
        return Ok(default);
    }
    let mut selected = text
        .contains("北京时间")
        .then_some(chrono_tz::Asia::Shanghai);
    for name in ZONES.find_iter(text) {
        let zone = name
            .as_str()
            .parse::<Tz>()
            .map_err(|_| "请提供可识别的地区时区。")?;
        if selected.is_some_and(|known| known != zone) {
            return Err("请先选定一个用于计算的时区。");
        }
        selected = Some(zone);
    }
    Ok(selected.unwrap_or(default))
}

fn local_to_utc(timezone: Tz, point: NaiveDateTime) -> Option<DateTime<Utc>> {
    timezone
        .from_local_datetime(&point)
        .single()
        .map(|date| date.with_timezone(&Utc))
}

fn absolute_boundary(
    date: &regex::Captures<'_>,
    context: &mut Option<NaiveDate>,
    timezone: Tz,
    end: bool,
) -> Option<DateTime<Utc>> {
    let value = date.get(0)?.as_str();
    let number = |name| date.name(name).and_then(|part| part.as_str().parse().ok());
    let calendar_date = if date.name("month").is_some() || date.name("short_day").is_some() {
        let year = date
            .name("year")
            .and_then(|part| part.as_str().parse().ok())
            .or_else(|| context.map(|prior| prior.year()))?;
        let month = number("month").or_else(|| context.map(|prior| prior.month()))?;
        NaiveDate::from_ymd_opt(year, month, number("day").or_else(|| number("short_day"))?)?
    } else if let Ok(parsed) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        parsed
    } else {
        if let Ok(point) = DateTime::parse_from_rfc3339(&value.replace(' ', "T")) {
            *context = Some(point.with_timezone(&timezone).date_naive());
            return Some(point.with_timezone(&Utc));
        }
        let datetime = value.replace('T', " ");
        let point = ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M"]
            .iter()
            .find_map(|format| NaiveDateTime::parse_from_str(&datetime, format).ok())?;
        *context = Some(point.date());
        return local_to_utc(timezone, point);
    };
    *context = Some(calendar_date);
    let boundary = if end {
        calendar_date.succ_opt()?
    } else {
        calendar_date
    };
    local_to_utc(timezone, boundary.and_hms_opt(0, 0, 0)?)
}

pub fn resolve_cutoff(
    text: &str,
    anchor: DateTime<Utc>,
    timezone: Tz,
    week_start: Weekday,
    turn: i64,
    previous: Option<&Window>,
) -> Resolution {
    if text.contains("CST") {
        return Resolution::Clarify("请提供明确的地区时区。");
    }
    let mut dates = DATES.captures_iter(text);
    if let Some(date) = dates.next() {
        let point = date.get(0).unwrap();
        if point.as_str().contains(':') && dates.next().is_none() {
            let timezone = match calendar_timezone(text, timezone) {
                Ok(zone) => zone,
                Err(reason) => return Resolution::Clarify(reason),
            };
            if let Some(end_exclusive) = absolute_boundary(&date, &mut None, timezone, true) {
                // This window represents a point query: callers only use its exclusive end.
                return Resolution::Resolved(Window {
                    start_inclusive: end_exclusive - Duration::nanoseconds(1),
                    end_exclusive,
                    timezone,
                    received_at: anchor,
                    expression: point.as_str().into(),
                    turn,
                    calendar_revision: None,
                });
            }
            return Resolution::Clarify("日期或当地时刻无法唯一确定，请核对日期、时区和时间。");
        }
    }
    resolve(text, anchor, timezone, week_start, turn, previous)
}

pub fn resolve(
    text: &str,
    anchor: DateTime<Utc>,
    timezone: Tz,
    week_start: Weekday,
    turn: i64,
    previous: Option<&Window>,
) -> Resolution {
    use Resolution::*;
    if ["上一期", "财务账期", "CST"]
        .iter()
        .any(|term| text.contains(term))
    {
        return Clarify("请补充明确的自然期间或时区。");
    }
    let timezone = match calendar_timezone(text, timezone) {
        Ok(zone) => zone,
        Err(reason) => return Clarify(reason),
    };
    let local = anchor.with_timezone(&timezone);
    let today = local.date_naive();
    let week = today
        - Duration::days(i64::from(
            (7 + today.weekday().num_days_from_monday() - week_start.num_days_from_monday()) % 7,
        ));
    let month = today.with_day(1).unwrap();
    let year = month.with_month(1).unwrap();
    let midnight = |date: NaiveDate| local_to_utc(timezone, date.and_hms_opt(0, 0, 0)?);
    let make = |start, end, zone, expression: &str| {
        if start >= end {
            return Clarify("这段期间尚未开始或起止顺序有误，请确认查询日期。");
        }
        Resolved(Window {
            start_inclusive: start,
            end_exclusive: end,
            timezone: zone,
            received_at: anchor,
            expression: expression.into(),
            turn,
            calendar_revision: None,
        })
    };
    let dates: Vec<_> = DATES.captures_iter(text).take(3).collect();
    if !dates.is_empty() {
        if dates.len() > 2 {
            return Clarify("请先指定一个要查询的日期范围。");
        }
        let first = dates[0].get(0).unwrap();
        let last = dates.last().unwrap().get(0).unwrap();
        if dates.len() == 2
            && !["至", "到", "-", "—", "–", "~", "～"]
                .contains(&text[first.end()..last.start()].trim())
        {
            return Clarify("请先选定一个期间，或用起始日期至结束日期指定范围。");
        }
        let mut context = None;
        let start = absolute_boundary(&dates[0], &mut context, timezone, false);
        let end = start
            .and_then(|_| absolute_boundary(dates.last().unwrap(), &mut context, timezone, true));
        return match (start, end) {
            (Some(start), Some(end)) => {
                make(start, end, timezone, &text[first.start()..last.end()])
            }
            _ => Clarify("日期或当地时刻无法唯一确定，请核对日期、时区和时间。"),
        };
    }
    if let Some(hours) = HOURS.captures(text).and_then(|m| m[1].parse::<i64>().ok()) {
        return make(
            anchor - Duration::hours(hours),
            anchor,
            timezone,
            "滚动小时",
        );
    }
    if text.contains("再往前一周") {
        let Some(old) = previous else {
            return Clarify("你想把哪个统计期间往前移一周？");
        };
        let shift = |date: DateTime<Utc>| {
            let local = date.with_timezone(&old.timezone).naive_local() - Duration::weeks(1);
            old.timezone
                .from_local_datetime(&local)
                .single()
                .map(|date| date.with_timezone(&Utc))
        };
        return match (shift(old.start_inclusive), shift(old.end_exclusive)) {
            (Some(start), Some(end)) => match make(start, end, old.timezone, "再往前一周") {
                Resolved(mut window) => {
                    window.calendar_revision = old.calendar_revision;
                    Resolved(window)
                }
                other => other,
            },
            _ => Clarify("移动后的当地时间无法唯一确定，请指定日期。"),
        };
    }
    let mut weekdays = WEEKDAY.captures_iter(text);
    if let Some(day) = weekdays.next() {
        if weekdays.next().is_some() {
            return Clarify("请先选定一个统计期间。");
        }
        let weekday = match &day[2] {
            "一" => 0,
            "二" => 1,
            "三" => 2,
            "四" => 3,
            "五" => 4,
            "六" => 5,
            _ => 6,
        };
        let offset = (7 + weekday - week_start.num_days_from_monday()) % 7;
        let date = week + Duration::days(i64::from(offset))
            - Duration::weeks(i64::from(&day[1] == "上周"));
        return match (midnight(date), date.succ_opt().and_then(midnight)) {
            (Some(start), Some(end)) => make(start, end, timezone, day.get(0).unwrap().as_str()),
            _ => Clarify("该日历边界无法唯一确定，请指定日期。"),
        };
    }
    let periods = [
        ("上周", week - Duration::weeks(1), Some(week)),
        ("本周", week, None),
        ("这周", week, None),
        (
            "上个月",
            (month - Duration::days(1)).with_day(1).unwrap(),
            Some(month),
        ),
        (
            "上月",
            (month - Duration::days(1)).with_day(1).unwrap(),
            Some(month),
        ),
        ("本月", month, None),
        ("这个月", month, None),
        (
            "去年",
            (year - Duration::days(1)).with_ordinal(1).unwrap(),
            Some(year),
        ),
        ("今年", year, None),
        ("昨天", today - Duration::days(1), Some(today)),
        ("今天", today, None),
        ("截至现在", today, None),
        ("当前", today, None),
    ];
    let matched: Vec<_> = periods
        .iter()
        .filter(|(name, _, _)| text.contains(name))
        .collect();
    if let Some((name, start, end)) = matched.first() {
        if matched
            .iter()
            .any(|(_, other_start, other_end)| other_start != start || other_end != end)
        {
            return Clarify("请先选定一个统计期间。");
        }
        return match (midnight(*start), end.map_or(Some(anchor), midnight)) {
            (Some(start), Some(end)) => make(start, end, timezone, name),
            _ => Clarify("该日历边界无法唯一确定，请指定日期。"),
        };
    }
    previous.cloned().map_or(Absent, Resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freezes_calendar_at_admission_and_inherits_across_week() {
        let anchor = "2026-11-22T15:59:00Z".parse().unwrap();
        let tz = "Asia/Shanghai".parse().unwrap();
        let Resolution::Resolved(window) = resolve("上周", anchor, tz, Weekday::Mon, 1, None)
        else {
            panic!()
        };
        assert_eq!(
            window.start_inclusive.to_rfc3339(),
            "2026-11-08T16:00:00+00:00"
        );
        assert_eq!(
            window.end_exclusive.to_rfc3339(),
            "2026-11-15T16:00:00+00:00"
        );
        let next = anchor + Duration::minutes(2);
        assert_eq!(
            resolve("只看 A 仓", next, tz, Weekday::Mon, 2, Some(&window)),
            Resolution::Resolved(window)
        );
    }

    #[test]
    fn respects_local_days_instead_of_fixed_24h() {
        let tz = "America/New_York".parse().unwrap();
        let anchor = "2024-03-11T12:00:00Z".parse().unwrap();
        let Resolution::Resolved(window) = resolve("昨天", anchor, tz, Weekday::Mon, 1, None)
        else {
            panic!()
        };
        assert_eq!(
            (window.end_exclusive - window.start_inclusive).num_hours(),
            23
        );
        assert!(matches!(
            resolve("2024-03-10 02:30", anchor, tz, Weekday::Mon, 1, None),
            Resolution::Clarify(_)
        ));
    }

    #[test]
    fn last_sunday_uses_the_configured_week_start() {
        let tz = chrono_tz::Asia::Shanghai;
        let anchor = "2026-11-28T00:00:00Z".parse().unwrap();
        for (week_start, expected) in [
            (Weekday::Mon, "2026-11-22T16:00:00Z"),
            (Weekday::Sun, "2026-11-15T16:00:00Z"),
        ] {
            let Resolution::Resolved(window) =
                resolve("截至上周日", anchor, tz, week_start, 1, None)
            else {
                panic!()
            };
            assert_eq!(
                window.end_exclusive,
                expected.parse::<DateTime<Utc>>().unwrap()
            );
        }
        assert!(matches!(
            resolve("截至上周六还是上周日", anchor, tz, Weekday::Mon, 1, None),
            Resolution::Clarify(_)
        ));
    }

    #[test]
    fn chinese_ranges_include_the_last_day_and_do_not_guess_the_year() {
        let anchor = "2026-11-28T00:00:00Z".parse().unwrap();
        let tz = chrono_tz::Asia::Shanghai;
        let query = |text| resolve(text, anchor, tz, Weekday::Mon, 1, None);
        let Resolution::Resolved(window) = query("查 2026 年 11 月 16 日至 22 日的损耗")
        else {
            panic!()
        };
        assert_eq!(
            window.start_inclusive,
            "2026-11-15T16:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        assert_eq!(
            window.end_exclusive,
            "2026-11-22T16:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        for text in ["11月16日至22日", "2025年2月29日", "2026-11-16和2026-11-22"] {
            assert!(matches!(query(text), Resolution::Clarify(_)), "{text}");
        }
    }

    #[test]
    fn offset_disambiguates_repeated_local_times_and_display_keeps_the_calendar() {
        let anchor = "2026-11-28T00:00:00Z".parse().unwrap();
        let tz = chrono_tz::America::New_York;
        let query = |text| resolve(text, anchor, tz, Weekday::Mon, 1, None);
        let Resolution::Resolved(range) =
            query("2024-11-03T01:30:00-04:00至2024-11-03T01:30:00-05:00")
        else {
            panic!()
        };
        assert_eq!((range.end_exclusive - range.start_inclusive).num_hours(), 1);
        assert!(matches!(
            query("2024-11-03 01:30至2024-11-03 02:30"),
            Resolution::Clarify(_)
        ));
        let Resolution::Resolved(local) = query("昨天的库存，用北京时间显示") else {
            panic!()
        };
        let Resolution::Resolved(shanghai) = query("按北京时间划分昨天的库存") else {
            panic!()
        };
        assert_eq!(local.timezone, tz);
        assert_eq!(shanghai.timezone, chrono_tz::Asia::Shanghai);
        assert_ne!(local.start_inclusive, shanghai.start_inclusive);
    }
}
