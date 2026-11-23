//! `claudash relay install-hooks [--project DIR | --user]`: adds the
//! `claudash relay hook <Event>` entries to Claude Code's `settings.json`,
//! showing a diff first. Writes only with `--yes`. Key order and every
//! other setting are kept.

use crate::hook::EVENTS;
use anyhow::{Context, bail};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::path::{Path, PathBuf};

/// JSON that keeps object key order (serde_json's map sorts keys unless
/// its `preserve_order` feature is on, which would change it for the
/// whole workspace).
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(serde_json::Number),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Serialize for Json {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Json::Null => s.serialize_unit(),
            Json::Bool(b) => s.serialize_bool(*b),
            Json::Num(n) => n.serialize(s),
            Json::Str(v) => s.serialize_str(v),
            Json::Arr(a) => {
                let mut seq = s.serialize_seq(Some(a.len()))?;
                for x in a {
                    seq.serialize_element(x)?;
                }
                seq.end()
            }
            Json::Obj(o) => {
                let mut m = s.serialize_map(Some(o.len()))?;
                for (k, v) in o {
                    m.serialize_entry(k, v)?;
                }
                m.end()
            }
        }
    }
}

struct JsonVisitor;

impl<'de> Visitor<'de> for JsonVisitor {
    type Value = Json;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("JSON")
    }
    fn visit_unit<E>(self) -> Result<Json, E> {
        Ok(Json::Null)
    }
    fn visit_none<E>(self) -> Result<Json, E> {
        Ok(Json::Null)
    }
    fn visit_bool<E>(self, b: bool) -> Result<Json, E> {
        Ok(Json::Bool(b))
    }
    fn visit_i64<E>(self, n: i64) -> Result<Json, E> {
        Ok(Json::Num(n.into()))
    }
    fn visit_u64<E>(self, n: u64) -> Result<Json, E> {
        Ok(Json::Num(n.into()))
    }
    fn visit_f64<E: de::Error>(self, n: f64) -> Result<Json, E> {
        serde_json::Number::from_f64(n).map(Json::Num).ok_or_else(|| E::custom("non-finite number"))
    }
    fn visit_str<E>(self, v: &str) -> Result<Json, E> {
        Ok(Json::Str(v.to_owned()))
    }
    fn visit_string<E>(self, v: String) -> Result<Json, E> {
        Ok(Json::Str(v))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
        let mut v = Vec::new();
        while let Some(x) = a.next_element()? {
            v.push(x);
        }
        Ok(Json::Arr(v))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
        let mut v: Vec<(String, Json)> = Vec::new();
        while let Some((k, x)) = a.next_entry::<String, Json>()? {
            if let Some(slot) = v.iter_mut().find(|(kk, _)| *kk == k) {
                slot.1 = x;
            } else {
                v.push((k, x));
            }
        }
        Ok(Json::Obj(v))
    }
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Json, D::Error> {
        d.deserialize_any(JsonVisitor)
    }
}

impl Json {
    fn obj_mut(&mut self) -> Option<&mut Vec<(String, Json)>> {
        match self {
            Json::Obj(o) => Some(o),
            _ => None,
        }
    }

    fn get_or_insert(&mut self, key: &str, default: Json) -> Option<&mut Json> {
        let o = self.obj_mut()?;
        let i = match o.iter().position(|(k, _)| k == key) {
            Some(i) => i,
            None => {
                o.push((key.to_owned(), default));
                o.len() - 1
            }
        };
        Some(&mut o[i].1)
    }

    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(o) => o.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

fn s(v: &str) -> Json {
    Json::Str(v.to_owned())
}

/// Whether a hook handler object is one of ours.
fn is_ours(h: &Json) -> bool {
    matches!(h.get("command"), Some(Json::Str(c)) if c.contains(" relay hook "))
}

/// The command prefix: this executable's path (forward slashes work in
/// bash, cmd and PowerShell; quoted only if it has spaces).
pub fn default_command() -> String {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| "claudash".into());
    if exe.contains(' ') { format!("\"{exe}\"") } else { exe }
}

