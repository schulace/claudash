//! Single instance per data dir (§12): an exclusive OS lock on
//! `<data_dir>/claudash.lock` holding `{pid, port, started, version,
//! instance_id}`, plus a `/api/health` probe of the port before binding.

use anyhow::Context;
use fs4::fs_std::FileExt;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LockInfo {
    pub pid: u32,
    pub port: u16,
    pub started: jiff::Timestamp,
    pub version: String,
    pub instance_id: String,
}

/// `GET /api/health`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Health {
    pub app: String,
    pub version: String,
    pub instance_id: String,
    pub data_dir: String,
}

/// Held for as long as the server runs.
pub struct InstanceLock {
    file: File,
    info_path: PathBuf,
}

/// Some systems (Windows) won't let another process read a locked file, so
/// the same info is also written next to it.
const INFO_FILE: &str = "claudash.lock.json";

fn read_info(data_dir: &Path) -> Option<LockInfo> {
    let mut text = String::new();
    let from_lock = File::open(data_dir.join("claudash.lock")).and_then(|mut f| f.read_to_string(&mut text)).is_ok();
    if from_lock && let Ok(i) = serde_json::from_str(&text) {
        return Some(i);
    }
    serde_json::from_str(&std::fs::read_to_string(data_dir.join(INFO_FILE)).ok()?).ok()
}

impl InstanceLock {
    /// Take the lock, or explain who holds it.
    pub fn acquire(data_dir: &Path) -> anyhow::Result<InstanceLock> {
        std::fs::create_dir_all(data_dir).with_context(|| format!("creating {}", data_dir.display()))?;
        let path = data_dir.join("claudash.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        let locked = FileExt::try_lock_exclusive(&file).unwrap_or(false);
        if !locked {
            let msg = match read_info(data_dir) {
                Some(i) => format!(
                    "claudash is already running on this data dir (pid {}, port {}, since {}): {}",
                    i.pid,
                    i.port,
                    i.started,
                    data_dir.display()
                ),
                None => format!("claudash is already running on this data dir: {}", data_dir.display()),
            };
            anyhow::bail!(msg);
        }
        Ok(InstanceLock { file, info_path: data_dir.join(INFO_FILE) })
    }

    pub fn write_info(&mut self, info: &LockInfo) -> anyhow::Result<()> {
        let text = serde_json::to_string(info)?;
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(text.as_bytes())?;
        self.file.sync_data()?;
        std::fs::write(&self.info_path, &text)?;
        Ok(())
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

/// The address to probe for a server bound to `bind`.
pub fn probe_addr(bind: SocketAddr) -> SocketAddr {
    let mut a = bind;
    if a.ip().is_unspecified() {
        a.set_ip(if a.is_ipv4() { [127, 0, 0, 1].into() } else { std::net::Ipv6Addr::LOCALHOST.into() });
    }
    a
}

/// Is a claudash answering on this address?
pub async fn probe(addr: SocketAddr) -> Option<Health> {
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_millis(1500)).build().ok()?;
    let resp = client.get(format!("http://{addr}/api/health")).send().await.ok()?;
    let h: Health = resp.json().await.ok()?;
    (h.app == "claudash").then_some(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_is_refused_with_details() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = InstanceLock::acquire(dir.path()).unwrap();
        a.write_info(&LockInfo {
            pid: 1234,
            port: 7700,
            started: "2026-11-23T10:00:00Z".parse().unwrap(),
            version: "0.1.0".into(),
            instance_id: "abc".into(),
        })
        .unwrap();
        let e = InstanceLock::acquire(dir.path()).err().unwrap().to_string();
        assert!(e.contains("already running") && e.contains("pid 1234") && e.contains("port 7700"), "{e}");
        drop(a);
        assert!(InstanceLock::acquire(dir.path()).is_ok());
    }

    #[test]
    fn probe_targets_loopback() {
        assert_eq!(probe_addr("0.0.0.0:7700".parse().unwrap()), "127.0.0.1:7700".parse().unwrap());
        assert_eq!(probe_addr("10.0.0.5:7700".parse().unwrap()), "10.0.0.5:7700".parse().unwrap());
    }
}
