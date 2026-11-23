//! `key: value` metric lines as Python trainers print them, with step-of-total
//! progress:
//!
//! - Keras: `313/313 [====] - 2s 5ms/step - loss: 0.2100 - accuracy: 0.9100`
//! - `loss: 0.21, acc: 0.90`, `train_loss: 0.21 | val_loss: 0.30`
//! - `Epoch 3/30`, `epoch 3 / 30`, `[epoch 3/30]`, `Epoch [3/30], Step [100/600], Loss: 0.21`
//!
//! The line is split into tokens (words, `,`, `|`, `[`, `]`, ASCII bars like
//! `[==>..]`), and every token must be one of:
//!
//! - a pair `key: <number>` (also `key: 91%` and `key=<number>`); the key looks
//!   like an identifier (`[A-Za-z_][A-Za-z0-9_./-]*`) and may have one plain
//!   word in front (`train loss: 0.2` → `train_loss`);
//! - a progress word (`epoch`, `step`, `iter`, `iteration`, `batch`, any case)
//!   followed by `N/M`, `N / M` or `[N/M]` → `epoch = N`, `epoch_total = M`;
//! - progress noise: a bare `N/M`, a bar (`[====>...]`, `━━━━`), a duration or
//!   rate (`2s`, `5ms/step`), `ETA: 2:35`;
//! - a separator (`-`, `,`, `|`, `[`, `]`);
//! - a level word before anything else (`INFO`, `WARN:`, `[error]`), which
//!   sets the level.
//!
//! Anything else (prose, a non-numeric value, a timestamp, a URL) means the
//! line is not this format, and it stays text. At least one field is needed.
//! The message is the whole line.

use super::{Fields, LineKind, Parsed, insert_field, typed_value};
use crate::level::{LevelRules, parse_level};
use claudash_proto::ingest::{Level, Scalar};
use regex::Regex;
use std::sync::LazyLock;

static TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[[=>.#*\-]+\]|[\[\],|]|[^\s\[\],|]+").unwrap());
static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_./\-]*$").unwrap());
/// A word allowed in front of a key: `train` in `train loss: 0.2`.
static KEY_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());
static OF_TOTAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d+)/(\d+):?$").unwrap());
static COUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+$").unwrap());
static TOTAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d+):?$").unwrap());
static DURATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d+(?:\.\d+)?(?:ns|us|µs|ms|s|m|h)(?:/[A-Za-z]+)?$").unwrap());
static CLOCK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+(?::\d{2})+$").unwrap());
static BAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:\[[=>.#*\-]+\]|[━─═█▉▊▋▌▍▎▏░▒▓=>.#*]+)$").unwrap());

const PROGRESS_WORDS: [&str; 5] = ["epoch", "step", "iter", "iteration", "batch"];

fn tokenize(line: &str) -> Vec<&str> {
    TOKEN.find_iter(line).map(|m| m.as_str()).collect()
}

fn is_separator(t: &str) -> bool {
    matches!(t, "-" | "," | "|" | "[" | "]" | "–" | "—")
}

/// Tokens that belong to a progress display and carry no field.
fn is_noise(t: &str) -> bool {
    OF_TOTAL.is_match(t) || BAR.is_match(t) || DURATION.is_match(t)
}

/// A metric value: a number, `nan` / `inf`, or a percentage (`91.2%` → 91.2).
fn metric_value(t: &str) -> Option<Scalar> {
    let v = typed_value(t.strip_suffix('%').unwrap_or(t));
    matches!(v, Scalar::Num(_) | Scalar::NonFinite(_)).then_some(v)
}

/// `key=<number>` in a colon line.
fn eq_pair(t: &str) -> Option<(&str, Scalar)> {
    let (k, v) = t.split_once('=')?;
    if !KEY.is_match(k) {
        return None;
    }
    Some((k, metric_value(v)?))
}

/// A progress counter at the start of `tokens`: `Epoch 3/30`, `epoch 3 / 30`,
/// `Epoch [3/30]`. Returns the lowercased word, N, M and the tokens used.
fn step_of_total(tokens: &[&str]) -> Option<(String, f64, f64, usize)> {
    let word = tokens.first()?.to_ascii_lowercase();
    if !PROGRESS_WORDS.contains(&word.as_str()) {
        return None;
    }
    let mut j = 1;
    if tokens.get(j) == Some(&"[") {
        j += 1;
    }
    let first = *tokens.get(j)?;
    let (n, m, used) = if let Some(c) = OF_TOTAL.captures(first) {
        (c[1].to_owned(), c[2].to_owned(), j + 1)
    } else if COUNT.is_match(first) && tokens.get(j + 1) == Some(&"/") {
        let c = TOTAL.captures(tokens.get(j + 2)?)?;
        (first.to_owned(), c[1].to_owned(), j + 3)
    } else {
        return None;
    };
    Some((word, n.parse().ok()?, m.parse().ok()?, used))
}

/// Parses a colon metrics line. `None` if the line isn't one.
pub fn parse(line: &str, rules: &LevelRules) -> Option<Parsed> {
    let tokens = tokenize(line);
    let mut fields = Fields::new();
    let mut errors = Vec::new();
    let mut level: Option<Level> = None;
    let mut pending: Option<&str> = None;
    let mut i = 0;
    while i < tokens.len() {
        let t = tokens[i];
        let next = tokens.get(i + 1).copied();
        // Nothing but separators so far: a level word may go here.
        let leading = fields.is_empty() && level.is_none() && pending.is_none();
        if let Some(key) = t.strip_suffix(':').filter(|k| KEY.is_match(k)) {
            let value = next.and_then(metric_value);
            if pending.is_none() && key.eq_ignore_ascii_case("eta") {
                if !next.is_some_and(|n| CLOCK.is_match(n) || DURATION.is_match(n)) {
                    return None;
                }
                i += 2;
                continue;
            }
            if leading && value.is_none() && parse_level(key).is_some() {
                level = parse_level(key);
                i += 1;
                continue;
            }
            let name = match pending.take() {
                Some(w) => format!("{w}_{key}"),
                None => key.to_owned(),
            };
            insert_field(&mut fields, &mut errors, &name, value?);
            i += 2;
            continue;
        }
        if pending.is_some() {
            return None; // a plain word must be followed by `key:`
        }
        if is_separator(t) || is_noise(t) {
            i += 1;
            continue;
        }
        if let Some((word, n, m, used)) = step_of_total(&tokens[i..]) {
            insert_field(&mut fields, &mut errors, &word, Scalar::Num(n));
            insert_field(&mut fields, &mut errors, &format!("{word}_total"), Scalar::Num(m));
            i += used;
            continue;
        }
        if let Some((k, v)) = eq_pair(t) {
            insert_field(&mut fields, &mut errors, k, v);
            i += 1;
            continue;
        }
        if leading
            && let Some(l) = parse_level(t.trim_matches(['[', ']']))
        {
            level = Some(l);
            i += 1;
            continue;
        }
        if KEY_WORD.is_match(t) {
            pending = Some(t);
            i += 1;
            continue;
        }
        return None;
    }
    if pending.is_some() || fields.is_empty() {
        return None;
    }
    Some(Parsed {
        level: level.unwrap_or(rules.structured),
        msg: Some(line.to_owned()),
        fields,
        errors,
        kind: LineKind::Colon,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudash_proto::FieldName;
    use claudash_proto::ingest::NonFinite;

    fn f(p: &Parsed, k: &str) -> Option<Scalar> {
        p.fields.get(&FieldName::new(k).unwrap()).cloned()
    }

    fn ok(s: &str) -> Parsed {
        parse(s, &LevelRules::default()).unwrap_or_else(|| panic!("not parsed: {s}"))
    }

    fn num(p: &Parsed, k: &str) -> f64 {
        match f(p, k) {
            Some(Scalar::Num(x)) => x,
            other => panic!("{k}: {other:?} in {p:?}"),
        }
    }

    #[test]
    fn tokens() {
        assert_eq!(tokenize("313/313 [==>..] - 2s, a|b [epoch 3/30]"), vec![
            "313/313", "[==>..]", "-", "2s", ",", "a", "|", "b", "[", "epoch", "3/30", "]"
        ]);
    }

    #[test]
    fn keras() {
        let line = "313/313 [==============================] - 2s 5ms/step - loss: 0.2100 - accuracy: 0.9100";
        let p = ok(line);
        assert_eq!((num(&p, "loss"), num(&p, "accuracy")), (0.21, 0.91));
        assert_eq!(p.fields.len(), 2);
        assert_eq!(p.msg.as_deref(), Some(line));
        assert_eq!((p.level, p.kind), (Level::Info, LineKind::Colon));
        let p = ok("  32/1875 [>.............................] - ETA: 2:35 - loss: 1.2000 - val_loss: nan");
        assert_eq!(num(&p, "loss"), 1.2);
        assert_eq!(f(&p, "val_loss"), Some(Scalar::NonFinite(NonFinite::NaN)));
        let p = ok("313/313 ━━━━━━━━━━━━━━━━━━━━ 2s 5ms/step - accuracy: 0.9100 - loss: 0.2100");
        assert_eq!(p.fields.len(), 2);
        let p = ok("Epoch 3/30");
        assert_eq!((num(&p, "epoch"), num(&p, "epoch_total")), (3.0, 30.0));
    }

    #[test]
    fn separators() {
        let p = ok("loss: 0.21, acc: 0.90");
        assert_eq!((num(&p, "loss"), num(&p, "acc")), (0.21, 0.9));
        let p = ok("train_loss: 0.21 | val_loss: 0.30");
        assert_eq!((num(&p, "train_loss"), num(&p, "val_loss")), (0.21, 0.3));
        let p = ok("loss: 0.21 acc: 91.5% lr=1e-4 val/loss: -inf");
        assert_eq!((num(&p, "acc"), num(&p, "lr")), (91.5, 1e-4));
        assert_eq!(f(&p, "val/loss"), Some(Scalar::NonFinite(NonFinite::NegInf)));
        let p = ok("epoch 1/9 | train loss: 0.5 | val acc: 0.8");
        assert_eq!((num(&p, "train_loss"), num(&p, "val_acc"), num(&p, "epoch")), (0.5, 0.8, 1.0));
    }

    #[test]
    fn progress_counters() {
        for (line, word, n, m) in [
            ("Epoch 3/30", "epoch", 3.0, 30.0),
            ("epoch 3 / 30", "epoch", 3.0, 30.0),
            ("Step 120/1000", "step", 120.0, 1000.0),
            ("[epoch 3/30]", "epoch", 3.0, 30.0),
            ("ITER 5/10:", "iter", 5.0, 10.0),
            ("Iteration [7/8]", "iteration", 7.0, 8.0),
            ("batch 2 / 4:", "batch", 2.0, 4.0),
        ] {
            let p = ok(line);
            assert_eq!((num(&p, word), num(&p, &format!("{word}_total"))), (n, m), "{line}");
            assert_eq!(p.fields.len(), 2, "{line}");
        }
        let p = ok("Epoch 3/30 - loss: 0.21");
        assert_eq!((num(&p, "epoch"), num(&p, "epoch_total"), num(&p, "loss")), (3.0, 30.0, 0.21));
        let p = ok("Epoch [1/5], Step [100/600], Loss: 0.2154");
        assert_eq!((num(&p, "epoch"), num(&p, "step_total"), num(&p, "Loss")), (1.0, 600.0, 0.2154));
    }

    #[test]
    fn levels() {
        assert_eq!(ok("WARNING: loss: nan").level, Level::Warn);
        assert_eq!(ok("[error] loss: 3").level, Level::Error);
        let p = ok("error: 0.3");
        assert_eq!((p.level, num(&p, "error")), (Level::Info, 0.3));
    }

    #[test]
    fn prose_stays_text() {
        for line in [
            "Error: file not found",
            "Note: using 4 GPUs",
            "Saving to: /tmp/x",
            "2026-11-23 10:00:00 INFO: started",
            "https://example.com/a/b",
            "see https://example.com:8080/x",
            "url: https://example.com",
            "12:34:56",
            "Time: 12:34:56",
            "INFO: started",
            "Total params: 1,234,567",
            "Loading checkpoint shards: 100%",
            "Downloaded 3/10",
            "Step 1: downloading data",
            "Epoch 3",
            "313/313 [====] - 2s 5ms/step",
            "cuda:0",
            "device: cuda:0",
            "loss:0.2",
            "train, loss: 0.2",
            "saving model with loss: 0.2",
            "loss: 0.2 done",
            "loss: True",
            "loss:",
            "ETA: soon - loss: 0.2",
            "a == b",
        ] {
            assert!(parse(line, &LevelRules::default()).is_none(), "{line}");
        }
    }
}
