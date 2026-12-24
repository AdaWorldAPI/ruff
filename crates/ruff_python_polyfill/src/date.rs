//! Calendar dates, spans of days and `dateutil`'s `relativedelta` over them.
//!
//! A time of day is only kept, compared and shown: what would calculate with
//! one raises `NotLoweredError`.

use std::fmt::Write as _;
use std::rc::Rc;

use crate::call::{Ctx, Params};
use crate::ops::{self, Op};
use crate::value::{Exc, R, Value};

/// A day of the proleptic Gregorian calendar, in the years 1 to 9999.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    year: i64,
    month: i64,
    day: i64,
}

fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

pub(crate) fn constant(name: &str) -> Option<Date> {
    let (year, month, day) = match name {
        "datetime.date.max" => (9999, 12, 31),
        "datetime.date.min" => (1, 1, 1),
        _ => return None,
    };
    Some(Date { year, month, day })
}

fn days_before_year(year: i64) -> i64 {
    let y = year - 1;
    y * 365 + y / 4 - y / 100 + y / 400
}

fn value_error(message: impl Into<String>) -> Exc {
    Exc::new("ValueError", message)
}

impl Date {
    pub fn new(year: i64, month: i64, day: i64) -> R<Self> {
        if !(1..=9999).contains(&year) {
            return Err(value_error(format!("year {year} is out of range")));
        }
        if !(1..=12).contains(&month) {
            return Err(value_error("month must be in 1..12"));
        }
        if !(1..=days_in_month(year, month)).contains(&day) {
            return Err(value_error("day is out of range for month"));
        }
        Ok(Self { year, month, day })
    }

    /// `YYYY-MM-DD`. Python's own parsers take more layouts than this one;
    /// those are not lowered.
    pub fn parse(text: &str) -> R<Self> {
        let part = |from: usize, to: usize| {
            text.get(from..to)
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse().ok())
        };
        let (Some(year), Some("-"), Some(month), Some("-"), Some(day), 10) = (
            part(0, 4),
            text.get(4..5),
            part(5, 7),
            text.get(7..8),
            part(8, 10),
            text.len(),
        ) else {
            return Err(Exc::not_lowered(format!(
                "a date that is not YYYY-MM-DD: {text:?}"
            )));
        };
        Self::new(year, month, day)
    }

    /// Days since the day before 0001-01-01, as `date.toordinal`.
    fn ordinal(self) -> i64 {
        let months: i64 = (1..self.month).map(|m| days_in_month(self.year, m)).sum();
        days_before_year(self.year) + months + self.day
    }

    fn from_ordinal(ordinal: i64) -> R<Self> {
        if !(1..=3_652_059).contains(&ordinal) {
            return Err(Exc::new("OverflowError", "date value out of range"));
        }
        // An estimate that is never too late, corrected upwards.
        let mut year = (ordinal - 1) / 366 + 1;
        while days_before_year(year + 1) < ordinal {
            year += 1;
        }
        let mut day = ordinal - days_before_year(year);
        let mut month = 1;
        while day > days_in_month(year, month) {
            day -= days_in_month(year, month);
            month += 1;
        }
        Ok(Self { year, month, day })
    }

    fn plus_days(self, days: i64) -> R<Self> {
        Self::from_ordinal(self.ordinal().saturating_add(days))
    }

    /// Monday is 0.
    fn weekday(self) -> i64 {
        (self.ordinal() + 6) % 7
    }

    pub(crate) fn repr(self) -> String {
        format!("datetime.date({}, {}, {})", self.year, self.month, self.day)
    }
}

/// A `datetime` without a time zone.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTime {
    pub date: Date,
    /// Of the day.
    microseconds: i64,
}

