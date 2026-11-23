//! File watching (design §6.2): globs (new files are picked up), the
//! `notify` crate plus polling (for network filesystems and Docker bind
//! mounts), and a cursor per file: identity (a hash of the first 256 bytes,
//! plus the creation time where the OS has one), byte offset and
//! partial-line buffer. Cursors are saved atomically after the lines they
//! cover are in the durable spool. Rotation (new identity) and truncation
//! (file shorter than the offset) start the file over from the beginning.

use crate::config::{StartAt, WatchConfig, expand_home};
use crate::ident;
use crate::input::{ErrorReporter, Input, InputSpec, REPORT_EVERY};
use crate::level::LevelRules;
use crate::parse::lines::Partial;
use crate::parse::ParseOpts;
use crate::ship::{Pipeline, is_stopped, wait_stop};
use crate::spool::write_atomic;
use anyhow::Context;
use crate::project::{Project, detect_cached};
use claudash_proto::ingest::{Body, Level, Message, RunMeta, StreamKind};
use claudash_proto::RunRef;
use notify::{RecursiveMode, Watcher};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::sync::{mpsc, watch};

pub const HEAD_LEN: u64 = 256;
/// Read at most this much of one file per pass, so one huge file can't
/// starve the others.
const READ_CHUNK: u64 = 4 << 20;
const TICK: Duration = Duration::from_millis(250);

/// A resolved `[[watch]]` entry.
#[derive(Debug, Clone)]
pub struct WatchSpec {
    pub pattern: String,
    pub source: String,
    pub run: String,
    pub owner: Option<RunRef>,
    pub opts: ParseOpts,
    pub allow_override: bool,
    pub start: StartAt,
    /// `None`: detect from each file's directory; `Some("")`: no project;
    /// `Some(id)`: this project.
    pub project: Option<String>,
}

impl WatchSpec {
    pub fn from_config(c: &WatchConfig, owner: Option<RunRef>) -> anyhow::Result<Self> {
        let extract = c
            .extract
            .iter()
            .map(|e| Regex::new(&e.regex).with_context(|| format!("bad extract regex {:?}", e.regex)))
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(Self {
            pattern: normalize_pattern(&c.path),
            source: c.source.clone(),
            run: c.run.clone().unwrap_or_else(|| "{stem}".into()),
            owner,
            opts: ParseOpts { format: c.format, levels: LevelRules::from_config(&c.level)?, extract },
            allow_override: c.allow_override,
            start: c.start,
            project: c.project.clone(),
        })
    }
}

/// `~` expanded, `\` → `/` on Windows (glob syntax uses `/`).
pub fn normalize_pattern(p: &str) -> String {
    let s = expand_home(p).to_string_lossy().into_owned();
    if cfg!(windows) { s.replace('\\', "/") } else { s }
}

fn has_glob(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

/// The directory to watch for a pattern, and whether recursively.
pub fn watch_base(pattern: &str) -> (PathBuf, RecursiveMode) {
    let parts: Vec<&str> = pattern.split('/').collect();
    let first_glob = parts.iter().position(|p| has_glob(p));
    match first_glob {
        None => {
            let p = Path::new(pattern);
            (p.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(".")), RecursiveMode::NonRecursive)
        }
        Some(i) => {
            let base = parts[..i].join("/");
            let base = if base.is_empty() { if pattern.starts_with('/') { "/".into() } else { ".".into() } } else { base };
            let rest = parts.len() - i;
            let mode = if rest > 1 { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
            (PathBuf::from(base), mode)
        }
    }
}

/// `{stem} {file} {parent_dir} {date} {host}`.
pub fn render(template: &str, path: &Path, date: &str, host: &str) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let file = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let parent = path.parent().and_then(Path::file_name).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    template.replace("{stem}", &stem).replace("{file}", &file).replace("{parent_dir}", &parent).replace("{date}", date).replace("{host}", host)
}

/// FNV-1a, stable across versions and platforms.
pub fn fnv1a(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &x in b {
        h ^= x as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    pub head_hash: u64,
    pub head_len: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_ms: Option<u64>,
    pub offset: u64,
    #[serde(default)]
    pub partial: Partial,
    /// The run this file's lines go to, fixed when the file was first seen.
    pub run: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    Same,
    /// Shorter than the offset.
    Truncated,
    /// Different first bytes or creation time: a new file at this path.
    Replaced,
}

fn created_ms(meta: &fs::Metadata) -> Option<u64> {
    meta.created().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64)
}

