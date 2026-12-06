//! The pi adapter (pi.dev). pi sessions report themselves through the pi
//! extension in `adapters/pi/extension` (a TypeScript file pi loads), which
//! posts to the relay daemon's HTTP ingest. What the relay itself needs is
//! the session a shell runs in: pi's bash tool sets `PI_SESSION_ID` on every
//! command, per session, even when one process (pi-web) hosts many sessions.
//! With it, `claudash relay run` and `relay describe` find the session
//! without `CLAUDASH_OWNER`.

use claudash_proto::RunRef;
use claudash_relay::agents::Adapter;
use claudash_relay::config::Env;
use claudash_relay::ident;

pub const SOURCE: &str = "pi";

/// The pi session whose shell this runs in (`PI_SESSION_ID`).
pub fn session_from_env(env: &dyn Env) -> Option<RunRef> {
  env.var("PI_SESSION_ID").map(|id| ident::run_ref(SOURCE, &id))
}

pub struct Pi;

impl Adapter for Pi {
  fn session_from_env(&self, env: &dyn Env) -> Option<RunRef> {
    session_from_env(env)
  }
  fn name(&self) -> &'static str {
    SOURCE
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use claudash_relay::testkit::TestEnv;

  #[test]
  fn finds_the_pi_session() {
    let env = TestEnv::new(&[("PI_SESSION_ID", "01a249a7-af9a-7762-b555-f0dc5d84cfbd")]);
    assert_eq!(session_from_env(&env).unwrap().to_string(), "pi/01a249a7-af9a-7762-b555-f0dc5d84cfbd");
    assert!(session_from_env(&TestEnv::new(&[])).is_none());
  }
}
