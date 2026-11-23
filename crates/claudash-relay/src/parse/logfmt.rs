//! logfmt, the format to write by hand: `step=10 loss=0.31 msg="saved ckpt"`.
//!
//! - `key=value` pairs; values in double quotes may contain spaces and the
//!   escapes `\"`, `\\`, `\n`, `\t`, `\r`.
//! - Unquoted values that parse as numbers or `true`/`false` become numbers
//!   or bools (`nan`, `inf`, `-inf` become the non-finite values). Quoted
//!   values stay strings.
//! - Bare words become the message. `msg` / `message` and `level` / `lvl` /
//!   `severity` are taken out of the fields.

use super::{Fields, LineKind, Parsed, insert_field, typed_value};
use crate::level::{LevelRules, parse_level, prefix_level};
use claudash_proto::ingest::Scalar;
use regex::Regex;
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Pair { key: String, value: String, quoted: bool },
    Word(String),
}

/// Keys allowed when guessing that a line is logfmt (`auto`).
static AUTO_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_.\-/]*$").unwrap());

/// Reads a quoted string starting after the opening quote. Returns the text
/// and the byte index after the closing quote (or the end of the input).
fn read_quoted(s: &str, start: usize) -> (String, usize) {
    let mut out = String::new();
    let mut chars = s[start..].char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return (out, start + i + 1),
            '\\' => match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, 't')) => out.push('\t'),
                Some((_, 'r')) => out.push('\r'),
                Some((_, '"')) => out.push('"'),
                Some((_, '\\')) => out.push('\\'),
                Some((_, other)) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            },
            c => out.push(c),
        }
    }
    (out, s.len())
}

fn read_until_space(s: &str, start: usize) -> usize {
    s[start..].find(char::is_whitespace).map_or(s.len(), |i| start + i)
}

pub fn tokenize(s: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        let Some(c) = rest.chars().next() else { break };
        if c.is_whitespace() {
            i += c.len_utf8();
            continue;
        }
        if c == '"' {
            let (text, end) = read_quoted(s, i + 1);
            tokens.push(Token::Word(text));
            i = end;
            continue;
        }
        let key_end = rest.find(|c: char| c.is_whitespace() || c == '=' || c == '"').map_or(s.len(), |k| i + k);
        if key_end > i && s[key_end..].starts_with('=') {
            let key = s[i..key_end].to_owned();
            let v = key_end + 1;
            if s[v..].starts_with('"') {
                let (value, end) = read_quoted(s, v + 1);
                tokens.push(Token::Pair { key, value, quoted: true });
                i = end;
            } else {
                let end = read_until_space(s, v);
                tokens.push(Token::Pair { key, value: s[v..end].to_owned(), quoted: false });
                i = end;
            }
            continue;
        }
        let end = read_until_space(s, i);
        tokens.push(Token::Word(s[i..end].to_owned()));
        i = end;
    }
    tokens
}

/// `auto` detection: at least one pair, keys that look like names, and
/// only pairs apart from up to two leading words that are a level
/// (`INFO step=1`) or start with a digit (a timestamp).
pub fn looks_like_logfmt(tokens: &[Token]) -> bool {
    let mut pairs = 0;
    for (i, t) in tokens.iter().enumerate() {
        match t {
            Token::Pair { key, .. } => {
                if !AUTO_KEY.is_match(key) {
                    return false;
                }
                pairs += 1;
            }
            Token::Word(w) => {
                let leading = i < 2 && pairs == 0;
                let ok = leading && (prefix_level(w).is_some() || w.starts_with(|c: char| c.is_ascii_digit()));
                if !ok {
                    return false;
                }
            }
        }
    }
    pairs > 0
}

fn is_msg_key(k: &str) -> bool {
    matches!(k, "msg" | "message")
}

fn is_level_key(k: &str) -> bool {
    matches!(k, "level" | "lvl" | "severity" | "loglevel")
}

