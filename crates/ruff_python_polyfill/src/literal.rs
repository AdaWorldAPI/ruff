//! `ast.literal_eval` of a text: numbers, texts, `None`, `True`, `False`, and
//! lists, tuples, sets and dictionaries of them.
//!
//! Python parses the whole text before it looks at what it parsed, so a text
//! that does not parse is a `SyntaxError` wherever a name stands in it, and a
//! name in a text that parses is a `ValueError`. What is neither a literal nor
//! plainly one of the two is refused by name.

use crate::call::Ctx;
use crate::value::{Dict, Exc, R, Set, Value};

/// As many brackets as CPython's tokenizer lets one stand in another.
const DEPTH: usize = 200;

/// As many sums, attributes, items, calls and the like as one expression may have. Each of them is one
/// level of what is evaluated, which CPython too stops at a depth: it reads a
/// few thousand and then raises `RecursionError`.
const LINKS: usize = 1000;

/// The names that Python has without anybody defining them.
const BUILTINS: &[&str] = &[
    "ArithmeticError",
    "AssertionError",
    "AttributeError",
    "BaseException",
    "BaseExceptionGroup",
    "BlockingIOError",
    "BrokenPipeError",
    "BufferError",
    "BytesWarning",
    "ChildProcessError",
    "ConnectionAbortedError",
    "ConnectionError",
    "ConnectionRefusedError",
    "ConnectionResetError",
    "DeprecationWarning",
    "EOFError",
    "Ellipsis",
    "EncodingWarning",
    "EnvironmentError",
    "Exception",
    "ExceptionGroup",
    "FileExistsError",
    "FileNotFoundError",
    "FloatingPointError",
    "FutureWarning",
    "GeneratorExit",
    "IOError",
    "ImportError",
    "ImportWarning",
    "IndentationError",
    "IndexError",
    "InterruptedError",
    "IsADirectoryError",
    "KeyError",
    "KeyboardInterrupt",
    "LookupError",
    "MemoryError",
    "ModuleNotFoundError",
    "NameError",
    "NotADirectoryError",
    "NotImplemented",
    "NotImplementedError",
    "OSError",
    "OverflowError",
    "PendingDeprecationWarning",
    "PermissionError",
    "ProcessLookupError",
    "RecursionError",
    "ReferenceError",
    "ResourceWarning",
    "RuntimeError",
    "RuntimeWarning",
    "StopAsyncIteration",
    "StopIteration",
    "SyntaxError",
    "SyntaxWarning",
    "SystemError",
    "SystemExit",
    "TabError",
    "TimeoutError",
    "TypeError",
    "UnboundLocalError",
    "UnicodeDecodeError",
    "UnicodeEncodeError",
    "UnicodeError",
    "UnicodeTranslateError",
    "UnicodeWarning",
    "UserWarning",
    "ValueError",
    "Warning",
    "ZeroDivisionError",
    "__build_class__",
    "__debug__",
    "__import__",
    "abs",
    "aiter",
    "all",
    "anext",
    "any",
    "ascii",
    "bin",
    "bool",
    "breakpoint",
    "bytearray",
    "bytes",
    "callable",
    "chr",
    "classmethod",
    "compile",
    "complex",
    "copyright",
    "credits",
    "delattr",
    "dict",
    "dir",
    "divmod",
    "enumerate",
    "eval",
    "exec",
    "exit",
    "filter",
    "float",
    "format",
    "frozenset",
    "getattr",
    "globals",
    "hasattr",
    "hash",
    "help",
    "hex",
    "id",
    "input",
    "int",
    "isinstance",
    "issubclass",
    "iter",
    "len",
    "license",
    "list",
    "locals",
    "map",
    "max",
    "memoryview",
    "min",
    "next",
    "object",
    "oct",
    "open",
    "ord",
    "pow",
    "print",
    "property",
    "quit",
    "range",
    "repr",
    "reversed",
    "round",
    "set",
    "setattr",
    "slice",
    "sorted",
    "staticmethod",
    "str",
    "sum",
    "super",
    "tuple",
    "type",
    "vars",
    "zip",
];

