//! Time source. The server uses [`SystemClock`]; tests drive a [`ManualClock`].

use claudash_proto::Duration;
use jiff::Timestamp;
use std::sync::Mutex;

pub trait Clock: Send + Sync {
    fn now(&self) -> Timestamp;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// A clock that only moves when told to.
pub struct ManualClock(Mutex<Timestamp>);

impl ManualClock {
    pub fn new(start: Timestamp) -> Self {
        Self(Mutex::new(start))
    }
    pub fn set(&self, t: Timestamp) {
        *self.0.lock().unwrap() = t;
    }
    pub fn advance(&self, d: std::time::Duration) {
        let mut t = self.0.lock().unwrap();
        *t = from_us(us(*t) + d.as_micros() as i64);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

/// Microseconds since the unix epoch.
pub fn us(t: Timestamp) -> i64 {
    t.as_microsecond()
}

/// The timestamp for `us` microseconds since the epoch, clamped to jiff's range.
pub fn from_us(us: i64) -> Timestamp {
    Timestamp::from_microsecond(us).unwrap_or(if us < 0 { Timestamp::MIN } else { Timestamp::MAX })
}

pub fn dur_us(d: Duration) -> i64 {
    i64::try_from(d.0.as_micros()).unwrap_or(i64::MAX)
}
