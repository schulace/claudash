//! Text formatting for answers: short durations, clock times, numbers,
//! bytes and series values (ports of `web/src/lib/time.ts`, `values.ts` and
//! the display defaults in `views.ts`), plus dashboard links.

use claudash_proto::api::RunStatus;
use claudash_proto::rules::{Display, DurUnit, SeriesView};
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};

/// Milliseconds between two instants (`b − a`).
pub fn ms_between(a: Timestamp, b: Timestamp) -> f64 {
    (b.as_microsecond() - a.as_microsecond()) as f64 / 1000.0
}

pub fn ts_ms(t: Timestamp) -> f64 {
    t.as_microsecond() as f64 / 1000.0
}

pub fn ts_from_ms(ms: f64) -> Option<Timestamp> {
    if !ms.is_finite() {
        return None;
    }
    Timestamp::from_microsecond((ms * 1000.0) as i64).ok()
}

/// Coarse age: `12s`, `4m`, `2h 10m`, `3d 4h`.
pub fn age(ms: f64) -> String {
    if !ms.is_finite() {
        return "–".into();
    }
    let s = (ms.max(0.0) / 1000.0).floor() as u64;
    let (d, h, m) = (s / 86_400, (s % 86_400) / 3600, (s % 3600) / 60);
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{m}m")
    } else if s < 86_400 {
        if m == 0 { format!("{h}h") } else { format!("{h}h {m}m") }
    } else if h == 0 {
        format!("{d}d")
    } else {
        format!("{d}d {h}h")
    }
}

/// Coarse duration for ETAs: `~42 min`, `~3 h 10 min`, `<1 min` (`formatEta`).
pub fn eta(ms: f64) -> String {
    if !ms.is_finite() {
        return "–".into();
    }
    if ms < 60_000.0 {
        return "<1 min".into();
    }
    let min = (ms / 60_000.0).round() as u64;
    if min < 60 {
        return format!("~{min} min");
    }
    let (h, m) = (min / 60, min % 60);
    if h < 48 {
        if m > 0 { format!("~{h} h {m} min") } else { format!("~{h} h") }
    } else {
        format!("~{} d", (h as f64 / 24.0).round())
    }
}

/// Spread in the same coarse units: `±5 min`, `±1 h`, `±20s` (`formatSpread`).
pub fn spread(ms: f64) -> String {
    if !ms.is_finite() {
        return String::new();
    }
    if ms < 60_000.0 {
        return format!("±{}s", (ms / 1000.0).round().max(1.0));
    }
    let min = (ms / 60_000.0).round() as u64;
    if min < 90 { format!("±{min} min") } else { format!("±{} h", (min as f64 / 60.0).round()) }
}

/// Wall-clock time: `14:20` today, `Tue 14:20` within 6 days, else `Nov 24 14:20`.
pub fn clock(t: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    let z: Zoned = t.to_zoned(tz.clone());
    let n: Zoned = now.to_zoned(tz.clone());
    if z.date() == n.date() {
        z.strftime("%H:%M").to_string()
    } else if ms_between(t, now).abs() < 6.0 * 86_400_000.0 {
        z.strftime("%a %H:%M").to_string()
    } else {
        z.strftime("%b %-d %H:%M").to_string()
    }
}

/// RFC 3339 in UTC with second precision, for structured content.
pub fn rfc3339(t: Timestamp) -> String {
    t.round(jiff::Unit::Second).map(|t| t.to_string()).unwrap_or_else(|_| t.to_string())
}

fn group_thousands(n: i64) -> String {
    let s = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

fn trim_zeros(s: &str) -> String {
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_owned() } else { s.to_owned() }
}

/// Compact number: 4 significant digits, thousands separators for integers,
/// exponents for big and tiny values (`formatNumber`).
pub fn number(x: f64) -> String {
    number_digits(x, 4)
}

pub fn number_digits(x: f64, digits: i32) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x == f64::INFINITY {
        return "∞".into();
    }
    if x == f64::NEG_INFINITY {
        return "-∞".into();
    }
    if x == 0.0 {
        return "0".into();
    }
    let a = x.abs();
    if x.fract() == 0.0 && a < 1e9 {
        return group_thousands(x as i64);
    }
    if !(1e-3..1e9).contains(&a) {
        let s = format!("{:.*e}", (digits - 1).max(0) as usize, x);
        let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
        return format!("{}e{}", trim_zeros(m), e);
    }
    let mag = a.log10().floor() as i32;
    let decimals = (digits - 1 - mag).max(0) as usize;
    trim_zeros(&format!("{x:.decimals$}"))
}

