//! JSON lines: types kept, nesting flattened with `.`, arrays of up to 16
//! numbers become `name.0`, `name.1`, …, `null` is ignored. Top-level
//! `msg` / `message` and `level` / `lvl` / `severity` / `levelname` strings
//! are taken out. Python's bare `NaN`, `Infinity` and `-Infinity` are
//! accepted.

use super::{Fields, LineKind, Parsed, insert_field};
use crate::level::{LevelRules, parse_level};
use claudash_proto::ingest::{NonFinite, Scalar};
use serde_json::{Map, Value};

/// Arrays of up to this many numbers are split into one field per element.
pub const MAX_NUMERIC_ARRAY: usize = 16;

/// Replaces bare `NaN`, `Infinity`, `-Infinity` outside strings with the
/// wire's `"NaN"`, `"Inf"`, `"-Inf"` strings.
fn quote_non_finite(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut in_str = false;
    let mut escaped = false;
    let mut i = 0;
    let b = s.as_bytes();
    while i < b.len() {
        let c = b[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == b'"' {
                in_str = false;
            }
        } else if c == b'"' {
            in_str = true;
        } else {
            let rest = &s[i..];
            let reps: [(&str, &str); 3] = [("-Infinity", "\"-Inf\""), ("Infinity", "\"Inf\""), ("NaN", "\"NaN\"")];
            if let Some((pat, rep)) = reps.iter().find(|(p, _)| rest.starts_with(p)) {
                out.push_str(rep);
                i += pat.len();
                continue;
            }
        }
        // Copy one whole UTF-8 character.
        let ch = s[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8().max(1);
    }
    out
}

fn non_finite_str(s: &str) -> Option<NonFinite> {
    match s {
        "NaN" => Some(NonFinite::NaN),
        "Inf" => Some(NonFinite::Inf),
        "-Inf" => Some(NonFinite::NegInf),
        _ => None,
    }
}

fn number_scalar(n: &serde_json::Number) -> Option<Scalar> {
    n.as_f64().map(Scalar::Num)
}

fn flatten(prefix: &str, v: Value, fields: &mut Fields, errors: &mut Vec<String>) {
    match v {
        Value::Null => {}
        Value::Bool(b) => insert_field(fields, errors, prefix, Scalar::Bool(b)),
        Value::Number(n) => {
            if let Some(s) = number_scalar(&n) {
                insert_field(fields, errors, prefix, s);
            }
        }
        Value::String(s) => {
            let v = match non_finite_str(&s) {
                Some(nf) => Scalar::NonFinite(nf),
                None => Scalar::Str(s),
            };
            insert_field(fields, errors, prefix, v);
        }
        Value::Array(items) => {
            if items.is_empty() {
                return;
            }
            let numeric = items.len() <= MAX_NUMERIC_ARRAY
                && items.iter().all(|x| x.is_number() || x.as_str().is_some_and(|s| non_finite_str(s).is_some()));
            if numeric {
                for (i, x) in items.into_iter().enumerate() {
                    flatten(&format!("{prefix}.{i}"), x, fields, errors);
                }
            } else {
                insert_field(fields, errors, prefix, Scalar::Str(Value::Array(items).to_string()));
            }
        }
        Value::Object(map) => flatten_object(Some(prefix), map, fields, errors),
    }
}

fn flatten_object(prefix: Option<&str>, map: Map<String, Value>, fields: &mut Fields, errors: &mut Vec<String>) {
    for (k, v) in map {
        let name = match prefix {
            Some(p) => format!("{p}.{k}"),
            None => k,
        };
        flatten(&name, v, fields, errors);
    }
}

/// Parses a JSON object line. `Err` if it isn't a JSON object.
pub fn parse(line: &str, rules: &LevelRules) -> Result<Parsed, String> {
    let value: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(first) => serde_json::from_str(&quote_non_finite(line)).map_err(|_| format!("invalid JSON: {first}"))?,
    };
    let Value::Object(mut map) = value else {
        return Err("JSON line is not an object".into());
    };
    let mut msg = None;
    for k in ["msg", "message"] {
        if let Some(Value::String(_)) = map.get(k)
            && msg.is_none()
            && let Some(Value::String(s)) = map.remove(k)
        {
            msg = Some(s);
        }
    }
    let mut level = None;
    for k in ["level", "lvl", "severity", "levelname"] {
        if level.is_some() {
            break;
        }
        if let Some(l) = map.get(k).and_then(Value::as_str).and_then(parse_level) {
            map.remove(k);
            level = Some(l);
        }
    }
    let mut fields = Fields::new();
    let mut errors = Vec::new();
    flatten_object(None, map, &mut fields, &mut errors);
    Ok(Parsed { level: level.unwrap_or(rules.structured), msg, fields, errors, kind: LineKind::Json })
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudash_proto::FieldName;
    use claudash_proto::ingest::Level;

    fn f(p: &Parsed, k: &str) -> Option<Scalar> {
        p.fields.get(&FieldName::new(k).unwrap()).cloned()
    }

    fn parse_ok(s: &str) -> Parsed {
        parse(s, &LevelRules::default()).unwrap()
    }

    #[test]
    fn types_and_flattening() {
        let p = parse_ok(r#"{"step":10,"loss":{"train":0.31,"val":null},"ok":true,"phase":"warm","nan":"NaN","a":{"b":{"c":1}}}"#);
        assert_eq!(f(&p, "step"), Some(Scalar::Num(10.0)));
        assert_eq!(f(&p, "loss.train"), Some(Scalar::Num(0.31)));
        assert_eq!(f(&p, "loss.val"), None);
        assert_eq!(f(&p, "ok"), Some(Scalar::Bool(true)));
        assert_eq!(f(&p, "phase"), Some(Scalar::Str("warm".into())));
        assert_eq!(f(&p, "nan"), Some(Scalar::NonFinite(NonFinite::NaN)));
        assert_eq!(f(&p, "a.b.c"), Some(Scalar::Num(1.0)));
        assert_eq!(p.level, Level::Info);
        assert_eq!(p.kind, LineKind::Json);
    }

    #[test]
    fn arrays() {
        let p = parse_ok(r#"{"lr":[0.1,0.2],"big":[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17],"mixed":[1,"a"],"empty":[]}"#);
        assert_eq!(f(&p, "lr.0"), Some(Scalar::Num(0.1)));
        assert_eq!(f(&p, "lr.1"), Some(Scalar::Num(0.2)));
        assert_eq!(f(&p, "big"), Some(Scalar::Str("[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17]".into())));
        assert_eq!(f(&p, "big.0"), None);
        assert_eq!(f(&p, "mixed"), Some(Scalar::Str(r#"[1,"a"]"#.into())));
        assert_eq!(f(&p, "empty"), None);
        let p = parse_ok(&format!("{{\"x\":[{}]}}", (0..16).map(|i| i.to_string()).collect::<Vec<_>>().join(",")));
        assert_eq!(f(&p, "x.15"), Some(Scalar::Num(15.0)));
    }

    #[test]
    fn msg_and_level() {
        let p = parse_ok(r#"{"msg":"hi","level":"warning","x":1}"#);
        assert_eq!((p.msg.as_deref(), p.level), (Some("hi"), Level::Warn));
        assert_eq!(p.fields.len(), 1);
        let p = parse_ok(r#"{"message":"m","levelname":"CRITICAL"}"#);
        assert_eq!((p.msg.as_deref(), p.level), (Some("m"), Level::Error));
        let p = parse_ok(r#"{"level":"loud","msg":3}"#);
        assert_eq!(p.level, Level::Info);
        assert_eq!(f(&p, "level"), Some(Scalar::Str("loud".into())));
        assert_eq!(f(&p, "msg"), Some(Scalar::Num(3.0)));
        let p = parse(r#"{"x":1}"#, &LevelRules { structured: Level::Debug, ..Default::default() }).unwrap();
        assert_eq!(p.level, Level::Debug);
    }

    #[test]
    fn python_non_finite() {
        let p = parse_ok(r#"{"loss": NaN, "g": Infinity, "h": -Infinity, "s": "NaN in a string: NaN"}"#);
        assert_eq!(f(&p, "loss"), Some(Scalar::NonFinite(NonFinite::NaN)));
        assert_eq!(f(&p, "g"), Some(Scalar::NonFinite(NonFinite::Inf)));
        assert_eq!(f(&p, "h"), Some(Scalar::NonFinite(NonFinite::NegInf)));
        assert_eq!(f(&p, "s"), Some(Scalar::Str("NaN in a string: NaN".into())));
        let p = parse_ok(r#"{"é": "ü\"x", "v": [NaN, 1]}"#);
        assert_eq!(f(&p, "é"), Some(Scalar::Str("ü\"x".into())));
        assert_eq!(f(&p, "v.0"), Some(Scalar::NonFinite(NonFinite::NaN)));
    }

    #[test]
    fn errors() {
        assert!(parse("{not json", &LevelRules::default()).is_err());
        assert!(parse("[1,2]", &LevelRules::default()).is_err());
        assert!(parse("3", &LevelRules::default()).is_err());
    }
}