fn read_head(f: &mut File, len: u64) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len.min(HEAD_LEN) as usize];
    f.seek(SeekFrom::Start(0))?;
    f.read_exact(&mut buf)?;
    Ok(buf)
}

impl Cursor {
    pub fn new(f: &mut File, meta: &fs::Metadata, offset: u64, run: String) -> std::io::Result<Self> {
        let head = read_head(f, meta.len())?;
        Ok(Self { head_hash: fnv1a(&head), head_len: head.len() as u64, created_ms: created_ms(meta), offset, partial: Partial::default(), run })
    }

    /// Compares the file with the cursor, and extends a short head hash
    /// once the file has grown.
    pub fn check(&mut self, f: &mut File, meta: &fs::Metadata) -> std::io::Result<Change> {
        let len = meta.len();
        if len < self.offset || len < self.head_len {
            return Ok(Change::Truncated);
        }
        if let (Some(a), Some(b)) = (self.created_ms, created_ms(meta))
            && a != b
        {
            return Ok(Change::Replaced);
        }
        let mut head = vec![0u8; self.head_len as usize];
        f.seek(SeekFrom::Start(0))?;
        f.read_exact(&mut head)?;
        if fnv1a(&head) != self.head_hash {
            return Ok(Change::Replaced);
        }
        if self.head_len < HEAD_LEN && len > self.head_len {
            let longer = read_head(f, len)?;
            self.head_hash = fnv1a(&longer);
            self.head_len = longer.len() as u64;
        }
        Ok(Change::Same)
    }
}

/// All cursors, saved as one JSON file (atomically, previous copy kept as `.bak`).
#[derive(Debug)]
pub struct CursorStore {
    path: PathBuf,
    pub map: BTreeMap<String, Cursor>,
    dirty: bool,
}

impl CursorStore {
    pub fn load(path: &Path) -> Self {
        let read = |p: &Path| fs::read(p).ok().and_then(|b| serde_json::from_slice::<BTreeMap<String, Cursor>>(&b).ok());
        let map = read(path).or_else(|| read(&path.with_extension("json.bak"))).unwrap_or_default();
        Self { path: path.to_owned(), map, dirty: false }
    }

    pub fn set(&mut self, key: &str, c: Cursor) {
        if self.map.get(key) != Some(&c) {
            self.map.insert(key.to_owned(), c);
            self.dirty = true;
        }
    }

    pub fn remove(&mut self, key: &str) {
        if self.map.remove(key).is_some() {
            self.dirty = true;
        }
    }

    pub fn save(&mut self) -> anyhow::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        if let Some(d) = self.path.parent() {
            fs::create_dir_all(d)?;
        }
        if self.path.exists() {
            let _ = fs::copy(&self.path, self.path.with_extension("json.bak"));
        }
        write_atomic(&self.path, &serde_json::to_vec_pretty(&self.map)?)?;
        self.dirty = false;
        Ok(())
    }
}

struct Tracked {
    spec: usize,
    input: Input,
    cursor: Cursor,
}

pub struct FileWatcher {
    specs: Vec<WatchSpec>,
    files: BTreeMap<PathBuf, Tracked>,
    pub cursors: CursorStore,
    errors: Arc<ErrorReporter>,
    host: String,
}

