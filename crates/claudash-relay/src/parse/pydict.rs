//! Python dict reprs, as `print(metrics)` writes them (Hugging Face Trainer):
//! `{'loss': 0.4213, 'grad_norm': 1.2, 'learning_rate': 5e-05, 'epoch': 1.0}`.
//!
//! - Keys and strings in single or double quotes (backslash escapes kept as
//!   Python reads them for `\\`, `\'`, `\"`, `\n`, `\t`, `\r`).
//! - Numbers, `True` / `False`, `nan` / `inf` / `-inf` become typed values;
//!   `None` is ignored.
//! - Nested dicts are flattened with `.`, like JSON. Lists, tuples and other
//!   expressions are kept as their source text, except calls whose first
//!   argument is a number (`np.float64(0.42)`, `tensor(0.5, device='cuda:0')`),
//!   which become that number.
//! - The message is the whole line; level is the input's structured level.

use super::{Fields, LineKind, Parsed, insert_field, typed_value};
use crate::level::LevelRules;
use claudash_proto::ingest::Scalar;
use regex::Regex;
use std::sync::LazyLock;

/// `np.float64(0.42)`, `tensor(0.5, device='cuda:0')`: the first argument.
static CALL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_.]*\(\s*([^,()\s]+)\s*(?:,.*)?\)$").unwrap());

/// A cursor over the line.
struct Reader<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Reader<'a> {
    fn peek(&self) -> Option<char> {
        self.s[self.i..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += c.len_utf8();
        Some(c)
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump();
        }
    }

    fn expect(&mut self, want: char) -> Result<(), String> {
        self.skip_ws();
        match self.bump() {
            Some(c) if c == want => Ok(()),
            Some(c) => Err(format!("expected {want:?} at byte {}, found {c:?}", self.i - c.len_utf8())),
            None => Err(format!("expected {want:?}, found end of line")),
        }
    }

    /// A quoted string; the cursor is on the opening quote.
    fn string(&mut self) -> Result<String, String> {
        let quote = self.bump().ok_or("expected a string")?;
        let mut out = String::new();
        while let Some(c) = self.bump() {
            match c {
                '\\' => match self.bump() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(e @ ('\\' | '\'' | '"')) => out.push(e),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => break,
                },
                c if c == quote => return Ok(out),
                c => out.push(c),
            }
        }
        Err("unterminated string".into())
    }

    /// Source text up to a `,`, `:` or closing bracket at depth 0, with
    /// brackets balanced and strings skipped. Returned trimmed.
    fn raw(&mut self) -> Result<&'a str, String> {
        let start = self.i;
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            match c {
                '\'' | '"' => {
                    self.string()?;
                    continue;
                }
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' if depth == 0 => break,
                ')' | ']' | '}' => depth -= 1,
                ',' | ':' if depth == 0 => break,
                _ => {}
            }
            self.bump();
        }
        if depth > 0 {
            return Err("unbalanced brackets".into());
        }
        let text = self.s[start..self.i].trim();
        if text.is_empty() {
            return Err(format!("expected a value at byte {start}"));
        }
        Ok(text)
    }

    fn key(&mut self) -> Result<String, String> {
        self.skip_ws();
        match self.peek() {
            Some('\'' | '"') => self.string(),
            _ => self.raw().map(str::to_owned),
        }
    }

    /// A dict; the cursor is before the `{`. Fields are named `prefix.key`.
    fn dict(&mut self, prefix: Option<&str>, fields: &mut Fields, errors: &mut Vec<String>) -> Result<(), String> {
        self.expect('{')?;
        loop {
            self.skip_ws();
            if self.peek() == Some('}') {
                self.bump();
                return Ok(());
            }
            let key = self.key()?;
            self.expect(':')?;
            let name = match prefix {
                Some(p) => format!("{p}.{key}"),
                None => key,
            };
            self.value(&name, fields, errors)?;
            self.skip_ws();
            match self.bump() {
                Some(',') => {}
                Some('}') => return Ok(()),
                Some(c) => return Err(format!("expected ',' or '}}', found {c:?}")),
                None => return Err("unterminated dict".into()),
            }
        }
    }

    fn value(&mut self, name: &str, fields: &mut Fields, errors: &mut Vec<String>) -> Result<(), String> {
        self.skip_ws();
        match self.peek() {
            Some('{') => self.dict(Some(name), fields, errors),
            Some('\'' | '"') => {
                let s = self.string()?;
                insert_field(fields, errors, name, Scalar::Str(s));
                Ok(())
            }
            _ => {
                if let Some(v) = atom(self.raw()?) {
                    insert_field(fields, errors, name, v);
                }
                Ok(())
            }
        }
    }
}

/// An unquoted value: `None` is dropped, numbers and words typed, numeric
/// calls unwrapped, anything else kept as text.
fn atom(text: &str) -> Option<Scalar> {
    if text == "None" {
        return None;
    }
    if let Some(c) = CALL.captures(text) {
        let inner = typed_value(&c[1]);
        if matches!(inner, Scalar::Num(_) | Scalar::NonFinite(_)) {
            return Some(inner);
        }
    }
    Some(typed_value(text))
}