impl DateTime {
    fn new(date: Date, [hour, minute, second, microsecond]: [i64; 4]) -> R<Self> {
        for (part, end, name) in [
            (hour, 24, "hour must be in 0..23"),
            (minute, 60, "minute must be in 0..59"),
            (second, 60, "second must be in 0..59"),
            (microsecond, 1_000_000, "microsecond must be in 0..999999"),
        ] {
            if !(0..end).contains(&part) {
                return Err(value_error(name));
            }
        }
        let microseconds = ((hour * 60 + minute) * 60 + second) * 1_000_000 + microsecond;
        Ok(Self { date, microseconds })
    }

    /// `YYYY-MM-DD HH:MM:SS`, with a `T` between them or a fraction at the end.
    pub fn parse(text: &str) -> R<Self> {
        let refused = || Exc::not_lowered(format!("a time that is not like Odoo's: {text:?}"));
        let (date, time) = text.split_once([' ', 'T']).ok_or_else(refused)?;
        let (time, fraction) = time.split_once('.').unwrap_or((time, "0"));
        let number = |digits: &str, width: usize| -> R<i64> {
            let is_number = digits.len() == width && digits.bytes().all(|b| b.is_ascii_digit());
            let number = is_number.then(|| digits.parse().ok()).flatten();
            number.ok_or_else(refused)
        };
        let [hour, minute, second] = time.split(':').collect::<Vec<_>>()[..] else {
            return Err(refused());
        };
        if !(1..=6).contains(&fraction.len()) {
            return Err(refused());
        }
        let parts = [
            number(hour, 2)?,
            number(minute, 2)?,
            number(second, 2)?,
            number(&format!("{fraction:0<6}"), 6)?,
        ];
        Self::new(Date::parse(date)?, parts)
    }

    fn parts(&self) -> [i64; 4] {
        let seconds = self.microseconds / 1_000_000;
        [
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60,
            self.microseconds % 1_000_000,
        ]
    }

    pub(crate) fn repr(&self) -> String {
        let Date { year, month, day } = self.date;
        let [hour, minute, second, microsecond] = self.parts();
        let mut text = format!("datetime.datetime({year}, {month}, {day}, {hour}, {minute}");
        if second != 0 || microsecond != 0 {
            let _ = write!(text, ", {second}");
        }
        if microsecond != 0 {
            let _ = write!(text, ", {microsecond}");
        }
        text + ")"
    }
}

impl std::fmt::Display for DateTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [hour, minute, second, microsecond] = self.parts();
        write!(f, "{} {hour:02}:{minute:02}:{second:02}", self.date)?;
        if microsecond == 0 {
            return Ok(());
        }
        write!(f, ".{microsecond:06}")
    }
}

impl std::fmt::Display for Date {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// A `relativedelta` of whole years, months and days. The absolute parts
/// replace those of the date it is added to, before the relative ones apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RelativeDelta {
    years: i64,
    months: i64,
    days: i64,
    year: Option<i64>,
    month: Option<i64>,
    day: Option<i64>,
}

fn too_large() -> Exc {
    Exc::not_lowered("a relativedelta beyond 64 bits")
}

impl RelativeDelta {
    /// Whole years of the months go to the years, as `relativedelta._fix`.
    fn fixed(mut self) -> R<Self> {
        self.years = self
            .years
            .checked_add(self.months / 12)
            .ok_or_else(too_large)?;
        self.months %= 12;
        Ok(self)
    }

    fn neg(self) -> Self {
        Self {
            years: -self.years,
            months: -self.months,
            days: -self.days,
            ..self
        }
    }

    pub(crate) fn truthy(self) -> bool {
        self != Self::default()
    }

    /// `self + other`; the absolute parts of `other` win.
    fn plus(self, other: Self) -> R<Self> {
        let add = |a: i64, b: i64| a.checked_add(b).ok_or_else(too_large);
        Self {
            years: add(self.years, other.years)?,
            months: add(self.months, other.months)?,
            days: add(self.days, other.days)?,
            year: other.year.or(self.year),
            month: other.month.or(self.month),
            day: other.day.or(self.day),
        }
        .fixed()
    }

