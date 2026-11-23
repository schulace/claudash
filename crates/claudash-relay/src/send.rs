//! `claudash relay send [--run S/R] key=value… [words…]`: one record from a shell.

use crate::client::Client;
use crate::context::{Ctx, enqueue};
use crate::ident;
use crate::level::{LevelRules, prefix_level};
use crate::parse::logfmt::{Token, parse_tokens};
use claudash_proto::api::{Command, Reply, Request};
use claudash_proto::ingest::{Batch, Body, Level, Message, Record, StreamKind};
use claudash_proto::{PROTOCOL_VERSION, RunRef};
use std::time::Duration;

const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// Each argument is one token: `key=value` (the shell already removed
/// quotes, so the value may contain spaces) or a word.
pub fn arg_tokens(args: &[String]) -> Vec<Token> {
    args.iter()
        .map(|a| match a.split_once('=') {
            Some((k, v)) if !k.is_empty() && !k.contains(char::is_whitespace) && !k.contains('"') => {
                let quoted = v.contains(char::is_whitespace);
                Token::Pair { key: k.to_owned(), value: v.to_owned(), quoted }
            }
            _ => Token::Word(a.clone()),
        })
        .collect()
}

/// The record `send` sends: logfmt rules, level `info` unless a `level=`
/// field, a level prefix word or `--level` says otherwise.
pub fn build_record(args: &[String], run: RunRef, owner: Option<RunRef>, level: Option<Level>) -> Message {
    let tokens = arg_tokens(args);
    let (lvl, msg, fields) = match parse_tokens(tokens, &LevelRules::default()) {
        Some(p) => (p.level, p.msg, p.fields),
        None => {
            let text = args.join(" ");
            (prefix_level(&text).unwrap_or(Level::Info), Some(text).filter(|t| !t.is_empty()), Default::default())
        }
    };
    let rec = Record { stream: Some(StreamKind::Cli), msg, fields };
    ident::message(run, owner, level.unwrap_or(lvl), Body::Record(rec))
}

async fn post(client: &Client, origin: &str, msgs: &[Message]) -> Result<(), crate::client::CallError> {
    let req = Request::Command(Command::Ingest(Batch {
        v: PROTOCOL_VERSION,
        origin: Some(ident::origin(origin)),
        messages: msgs.to_vec(),
    }));
    match client.call(&req, SEND_TIMEOUT).await? {
        Reply::Ingested { rejected, .. } => {
            for r in rejected {
                eprintln!("claudash relay: the server rejected the record: {}", r.message);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Sends messages from a one-shot command: through the daemon if one runs,
/// else straight to the server, else into the queue for a later daemon.
pub async fn deliver(ctx: &Ctx, msgs: &[Message]) -> anyhow::Result<()> {
    if ctx.daemon_running() {
        enqueue(&ctx.queue_dir(), msgs)?;
        return Ok(());
    }
    let origin = format!("{}.direct", ctx.relay_id()?);
    match post(&ctx.client()?, &origin, msgs).await {
        Ok(()) => Ok(()),
        Err(e) if e.is_retryable() => {
            let path = enqueue(&ctx.queue_dir(), msgs)?;
            eprintln!("claudash relay: {e}; queued in {} for the relay daemon", path.display());
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudash_proto::FieldName;
    use claudash_proto::ingest::Scalar;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    fn rec(m: &Message) -> &Record {
        match &m.body {
            Body::Record(r) => r,
            _ => panic!(),
        }
    }

    #[test]
    fn records_from_args() {
        let run: RunRef = "t/a".parse().unwrap();
        let m = build_record(&v(&["step=10", "loss=0.3", "msg=saved ckpt"]), run.clone(), None, None);
        let r = rec(&m);
        assert_eq!(r.fields[&FieldName::new("step").unwrap()], Scalar::Num(10.0));
        assert_eq!(r.msg.as_deref(), Some("saved ckpt"));
        assert_eq!(m.level, Level::Info);
        assert_eq!(r.stream, Some(StreamKind::Cli));
        let m = build_record(&v(&["epoch=3", "starting", "eval", "level=warn"]), run.clone(), None, None);
        assert_eq!((rec(&m).msg.as_deref(), m.level), (Some("starting eval"), Level::Warn));
        let m = build_record(&v(&["ERROR", "disk", "full"]), run.clone(), None, None);
        assert_eq!((rec(&m).msg.as_deref(), m.level), (Some("ERROR disk full"), Level::Error));
        let m = build_record(&v(&["note=a b", "x=1 "]), run.clone(), Some("o/x".parse().unwrap()), Some(Level::Debug));
        assert_eq!(rec(&m).fields[&FieldName::new("note").unwrap()], Scalar::Str("a b".into()));
        assert_eq!(rec(&m).fields[&FieldName::new("x").unwrap()], Scalar::Str("1 ".into()));
        assert_eq!(m.level, Level::Debug);
        assert_eq!(m.owner.unwrap().to_string(), "o/x");
        let m = build_record(&v(&["a = b"]), run, None, None);
        assert_eq!(rec(&m).msg.as_deref(), Some("a = b"));
    }
}
