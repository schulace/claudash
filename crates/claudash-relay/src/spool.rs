//! The on-disk queue (design §6.3): append-only segments of NDJSON
//! messages, each with its `seq`, fsynced per append. The shipper reads
//! from the oldest segment and acknowledges by `seq`; a segment is deleted
//! once every message in it is accepted. The last accepted `seq` is kept in
//! `acked`, so a restart resends at most one batch (which the server drops
//! as duplicates).
//!
//! When the queue is over its size cap, the oldest segments are compacted
//! first: `record`, `metric` and `heartbeat` messages are dropped and
//! `state`, `run` and `event` messages kept. If that isn't enough, the
//! oldest segments are deleted. Drops are counted per run for a report.

use anyhow::{Context, bail};
use claudash_proto::ingest::{Body, Message};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Segments roll over at about this size.
pub const DEFAULT_SEGMENT_BYTES: u64 = 8 << 20;

const SEG_EXT: &str = "seg";
const KEPT_EXT: &str = "kept";

#[derive(Debug, Clone)]
struct Seg {
    path: PathBuf,
    first: u64,
    last: u64,
    bytes: u64,
    compacted: bool,
}

/// Messages dropped because the queue was full, by run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DropReport {
    pub total: u64,
    pub by_run: BTreeMap<String, u64>,
}

#[derive(Debug)]
pub struct Spool {
    dir: PathBuf,
    relay_id: String,
    _lock: File,
    segs: VecDeque<Seg>,
    /// Append handle for the last segment, if it is still being written.
    active: Option<File>,
    next_seq: u64,
    acked: u64,
    max_bytes: u64,
    seg_bytes: u64,
    /// Where reading can resume: (segment path, offset, seqs before it are ≤ this).
    hint: Option<(PathBuf, u64)>,
    pending_hint: Option<(PathBuf, u64, u64)>,
    dropped: DropReport,
}

fn seg_path(dir: &Path, first: u64, ext: &str) -> PathBuf {
    dir.join(format!("{first:020}.{ext}"))
}

/// Fast path: lines are written by serde with `seq` as the first field.
fn line_seq(line: &str) -> Option<u64> {
    if let Some(rest) = line.strip_prefix("{\"seq\":") {
        let end = rest.find(|c: char| !c.is_ascii_digit())?;
        return rest[..end].parse().ok();
    }
    serde_json::from_str::<Message>(line).ok()?.seq
}

/// Scans a segment: (first seq, last seq, valid length). A torn last line
/// (no newline, or not valid) ends the valid part.
fn scan_segment(path: &Path) -> anyhow::Result<(Option<u64>, Option<u64>, u64)> {
    let f = File::open(path)?;
    let mut r = BufReader::new(f);
    let mut line = String::new();
    let (mut first, mut last, mut valid) = (None, None, 0u64);
    loop {
        line.clear();
        let n = r.read_line(&mut line)?;
        if n == 0 || !line.ends_with('\n') {
            break;
        }
        let Some(seq) = line_seq(line.trim_end()) else { break };
        first.get_or_insert(seq);
        last = Some(seq);
        valid += n as u64;
    }
    Ok((first, last, valid))
}

/// Writes `contents` to `path` atomically (temp file, fsync, rename).
pub fn write_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(contents)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

fn kind_is_kept(b: &Body) -> bool {
    matches!(b, Body::State(_) | Body::Run(_) | Body::Event(_))
}

impl Spool {
    /// Opens (or creates) the spool in `dir`, holding its lock. `relay_id`
    /// is used if the spool is new; an existing spool keeps its own.
    pub fn open(dir: &Path, relay_id: &str, max_bytes: u64) -> anyhow::Result<Self> {
        Self::open_with(dir, relay_id, max_bytes, DEFAULT_SEGMENT_BYTES)
    }