fn key(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

impl FileWatcher {
    pub fn new(specs: Vec<WatchSpec>, cursor_path: &Path, errors: Arc<ErrorReporter>) -> Self {
        Self { specs, files: BTreeMap::new(), cursors: CursorStore::load(cursor_path), errors, host: ident::host() }
    }

    pub fn specs(&self) -> &[WatchSpec] {
        &self.specs
    }

    fn input_for(&self, spec: usize, path: &Path, run: &str, partial: Partial) -> Input {
        let s = &self.specs[spec];
        let run: RunRef = run.parse().unwrap_or_else(|_| ident::run_ref(&s.source, "file"));
        Input::with_partial(
            InputSpec {
                name: path.display().to_string(),
                run,
                owner: s.owner.clone(),
                stream: Some(StreamKind::File),
                opts: s.opts.clone(),
                allow_override: s.allow_override,
            },
            partial,
        )
    }

    fn start_file(&mut self, spec: usize, path: &Path, out: &mut Vec<Message>) -> anyhow::Result<()> {
        let mut f = File::open(path)?;
        let meta = f.metadata()?;
        if !meta.is_file() {
            return Ok(());
        }
        let k = key(path);
        let cursor = match self.cursors.map.get(&k) {
            Some(c) => c.clone(),
            None => {
                let s = &self.specs[spec];
                let date = jiff::Zoned::now().strftime("%Y-%m-%d").to_string();
                let source = ident::sanitize_source(&render(&s.source, path, &date, &self.host));
                let name = render(&s.run, path, &date, &self.host);
                let run = ident::run_ref(&source, &name).to_string();
                let offset = if s.start == StartAt::End { meta.len() } else { 0 };
                Cursor::new(&mut f, &meta, offset, run)?
            }
        };
        let input = self.input_for(spec, path, &cursor.run, cursor.partial.clone());
        if let Some(m) = self.project_meta(spec, path, &input.spec.run) {
            out.push(m);
        }
        self.files.insert(path.to_owned(), Tracked { spec, input, cursor });
        Ok(())
    }

    /// `run` meta with the project of a newly tracked file, if it has one.
    fn project_meta(&self, spec: usize, path: &Path, run: &RunRef) -> Option<Message> {
        let s = &self.specs[spec];
        let project = match s.project.as_deref() {
            Some("") => return None,
            Some(id) => Project::fixed(id),
            None => detect_cached(path.parent()?)?,
        };
        let meta = RunMeta { title: None, attrs: project.attrs(), expect: None, silent_after: None };
        Some(ident::message(run.clone(), s.owner.clone(), Level::Info, Body::Run(meta)))
    }

    /// Re-expands the globs: starts new files, forgets vanished ones.
    pub fn rescan(&mut self, out: &mut Vec<Message>) {
        let mut seen = HashSet::new();
        for i in 0..self.specs.len() {
            let paths: Vec<PathBuf> = match glob::glob(&self.specs[i].pattern) {
                Ok(g) => g.filter_map(Result::ok).collect(),
                Err(e) => {
                    tracing::warn!("bad watch pattern {:?}: {e}", self.specs[i].pattern);
                    continue;
                }
            };
            for p in paths {
                if !seen.insert(p.clone()) {
                    continue; // an earlier pattern has it
                }
                if !self.files.contains_key(&p)
                    && let Err(e) = self.start_file(i, &p, out)
                {
                    tracing::debug!("can't open {}: {e}", p.display());
                }
            }
        }
        let gone: Vec<PathBuf> = self.files.keys().filter(|p| !seen.contains(*p)).cloned().collect();
        for p in gone {
            if let Some(mut t) = self.files.remove(&p) {
                t.input.flush_held(out);
            }
            self.cursors.remove(&key(&p));
        }
    }

    /// Reads whatever is new in every tracked file.
    pub fn read_all(&mut self, out: &mut Vec<Message>) {
        let now = Instant::now();
        let paths: Vec<PathBuf> = self.files.keys().cloned().collect();
        for p in paths {
            if let Err(e) = self.read_file(&p, now, out) {
                tracing::debug!("reading {}: {e}", p.display());
            }
        }
    }

    fn read_file(&mut self, path: &Path, now: Instant, out: &mut Vec<Message>) -> std::io::Result<()> {
        let mut f = File::open(path)?;
        let meta = f.metadata()?;
        let change = {
            let t = self.files.get_mut(path).expect("tracked");
            t.cursor.check(&mut f, &meta)?
        };
        if change != Change::Same {
            tracing::info!(path = %path.display(), ?change, "file rotated or truncated; reading it from the start");
            let (spec, run) = {
                let t = self.files.get_mut(path).expect("tracked");
                t.input.finish(now, &self.errors, out);
                (t.spec, t.cursor.run.clone())
            };
            let cursor = Cursor::new(&mut f, &meta, 0, run.clone())?;
            let input = self.input_for(spec, path, &run, Partial::default());
            self.files.insert(path.to_owned(), Tracked { spec, input, cursor });
        }
        let t = self.files.get_mut(path).expect("tracked");
        let len = meta.len();
        if len > t.cursor.offset {
            let n = (len - t.cursor.offset).min(READ_CHUNK);
            let mut buf = vec![0u8; n as usize];
            f.seek(SeekFrom::Start(t.cursor.offset))?;
            f.read_exact(&mut buf)?;
            t.input.feed(&buf, now, &self.errors, out);
            t.cursor.offset += n;
        }
        t.input.tick(now, out);
        Ok(())
    }

    /// Sends held `\r` updates whose window has passed.
    pub fn tick(&mut self, out: &mut Vec<Message>) {
        let now = Instant::now();
        for t in self.files.values_mut() {
            t.input.tick(now, out);
        }
    }

    /// Copies the in-memory cursors to the store (call once their lines are in the spool).
    pub fn commit_cursors(&mut self) -> anyhow::Result<()> {
        let updates: Vec<(String, Cursor)> = self
            .files
            .iter()
            .map(|(p, t)| {
                let mut c = t.cursor.clone();
                c.partial = t.input.partial().clone();
                (key(p), c)
            })
            .collect();
        for (k, c) in updates {
            self.cursors.set(&k, c);
        }
        self.cursors.save()
    }

    pub fn tracked(&self) -> Vec<PathBuf> {
        self.files.keys().cloned().collect()
    }
}

/// Watches until `stop`: reads on file events and every `poll`, flushes
/// to the spool, then saves cursors.
pub async fn run_watcher(mut fw: FileWatcher, pipeline: Pipeline, poll: Duration, mut stop: watch::Receiver<bool>) -> anyhow::Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel::<()>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok() {
            let _ = tx.send(());
        }
    })
    .ok();
    if watcher.is_none() {
        tracing::warn!("file notifications unavailable; polling only");
    }
    let mut watched: BTreeSet<PathBuf> = BTreeSet::new();
    let mut last_poll: Option<Instant> = None;
    let mut last_report = Instant::now();
    loop {
        let poll_due = last_poll.is_none_or(|t| t.elapsed() >= poll);
        let mut out = Vec::new();
        if poll_due {
            last_poll = Some(Instant::now());
            if let Some(w) = watcher.as_mut() {
                for s in fw.specs() {
                    let (base, mode) = watch_base(&s.pattern);
                    if !watched.contains(&base) && base.is_dir() && w.watch(&base, mode).is_ok() {
                        watched.insert(base);
                    }
                }
            }
            fw.rescan(&mut out);
        }
        fw.read_all(&mut out);
        if last_report.elapsed() >= REPORT_EVERY {
            last_report = Instant::now();
            out.extend(fw.errors.report());
        }
        let had = !out.is_empty();
        pipeline.push_all(out);
        if had || poll_due {
            pipeline.flush()?;
            fw.commit_cursors()?;
        }
        if is_stopped(&stop) {
            return Ok(());
        }
        let wait = TICK.min(poll);
        tokio::select! {
            _ = rx.recv() => {
                // Let a burst of events settle.
                tokio::time::sleep(Duration::from_millis(20)).await;
                while rx.try_recv().is_ok() {}
            }
            _ = tokio::time::sleep(wait) => {}
            _ = wait_stop(&mut stop) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudash_proto::ingest::{Body, Message};
    use std::io::Write;

    fn spec(pattern: &str) -> WatchSpec {
        WatchSpec {
            pattern: normalize_pattern(pattern),
            source: "train".into(),
            run: "{parent_dir}-{stem}".into(),
            owner: None,
            opts: ParseOpts::default(),
            allow_override: false,
            start: StartAt::Beginning,
            project: None,
        }
    }

    fn msgs_text(out: &[Message]) -> Vec<String> {
        out.iter()
            .map(|m| match &m.body {
                Body::Record(r) => r.msg.clone().unwrap_or_else(|| format!("{:?}", r.fields.keys().collect::<Vec<_>>())),
                _ => String::new(),
            })
            .collect()
    }

    fn append(p: &Path, s: &str) {
        let mut f = fs::OpenOptions::new().create(true).append(true).open(p).unwrap();
        f.write_all(s.as_bytes()).unwrap();
    }

    #[test]
    fn templates_and_bases() {
        let p = Path::new("/runs/seg-a/metrics.log");
        assert_eq!(render("{parent_dir}/{stem}/{file}@{host} {date}", p, "2026-11-23", "pc"), "seg-a/metrics/metrics.log@pc 2026-11-23");
        assert_eq!(watch_base("/runs/*/metrics.log"), (PathBuf::from("/runs"), RecursiveMode::Recursive));
        assert_eq!(watch_base("/runs/*.log"), (PathBuf::from("/runs"), RecursiveMode::NonRecursive));
        assert_eq!(watch_base("/runs/a.log"), (PathBuf::from("/runs"), RecursiveMode::NonRecursive));
        assert_eq!(watch_base("*.log").0, PathBuf::from("."));
        assert_ne!(fnv1a(b"a"), fnv1a(b"b"));
    }

    #[test]
    fn follows_appends_partial_lines_and_new_files() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("seg-a");
        fs::create_dir(&dir).unwrap();
        let log = dir.join("m.log");
        append(&log, "one\ntw");
        let pattern = format!("{}/*/*.log", d.path().display());
        let cursors = d.path().join("cursors.json");
        let mut fw = FileWatcher::new(vec![spec(&pattern)], &cursors, Arc::new(ErrorReporter::new()));
        let mut out = Vec::new();
        fw.rescan(&mut out);
        fw.read_all(&mut out);
        assert_eq!(msgs_text(&out), vec!["one"]);
        assert_eq!(out[0].run.to_string(), "train/seg-a-m");
        append(&log, "o\nthree\n");
        out.clear();
        fw.read_all(&mut out);
        assert_eq!(msgs_text(&out), vec!["two", "three"]);
        // a new file matching the glob
        let dir2 = d.path().join("seg-b");
        fs::create_dir(&dir2).unwrap();
        append(&dir2.join("m.log"), "b1\n");
        out.clear();
        fw.rescan(&mut out);
        fw.read_all(&mut out);
        assert_eq!(msgs_text(&out), vec!["b1"]);
        assert_eq!(out[0].run.to_string(), "train/seg-b-m");
        // cursors survive a restart, partial line included
        append(&log, "fo");
        out.clear();
        fw.read_all(&mut out);
        assert!(out.is_empty());
        fw.commit_cursors().unwrap();
        let mut fw2 = FileWatcher::new(vec![spec(&pattern)], &cursors, Arc::new(ErrorReporter::new()));
        append(&log, "ur\n");
        out.clear();
        fw2.rescan(&mut out);
        fw2.read_all(&mut out);
        assert_eq!(msgs_text(&out), vec!["four"]);
    }

    #[test]
    fn truncation_and_rotation() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("app.log");
        append(&log, &format!("{}\nline2\n", "h".repeat(300)));
        let mut fw = FileWatcher::new(vec![spec(&log.display().to_string())], &d.path().join("c.json"), Arc::new(ErrorReporter::new()));
        let mut out = Vec::new();
        fw.rescan(&mut out);
        fw.read_all(&mut out);
        assert_eq!(out.len(), 2);
        // truncate (copytruncate-style) and write less than before
        fs::write(&log, "new1\n").unwrap();
        out.clear();
        fw.read_all(&mut out);
        assert_eq!(msgs_text(&out), vec!["new1"]);
        // replace with a different file that is longer than the offset
        fs::remove_file(&log).unwrap();
        append(&log, "different start of file\nx\ny\nz\n");
        out.clear();
        fw.read_all(&mut out);
        assert_eq!(msgs_text(&out), vec!["different start of file", "x", "y", "z"]);
        // the run stays the same across rotation
        assert!(out.iter().all(|m| m.run.to_string() == "train/-app" || m.run.source.as_str() == "train"));
    }

    #[test]
    fn project_per_watch() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join(".git")).unwrap();
        fs::write(d.path().join(".git").join("config"), "[remote \"origin\"]\n\turl = https://github.com/a/detected\n").unwrap();
        let log = d.path().join("x.log");
        append(&log, "hi\n");
        let projects = |setting: Option<&str>| {
            let mut s = spec(&log.display().to_string());
            s.project = setting.map(str::to_owned);
            let mut fw = FileWatcher::new(vec![s], &d.path().join("c.json"), Arc::new(ErrorReporter::new()));
            let mut out = Vec::new();
            fw.rescan(&mut out);
            out.iter()
                .filter_map(|m| match &m.body {
                    Body::Run(r) => Some(r.attrs["project"].as_str().unwrap().to_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(projects(None), vec!["github.com/a/detected"]);
        assert_eq!(projects(Some("github.com/a/fixed")), vec!["github.com/a/fixed"]);
        assert!(projects(Some("")).is_empty());
    }

    #[test]
    fn start_at_end() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("old.log");
        append(&log, "history\n");
        let mut s = spec(&log.display().to_string());
        s.start = StartAt::End;
        let mut fw = FileWatcher::new(vec![s], &d.path().join("c.json"), Arc::new(ErrorReporter::new()));
        let mut out = Vec::new();
        fw.rescan(&mut out);
        fw.read_all(&mut out);
        assert!(out.is_empty());
        append(&log, "new\n");
        fw.read_all(&mut out);
        assert_eq!(msgs_text(&out), vec!["new"]);
    }
}
