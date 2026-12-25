//! `ast.literal_eval` of a text: numbers, texts, `None`, `True`, `False`, and
//! lists, tuples, sets and dictionaries of them.

use crate::value::{Dict, Exc, R, Set, Value};

/// What Python parses and then refuses, as a name.
fn malformed() -> Exc {
    Exc::new("ValueError", "malformed node or string")
}

/// What Python does not parse.
fn syntax() -> Exc {
    Exc::new("SyntaxError", "invalid syntax")
}

struct Text<'a> {
    rest: &'a str,
}

impl Text<'_> {
    fn space(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\n', '\r']);
    }

    fn eat(&mut self, c: char) -> bool {
        self.space();
        match self.rest.strip_prefix(c) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    /// Values up to `close`, and whether a comma came last.
    fn items(&mut self, close: char) -> R<(Vec<Value>, bool)> {
        let (mut out, mut comma) = (Vec::new(), false);
        while !self.eat(close) {
            if !out.is_empty() && !comma {
                return Err(syntax());
            }
            out.push(self.value()?);
            comma = self.eat(',');
        }
        Ok((out, comma))
    }

    fn string(&mut self, quote: char) -> R<Value> {
        let mut out = String::new();
        let mut chars = self.rest.char_indices();
        while let Some((at, c)) = chars.next() {
            match c {
                c if c == quote => {
                    self.rest = &self.rest[at + 1..];
                    return Ok(Value::str(out));
                }
                '\n' => return Err(syntax()),
                '\\' => match chars.next().map(|(_, c)| c) {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('0') => out.push('\0'),
                    Some(c @ ('\\' | '\'' | '"')) => out.push(c),
                    _ => return Err(Exc::not_lowered("this escape in a literal")),
                },
                c => out.push(c),
            }
        }
        Err(syntax())
    }

    fn number(&mut self) -> R<Value> {
        let end = self
            .rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-')))
            .unwrap_or(self.rest.len());
        // A sign within is an exponent's, and anything else ends the number.
        let mut end = end;
        for (at, c) in self.rest[..end].char_indices().skip(1) {
            let before = self.rest.as_bytes()[at - 1];
            if matches!(c, '+' | '-') && !matches!(before, b'e' | b'E') {
                end = at;
                break;
            }
        }
        let word = &self.rest[..end];
        let plain = |w: &str| !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit());
        let value = if plain(word) {
            if word.len() > 1 && word.starts_with('0') && word.bytes().any(|b| b != b'0') {
                return Err(syntax());
            }
            match word.parse::<i64>() {
                Ok(i) => Value::Int(i),
                Err(_) => return Err(Exc::not_lowered("an integer beyond 64 bits")),
            }
        } else if word
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
            && word.bytes().any(|b| b.is_ascii_digit())
        {
            Value::Float(word.parse::<f64>().map_err(|_| syntax())?)
        } else if word.is_empty() {
            return Err(syntax());
        } else {
            return Err(Exc::not_lowered("this number in a literal"));
        };
        self.rest = &self.rest[end..];
        Ok(value)
    }

    fn value(&mut self) -> R<Value> {
        self.space();
        let Some(first) = self.rest.chars().next() else {
            return Err(syntax());
        };
        let rest = &self.rest[first.len_utf8()..];
        match first {
            '[' => {
                self.rest = rest;
                Ok(Value::list(self.items(']')?.0))
            }
            '(' => {
                self.rest = rest;
                let (mut items, comma) = self.items(')')?;
                if items.len() == 1 && !comma {
                    return Ok(items.remove(0));
                }
                Ok(Value::tuple(items))
            }
            '{' => {
                self.rest = rest;
                let mut dict = Dict::default();
                let (mut set, mut comma) = (Vec::new(), false);
                let mut pairs = None;
                while !self.eat('}') {
                    if pairs.is_some() && !comma {
                        return Err(syntax());
                    }
                    let key = self.value()?;
                    let pair = self.eat(':');
                    if *pairs.get_or_insert(pair) != pair {
                        return Err(syntax());
                    }
                    if pair {
                        dict.insert(key, self.value()?)?;
                    } else {
                        set.push(key);
                    }
                    comma = self.eat(',');
                }
                match pairs {
                    Some(false) => Ok(Value::set(Set::collect(set)?)),
                    _ => Ok(Value::dict(dict)),
                }
            }
            '\'' | '"' => {
                if rest.starts_with(first) && rest[1..].starts_with(first) {
                    return Err(Exc::not_lowered("a text in three quotes in a literal"));
                }
                self.rest = rest;
                self.string(first)
            }
            '+' | '-' => {
                self.rest = rest;
                self.space();
                match (first, self.number()?) {
                    ('-', Value::Int(i)) => Ok(Value::Int(-i)),
                    ('-', Value::Float(f)) => Ok(Value::Float(-f)),
                    (_, number) => Ok(number),
                }
            }
            c if c.is_ascii_digit() || c == '.' => self.number(),
            _ => {
                for (word, value) in [
                    ("None", Value::None),
                    ("True", Value::Bool(true)),
                    ("False", Value::Bool(false)),
                ] {
                    if let Some(after) = self.rest.strip_prefix(word)
                        && !after.starts_with(|c: char| c.is_alphanumeric() || c == '_')
                    {
                        self.rest = after;
                        return Ok(value);
                    }
                }
                if first.is_alphabetic() || first == '_' {
                    return Err(malformed());
                }
                Err(syntax())
            }
        }
    }
}

/// `ast.literal_eval(text)`.
pub(crate) fn eval(text: &str) -> R {
    // As Python's: blanks and tabs in front are dropped, what follows is not.
    let mut text = Text {
        rest: text.trim_start_matches([' ', '\t']),
    };
    let value = text.value()?;
    text.space();
    if !text.rest.is_empty() {
        // A tuple without parentheses.
        if text.rest.starts_with(',') {
            let mut items = vec![value];
            while text.eat(',') {
                text.space();
                if text.rest.is_empty() {
                    break;
                }
                items.push(text.value()?);
            }
            text.space();
            if text.rest.is_empty() {
                return Ok(Value::tuple(items));
            }
        }
        return Err(syntax());
    }
    Ok(value)
}
