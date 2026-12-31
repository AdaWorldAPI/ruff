//! Calendar dates, spans of days and `dateutil`'s `relativedelta` over them.
//!
//! A time of day is only kept, compared and shown: what would calculate with
//! one raises `NotLoweredError`.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::rc::Rc;

use crate::call::{Ctx, Params};
use crate::methods::is_space;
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
    pub(crate) fn new(date: Date, [hour, minute, second, microsecond]: [i64; 4]) -> R<Self> {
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

    /// `replace(microsecond=0)`.
    fn whole(&self) -> Self {
        Self {
            date: self.date,
            microseconds: self.microseconds - self.microseconds % 1_000_000,
        }
    }

    fn plus(&self, span: i128) -> R<Self> {
        let at = i128::from(self.microseconds) + span;
        let days = i64::try_from(at.div_euclid(DAY)).unwrap_or(i64::MAX / 2);
        Ok(Self {
            date: self.date.plus_days(days)?,
            microseconds: i64::try_from(at.rem_euclid(DAY)).unwrap_or_default(),
        })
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

const DAY: i128 = 86_400_000_000;

/// The days, seconds and microseconds of a span; only the days may be negative.
fn span_parts(span: i128) -> [i64; 3] {
    let rest = span.rem_euclid(DAY);
    // A span holds few enough of each.
    let whole = |n: i128| i64::try_from(n).unwrap_or_default();
    [
        whole(span.div_euclid(DAY)),
        whole(rest / 1_000_000),
        whole(rest % 1_000_000),
    ]
}

pub(crate) fn span_repr(span: i128) -> String {
    let parts = ["days", "seconds", "microseconds"].into_iter();
    let parts = parts.zip(span_parts(span)).filter(|(_, n)| *n != 0);
    let parts: Vec<String> = parts.map(|(name, n)| format!("{name}={n}")).collect();
    match &*parts {
        [] => "datetime.timedelta(0)".into(),
        parts => format!("datetime.timedelta({})", parts.join(", ")),
    }
}

pub(crate) fn span_str(span: i128) -> String {
    let [days, seconds, microseconds] = span_parts(span);
    let mut out = match days {
        0 => String::new(),
        1 | -1 => format!("{days} day, "),
        _ => format!("{days} days, "),
    };
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    let _ = write!(out, "{hours}:{minutes:02}:{:02}", seconds % 60);
    if microseconds != 0 {
        let _ = write!(out, ".{microseconds:06}");
    }
    out
}

/// A `timedelta` holds at most 999999999 days.
fn span(span: Option<i128>) -> R {
    span.filter(|s| (-999_999_999..=999_999_999).contains(&s.div_euclid(DAY)))
        .map(Value::Span)
        .ok_or_else(|| Exc::new("OverflowError", "days out of range for a timedelta"))
}

/// `span.total_seconds()`.
pub(crate) fn total_seconds(span: i128) -> R<f64> {
    // Exact before the division, which then rounds once.
    let exact = i64::try_from(span)
        .ok()
        .filter(|s| s.unsigned_abs() < 1 << 53);
    let exact = exact.ok_or_else(|| Exc::not_lowered("the seconds of centuries"))?;
    Ok(ops::float(exact) / 1e6)
}

/// `a op b` where one of them is a date or a span. `None` when Python has no
/// such operation.
pub(crate) fn binary(op: Op, a: &Value, b: &Value) -> R<Option<Value>> {
    Ok(Some(match (op, a, b) {
        // Of a date only the whole days.
        (Op::Add, Value::Date(d), Value::Span(n)) | (Op::Add, Value::Span(n), Value::Date(d)) => {
            Value::Date(d.plus_days(span_parts(*n)[0])?)
        }
        (Op::Sub, Value::Date(d), Value::Span(n)) => Value::Date(d.plus_days(-span_parts(*n)[0])?),
        (Op::Sub, Value::Date(x), Value::Date(y)) => {
            span(Some(i128::from(x.ordinal() - y.ordinal()) * DAY))?
        }
        (Op::Add, Value::DateTime(d), Value::Span(n))
        | (Op::Add, Value::Span(n), Value::DateTime(d)) => Value::DateTime(Rc::new(d.plus(*n)?)),
        (Op::Sub, Value::DateTime(d), Value::Span(n)) => Value::DateTime(Rc::new(d.plus(-n)?)),
        (Op::Sub, Value::DateTime(x), Value::DateTime(y)) => {
            let days = i128::from(x.date.ordinal() - y.date.ordinal());
            span(Some(
                days * DAY + i128::from(x.microseconds - y.microseconds),
            ))?
        }
        (Op::Add, Value::DateTime(d), Value::Delta(r))
        | (Op::Add, Value::Delta(r), Value::DateTime(d)) => {
            let date = r.apply(d.date)?;
            Value::DateTime(Rc::new(DateTime { date, ..**d }))
        }
        (Op::Sub, Value::DateTime(d), Value::Delta(r)) => {
            let date = r.neg().apply(d.date)?;
            Value::DateTime(Rc::new(DateTime { date, ..**d }))
        }
        (Op::Add, Value::Span(x), Value::Span(y)) => span(x.checked_add(*y))?,
        (Op::Sub, Value::Span(x), Value::Span(y)) => span(x.checked_sub(*y))?,
        (Op::Mul, Value::Span(x), Value::Int(y)) | (Op::Mul, Value::Int(y), Value::Span(x)) => {
            span(x.checked_mul(i128::from(*y)))?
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
        (_, Value::Delta(_) | Value::Span(_) | Value::DateTime(_), _)
        | (_, _, Value::Delta(_) | Value::Span(_) | Value::DateTime(_)) => {
            return Err(Exc::not_lowered(format!(
                "this operation on '{}' and '{}'",
                a.type_name(),
                b.type_name()
            )));
        }
        _ => return Ok(None),
    }))
}

pub(crate) fn neg(value: &Value) -> R<Option<Value>> {
    Ok(match value {
        Value::Span(n) => Some(span(Some(-n))?),
        Value::Delta(r) => Some(Value::Delta(Rc::new(r.neg()))),
        _ => None,
    })
}

pub(crate) fn attr(value: &Value, name: &str) -> Option<Value> {
    if let Value::DateTime(moment) = value {
        let [hour, minute, second, microsecond] = moment.parts();
        return match name {
            "hour" => Some(Value::Int(hour)),
            "minute" => Some(Value::Int(minute)),
            "second" => Some(Value::Int(second)),
            "microsecond" => Some(Value::Int(microsecond)),
            "tzinfo" => Some(Value::None),
            _ => attr(&Value::Date(moment.date), name),
        };
    }
    let part = |p: Option<i64>| p.map_or(Value::None, Value::Int);
    Some(match (value, name) {
        (Value::Date(d), "year") => Value::Int(d.year),
        (Value::Date(d), "month") => Value::Int(d.month),
        (Value::Date(d), "day") => Value::Int(d.day),
        (Value::Span(n), "days") => Value::Int(span_parts(*n)[0]),
        (Value::Span(n), "seconds") => Value::Int(span_parts(*n)[1]),
        (Value::Span(n), "microseconds") => Value::Int(span_parts(*n)[2]),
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

/// `strftime` of a day, or of a time of it, for what has the same result in
/// every language.
fn strftime(date: Date, time: [i64; 4], template: &str) -> R<String> {
    let [hour, minute, second, microsecond] = time;
    let day_of_year = date.ordinal() - days_before_year(date.year);
    // Weeks begin with the first Monday, or the first Sunday, of the year.
    let week = |since: i64| (day_of_year + 6 - since) / 7;
    // An ISO week is of the year that its Thursday is in.
    let thursday = || Date::from_ordinal(date.ordinal() - date.weekday() + 3);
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
            Some('G') if date.year > 1000 => write!(out, "{}", thursday()?.year),
            Some('y') => write!(out, "{:02}", date.year % 100),
            Some('g') => write!(out, "{:02}", thursday()?.year % 100),
            Some('m') => write!(out, "{:02}", date.month),
            Some('d') => write!(out, "{:02}", date.day),
            Some('j') => write!(out, "{day_of_year:03}"),
            Some('W') => write!(out, "{:02}", week(date.weekday())),
            Some('U') => write!(out, "{:02}", week((date.weekday() + 1) % 7)),
            Some('V') => {
                let thursday = thursday()?;
                let day = thursday.ordinal() - days_before_year(thursday.year);
                write!(out, "{:02}", (day + 6) / 7)
            }
            Some('w') => write!(out, "{}", (date.weekday() + 1) % 7),
            Some('u') => write!(out, "{}", date.weekday() + 1),
            Some('H') => write!(out, "{hour:02}"),
            Some('I') => write!(out, "{:02}", (hour + 11) % 12 + 1),
            Some('M') => write!(out, "{minute:02}"),
            Some('S') => write!(out, "{second:02}"),
            Some('f') => write!(out, "{microsecond:06}"),
            Some('%') => write!(out, "%"),
            _ => {
                return Err(Exc::not_lowered(format!("strftime({template:?})")));
            }
        };
    }
    Ok(out)
}

/// What the directives of a `strptime` format may read at the start of a text,
/// in the order in which Python's `_strptime` tries it.
fn readings(directive: char, text: &str) -> R<Vec<usize>> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let number = |width: usize| text[..width].parse::<i64>().unwrap_or(-1);
    let two = |least: i64, most: i64| digits >= 2 && (least..=most).contains(&number(2));
    let one = |least: i64| digits >= 1 && number(1) >= least;
    let mut out = Vec::new();
    let (both, single) = match directive {
        'Y' => {
            if digits >= 4 {
                out.push(4);
            }
            return Ok(out);
        }
        'm' => (two(1, 12), one(1)),
        'd' => (two(1, 31), one(1)),
        'H' => (two(0, 23), one(0)),
        'M' => (two(0, 59), one(0)),
        'S' => (two(0, 61), one(0)),
        _ => return Err(Exc::not_lowered(format!("strptime() with %{directive}"))),
    };
    out.extend(both.then_some(2));
    out.extend(single.then_some(1));
    // A day may have a space for its first digit.
    let spaced = text.strip_prefix(' ').and_then(|t| t.bytes().next());
    if directive == 'd' && spaced.is_some_and(|b| (b'1'..=b'9').contains(&b)) {
        out.push(2);
    }
    Ok(out)
}

/// Read `text` as `format` says; how much is left of it.
fn read<'t>(format: &str, text: &'t str, found: &mut Vec<(char, i64)>) -> R<Option<&'t str>> {
    let mut chars = format.chars();
    let Some(c) = chars.next() else {
        return Ok(Some(text));
    };
    if is_space(c) {
        // Any amount of it stands for any other.
        let format = format.trim_start_matches(is_space);
        let mut rest = text.trim_start_matches(is_space);
        while rest.len() < text.len() {
            if let Some(left) = read(format, rest, found)? {
                return Ok(Some(left));
            }
            let before = text[..text.len() - rest.len()].chars().next_back();
            let from = text.len() - rest.len() - before.map_or(0, char::len_utf8);
            rest = &text[from..];
        }
        return Ok(None);
    }
    if c == '%' {
        let Some(directive) = chars.next() else {
            return Err(Exc::not_lowered(format!("strptime() with {format:?}")));
        };
        for width in readings(directive, text)? {
            let value = text[..width].trim_start().parse().unwrap_or(0);
            let known = found.len();
            found.push((directive, value));
            if let Some(left) = read(chars.as_str(), &text[width..], found)? {
                return Ok(Some(left));
            }
            found.truncate(known);
        }
        return Ok(None);
    }
    match text.chars().next() {
        Some(t) if t.eq_ignore_ascii_case(&c) => read(chars.as_str(), &text[t.len_utf8()..], found),
        _ => Ok(None),
    }
}

/// `datetime.strptime(text, format)`.
fn strptime(text: &str, format: &str) -> R<DateTime> {
    if !text.is_ascii() || !format.is_ascii() {
        // `\d` takes the digits of every script.
        return Err(Exc::not_lowered(format!("strptime({text:?}, {format:?})")));
    }
    let directives = format
        .split('%')
        .skip(1)
        .filter_map(|part| part.chars().next());
    let mut seen = HashSet::new();
    if !directives
        .into_iter()
        .all(|directive| seen.insert(directive))
    {
        // Python refuses it as a pattern with two groups of one name.
        return Err(Exc::not_lowered(format!("strptime() with {format:?}")));
    }
    let mut found = Vec::new();
    let Some(left) = read(format, text, &mut found)? else {
        let (text, format) = (crate::format::quoted(text), crate::format::quoted(format));
        return Err(value_error(format!(
            "time data {text} does not match format {format}"
        )));
    };
    if !left.is_empty() {
        return Err(value_error(format!("unconverted data remains: {left}")));
    }
    let part = |directive, other| {
        let given = found.iter().find(|(d, _)| *d == directive);
        given.map_or(other, |(_, value)| *value)
    };
    let date = Date::new(part('Y', 1900), part('m', 1), part('d', 1))?;
    DateTime::new(date, [part('H', 0), part('M', 0), part('S', 0), 0])
}

/// The seconds since 1970 where the process has its zone, which is UTC as for
/// `now()`.
fn timestamp(at: &DateTime) -> R {
    // Python also looks at the day before, for a zone that changes.
    if at.date.ordinal() == 1 {
        return Err(Exc::new("ValueError", "year 0 is out of range"));
    }
    let [hour, minute, second, micro] = at.parts();
    let days = at.date.ordinal() - Date::new(1970, 1, 1)?.ordinal();
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second;
    #[expect(clippy::cast_precision_loss)]
    Ok(Value::Float(seconds as f64 + micro as f64 / 1e6))
}

/// `datetime.name(...)`; `None` when a time has no such method here.
pub(crate) fn moment(at: &DateTime, name: &'static str, p: &mut Params) -> R<Option<Value>> {
    Ok(Some(match name {
        "date" => Value::Date(at.date),
        "timestamp" => timestamp(at)?,
        // Of a time of day only midnight is here.
        "time" if at.parts() == [0; 4] => Value::Builtin("datetime.time.min"),
        "isoformat" => Value::str(at.to_string().replacen(' ', "T", 1)),
        "strftime" => match p.required("format")? {
            Value::Str(template) => Value::str(strftime(at.date, at.parts(), &template)?),
            _ => return Err(Exc::type_error("strftime() argument 1 must be str")),
        },
        "replace" => {
            let mut part = |name, now| p.optional(name)?.map_or(Ok(now), |v| int(&v));
            let Date { year, month, day } = at.date;
            let (year, month, day) = (
                part("year", year)?,
                part("month", month)?,
                part("day", day)?,
            );
            let mut time = at.parts();
            for (at, name) in time.iter_mut().zip(TIME) {
                *at = part(name, *at)?;
            }
            // Without a zone it has none to lose.
            if p.optional("tzinfo")?.is_some_and(|zone| !zone.is_none()) {
                return Err(Exc::not_lowered("a time in a zone"));
            }
            Value::DateTime(Rc::new(DateTime::new(Date::new(year, month, day)?, time)?))
        }
        _ => return Ok(None),
    }))
}

/// The parts of a time of day, as Python names them.
const TIME: [&str; 4] = ["hour", "minute", "second", "microsecond"];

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
            Value::Str(template) => Value::str(strftime(date, [0; 4], &template)?),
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
            for (part, name) in time.iter_mut().zip(TIME) {
                if let Some(given) = p.optional(name)? {
                    *part = int(&given)?;
                }
            }
            let [year, month, day] = date;
            let time = DateTime::new(Date::new(year, month, day)?, time)?;
            Value::DateTime(Rc::new(time))
        }
        "datetime.datetime.now" => {
            let zone = p.optional("tz")?.filter(|zone| !zone.is_none());
            Value::DateTime(Rc::new(ctx.host.now(zone.as_ref())?))
        }
        "datetime.datetime.timestamp" => match p.positional_only() {
            Some(Value::DateTime(at)) => timestamp(&at)?,
            _ => return Err(Exc::type_error("timestamp() of what is no datetime")),
        },
        // Midnight, which is the least time of day.
        "datetime.datetime.min.time" => {
            p.nothing_left()?;
            Value::Builtin("datetime.time.min")
        }
        "datetime.datetime.combine" => {
            let (date, time) = (p.required("date")?, p.required("time")?);
            let date = match date {
                Value::Date(date) => date,
                Value::DateTime(at) => at.date,
                other => {
                    let what = other.type_name();
                    return Err(Exc::type_error(format!(
                        "combine() argument 1 must be datetime.date, not {what}"
                    )));
                }
            };
            let time = match time {
                Value::Builtin("datetime.time.min") => [0; 4],
                Value::Builtin("datetime.time.max") => [23, 59, 59, 999_999],
                _ => return Err(Exc::not_lowered("a time of day")),
            };
            Value::DateTime(Rc::new(DateTime::new(date, time)?))
        }
        "datetime.datetime.strptime" => match (p.required("date_string")?, p.required("format")?) {
            (Value::Str(text), Value::Str(format)) => {
                Value::DateTime(Rc::new(strptime(&text, &format)?))
            }
            _ => return Err(Exc::type_error("strptime() takes a text and a format")),
        },
        "datetime.datetime.fromisoformat" => match p.required("date_string")? {
            Value::Str(s) if s.len() == 10 => {
                Value::DateTime(Rc::new(DateTime::new(Date::parse(&s)?, [0; 4])?))
            }
            Value::Str(s) => Value::DateTime(Rc::new(DateTime::parse(&s)?)),
            _ => {
                return Err(Exc::type_error("fromisoformat: argument must be str"));
            }
        },
        "datetime.date.fromisoformat" => match p.required("date_string")? {
            // Any other form of ISO 8601 has digits, a `W` and dashes.
            Value::Str(s) if !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'W' | b'-')) => {
                let what = format!(
                    "Invalid isoformat string: {}",
                    crate::format::repr(&Value::Str(s))
                );
                return Err(Exc::new("ValueError", what));
            }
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
            match p.optional("timestamp")?.filter(Value::truthy) {
                None => {}
                // `Datetime.now()`, which has whole seconds: the day is today's.
                Some(Value::DateTime(time)) if *time == ctx.host.now(None)?.whole() => {}
                Some(_) => return Err(Exc::not_lowered("context_today() of another time")),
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
            Value::Date(d) => Value::str(strftime(d, [0; 4], "%Y-%m-%d")?),
            Value::DateTime(d) => Value::str(strftime(d.date, [0; 4], "%Y-%m-%d")?),
            other => return Err(ops::no_attribute(&other, "strftime")),
        },
        "datetime.timedelta" => {
            let mut all: i128 = 0;
            for (name, unit) in [
                ("days", DAY),
                ("seconds", 1_000_000),
                ("microseconds", 1),
                ("milliseconds", 1_000),
                ("minutes", 60_000_000),
                ("hours", 3_600_000_000),
                ("weeks", 7 * DAY),
            ] {
                if let Some(given) = p.optional(name)? {
                    // Neither can leave 128 bits.
                    all += i128::from(int(&given)?) * unit;
                }
            }
            span(Some(all))?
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
    use super::*;
    use crate::value::NOT_LOWERED;
    use crate::{Env, Host, Records};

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

    /// Where it is already the next day for a user, and the clock has microseconds.
    struct Late;

    impl Host for Late {
        fn field_type(&self, _: &str, _: &str) -> Option<crate::FieldType> {
            None
        }

        fn field(&self, _: &Ctx, _: &Records, name: &str) -> R {
            Err(Exc::not_lowered(name))
        }

        fn now(&self, _: Option<&Value>) -> R<DateTime> {
            DateTime::parse("2024-02-29 23:30:15.250000")
        }

        fn today(&self, env: Option<&Env>) -> R<Date> {
            match env.and_then(|env| env.user) {
                Some(7) => Date::parse("2024-03-01"),
                _ => Date::parse("2024-02-29"),
            }
        }
    }

    /// `Datetime.now()` has whole seconds. Of another time the day is not known.
    #[test]
    fn the_day_of_the_current_time_is_that_of_the_user() {
        let ctx = Ctx::new(Rc::new(Late), &[], 12);
        let day = |user, time: Option<&str>| -> R<String> {
            let env = Env {
                user: Some(user),
                ..Env::default()
            };
            let mut args = crate::Args::new().pos(Value::records("m", vec![], Rc::new(env)));
            if let Some(time) = time {
                args = args.pos(Value::DateTime(Rc::new(DateTime::parse(time)?)));
            }
            let day = crate::builtins::call(&ctx, "odoo.fields.Date.context_today", args)?;
            crate::format::text(&day)
        };
        let now = Some("2024-02-29 23:30:15");
        assert_eq!(day(7, now).unwrap(), "2024-03-01");
        assert_eq!(day(7, None).unwrap(), "2024-03-01");
        assert_eq!(day(8, now).unwrap(), "2024-02-29");
        for other in ["2024-02-29 23:30:14", "2024-02-28 23:30:15"] {
            assert_eq!(&*day(7, Some(other)).unwrap_err().kind, NOT_LOWERED);
        }
    }
}