    fn apply(self, date: Date) -> R<Date> {
        // An absolute part of 0 is falsy, which dateutil takes as not given.
        let given = |part: Option<i64>, other: i64| part.filter(|p| *p != 0).unwrap_or(other);
        let mut year = given(self.year, date.year)
            .checked_add(self.years)
            .ok_or_else(too_large)?;
        let mut month = given(self.month, date.month) + self.months;
        if self.months != 0 {
            if month > 12 {
                year += 1;
                month -= 12;
            } else if month < 1 {
                year -= 1;
                month += 12;
            }
        }
        if !(1..=12).contains(&month) {
            return Err(Exc::not_lowered(format!("relativedelta(month={month})")));
        }
        let day = given(self.day, date.day).min(days_in_month(year, month));
        Date::new(year, month, day)?.plus_days(self.days)
    }

    pub(crate) fn repr(&self) -> String {
        let mut parts = Vec::new();
        for (name, value) in [
            ("years", self.years),
            ("months", self.months),
            ("days", self.days),
        ] {
            if value != 0 {
                parts.push(format!("{name}={value:+}"));
            }
        }
        for (name, value) in [
            ("year", self.year),
            ("month", self.month),
            ("day", self.day),
        ] {
            if let Some(value) = value {
                parts.push(format!("{name}={value}"));
            }
        }
        format!("relativedelta({})", parts.join(", "))
    }
}

pub(crate) fn span_repr(days: i64) -> String {
    if days == 0 {
        "datetime.timedelta(0)".into()
    } else {
        format!("datetime.timedelta(days={days})")
    }
}

pub(crate) fn span_str(days: i64) -> String {
    match days {
        0 => "0:00:00".into(),
        1 | -1 => format!("{days} day, 0:00:00"),
        _ => format!("{days} days, 0:00:00"),
    }
}

/// A `timedelta` holds at most 999999999 days.
fn span(days: Option<i64>) -> R {
    days.filter(|d| d.unsigned_abs() <= 999_999_999)
        .map(Value::Days)
        .ok_or_else(|| Exc::new("OverflowError", "days out of range for a timedelta"))
}

/// `a op b` where one of them is a date or a span. `None` when Python has no
/// such operation.
pub(crate) fn binary(op: Op, a: &Value, b: &Value) -> R<Option<Value>> {
    Ok(Some(match (op, a, b) {
        (Op::Add, Value::Date(d), Value::Days(n)) | (Op::Add, Value::Days(n), Value::Date(d)) => {
            Value::Date(d.plus_days(*n)?)
        }
        (Op::Sub, Value::Date(d), Value::Days(n)) => Value::Date(d.plus_days(-n)?),
        (Op::Sub, Value::Date(x), Value::Date(y)) => span(Some(x.ordinal() - y.ordinal()))?,
        (Op::Add, Value::Days(x), Value::Days(y)) => span(x.checked_add(*y))?,
        (Op::Sub, Value::Days(x), Value::Days(y)) => span(x.checked_sub(*y))?,
        (Op::Mul, Value::Days(x), Value::Int(y)) | (Op::Mul, Value::Int(y), Value::Days(x)) => {
            span(x.checked_mul(*y))?
        }
        (Op::Add, Value::Date(d), Value::Delta(r)) | (Op::Add, Value::Delta(r), Value::Date(d)) => {
            Value::Date(r.apply(*d)?)
        }
        (Op::Sub, Value::Date(d), Value::Delta(r)) => Value::Date(r.neg().apply(*d)?),
        (Op::Add, Value::Delta(x), Value::Delta(y)) => Value::Delta(Rc::new(x.plus(**y)?)),
        // Of a difference, the absolute parts of the first win.
        (Op::Sub, Value::Delta(x), Value::Delta(y)) => Value::Delta(Rc::new(y.neg().plus(**x)?)),
        // `'%s' % value` is the string's operation.
        (Op::Mod, Value::Str(_), _) => return Ok(None),
        (_, Value::Delta(_) | Value::Days(_) | Value::DateTime(_), _)
        | (_, _, Value::Delta(_) | Value::Days(_) | Value::DateTime(_)) => {
            return Err(Exc::not_lowered(format!(
                "this operation on '{}' and '{}'",
                a.type_name(),
                b.type_name()
            )));
        }
        _ => return Ok(None),
    }))
}

