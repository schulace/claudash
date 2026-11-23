//! tqdm progress bars:
//! `train:  45%|████▌     | 450/1000 [00:10<00:12, 42.1it/s, loss=0.3]` →
//! `train.n = 450`, `train.total = 1000`, `train.rate = 42.1`, `loss = 0.3`.
//! Also the no-total form `train: 450it [00:10, 42.1it/s]`, `s/it` rates
//! (inverted) and unit-scaled numbers (`1.2k`). Level `trace`.

use super::{Fields, LineKind, Parsed, insert_field, typed_value};
use claudash_proto::ingest::{Level, Scalar};
use regex::Regex;
use std::sync::LazyLock;

static BAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\s*(?:(?P<desc>.*?):\s*)??(?P<pct>\d{1,3})%\|[^|]*\|\s*(?P<n>[0-9.]+[kMGTPEZY]?)(?:/(?P<total>[0-9.]+[kMGTPEZY]?|\?))?\s*\[(?P<inside>[^\]]*)\]\s*$",
    )
    .unwrap()
});
static NO_TOTAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:(?P<desc>.*?):\s*)??(?P<n>[0-9.]+[kMGTPEZY]?)(?P<unit>[A-Za-z]+)\s+\[(?P<inside>[^\]<]*)\]\s*$")
        .unwrap()
});
static RATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?P<v>[0-9.]+)(?P<scale>[kMGTPEZY]?)(?P<unit>[A-Za-z]*)/(?P<per>[A-Za-z]+)$").unwrap());

fn scale(suffix: &str) -> f64 {
    match suffix {
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "P" => 1e15,
        "E" => 1e18,
        "Z" => 1e21,
        "Y" => 1e24,
        _ => 1.0,
    }
}

/// `450`, `1.2k` → a number.
fn scaled_number(s: &str) -> Option<f64> {
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let (num, suffix) = s.split_at(split);
    num.parse::<f64>().ok().map(|v| v * scale(suffix))
}

/// `42.1it/s` → 42.1, `1.25s/it` → 0.8, `?it/s` → None.
fn rate(s: &str) -> Option<f64> {
    let c = RATE.captures(s.trim())?;
    let v: f64 = c["v"].parse().ok()?;
    let v = v * scale(&c["scale"]);
    if &c["unit"] == "s" {
        (v > 0.0).then(|| 1.0 / v)
    } else if &c["per"] == "s" {
        Some(v)
    } else {
        None
    }
}

fn bar_name(desc: Option<&str>) -> String {
    let d = desc.map(str::trim).unwrap_or("");
    if d.is_empty() {
        return "progress".into();
    }
    d.split_whitespace().collect::<Vec<_>>().join("_")
}

/// Fields from the bracket: `00:10<00:12, 42.1it/s, loss=0.3`.
fn inside(name: &str, text: &str, fields: &mut Fields, errors: &mut Vec<String>) {
    for (i, part) in text.split(',').map(str::trim).enumerate() {
        if i == 0 {
            continue; // elapsed<remaining
        }
        if let Some((k, v)) = part.split_once('=') {
            insert_field(fields, errors, k.trim(), typed_value(v.trim()));
        } else if let Some(r) = rate(part) {
            insert_field(fields, errors, &format!("{name}.rate"), Scalar::Num(r));
        }
    }
}

pub fn is_tqdm(line: &str) -> bool {
    BAR.is_match(line) || NO_TOTAL.is_match(line)
}

pub fn parse(line: &str) -> Option<Parsed> {
    let mut fields = Fields::new();
    let mut errors = Vec::new();
    if let Some(c) = BAR.captures(line) {
        let name = bar_name(c.name("desc").map(|m| m.as_str()));
        if let Some(n) = scaled_number(&c["n"]) {
            insert_field(&mut fields, &mut errors, &format!("{name}.n"), Scalar::Num(n));
        }
        if let Some(t) = c.name("total").and_then(|m| scaled_number(m.as_str())) {
            insert_field(&mut fields, &mut errors, &format!("{name}.total"), Scalar::Num(t));
        }
        inside(&name, &c["inside"], &mut fields, &mut errors);
    } else {
        let c = NO_TOTAL.captures(line)?;
        let name = bar_name(c.name("desc").map(|m| m.as_str()));
        if let Some(n) = scaled_number(&c["n"]) {
            insert_field(&mut fields, &mut errors, &format!("{name}.n"), Scalar::Num(n));
        }
        inside(&name, &c["inside"], &mut fields, &mut errors);
    }
    Some(Parsed { level: Level::Trace, msg: None, fields, errors, kind: LineKind::Tqdm })
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudash_proto::FieldName;

    fn f(p: &Parsed, k: &str) -> Option<Scalar> {
        p.fields.get(&FieldName::new(k).unwrap()).cloned()
    }

    #[test]
    fn standard_bar() {
        let p = parse("train:  45%|████▌     | 450/1000 [00:10<00:12, 42.1it/s]").unwrap();
        assert_eq!(f(&p, "train.n"), Some(Scalar::Num(450.0)));
        assert_eq!(f(&p, "train.total"), Some(Scalar::Num(1000.0)));
        assert_eq!(f(&p, "train.rate"), Some(Scalar::Num(42.1)));
        assert_eq!(p.level, Level::Trace);
        assert_eq!(p.fields.len(), 3);
    }

    #[test]
    fn variants() {
        let p = parse("100%|██████████| 10/10 [00:01<00:00,  9.83it/s]").unwrap();
        assert_eq!(f(&p, "progress.n"), Some(Scalar::Num(10.0)));
        let p = parse("Epoch 3:  12%|█▏        | 12/100 [00:30<03:40,  2.50s/it, loss=0.31, acc=0.9]").unwrap();
        assert_eq!(f(&p, "Epoch_3.n"), Some(Scalar::Num(12.0)));
        assert_eq!(f(&p, "Epoch_3.rate"), Some(Scalar::Num(0.4)));
        assert_eq!(f(&p, "loss"), Some(Scalar::Num(0.31)));
        assert_eq!(f(&p, "acc"), Some(Scalar::Num(0.9)));
        let p = parse("dl: 3%|▎ | 1.2k/40.0k [00:01<00:30, 1.20kit/s]").unwrap();
        assert_eq!(f(&p, "dl.n"), Some(Scalar::Num(1200.0)));
        assert_eq!(f(&p, "dl.total"), Some(Scalar::Num(40000.0)));
        assert_eq!(f(&p, "dl.rate"), Some(Scalar::Num(1200.0)));
        let p = parse("a:b:  50%|#####     | 5/10 [00:01<00:01, ?it/s]").unwrap();
        assert_eq!(f(&p, "a:b.n"), Some(Scalar::Num(5.0)));
        assert_eq!(f(&p, "a:b.rate"), None);
        let p = parse("train: 450it [00:10, 42.1it/s]").unwrap();
        assert_eq!(f(&p, "train.n"), Some(Scalar::Num(450.0)));
        assert_eq!(f(&p, "train.total"), None);
        assert_eq!(f(&p, "train.rate"), Some(Scalar::Num(42.1)));
        let p = parse("  0%|          | 0/5 [00:00<?, ?it/s]").unwrap();
        assert_eq!(f(&p, "progress.n"), Some(Scalar::Num(0.0)));
        assert_eq!(f(&p, "progress.total"), Some(Scalar::Num(5.0)));
    }

    #[test]
    fn not_tqdm() {
        assert!(parse("step=1 loss=2").is_none());
        assert!(parse("50% done").is_none());
        assert!(parse("hello [world]").is_none());
        assert!(!is_tqdm("ERROR 3 [x]"));
    }
}
