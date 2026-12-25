//! `ast.literal_eval` of a text: numbers, texts, `None`, `True`, `False`, and
//! lists, tuples, sets and dictionaries of them.
//!
//! Python parses the whole text before it looks at what it parsed, so a text
//! that does not parse is a `SyntaxError` wherever a name stands in it, and a
//! name in a text that parses is a `ValueError`. What is neither a literal nor
//! plainly one of the two is refused by name.

use crate::value::{Dict, Exc, R, Set, Value};

/// As many brackets as CPython's tokenizer lets one stand in another.
const DEPTH: usize = 200;

/// What Python does not parse.
fn syntax() -> Exc {
    Exc::new("SyntaxError", "invalid syntax")
}

fn refused() -> Exc {
    Exc::not_lowered("this expression in a literal")
}

struct Text<'a> {
    rest: &'a str,
    /// In how many brackets the reader stands, where a line may end.
    depth: usize,
    /// It parsed something that is no literal: a name, or a sign before what
    /// is no number.
    malformed: bool,
}

impl Text<'_> {
    fn space(&mut self) {
        let lines: &[char] = if self.depth > 0 {
            &[' ', '\t', '\n', '\r']
        } else {
            &[' ', '\t']
        };
        self.rest = self.rest.trim_start_matches(lines);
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

    fn open(&mut self, rest_after: usize) -> R<()> {
        self.rest = &self.rest[rest_after..];
        self.depth += 1;
        if self.depth > DEPTH {
            return Err(syntax());
        }
        Ok(())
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
        self.depth -= 1;
        Ok((out, comma))
    }

    fn string(&mut self, quote: char) -> R<Value> {
        let mut out = String::new();
        let mut chars = self.rest.char_indices().peekable();
        while let Some((at, c)) = chars.next() {
            match c {
                c if c == quote => {
                    self.rest = &self.rest[at + 1..];
                    return Ok(Value::str(out));
                }
                '\n' | '\r' => return Err(syntax()),
                '\\' => match chars.next().map(|(_, c)| c) {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    // More digits make it another character.
                    Some('0') if !chars.peek().is_some_and(|(_, c)| c.is_digit(8)) => {
                        out.push('\0');
                    }
                    Some(c @ ('\\' | '\'' | '"')) => out.push(c),
                    _ => return Err(Exc::not_lowered("this escape in a literal")),
                },
                c => out.push(c),
            }
        }
        Err(syntax())
    }

    fn number(&mut self) -> R<Value> {
        let digits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_');
        let mut end = self.rest.find(|c| !digits(c)).unwrap_or(self.rest.len());
        // The sign of an exponent belongs to the number.
        let exponent = self.rest[..end].ends_with(['e', 'E'])
            && self.rest[..end - 1]
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.');
        if exponent && self.rest[end..].starts_with(['+', '-']) {
            let after = &self.rest[end + 1..];
            end += 1 + after.find(|c| !digits(c)).unwrap_or(after.len());
        }
        let word = &self.rest[..end];
        let value = if word.bytes().all(|b| b.is_ascii_digit()) {
            // Only zero may begin with a zero.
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
        {
            Value::Float(word.parse::<f64>().map_err(|_| syntax())?)
        } else {
            return Err(Exc::not_lowered("this number in a literal"));
        };
        self.rest = &self.rest[end..];
        Ok(value)
    }

    /// A value, and nothing after it that would make it a part of an
    /// expression.
    fn value(&mut self) -> R<Value> {
        let value = self.term()?;
        self.space();
        match self.rest.chars().next() {
            Some(c)
                if c.is_alphabetic()
                    || matches!(c, '_' | '\'' | '"' | '(' | '[' | '.')
                    || "+-*/%@&|^<>=!~".contains(c) =>
            {
                Err(refused())
            }
            _ => Ok(value),
        }
    }

    fn term(&mut self) -> R<Value> {
        self.space();
        let Some(first) = self.rest.chars().next() else {
            return Err(syntax());
        };
        let rest = &self.rest[first.len_utf8()..];
        match first {
            '[' => {
                self.open(1)?;
                Ok(Value::list(self.items(']')?.0))
            }
            '(' => {
                self.open(1)?;
                let (mut items, comma) = self.items(')')?;
                if items.len() == 1 && !comma {
                    return Ok(items.remove(0));
                }
                Ok(Value::tuple(items))
            }
            '{' => {
                self.open(1)?;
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
                        let value = self.value()?;
                        if !self.malformed {
                            dict.insert(key, value)?;
                        }
                    } else {
                        set.push(key);
                    }
                    comma = self.eat(',');
                }
                self.depth -= 1;
                match pairs {
                    Some(false) if !self.malformed => Ok(Value::set(Set::collect(set)?)),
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
                let signed = self
                    .rest
                    .starts_with(|c: char| c.is_ascii_digit() || c == '.');
                match (first, self.term()?) {
                    ('-', Value::Int(i)) if signed => Ok(Value::Int(-i)),
                    ('-', Value::Float(f)) if signed => Ok(Value::Float(-f)),
                    ('+', number @ (Value::Int(_) | Value::Float(_))) if signed => Ok(number),
                    // A sign before a number in brackets is one too, and before
                    // anything else it is none.
                    (_, Value::Int(_) | Value::Float(_)) => Err(refused()),
                    _ => {
                        self.malformed = true;
                        Ok(Value::None)
                    }
                }
            }
            c if c.is_ascii_digit() || c == '.' => self.number(),
            c if c.is_alphabetic() || c == '_' => {
                let end = self
                    .rest
                    .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .unwrap_or(self.rest.len());
                let (word, after) = self.rest.split_at(end);
                self.rest = after;
                Ok(match word {
                    "None" => Value::None,
                    "True" => Value::Bool(true),
                    "False" => Value::Bool(false),
                    // Words of the language, of which some begin an expression.
                    "not" | "lambda" | "await" | "if" | "else" | "for" | "in" | "is" | "and"
                    | "or" | "yield" | "async" | "def" | "class" | "import" | "from" | "with"
                    | "while" | "return" | "pass" | "break" | "continue" | "raise" | "try"
                    | "except" | "finally" | "del" | "global" | "nonlocal" | "assert" | "as" => {
                        return Err(refused());
                    }
                    _ => {
                        self.malformed = true;
                        Value::None
                    }
                })
            }
            _ => Err(syntax()),
        }
    }
}

/// `ast.literal_eval(text)`.
pub(crate) fn eval(text: &str) -> R {
    // As Python's: blanks and tabs in front are dropped, what follows is not.
    let mut text = Text {
        rest: text.trim_start_matches([' ', '\t']),
        depth: 0,
        malformed: false,
    };
    let mut value = text.value()?;
    // A tuple without brackets.
    if text.rest.starts_with(',') {
        let mut items = vec![value];
        while text.eat(',') {
            text.space();
            if text.rest.is_empty() || text.rest.starts_with(['\n', '\r']) {
                break;
            }
            items.push(text.value()?);
        }
        value = Value::tuple(items);
    }
    // Lines may follow that have nothing.
    if !text
        .rest
        .trim_start_matches([' ', '\t', '\n', '\r'])
        .is_empty()
    {
        return Err(syntax());
    }
    if text.malformed {
        return Err(Exc::new("ValueError", "malformed node or string"));
    }
    Ok(value)
}