pub(crate) fn neg(value: &Value) -> Option<Value> {
    match value {
        Value::Days(n) => Some(Value::Days(-n)),
        Value::Delta(r) => Some(Value::Delta(Rc::new(r.neg()))),
        _ => None,
    }
}

pub(crate) fn attr(value: &Value, name: &str) -> Option<Value> {
    if let Value::DateTime(moment) = value {
        let [hour, minute, second, microsecond] = moment.parts();
        return match name {
            "hour" => Some(Value::Int(hour)),
            "minute" => Some(Value::Int(minute)),
            "second" => Some(Value::Int(second)),
            "microsecond" => Some(Value::Int(microsecond)),
            _ => attr(&Value::Date(moment.date), name),
        };
    }
    let part = |p: Option<i64>| p.map_or(Value::None, Value::Int);
    Some(match (value, name) {
        (Value::Date(d), "year") => Value::Int(d.year),
        (Value::Date(d), "month") => Value::Int(d.month),
        (Value::Date(d), "day") => Value::Int(d.day),
        (Value::Days(n), "days") => Value::Int(*n),
        (Value::Delta(r), "years") => Value::Int(r.years),
        (Value::Delta(r), "months") => Value::Int(r.months),
        (Value::Delta(r), "days") => Value::Int(r.days),
        (Value::Delta(r), "year") => part(r.year),
        (Value::Delta(r), "month") => part(r.month),
        (Value::Delta(r), "day") => part(r.day),
        _ => return None,
    })
}

fn int(value: &Value) -> R<i64> {
    match ops::binary(Op::Add, value, &Value::Int(0))? {
        Value::Int(i) => Ok(i),
        other => Err(Exc::not_lowered(format!(
            "a part of a date that is a '{}'",
            other.type_name()
        ))),
    }
}

/// `date.strftime` for `%Y`, `%y`, `%m`, `%d` and `%%`.
fn strftime(date: Date, template: &str) -> R<String> {
    let mut out = String::new();
    let mut chars = template.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let _ = match chars.next() {
            // Below 1000 the width depends on the C library.
            Some('Y') if date.year >= 1000 => write!(out, "{}", date.year),
            Some('y') => write!(out, "{:02}", date.year % 100),
            Some('m') => write!(out, "{:02}", date.month),
            Some('d') => write!(out, "{:02}", date.day),
            Some('%') => write!(out, "%"),
            _ => {
                return Err(Exc::not_lowered(format!("strftime({template:?})")));
            }
        };
    }
    Ok(out)
}

/// `date.name(...)`; `None` when a date has no such method here.
pub(crate) fn method(date: Date, name: &'static str, p: &mut Params) -> R<Option<Value>> {
    Ok(Some(match name {
        "replace" => {
            let mut part = |name, now| p.optional(name)?.map_or(Ok(now), |v| int(&v));
            let (year, month, day) = (
                part("year", date.year)?,
                part("month", date.month)?,
                part("day", date.day)?,
            );
            Value::Date(Date::new(year, month, day)?)
        }
        "weekday" => Value::Int(date.weekday()),
        "isoweekday" => Value::Int(date.weekday() + 1),
        "isoformat" => Value::str(date.to_string()),
        "toordinal" => Value::Int(date.ordinal()),
        "strftime" => match p.required("format")? {
            Value::Str(template) => Value::str(strftime(date, &template)?),
            _ => return Err(Exc::type_error("strftime() argument 1 must be str")),
        },
        _ => return Ok(None),
    }))
}