/// `6.9 GiB` (`formatBytes`).
pub fn bytes(x: f64) -> String {
    if !x.is_finite() {
        return number(x);
    }
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = x.abs();
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    let s = if i == 0 {
        format!("{}", v.round())
    } else if v < 10.0 {
        format!("{v:.2}")
    } else if v < 100.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.0}")
    };
    format!("{}{} {}", if x < 0.0 { "-" } else { "" }, s, UNITS[i])
}

/// Short duration: `850ms`, `12s`, `4m 05s`, `2h 10m` (`formatDuration`).
pub fn duration_ms(ms: f64) -> String {
    if !ms.is_finite() {
        return "–".into();
    }
    let a = ms.abs();
    let out = if a < 1000.0 {
        format!("{}ms", a.round())
    } else if a < 60_000.0 {
        if a < 10_000.0 { format!("{:.1}s", a / 1000.0) } else { format!("{}s", (a / 1000.0).round()) }
    } else if a < 3_600_000.0 {
        format!("{}m {:02}s", (a / 60_000.0).floor(), ((a % 60_000.0) / 1000.0).floor())
    } else if a < 86_400_000.0 {
        format!("{}h {:02}m", (a / 3_600_000.0).floor(), ((a % 3_600_000.0) / 60_000.0).floor())
    } else {
        format!("{}d {}h", (a / 86_400_000.0).floor(), ((a % 86_400_000.0) / 3_600_000.0).floor())
    };
    if ms < 0.0 { format!("-{out}") } else { out }
}

/// Default display by series name when no view says otherwise
/// (`defaultDisplay` in `views.ts`).
pub fn default_display(name: &str) -> Option<SeriesView> {
    let sv = |display: Display, unit: Option<&str>| SeriesView { display, unit: unit.map(str::to_owned), ..Default::default() };
    let segs: Vec<&str> = name.split(['.', '_']).collect();
    if name.ends_with("_bytes_per_s") {
        Some(sv(Display::Bytes, Some("/s")))
    } else if name.ends_with("_bytes") {
        Some(sv(Display::Bytes, None))
    } else if name.ends_with("_cores") || name.ends_with("_cores_total") {
        Some(sv(Display::Number, Some("cores")))
    } else if name == "util" || name.ends_with(".util") {
        Some(sv(Display::Percent, None))
    } else if name.ends_with("_per_s") {
        Some(sv(Display::Number, Some("/s")))
    } else if segs.iter().any(|s| matches!(*s, "bytes" | "mem" | "memory" | "rss" | "vram")) {
        Some(sv(Display::Bytes, None))
    } else {
        None
    }
}

/// A value through its series view (scale, then display, then unit).
pub fn value(x: f64, sv: Option<&SeriesView>) -> String {
    let x = match sv.and_then(|s| s.scale) {
        Some(k) => x * k,
        None => x,
    };
    if !x.is_finite() {
        return number(x);
    }
    let unit = match sv.and_then(|s| s.unit.as_deref()) {
        Some(u) if u.starts_with('/') => u.to_owned(),
        Some(u) => format!(" {u}"),
        None => String::new(),
    };
    match sv.map(|s| s.display).unwrap_or_default() {
        Display::Number => format!("{}{unit}", number(x)),
        Display::Bytes => format!("{}{unit}", bytes(x)),
        Display::Percent => format!("{}%", number_digits(x * 100.0, 3)),
        Display::Duration { unit: u } => duration_ms(match u {
            DurUnit::Ns => x / 1e6,
            DurUnit::Us => x / 1e3,
            DurUnit::Ms => x,
            DurUnit::S => x * 1e3,
        }),
        Display::Timestamp { .. } => number(x),
    }
}

pub fn status_label(s: RunStatus) -> &'static str {
    match s {
        RunStatus::Running => "running",
        RunStatus::Idle => "idle",
        RunStatus::NeedsInput => "needs input",
        RunStatus::Error => "error",
        RunStatus::Done => "done",
        RunStatus::Silent => "silent",
        RunStatus::Lost => "lost",
        RunStatus::Waiting => "waiting",
        RunStatus::Queued => "queued for a lock",
    }
}