/// Adds (or refreshes) our hook entries for every event in [`EVENTS`].
pub fn add_hooks(settings: &mut Json, command: &str) -> anyhow::Result<()> {
    let Some(hooks) = settings.get_or_insert("hooks", Json::Obj(Vec::new())) else { bail!("settings.json is not a JSON object") };
    let Some(events) = hooks.obj_mut() else { bail!("\"hooks\" in settings.json is not an object") };
    for &event in EVENTS {
        let i = match events.iter().position(|(k, _)| k == event) {
            Some(i) => i,
            None => {
                events.push((event.to_owned(), Json::Arr(Vec::new())));
                events.len() - 1
            }
        };
        let Json::Arr(groups) = &mut events[i].1 else { bail!("hooks.{event} is not an array") };
        // Drop our earlier entries, keep everyone else's.
        for g in groups.iter_mut() {
            if let Some(Json::Arr(hs)) = g.obj_mut().and_then(|o| o.iter_mut().find(|(k, _)| k == "hooks")).map(|(_, v)| v) {
                hs.retain(|h| !is_ours(h));
            }
        }
        groups.retain(|g| !matches!(g.get("hooks"), Some(Json::Arr(hs)) if hs.is_empty()));
        let handler = Json::Obj(vec![
            ("type".into(), s("command")),
            ("command".into(), s(&format!("{command} relay hook {event}"))),
            ("timeout".into(), Json::Num(10.into())),
        ]);
        groups.push(Json::Obj(vec![("hooks".into(), Json::Arr(vec![handler]))]));
    }
    Ok(())
}

pub fn settings_path(project: Option<&Path>, user: bool) -> anyhow::Result<PathBuf> {
    if user {
        let home = dirs::home_dir().context("no home directory")?;
        return Ok(home.join(".claude").join("settings.json"));
    }
    let dir = match project {
        Some(d) => d.to_owned(),
        None => std::env::current_dir()?,
    };
    Ok(dir.join(".claude").join("settings.json"))
}

pub fn diff(old: &str, new: &str, path: &Path) -> String {
    let name = path.display().to_string();
    similar::TextDiff::from_lines(old, new).unified_diff().context_radius(3).header(&name, &name).to_string()
}

/// Removes our hook entries (e.g. when the claudash plugin takes over),
/// keeping everyone else's; groups and events left empty go too.
pub fn remove_hooks(settings: &mut Json) {
    let Some(events) = settings.obj_mut().and_then(|o| o.iter_mut().find(|(k, _)| k == "hooks")).and_then(|(_, v)| v.obj_mut())
    else {
        return;
    };
    for (_, groups) in events.iter_mut() {
        let Json::Arr(groups) = groups else { continue };
        for g in groups.iter_mut() {
            if let Some(Json::Arr(hs)) = g.obj_mut().and_then(|o| o.iter_mut().find(|(k, _)| k == "hooks")).map(|(_, v)| v) {
                hs.retain(|h| !is_ours(h));
            }
        }
        groups.retain(|g| !matches!(g.get("hooks"), Some(Json::Arr(hs)) if hs.is_empty()));
    }
    events.retain(|(_, v)| !matches!(v, Json::Arr(gs) if gs.is_empty()));
}

/// Returns (old text, new text): ours added (`command`), or removed (`None`).
pub fn plan(path: &Path, command: Option<&str>) -> anyhow::Result<(String, String)> {
    let old = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut settings: Json = if old.trim().is_empty() {
        Json::Obj(Vec::new())
    } else {
        serde_json::from_str(&old).with_context(|| format!("{} is not valid JSON", path.display()))?
    };
    match command {
        Some(c) => add_hooks(&mut settings, c)?,
        None => remove_hooks(&mut settings),
    }
    let mut new = serde_json::to_string_pretty(&settings)?;
    new.push('\n');
    Ok((old, new))
}