/// Parses tokens into a record. Returns `None` if there are no pairs (the
/// caller treats such a line as text).
pub fn parse_tokens(tokens: Vec<Token>, rules: &LevelRules) -> Option<Parsed> {
    if !tokens.iter().any(|t| matches!(t, Token::Pair { .. })) {
        return None;
    }
    let mut fields = Fields::new();
    let mut errors = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut msg: Option<String> = None;
    let mut level = None;
    let mut prefix = None;
    for (i, t) in tokens.into_iter().enumerate() {
        match t {
            Token::Word(w) => {
                if i == 0
                    && let Some(l) = prefix_level(&w)
                {
                    prefix = Some(l);
                    continue;
                }
                words.push(w);
            }
            Token::Pair { key, value, quoted } => {
                if is_msg_key(&key) {
                    msg = Some(value);
                } else if is_level_key(&key) && parse_level(&value).is_some() {
                    level = parse_level(&value);
                } else {
                    let v = if quoted { Scalar::Str(value) } else { typed_value(&value) };
                    insert_field(&mut fields, &mut errors, &key, v);
                }
            }
        }
    }
    if !words.is_empty() {
        let w = words.join(" ");
        msg = Some(match msg {
            Some(m) => format!("{w} {m}"),
            None => w,
        });
    }
    Some(Parsed {
        level: level.or(prefix).unwrap_or(rules.structured),
        msg,
        fields,
        errors,
        kind: LineKind::Logfmt,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudash_proto::FieldName;
    use claudash_proto::ingest::{Level, NonFinite};

    fn f(p: &Parsed, k: &str) -> Scalar {
        p.fields.get(&FieldName::new(k).unwrap()).cloned().unwrap_or_else(|| panic!("no field {k}: {p:?}"))
    }

    fn parse(s: &str) -> Parsed {
        parse_tokens(tokenize(s), &LevelRules::default()).unwrap()
    }

    #[test]
    fn tokens() {
        assert_eq!(
            tokenize(r#"a=1 b="x y" word c= "quoted word" d=e=f"#),
            vec![
                Token::Pair { key: "a".into(), value: "1".into(), quoted: false },
                Token::Pair { key: "b".into(), value: "x y".into(), quoted: true },
                Token::Word("word".into()),
                Token::Pair { key: "c".into(), value: "".into(), quoted: false },
                Token::Word("quoted word".into()),
                Token::Pair { key: "d".into(), value: "e=f".into(), quoted: false },
            ]
        );
        let t = tokenize(r#"m="a \"b\" \\ \n\t \q""#);
        assert_eq!(t, vec![Token::Pair { key: "m".into(), value: "a \"b\" \\ \n\t \\q".into(), quoted: true }]);
        assert_eq!(tokenize(r#"x="unterminated value"#), vec![Token::Pair { key: "x".into(), value: "unterminated value".into(), quoted: true }]);
        assert_eq!(tokenize("=x  ü=1"), vec![Token::Word("=x".into()), Token::Pair { key: "ü".into(), value: "1".into(), quoted: false }]);
        assert!(tokenize("   ").is_empty());
    }

    #[test]
    fn values_are_typed() {
        let p = parse(r#"step=10 loss=0.31 phase=warmup ok=true bad=False n=-3e2 q="42" e= nan=nan inf=-inf v=1.2.3"#);
        assert_eq!(f(&p, "step"), Scalar::Num(10.0));
        assert_eq!(f(&p, "loss"), Scalar::Num(0.31));
        assert_eq!(f(&p, "phase"), Scalar::Str("warmup".into()));
        assert_eq!(f(&p, "ok"), Scalar::Bool(true));
        assert_eq!(f(&p, "bad"), Scalar::Bool(false));
        assert_eq!(f(&p, "n"), Scalar::Num(-300.0));
        assert_eq!(f(&p, "q"), Scalar::Str("42".into()));
        assert_eq!(f(&p, "e"), Scalar::Str("".into()));
        assert_eq!(f(&p, "nan"), Scalar::NonFinite(NonFinite::NaN));
        assert_eq!(f(&p, "inf"), Scalar::NonFinite(NonFinite::NegInf));
        assert_eq!(f(&p, "v"), Scalar::Str("1.2.3".into()));
        assert_eq!(p.level, Level::Info);
        assert_eq!(p.msg, None);
    }

    #[test]
    fn msg_level_and_words() {
        let p = parse(r#"step=1 msg="saved ckpt" level=warning"#);
        assert_eq!(p.msg.as_deref(), Some("saved ckpt"));
        assert_eq!(p.level, Level::Warn);
        assert_eq!(p.fields.len(), 1);
        let p = parse("saved checkpoint step=3 now");
        assert_eq!(p.msg.as_deref(), Some("saved checkpoint now"));
        let p = parse("ERROR step=3 loss=nan");
        assert_eq!(p.level, Level::Error);
        assert_eq!(p.msg, None);
        let p = parse("level=critical x=1");
        assert_eq!(p.level, Level::Error);
        let p = parse("level=loud x=1");
        assert_eq!(p.level, Level::Info);
        assert_eq!(f(&p, "level"), Scalar::Str("loud".into()));
        let p = parse("message=hi lvl=debug x=1");
        assert_eq!((p.msg.as_deref(), p.level), (Some("hi"), Level::Debug));
        assert!(parse_tokens(tokenize("just words"), &LevelRules::default()).is_none());
    }

    #[test]
    fn auto_detection() {
        let yes = |s: &str| looks_like_logfmt(&tokenize(s));
        assert!(yes("step=1 loss=0.2"));
        assert!(yes("INFO step=1"));
        assert!(yes("[warn] step=1"));
        assert!(yes("2026-11-23T10:00:00Z step=1"));
        assert!(yes("val/loss=0.3 lr=1e-4"));
        assert!(!yes("hello step=1"));
        assert!(!yes("a == b"));
        assert!(!yes("plain text"));
        assert!(!yes("see https://x.y/?a=b"));
        assert!(!yes("1+1=2"));
    }
}