/// Cut to `max` characters with an ellipsis; newlines become `⏎`.
pub fn truncate(s: &str, max: usize) -> String {
    let flat: String = s.trim().chars().map(|c| if c == '\n' { '⏎' } else if c.is_control() { ' ' } else { c }).collect();
    if flat.chars().count() <= max {
        flat
    } else {
        let mut out: String = flat.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// `1 line`, `3 lines`.
pub fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// "+N more" suffix line, or nothing.
pub fn more(n: usize) -> String {
    if n > 0 { format!("+{n} more") } else { String::new() }
}

// ------------------------------------------------------------ links

fn encode_query_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/:@".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Dashboard links (`web/src`: `/?project=&under=`, `/run?r=`,
/// `/logs?project=&run=&children=1&level=&q=`, `/resources`, `/alerts`).
#[derive(Debug, Clone)]
pub struct Links {
    pub base: String,
}

impl Links {
    pub fn new(base: &str) -> Self {
        Self { base: base.trim_end_matches('/').to_owned() }
    }

    pub fn page(&self, path: &str, params: &[(&str, Option<&str>)]) -> String {
        let q: Vec<String> =
            params.iter().filter_map(|(k, v)| v.filter(|v| !v.is_empty()).map(|v| format!("{k}={}", encode_query_value(v)))).collect();
        if q.is_empty() { format!("{}{path}", self.base) } else { format!("{}{path}?{}", self.base, q.join("&")) }
    }

    pub fn overview(&self, project: Option<&str>) -> String {
        self.page("/", &[("project", project)])
    }

    pub fn focus(&self, project: Option<&str>, under: &str) -> String {
        self.page("/", &[("project", project), ("under", Some(under))])
    }

    pub fn run(&self, run: &str) -> String {
        self.page("/run", &[("r", Some(run))])
    }

    pub fn logs(&self, project: Option<&str>, run: Option<&str>, level: Option<&str>, text: Option<&str>) -> String {
        let children = run.map(|_| "1");
        self.page("/logs", &[("project", project), ("run", run), ("children", children), ("level", level), ("q", text)])
    }

    pub fn resources(&self) -> String {
        self.page("/resources", &[])
    }

    pub fn alerts(&self) -> String {
        self.page("/alerts", &[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_like_the_browser() {
        assert_eq!(number(1234.0), "1,234");
        assert_eq!(number(0.31416), "0.3142");
        assert_eq!(number(12.5), "12.5");
        assert_eq!(number(0.0001234), "1.234e-4");
        assert_eq!(number(-1_000_000.0), "-1,000,000");
        assert_eq!(bytes(6.9 * 1024.0 * 1024.0 * 1024.0), "6.90 GiB");
        assert_eq!(bytes(512.0), "512 B");
    }

    #[test]
    fn durations() {
        assert_eq!(age(4.0 * 60_000.0 + 5_000.0), "4m");
        assert_eq!(age(2.0 * 3_600_000.0), "2h");
        assert_eq!(age(26.0 * 3_600_000.0), "1d 2h");
        assert_eq!(eta(17.0 * 60_000.0), "~17 min");
        assert_eq!(eta(190.0 * 60_000.0), "~3 h 10 min");
        assert_eq!(spread(3.0 * 60_000.0), "±3 min");
        assert_eq!(spread(20_000.0), "±20s");
    }

    #[test]
    fn displays() {
        assert_eq!(value(1.8, default_display("proc.cpu_cores").as_ref()), "1.8 cores");
        assert_eq!(value(0.87, default_display("gpu.0.util").as_ref()), "87%");
        assert_eq!(value(3.0 * 1024.0 * 1024.0, default_display("proc.write_bytes_per_s").as_ref()), "3.00 MiB/s");
    }

    #[test]
    fn links() {
        let l = Links::new("http://pc:7700/");
        assert_eq!(l.overview(Some("github.com/you/claudash")), "http://pc:7700/?project=github.com/you/claudash");
        assert_eq!(l.run("claude-code/8c1e"), "http://pc:7700/run?r=claude-code/8c1e");
        assert_eq!(l.logs(None, Some("a/b c"), Some("warn"), Some("x&y")), "http://pc:7700/logs?run=a/b%20c&children=1&level=warn&q=x%26y");
        assert_eq!(l.overview(None), "http://pc:7700/");
    }
}