/// The words of the language, which are no names.
const WORDS: &[&str] = &[
    "not", "lambda", "await", "if", "else", "for", "in", "is", "and", "or", "yield", "async",
    "def", "class", "import", "from", "with", "while", "return", "pass", "break", "continue",
    "raise", "try", "except", "finally", "del", "global", "nonlocal", "assert", "as", "elif",
];

/// What Python does not parse.
fn syntax() -> Exc {
    Exc::new("SyntaxError", "invalid syntax")
}

fn refused() -> Exc {
    Exc::not_lowered("this expression in a literal")
}

/// What a text parsed to, before any of it is made a value: Python reads all
/// of a text first, and makes its values in their order then.
enum Node {
    Value(Value),
    /// What is no literal and no expression that is evaluated here: a sign
    /// before what is no number.
    Malformed,
    /// A name, which only an expression may have.
    Name(String),
    /// An attribute of what stands before the dot.
    Attr(Box<Node>, String),
    /// What a name or an attribute gives when it is called.
    Call(Box<Node>, Vec<Node>),
    /// A sum, or a remainder, which of a text is the text filled in.
    Binary(crate::ops::Op, Box<Node>, Box<Node>),
    /// What stands in brackets after something, of that.
    Item(Box<Node>, Box<Node>),
    /// The first that is true, or with `false` the first that is not, or else
    /// the last.
    Either(bool, Vec<Node>),
    Not(Box<Node>),
    List(Vec<Node>),
    Tuple(Vec<Node>),
    Set(Vec<Node>),
    Dict(Vec<(Node, Node)>),
}

impl Node {
    /// The value of a literal, or with `names` that of an expression of
    /// literals, names, their attributes and items, calls, sums, and `or`,
    /// `and` and `not` of them.
    fn value(self, names: Option<(&Ctx, &[Value])>) -> R {
        let all = |items: Vec<Node>| {
            let values = items.into_iter().map(|item| item.value(names));
            values.collect::<R<Vec<_>>>()
        };
        let malformed = || match names {
            None => Exc::new("ValueError", "malformed node or string"),
            Some(_) => refused(),
        };
        match self {
            Node::Value(value) => Ok(value),
            Node::Malformed => Err(malformed()),
            Node::Name(name) => {
                let (_, known) = names.ok_or_else(malformed)?;
                // Python makes a constant of it when it compiles the text.
                if name == "__debug__" {
                    return Err(Exc::not_lowered("__debug__ in an expression"));
                }
                // Each name is read when its turn comes, as Python reads it.
                let of = |key: &str| {
                    let key = Value::str(key);
                    let read = |names: &Value| names.with_dict(|d| d.get(&key).cloned());
                    known.iter().find_map(read)
                };
                if let Some(value) = of(&name) {
                    return Ok(value);
                }
                // Python then looks among its builtins, or those it is given.
                if of("__builtins__").is_some() || BUILTINS.contains(&&*name) {
                    return Err(Exc::not_lowered(format!(
                        "the builtin {name} in an expression"
                    )));
                }
                Err(Exc::new(
                    "NameError",
                    format!("name '{name}' is not defined"),
                ))
            }
            Node::Attr(of, name) => {
                let (ctx, _) = names.ok_or_else(malformed)?;
                // What Python itself gives every object, like its class.
                if name.starts_with("__") {
                    return Err(Exc::not_lowered(format!(
                        "the attribute {name} in an expression"
                    )));
                }
                let given = crate::call::Args::new()
                    .pos(of.value(names)?)
                    .pos(Value::str(name.as_str()));
                crate::builtins::call(ctx, "getattr", given)
            }
            Node::Call(of, given) => {
                let (ctx, _) = names.ok_or_else(malformed)?;
                let of = of.value(names)?;
                let given = all(given)?.into_iter();
                let given = given.fold(crate::call::Args::new(), crate::call::Args::pos);
                crate::call::call(ctx, &of, given)
            }
            Node::Binary(op, one, other) => {
                names.ok_or_else(malformed)?;
                let (one, other) = (one.value(names)?, other.value(names)?);
                crate::ops::binary(op, &one, &other)
            }
            Node::Item(of, key) => {
                let (ctx, _) = names.ok_or_else(malformed)?;
                let (of, key) = (of.value(names)?, key.value(names)?);
                crate::ops::getitem(ctx, &of, &key)
            }
            Node::Either(when, nodes) => {
                names.ok_or_else(malformed)?;
                let mut last = Value::None;
                for node in nodes {
                    last = node.value(names)?;
                    if last.truthy() == when {
                        break;
                    }
                }
                Ok(last)
            }
            Node::Not(node) => {
                names.ok_or_else(malformed)?;
                Ok(Value::Bool(!node.value(names)?.truthy()))
            }
            Node::List(items) => Ok(Value::list(all(items)?)),
            Node::Tuple(items) => Ok(Value::tuple(all(items)?)),
            Node::Set(items) => {
                let mut set = Vec::new();
                for item in items {
                    let item = item.value(names)?;
                    // What cannot be in a set is refused where it stands.
                    Set::collect([item.clone()])?;
                    set.push(item);
                }
                Ok(Value::set(Set::collect(set)?))
            }
            Node::Dict(pairs) => {
                let mut dict = Dict::default();
                for (key, value) in pairs {
                    let (key, value) = (key.value(names)?, value.value(names)?);
                    dict.insert(key, value)?;
                }
                Ok(Value::dict(dict))
            }
        }
    }
}