    pub fn open_with(dir: &Path, relay_id: &str, max_bytes: u64, seg_bytes: u64) -> anyhow::Result<Self> {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => bail!("spool {} is in use by another relay process", dir.display()),
            Err(TryLockError::Error(e)) => return Err(e).context("locking spool"),
        }
        let origin_path = dir.join("origin");
        let relay_id = match fs::read_to_string(&origin_path) {
            Ok(s) if !s.trim().is_empty() => s.trim().to_owned(),
            _ => {
                write_atomic(&origin_path, relay_id.as_bytes())?;
                relay_id.to_owned()
            }
        };
        let acked = fs::read_to_string(dir.join("acked")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
        let mut found: Vec<(u64, PathBuf, bool)> = Vec::new();
        for e in fs::read_dir(dir)? {
            let p = e?.path();
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_owned();
            if ext != SEG_EXT && ext != KEPT_EXT {
                continue;
            }
            if let Some(first) = p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse().ok()) {
                found.push((first, p, ext == KEPT_EXT));
            }
        }
        found.sort();
        let mut segs = VecDeque::new();
        for (_, path, compacted) in found {
            let (first, last, valid) = scan_segment(&path)?;
            let len = fs::metadata(&path)?.len();
            if valid < len {
                tracing::warn!(path = %path.display(), "truncating a torn spool segment tail");
                OpenOptions::new().write(true).open(&path)?.set_len(valid)?;
            }
            match (first, last) {
                (Some(first), Some(last)) if last > acked => {
                    segs.push_back(Seg { path, first, last, bytes: valid, compacted })
                }
                _ => fs::remove_file(&path)?,
            }
        }
        let next_seq = segs.back().map_or(acked, |s| s.last.max(acked)) + 1;
        Ok(Self {
            dir: dir.to_owned(),
            relay_id,
            _lock: lock,
            segs,
            active: None,
            next_seq,
            acked,
            max_bytes,
            seg_bytes,
            hint: None,
            pending_hint: None,
            dropped: DropReport::default(),
        })
    }

    pub fn relay_id(&self) -> &str {
        &self.relay_id
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn bytes(&self) -> u64 {
        self.segs.iter().map(|s| s.bytes).sum()
    }

    /// Nothing left to send.
    pub fn is_empty(&self) -> bool {
        self.segs.iter().all(|s| s.last <= self.acked)
    }

    pub fn acked(&self) -> u64 {
        self.acked
    }

    pub fn last_seq(&self) -> u64 {
        self.next_seq - 1
    }

    fn start_segment(&mut self) -> anyhow::Result<()> {
        let path = seg_path(&self.dir, self.next_seq, SEG_EXT);
        let f = OpenOptions::new().create(true).append(true).open(&path)?;
        self.segs.push_back(Seg { path, first: self.next_seq, last: self.next_seq - 1, bytes: 0, compacted: false });
        self.active = Some(f);
        Ok(())
    }

    /// Appends messages, giving each the next `seq`, and fsyncs. Returns the
    /// last `seq` written.
    pub fn append(&mut self, msgs: Vec<Message>) -> anyhow::Result<u64> {
        if msgs.is_empty() {
            return Ok(self.last_seq());
        }
        let mut buf = Vec::new();
        let first = self.next_seq;
        for (i, mut m) in msgs.into_iter().enumerate() {
            m.seq = Some(first + i as u64);
            serde_json::to_writer(&mut buf, &m)?;
            buf.push(b'\n');
        }
        let count = buf.iter().filter(|&&b| b == b'\n').count() as u64;
        let active_bytes = self.segs.back().map_or(0, |s| s.bytes);
        if self.active.is_none() || (active_bytes > 0 && active_bytes + buf.len() as u64 > self.seg_bytes) {
            self.active = None;
            self.start_segment()?;
        }
        let f = self.active.as_mut().expect("active segment");
        f.write_all(&buf)?;
        f.sync_data()?;
        self.next_seq += count;
        let seg = self.segs.back_mut().expect("active segment");
        seg.last = self.next_seq - 1;
        seg.bytes += buf.len() as u64;
        self.enforce_cap()?;
        Ok(self.last_seq())
    }

    /// Up to `max_msgs` unacknowledged messages, at most about `max_bytes`
    /// of JSON (always at least one), oldest first.
    pub fn peek(&mut self, max_msgs: usize, max_bytes: usize) -> anyhow::Result<Vec<Message>> {
        let mut out = Vec::new();
        let mut size = 0usize;
        let mut end: Option<(PathBuf, u64, u64)> = None;
        'segs: for seg in self.segs.iter() {
            if seg.last <= self.acked {
                continue;
            }
            let start = match &self.hint {
                Some((p, off)) if *p == seg.path => *off,
                _ => 0,
            };
            let mut r = BufReader::new(File::open(&seg.path)?);
            r.seek(SeekFrom::Start(start))?;
            let mut off = start;
            let mut line = String::new();
            loop {
                line.clear();
                let n = r.read_line(&mut line)?;
                if n == 0 || !line.ends_with('\n') || off >= seg.bytes {
                    break;
                }
                off += n as u64;
                let m: Message = match serde_json::from_str(line.trim_end()) {
                    Ok(m) => m,
                    Err(e) => {
                        tracing::warn!("skipping a corrupt spool line: {e}");
                        continue;
                    }
                };
                let seq = m.seq.unwrap_or(0);
                if seq <= self.acked {
                    continue;
                }
                if !out.is_empty() && (out.len() >= max_msgs || size + n > max_bytes) {
                    break 'segs;
                }
                size += n;
                out.push(m);
                end = Some((seg.path.clone(), off, seq));
            }
        }
        self.pending_hint = end;
        Ok(out)
    }

    /// Everything up to and including `seq` was accepted.
    pub fn ack(&mut self, seq: u64) -> anyhow::Result<()> {
        if seq <= self.acked {
            return Ok(());
        }
        self.acked = seq;
        if let Some((p, off, last)) = self.pending_hint.take()
            && last == seq
        {
            self.hint = Some((p, off));
        }
        while let Some(front) = self.segs.front() {
            if front.last > self.acked {
                break;
            }
            let is_active = self.segs.len() == 1 && self.active.is_some();
            if is_active {
                self.active = None;
            }
            let s = self.segs.pop_front().expect("front");
            fs::remove_file(&s.path).with_context(|| format!("removing {}", s.path.display()))?;
            if self.hint.as_ref().is_some_and(|(p, _)| *p == s.path) {
                self.hint = None;
            }
        }
        // Not fsynced: losing it only means resending one batch.
        let tmp = self.dir.join("acked.tmp");
        fs::write(&tmp, self.acked.to_string())?;
        fs::rename(&tmp, self.dir.join("acked"))?;
        Ok(())
    }

    fn note_drop(&mut self, m: &Message) {
        self.dropped.total += 1;
        *self.dropped.by_run.entry(m.run.to_string()).or_default() += 1;
    }

    fn read_messages(path: &Path) -> anyhow::Result<Vec<Message>> {
        let r = BufReader::new(File::open(path)?);
        let mut out = Vec::new();
        for line in r.lines() {
            if let Ok(m) = serde_json::from_str::<Message>(&line?) {
                out.push(m);
            }
        }
        Ok(out)
    }

    /// Rewrites segment `i` keeping only state/run/event messages.
    fn compact(&mut self, i: usize) -> anyhow::Result<()> {
        let seg = self.segs[i].clone();
        let mut kept = Vec::new();
        let mut buf = Vec::new();
        for m in Self::read_messages(&seg.path)? {
            if m.seq.unwrap_or(0) <= self.acked {
                continue;
            }
            if kind_is_kept(&m.body) {
                serde_json::to_writer(&mut buf, &m)?;
                buf.push(b'\n');
                kept.push(m.seq.unwrap_or(0));
            } else {
                self.note_drop(&m);
            }
        }
        let new_path = seg_path(&self.dir, seg.first, KEPT_EXT);
        if kept.is_empty() {
            fs::remove_file(&seg.path)?;
            self.segs.remove(i);
        } else {
            write_atomic(&new_path, &buf)?;
            if new_path != seg.path {
                fs::remove_file(&seg.path)?;
            }
            self.segs[i] = Seg { path: new_path, first: seg.first, last: seg.last, bytes: buf.len() as u64, compacted: true };
        }
        self.hint = None;
        self.pending_hint = None;
        Ok(())
    }

    fn enforce_cap(&mut self) -> anyhow::Result<()> {
        while self.bytes() > self.max_bytes {
            let closed = if self.active.is_some() { self.segs.len().saturating_sub(1) } else { self.segs.len() };
            if closed == 0 {
                if self.segs.len() == 1 && self.segs[0].bytes > 0 {
                    // Only the active segment: close it so it can be compacted.
                    self.active = None;
                    continue;
                }
                break;
            }
            if let Some(i) = (0..closed).find(|&i| !self.segs[i].compacted) {
                self.compact(i)?;
                continue;
            }
            let s = self.segs.pop_front().expect("closed segment");
            for m in Self::read_messages(&s.path)? {
                if m.seq.unwrap_or(0) > self.acked {
                    self.note_drop(&m);
                }
            }
            fs::remove_file(&s.path)?;
            self.hint = None;
            self.pending_hint = None;
        }
        Ok(())
    }

    /// Drops since the last call, if any.
    pub fn take_drops(&mut self) -> Option<DropReport> {
        if self.dropped.total == 0 {
            return None;
        }
        Some(std::mem::take(&mut self.dropped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudash_proto::ingest::{Level, Record, ReportedState, StateChange};

    fn rec(run: &str, i: u64) -> Message {
        let mut fields = BTreeMap::new();
        fields.insert(claudash_proto::FieldName::new("i").unwrap(), claudash_proto::ingest::Scalar::Num(i as f64));
        Message {
            seq: None,
            id: None,
            ts: None,
            run: run.parse().unwrap(),
            owner: None,
            level: Level::Info,
            body: Body::Record(Record { stream: None, msg: Some("x".repeat(50)), fields }),
        }
    }

    fn state(run: &str) -> Message {
        Message {
            seq: None,
            id: None,
            ts: None,
            run: run.parse().unwrap(),
            owner: None,
            level: Level::Info,
            body: Body::State(StateChange { state: ReportedState::Running, reason: None }),
        }
    }

    fn seqs(v: &[Message]) -> Vec<u64> {
        v.iter().map(|m| m.seq.unwrap()).collect()
    }

    #[test]
    fn append_peek_ack() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Spool::open_with(d.path(), "r1", 1 << 30, 400).unwrap();
        assert!(s.is_empty());
        s.append((0..5).map(|i| rec("t/a", i)).collect()).unwrap();
        s.append((5..10).map(|i| rec("t/a", i)).collect()).unwrap();
        assert!(s.segs.len() >= 2, "rolled over: {:?}", s.segs);
        let b = s.peek(4, 1 << 20).unwrap();
        assert_eq!(seqs(&b), vec![1, 2, 3, 4]);
        // not acked: same batch again
        assert_eq!(seqs(&s.peek(4, 1 << 20).unwrap()), vec![1, 2, 3, 4]);
        s.ack(4).unwrap();
        assert_eq!(seqs(&s.peek(100, 1 << 20).unwrap()), vec![5, 6, 7, 8, 9, 10]);
        // byte limit: always at least one
        assert_eq!(s.peek(100, 1).unwrap().len(), 1);
        s.peek(100, 1 << 20).unwrap();
        s.ack(10).unwrap();
        assert!(s.is_empty());
        assert!(s.segs.is_empty(), "segments deleted once accepted");
        assert_eq!(s.append(vec![rec("t/a", 0)]).unwrap(), 11);
    }

    #[test]
    fn crash_safe_replay() {
        let d = tempfile::tempdir().unwrap();
        {
            let mut s = Spool::open(d.path(), "r1", 1 << 30).unwrap();
            s.append((0..6).map(|i| rec("t/a", i)).collect()).unwrap();
            s.peek(3, 1 << 20).unwrap();
            s.ack(3).unwrap();
            // second open while held fails
            assert!(Spool::open(d.path(), "r2", 1 << 30).is_err());
        }
        // a torn write at the end
        let seg = fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().path()).find(|p| p.extension().unwrap() == "seg").unwrap();
        OpenOptions::new().append(true).open(&seg).unwrap().write_all(b"{\"seq\":7,\"run\":\"t/a\",\"le").unwrap();
        let mut s = Spool::open(d.path(), "r2", 1 << 30).unwrap();
        assert_eq!(s.relay_id(), "r1", "keeps its relay id");
        assert_eq!(seqs(&s.peek(100, 1 << 20).unwrap()), vec![4, 5, 6]);
        assert_eq!(s.append(vec![rec("t/a", 9)]).unwrap(), 7, "seq continues after the torn line");
        assert_eq!(seqs(&s.peek(100, 1 << 20).unwrap()), vec![4, 5, 6, 7]);
        s.ack(7).unwrap();
        drop(s);
        let s = Spool::open(d.path(), "r3", 1 << 30).unwrap();
        assert!(s.is_empty());
        assert_eq!(s.last_seq(), 7, "seq survives an empty spool");
    }

    #[test]
    fn cap_drops_records_first_and_keeps_states() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Spool::open_with(d.path(), "r1", 2000, 600).unwrap();
        for i in 0..30 {
            let mut batch = vec![rec("t/a", i)];
            if i % 10 == 0 {
                batch.push(state("t/a"));
            }
            s.append(batch).unwrap();
        }
        assert!(s.bytes() <= 2000, "under cap: {}", s.bytes());
        let drops = s.take_drops().expect("dropped some");
        assert_eq!(drops.by_run.get("t/a"), Some(&drops.total));
        assert!(s.take_drops().is_none());
        let all = s.peek(1000, 1 << 20).unwrap();
        let states = all.iter().filter(|m| matches!(m.body, Body::State(_))).count();
        assert_eq!(states, 3, "all state messages kept");
        // seqs still strictly increasing
        let q = seqs(&all);
        assert!(q.windows(2).all(|w| w[0] < w[1]), "{q:?}");
        // the newest records survive
        assert_eq!(*q.last().unwrap(), s.last_seq());
        assert_eq!(drops.total + all.len() as u64, 33);
    }

    #[test]
    fn cap_deletes_oldest_when_compaction_is_not_enough() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Spool::open_with(d.path(), "r1", 600, 300).unwrap();
        for _ in 0..40 {
            s.append(vec![state("t/a")]).unwrap();
        }
        assert!(s.bytes() <= 600);
        let all = s.peek(1000, 1 << 20).unwrap();
        assert_eq!(*seqs(&all).last().unwrap(), 40);
        assert_eq!(s.take_drops().unwrap().total + all.len() as u64, 40);
    }
}