/// `remove`: take our hooks out instead of adding them.
pub fn install(project: Option<&Path>, user: bool, yes: bool, command: Option<&str>, remove: bool) -> anyhow::Result<()> {
    let path = settings_path(project, user)?;
    let command = command.map(str::to_owned).unwrap_or_else(default_command);
    if remove && !path.exists() {
        println!("{} doesn't exist: no claudash hooks to remove.", path.display());
        return Ok(());
    }
    let (old, new) = plan(&path, (!remove).then_some(command.as_str()))?;
    if old == new {
        let state = if remove { "has no claudash hooks" } else { "already has the claudash hooks" };
        println!("{} {state}.", path.display());
        return Ok(());
    }
    print!("{}", diff(&old, &new, &path));
    if !yes {
        println!("\nNothing written. Run again with --yes to update {}.", path.display());
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if !old.is_empty() {
        std::fs::write(path.with_extension("json.bak"), &old)?;
    }
    crate::spool::write_atomic(&path, new.as_bytes())?;
    println!("\nUpdated {}.", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_order_and_other_hooks() {
        let old = r#"{
  "permissions": {"deny": ["x"], "allow": ["y"]},
  "hooks": {
    "Stop": [{"matcher": "", "hooks": [{"type": "command", "command": "say done"}]}],
    "PreToolUse": [{"hooks": [{"type": "command", "command": "/old/claudash relay hook PreToolUse"}]}]
  },
  "model": "opus"
}"#;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("settings.json");
        std::fs::write(&p, old).unwrap();
        let (_, new) = plan(&p, Some("/bin/claudash")).unwrap();
        let v: Json = serde_json::from_str(&new).unwrap();
        let Json::Obj(top) = &v else { panic!() };
        let keys: Vec<&str> = top.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["permissions", "hooks", "model"]);
        let perms = serde_json::to_string(v.get("permissions").unwrap()).unwrap();
        assert_eq!(perms, r#"{"deny":["x"],"allow":["y"]}"#);
        let hooks = v.get("hooks").unwrap();
        let Some(Json::Arr(stop)) = hooks.get("Stop") else { panic!() };
        assert_eq!(stop.len(), 2, "the user's Stop hook stays");
        let Some(Json::Arr(pre)) = hooks.get("PreToolUse") else { panic!() };
        assert_eq!(pre.len(), 1, "our old entry is replaced");
        assert!(new.contains("\"/bin/claudash relay hook PreToolUse\""));
        for e in EVENTS {
            assert!(hooks.get(e).is_some(), "{e}");
        }
        // idempotent
        std::fs::write(&p, &new).unwrap();
        let (again_old, again_new) = plan(&p, Some("/bin/claudash")).unwrap();
        assert_eq!(again_old, again_new);
        assert!(diff(old, &new, &p).contains("+"));
    }

    #[test]
    fn writes_only_with_yes() {
        let d = tempfile::tempdir().unwrap();
        install(Some(d.path()), false, false, Some("claudash"), false).unwrap();
        assert!(!d.path().join(".claude/settings.json").exists());
        install(Some(d.path()), false, true, Some("claudash"), false).unwrap();
        let t = std::fs::read_to_string(d.path().join(".claude/settings.json")).unwrap();
        assert!(t.contains("claudash relay hook SessionStart"));
    }

    #[test]
    fn remove_keeps_everyone_elses() {
        let old = r#"{"hooks": {
  "Stop": [{"hooks": [{"type": "command", "command": "notify-me"}]}],
  "PreToolUse": [{"hooks": [{"type": "command", "command": "/bin/claudash relay hook PreToolUse"}]}]
}, "model": "opus"}"#;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("settings.json");
        std::fs::write(&p, old).unwrap();
        let (_, with) = plan(&p, Some("/bin/claudash")).unwrap();
        std::fs::write(&p, &with).unwrap();
        let (_, without) = plan(&p, None).unwrap();
        let v: Json = serde_json::from_str(&without).unwrap();
        let hooks = v.get("hooks").unwrap();
        assert!(!without.contains(" relay hook "), "{without}");
        assert!(hooks.get("PreToolUse").is_none(), "events left empty go");
        let Some(Json::Arr(stop)) = hooks.get("Stop") else { panic!() };
        assert_eq!(stop.len(), 1, "the user's Stop hook stays");
        assert!(v.get("model").is_some());
    }

    #[test]
    fn the_plugin_registers_every_event() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin/hooks/hooks.json");
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let hooks = v["hooks"].as_object().unwrap();
        let mut got: Vec<&str> = hooks.keys().map(String::as_str).collect();
        let mut want: Vec<&str> = EVENTS.to_vec();
        got.sort();
        want.sort();
        assert_eq!(got, want, "plugin/hooks/hooks.json matches hook::EVENTS");
        for (event, groups) in hooks {
            assert_eq!(groups[0]["hooks"][0]["command"], format!("claudash relay hook {event}"));
        }
    }
}