/// Parses a line holding one Python dict. `Err` if it isn't one.
pub fn parse(line: &str, rules: &LevelRules) -> Result<Parsed, String> {
    let mut r = Reader { s: line, i: 0 };
    let mut fields = Fields::new();
    let mut errors = Vec::new();
    r.dict(None, &mut fields, &mut errors)?;
    r.skip_ws();
    if r.i < line.len() {
        return Err(format!("text after the dict at byte {}", r.i));
    }
    Ok(Parsed { level: rules.structured, msg: Some(line.to_owned()), fields, errors, kind: LineKind::PyDict })
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudash_proto::FieldName;
    use claudash_proto::ingest::{Level, NonFinite};

    fn f(p: &Parsed, k: &str) -> Option<Scalar> {
        p.fields.get(&FieldName::new(k).unwrap()).cloned()
    }

    fn ok(s: &str) -> Parsed {
        parse(s, &LevelRules::default()).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn hf_trainer_line() {
        let line = "{'loss': 0.4213, 'grad_norm': 1.2, 'learning_rate': 5e-05, 'epoch': 1.0}";
        let p = ok(line);
        assert_eq!(f(&p, "loss"), Some(Scalar::Num(0.4213)));
        assert_eq!(f(&p, "grad_norm"), Some(Scalar::Num(1.2)));
        assert_eq!(f(&p, "learning_rate"), Some(Scalar::Num(5e-05)));
        assert_eq!(f(&p, "epoch"), Some(Scalar::Num(1.0)));
        assert_eq!(p.fields.len(), 4);
        assert_eq!(p.msg.as_deref(), Some(line));
        assert_eq!((p.level, p.kind), (Level::Info, LineKind::PyDict));
        assert!(p.errors.is_empty());
    }

    #[test]
    fn value_kinds() {
        let p = ok(
            r#"{'a': True, 'b': False, 'c': None, 'd': nan, 'e': inf, 'g': -inf, 'h': 'x, y: z', "i": "it's", 'j': -3, 'k': 'a\'b'}"#,
        );
        assert_eq!(f(&p, "a"), Some(Scalar::Bool(true)));
        assert_eq!(f(&p, "b"), Some(Scalar::Bool(false)));
        assert_eq!(f(&p, "c"), None);
        assert_eq!(f(&p, "d"), Some(Scalar::NonFinite(NonFinite::NaN)));
        assert_eq!(f(&p, "e"), Some(Scalar::NonFinite(NonFinite::Inf)));
        assert_eq!(f(&p, "g"), Some(Scalar::NonFinite(NonFinite::NegInf)));
        assert_eq!(f(&p, "h"), Some(Scalar::Str("x, y: z".into())));
        assert_eq!(f(&p, "i"), Some(Scalar::Str("it's".into())));
        assert_eq!(f(&p, "j"), Some(Scalar::Num(-3.0)));
        assert_eq!(f(&p, "k"), Some(Scalar::Str("a'b".into())));
    }

    #[test]
    fn nesting_and_expressions() {
        let p = ok("{'eval': {'loss': 0.3, 'acc': {'top1': 0.9}}, 'shape': [1, (2, 3)], 't': (1, 'a,b'), 'x': np.float64(0.42), 'y': tensor(0.5, device='cuda:0'), 'z': Foo(bar)}");
        assert_eq!(f(&p, "eval.loss"), Some(Scalar::Num(0.3)));
        assert_eq!(f(&p, "eval.acc.top1"), Some(Scalar::Num(0.9)));
        assert_eq!(f(&p, "shape"), Some(Scalar::Str("[1, (2, 3)]".into())));
        assert_eq!(f(&p, "t"), Some(Scalar::Str("(1, 'a,b')".into())));
        assert_eq!(f(&p, "x"), Some(Scalar::Num(0.42)));
        assert_eq!(f(&p, "y"), Some(Scalar::Num(0.5)));
        assert_eq!(f(&p, "z"), Some(Scalar::Str("Foo(bar)".into())));
        let p = ok("{1: 2, 'trailing': 3,}");
        assert_eq!(f(&p, "1"), Some(Scalar::Num(2.0)));
        assert_eq!(f(&p, "trailing"), Some(Scalar::Num(3.0)));
        assert!(ok("{}").fields.is_empty());
    }

    #[test]
    fn not_a_dict() {
        let bad = |s: &str| assert!(parse(s, &LevelRules::default()).is_err(), "{s}");
        bad("{broken");
        bad("{'a': 1");
        bad("{'a' 1}");
        bad("{'a': 1} trailing");
        bad("{'a': [1, 2}");
        bad("{'a': 'unterminated}");
        bad("{'a': }");
        bad("not a dict");
    }
}