struct Text<'a> {
    rest: &'a str,
    /// In how many brackets the reader stands, where a line may end.
    depth: usize,
    /// How many sums, attributes and calls the expression has so far.
    links: usize,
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

    /// One more sum or attribute.
    fn link(&mut self) -> R<()> {
        self.links += 1;
        if self.links > LINKS {
            return Err(Exc::not_lowered(format!(
                "an expression of more than {LINKS} sums and attributes"
            )));
        }
        Ok(())
    }

    /// Values up to `close`, and whether a comma came last.
    fn items(&mut self, close: char) -> R<(Vec<Node>, bool)> {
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

    fn string(&mut self, quote: char) -> R<Node> {
        let mut out = String::new();
        let mut chars = self.rest.char_indices().peekable();
        while let Some((at, c)) = chars.next() {
            match c {
                c if c == quote => {
                    self.rest = &self.rest[at + 1..];
                    return Ok(Node::Value(Value::str(out)));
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

    fn number(&mut self) -> R<Node> {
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
        Ok(Node::Value(value))
    }

    /// Whether this word of the language comes next, which is read then.
    fn word(&mut self, word: &str) -> bool {
        self.space();
        let Some(rest) = self.rest.strip_prefix(word) else {
            return false;
        };
        if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
            return false;
        }
        self.rest = rest;
        true
    }

    /// A value, and nothing after it that would make it a part of another
    /// expression.
    fn value(&mut self) -> R<Node> {
        self.either("or")
    }

    /// What `or` stands between, or what `and` does, which binds tighter.
    fn either(&mut self, word: &str) -> R<Node> {
        let or = word == "or";
        let mut nodes = Vec::new();
        loop {
            nodes.push(if or { self.either("and")? } else { self.not()? });
            if !self.word(word) {
                break;
            }
            self.link()?;
        }
        Ok(if nodes.len() == 1 {
            nodes.remove(0)
        } else {
            Node::Either(or, nodes)
        })
    }

    fn not(&mut self) -> R<Node> {
        let mut times = 0;
        while self.word("not") {
            self.link()?;
            times += 1;
        }
        let node = self.sum()?;
        Ok((0..times).fold(node, |node, _| Node::Not(Box::new(node))))
    }

    fn sum(&mut self) -> R<Node> {
        use crate::ops::Op;
        let mut value = self.product()?;
        loop {
            self.space();
            // Read by those that it stands between.
            let mut ahead = Text { ..*self };
            if ahead.word("or") || ahead.word("and") {
                return Ok(value);
            }
            match self.rest.chars().next() {
                // A sum, of which only an expression has the value.
                Some('+') if !self.rest.starts_with("+=") => {
                    self.rest = &self.rest[1..];
                    self.link()?;
                    value = Node::Binary(Op::Add, Box::new(value), Box::new(self.product()?));
                }
                Some(c)
                    if c.is_alphabetic()
                        || matches!(c, '_' | '\'' | '"' | '(' | '[' | '.')
                        || "+-*/%@&|^<>=!~".contains(c) =>
                {
                    return Err(refused());
                }
                _ => return Ok(value),
            }
        }
    }

    /// What a sum adds: a term, or the remainder of some.
    fn product(&mut self) -> R<Node> {
        let mut value = self.term()?;
        loop {
            self.space();
            match self.rest.strip_prefix('%') {
                Some(rest) if !rest.starts_with('=') => {
                    self.rest = rest;
                    self.link()?;
                    let other = Box::new(self.term()?);
                    value = Node::Binary(crate::ops::Op::Mod, Box::new(value), other);
                }
                _ => return Ok(value),
            }
        }
    }

    fn term(&mut self) -> R<Node> {
        self.space();
        // Signs one after another are read here, however many they are.
        let mut signs = Vec::new();
        while let Some(sign) = self.rest.chars().next().filter(|c| matches!(c, '+' | '-')) {
            signs.push(sign);
            self.rest = &self.rest[1..];
            self.space();
        }
        let Some(first) = self.rest.chars().next() else {
            return Err(syntax());
        };
        let rest = &self.rest[first.len_utf8()..];
        let number = first.is_ascii_digit() || first == '.';
        let node = match first {
            '[' => {
                self.open(1)?;
                Node::List(self.items(']')?.0)
            }
            '(' => {
                self.open(1)?;
                let (mut items, comma) = self.items(')')?;
                if items.len() == 1 && !comma {
                    // A sign before a number in brackets is one too.
                    if !signs.is_empty() {
                        return Err(refused());
                    }
                    items.remove(0)
                } else {
                    Node::Tuple(items)
                }
            }
            '{' => {
                self.open(1)?;
                let (mut pairs, mut set, mut comma) = (Vec::new(), Vec::new(), false);
                let mut paired = None;
                while !self.eat('}') {
                    if paired.is_some() && !comma {
                        return Err(syntax());
                    }
                    let key = self.value()?;
                    let pair = self.eat(':');
                    if *paired.get_or_insert(pair) != pair {
                        return Err(syntax());
                    }
                    if pair {
                        pairs.push((key, self.value()?));
                    } else {
                        set.push(key);
                    }
                    comma = self.eat(',');
                }
                self.depth -= 1;
                match paired {
                    Some(false) => Node::Set(set),
                    _ => Node::Dict(pairs),
                }
            }
            '\'' | '"' => {
                if rest.starts_with(first) && rest[1..].starts_with(first) {
                    return Err(Exc::not_lowered("a text in three quotes in a literal"));
                }
                self.rest = rest;
                self.string(first)?
            }
            _ if number => self.number()?,
            c if c.is_alphabetic() || c == '_' => {
                let end = self
                    .rest
                    .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .unwrap_or(self.rest.len());
                let (word, after) = self.rest.split_at(end);
                self.rest = after;
                match word {
                    "None" => Node::Value(Value::None),
                    "True" => Node::Value(Value::Bool(true)),
                    "False" => Node::Value(Value::Bool(false)),
                    // Words of the language, of which these begin an expression.
                    "lambda" | "await" | "yield" => return Err(refused()),
                    word if WORDS.contains(&word) => return Err(syntax()),
                    // Python reads another spelling of a letter as the letter,
                    // which is not done here; a literal has no name anyway.
                    word if !word.is_ascii() => Node::Malformed,
                    _ => Node::Name(word.to_owned()),
                }
            }
            // Items of a list and of a call may begin with it.
            '*' => return Err(refused()),
            _ => return Err(syntax()),
        };
        // What follows a dot is an attribute, what follows in square brackets
        // is an item, and in round ones what it is called with.
        let mut node = node;
        loop {
            if number {
                break;
            }
            self.space();
            if self.rest.starts_with('(')
                && matches!(
                    node,
                    Node::Name(_) | Node::Attr(..) | Node::Call(..) | Node::Item(..)
                )
            {
                self.link()?;
                self.open(1)?;
                node = Node::Call(Box::new(node), self.items(')')?.0);
                continue;
            }
            if self.rest.starts_with('[') {
                self.link()?;
                self.open(1)?;
                let key = self.value()?;
                if !self.eat(']') {
                    // A slice, or several keys.
                    return Err(refused());
                }
                self.depth -= 1;
                node = Node::Item(Box::new(node), Box::new(key));
                continue;
            }
            let Some(after) = self.rest.strip_prefix('.') else {
                break;
            };
            if !after.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                break;
            }
            let end = after
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            self.link()?;
            let name = &after[..end];
            // A word of the language is no name of an attribute.
            if WORDS.contains(&name) || matches!(name, "None" | "True" | "False") {
                return Err(syntax());
            }
            node = if name.is_ascii() {
                Node::Attr(Box::new(node), name.to_owned())
            } else {
                Node::Malformed
            };
            self.rest = &after[end..];
        }
        Ok(match (&*signs, node) {
            ([], node) => node,
            (['-'], Node::Value(Value::Int(i))) if number => Node::Value(Value::Int(-i)),
            (['-'], Node::Value(Value::Float(f))) if number => Node::Value(Value::Float(-f)),
            (['+'], node @ Node::Value(Value::Int(_) | Value::Float(_))) if number => node,
            _ => Node::Malformed,
        })
    }
}

/// `ast.literal_eval(text)`.
pub(crate) fn eval(text: &str) -> R {
    parsed(text)?.value(None)
}

/// `eval(text, names)` of an expression of literals, names, their attributes,
/// calls and sums, as a domain or the name of a report that is kept as a text
/// has them. Anything else is refused by name.
///
/// `names` are the dictionaries that a name is looked for in, in their order.
pub(crate) fn expression(ctx: &Ctx, text: &str, names: &[Value]) -> R {
    parsed(text)?.value(Some((ctx, names)))
}

fn parsed(text: &str) -> R<Node> {
    // As Python's: blanks and tabs in front are dropped, what follows is not.
    let mut text = Text {
        rest: text.trim_start_matches([' ', '\t']),
        depth: 0,
        links: 0,
    };
    let mut node = text.value()?;
    // A tuple without brackets.
    if text.rest.starts_with(',') {
        let mut items = vec![node];
        while text.eat(',') {
            text.space();
            if text.rest.is_empty() || text.rest.starts_with(['\n', '\r']) {
                break;
            }
            items.push(text.value()?);
        }
        node = Node::Tuple(items);
    }
    // Lines may follow that have nothing.
    let lines: &[char] = &[' ', '\t', '\n', '\r'];
    if !text.rest.trim_start_matches(lines).is_empty() {
        return Err(syntax());
    }
    Ok(node)
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::{LINKS, eval, expression};
    use crate::call::{Args, Ctx};
    use crate::value::{Dict, Exc, Value};

    /// A sum or a chain of attributes that is too long is refused, and is not
    /// evaluated as deep as it is long.
    #[test]
    fn an_expression_is_as_long_as_it_may_be() {
        let ctx = Ctx::new(Rc::new(crate::MemoryHost::default()), &[], 12);
        let sum = |terms: usize| vec!["1"; terms].join("+");
        let read = |text: &str| expression(&ctx, text, &[]);
        let all = read(&sum(LINKS + 1)).unwrap();
        assert!(all.py_eq(&Value::Int(1001)));
        let refused = |e: Exc| assert_eq!(&*e.kind, crate::value::NOT_LOWERED, "{e:?}");
        refused(read(&sum(LINKS + 2)).err().unwrap());
        refused(read(&sum(100_000)).err().unwrap());
        refused(eval(&sum(100_000)).err().unwrap());
        let chain = format!("a{}", ".a".repeat(100_000));
        refused(read(&chain).err().unwrap());
    }

    /// Without globals `eval` reads the names of its caller, which are not here.
    #[test]
    fn eval_is_given_its_names() {
        let ctx = Ctx::new(Rc::new(crate::MemoryHost::default()), &[], 12);
        let mut names = Dict::default();
        names.insert(Value::str("word"), Value::Int(3)).unwrap();
        let text = || Args::new().pos(Value::str("word"));
        let given = text().pos(Value::dict(names.clone()));
        let read = crate::builtins::call(&ctx, "eval", given).unwrap();
        assert!(read.py_eq(&Value::Int(3)));
        let locals = text().pos(Value::None).pos(Value::dict(names));
        // Nor are Python's builtins, another spelling of a letter, or a
        // dictionary that makes what it does not have.
        let of = |text: &str, names: Value| Args::new().pos(Value::str(text)).pos(names);
        let empty = || Value::dict(Dict::default());
        let mut own = Dict::default();
        own.insert(Value::str("__builtins__"), empty()).unwrap();
        let made = crate::builtins::call(
            &ctx,
            "collections.defaultdict",
            Args::new().pos(Value::Builtin("int")),
        )
        .unwrap();
        let refused = [
            text(),
            text().pos(Value::None),
            locals,
            of("len", empty()),
            of("flag", Value::dict(own)),
            of("\u{212a}", empty()),
            of("word.\u{212a}", empty()),
            of("word", empty()).pos(made.clone()),
            of("word", made),
        ];
        for args in refused {
            let error = crate::builtins::call(&ctx, "eval", args).err().unwrap();
            assert_eq!(&*error.kind, crate::value::NOT_LOWERED, "{error:?}");
        }
        let mut debug = Dict::default();
        debug
            .insert(Value::str("__debug__"), Value::Bool(false))
            .unwrap();
        let frozen = Value::FrozenDict(Rc::default());
        let stack = crate::builtins::call(&ctx, "odoo.tools.misc.StackMap", Args::new()).unwrap();
        let mut one = Dict::default();
        one.insert(Value::str("x"), Value::Int(1)).unwrap();
        let refused = [
            of("__debug__", Value::dict(debug)),
            of("1", frozen),
            of("1", empty()).pos(stack),
            of("x.__class__", Value::dict(one)),
        ];
        for args in refused {
            let error = crate::builtins::call(&ctx, "eval", args).err().unwrap();
            assert_eq!(&*error.kind, crate::value::NOT_LOWERED, "{error:?}");
        }
        // Python's own refusals come before anything is evaluated.
        let kind = |args| {
            crate::builtins::call(&ctx, "eval", args)
                .err()
                .unwrap()
                .kind
        };
        let named = Args::new()
            .pos(Value::str("1"))
            .pos(empty())
            .kw("locals", empty());
        assert_eq!(&*kind(named), "TypeError");
        let four = of("missing", empty()).pos(Value::None).pos(Value::Int(0));
        assert_eq!(&*kind(four), "TypeError");
        assert_eq!(&*kind(of("1", Value::Int(1))), "TypeError");
        assert_eq!(&*kind(of("x.if", empty())), "SyntaxError");
        assert_eq!(&*kind(of("x.None", empty())), "SyntaxError");
        // A literal has no name, of any spelling.
        for text in ["\u{e9}", "a.\u{e9}"] {
            assert_eq!(&*eval(text).err().unwrap().kind, "ValueError");
        }
        let missing = crate::builtins::call(&ctx, "eval", of("flag", empty()));
        assert_eq!(&*missing.err().unwrap().kind, "NameError");
        // A name is read when its turn comes: a local goes before a global.
        let (mut local, mut global) = (Dict::default(), Dict::default());
        local.insert(Value::str("a"), Value::Int(1)).unwrap();
        global.insert(Value::str("a"), Value::Int(2)).unwrap();
        global.insert(Value::str("b"), Value::Int(3)).unwrap();
        let both = of("(a, b)", Value::dict(global)).pos(Value::dict(local));
        let read = crate::builtins::call(&ctx, "eval", both).unwrap();
        assert_eq!(crate::format::repr(&read), "(1, 3)");
    }
}