/// Odoo's `Date.to_date`.
fn to_date(value: &Value) -> R {
    match value {
        v if !v.truthy() => Ok(Value::None),
        Value::Date(d) => Ok(Value::Date(*d)),
        Value::DateTime(d) => Ok(Value::Date(d.date)),
        Value::Str(s) => {
            let head: String = s.chars().take(10).collect();
            Date::parse(&head).map(Value::Date)
        }
        other => Err(Exc::type_error(format!(
            "'{}' object is not subscriptable",
            other.type_name()
        ))),
    }
}

fn relativedelta(p: &mut Params) -> R {
    for name in ["dt1", "dt2"] {
        if p.optional(name)?.is_some_and(|v| v.truthy()) {
            return Err(Exc::not_lowered("relativedelta between two dates"));
        }
    }
    let mut relative = |name| p.keyword_only(name).map_or(Ok(0), |v| int(&v));
    let (years, months) = (relative("years")?, relative("months")?);
    let (weeks, days) = (relative("weeks")?, relative("days")?);
    let days = weeks
        .checked_mul(7)
        .and_then(|w| w.checked_add(days))
        .ok_or_else(too_large)?;
    let mut absolute = |name| {
        p.keyword_only(name)
            .filter(|v| !v.is_none())
            .map(|v| int(&v))
            .transpose()
    };
    let delta = RelativeDelta {
        years,
        months,
        days,
        year: absolute("year")?,
        month: absolute("month")?,
        day: absolute("day")?,
    };
    for name in ["hours", "minutes", "seconds", "microseconds", "leapdays"] {
        if p.keyword_only(name).is_some_and(|v| v.truthy()) {
            return Err(Exc::not_lowered(format!("relativedelta({name}=...)")));
        }
    }
    for name in [
        "hour",
        "minute",
        "second",
        "microsecond",
        "weekday",
        "yearday",
        "nlyearday",
    ] {
        if p.keyword_only(name).is_some_and(|v| !v.is_none()) {
            return Err(Exc::not_lowered(format!("relativedelta({name}=...)")));
        }
    }
    Ok(Value::Delta(Rc::new(delta.fixed()?)))
}

/// The builtins of this module; `None` for a name that is none of them.
pub(crate) fn call(ctx: &Ctx, name: &'static str, p: &mut Params) -> R<Option<Value>> {
    Ok(Some(match name {
        "datetime.date" => {
            let (year, month, day) = (
                p.required("year")?,
                p.required("month")?,
                p.required("day")?,
            );
            Value::Date(Date::new(int(&year)?, int(&month)?, int(&day)?)?)
        }
        "datetime.datetime" => {
            let mut date = [0; 3];
            for (part, name) in date.iter_mut().zip(["year", "month", "day"]) {
                *part = int(&p.required(name)?)?;
            }
            let mut time = [0; 4];
            let names = ["hour", "minute", "second", "microsecond"];
            for (part, name) in time.iter_mut().zip(names) {
                if let Some(given) = p.optional(name)? {
                    *part = int(&given)?;
                }
            }
            let [year, month, day] = date;
            let time = DateTime::new(Date::new(year, month, day)?, time)?;
            Value::DateTime(Rc::new(time))
        }
        "datetime.date.fromisoformat" => match p.required("date_string")? {
            Value::Str(s) => Value::Date(Date::parse(&s)?),
            _ => {
                return Err(Exc::type_error("fromisoformat: argument must be str"));
            }
        },
        "datetime.date.today" => Value::Date(ctx.host.today(None)?),
        // Odoo's takes and ignores arguments, to serve as a field's default.
        "odoo.fields.Date.today" => {
            p.varargs();
            Value::Date(ctx.host.today(None)?)
        }
        "odoo.fields.Date.context_today" => {
            let record = p.required("record")?;
            if p.optional("timestamp")?.is_some_and(|v| v.truthy()) {
                return Err(Exc::not_lowered("context_today() of a time"));
            }
            let Value::Records(record) = record else {
                return Err(ops::no_attribute(&record, "env"));
            };
            Value::Date(ctx.host.today(Some(&record.env))?)
        }
        "odoo.fields.Date.to_date" | "odoo.fields.Date.from_string" => {
            to_date(&p.required("value")?)?
        }
        "odoo.fields.Date.to_string" => match p.required("value")? {
            v if !v.truthy() => Value::Bool(false),
            Value::Date(d) => Value::str(strftime(d, "%Y-%m-%d")?),
            Value::DateTime(d) => Value::str(strftime(d.date, "%Y-%m-%d")?),
            other => return Err(ops::no_attribute(&other, "strftime")),
        },
        "datetime.timedelta" => {
            let days = p.optional("days")?.map_or(Ok(0), |v| int(&v))?;
            for name in [
                "seconds",
                "microseconds",
                "milliseconds",
                "minutes",
                "hours",
            ] {
                if p.optional(name)?.is_some_and(|v| v.truthy()) {
                    return Err(Exc::not_lowered(format!("timedelta({name}=...)")));
                }
            }
            let weeks = p.optional("weeks")?.map_or(Ok(0), |v| int(&v))?;
            span(weeks.checked_mul(7).and_then(|w| w.checked_add(days)))?
        }
        "dateutil.relativedelta.relativedelta" => relativedelta(p)?,
        "calendar.isleap" => Value::Bool(is_leap(int(&p.required("year")?)?)),
        "calendar.monthrange" => {
            let (year, month) = (int(&p.required("year")?)?, int(&p.required("month")?)?);
            let first = Date::new(year, month, 1)
                .map_err(|_| Exc::not_lowered(format!("calendar.monthrange({year}, {month})")))?;
            Value::tuple(vec![
                Value::Int(first.weekday()),
                Value::Int(days_in_month(year, month)),
            ])
        }
        "calendar.weekday" => {
            let mut part = |name| p.required(name).and_then(|v| int(&v));
            let (year, month, day) = (part("year")?, part("month")?, part("day")?);
            if !(1..=9999).contains(&year) {
                return Err(Exc::not_lowered(format!("calendar.weekday() in {year}")));
            }
            Value::Int(Date::new(year, month, day)?.weekday())
        }
        _ => return Ok(None),
    }))
}

#[cfg(test)]
mod tests {
    use super::{Date, DateTime};

    #[test]
    fn a_time_reads_back() {
        for text in ["2024-02-29 23:05:07", "2024-02-29 00:00:00.000120"] {
            assert_eq!(DateTime::parse(text).unwrap().to_string(), text);
        }
        let short = DateTime::parse("2024-02-29T00:00:00.5").unwrap();
        assert_eq!(short.to_string(), "2024-02-29 00:00:00.500000");
        for text in [
            "2024-02-29 00:00:00.",
            "2024-02-29 00:00",
            "2024-02-29",
            "2024-02-29 24:00:00",
            "2024-02-29 00:00:00.0000001",
        ] {
            assert!(DateTime::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn every_day_reads_back_from_its_ordinal() {
        let mut expected = Date::new(1, 1, 1).unwrap();
        for ordinal in 1..=3_652_059 {
            let date = Date::from_ordinal(ordinal).unwrap();
            assert_eq!(date, expected, "{ordinal}");
            assert_eq!(date.ordinal(), ordinal);
            let next = Date::new(date.year, date.month, date.day + 1)
                .or_else(|_| Date::new(date.year, date.month + 1, 1))
                .or_else(|_| Date::new(date.year + 1, 1, 1));
            match next {
                Ok(next) => expected = next,
                Err(_) => assert_eq!(ordinal, 3_652_059),
            }
        }
        assert!(Date::from_ordinal(0).is_err() && Date::from_ordinal(3_652_060).is_err());
    }
}
