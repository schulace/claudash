//! Project identity: which runs belong to "the same project".
//!
//! A project id is the checkout's git remote `origin` URL, normalized, if
//! it has one (`github.com/you/claudash`), so the same repo checked out in WSL,
//! on Windows and on another machine is one project. Otherwise it's the
//! project's [`location`]: the machine and its root directory
//! (`my-pc:c:/users/you/prog/claudash`).
//!
//! Every run also reports its location. The server maps each location to
//! one project, so when a folder's id changes (it gets a remote, or the
//! remote is renamed), the project it had continues under the new id.
//! The relay computes ids with these functions; the server only compares
//! them, so producers on every OS agree.

/// Where a project lives: `<host>:<normalized dir>` ([`id_from_path`]).
/// The host is lowercased. WSL and Windows on one PC share a host name and
/// normalize `/mnt/c/...` to `c:/...`, so the same folder gives the same location.
pub fn location(host: &str, dir: &str) -> String {
    format!("{}:{}", host.trim().to_lowercase(), id_from_path(dir))
}

/// Normalize a git remote URL into a project id, or `None` if it's empty.
/// Local-path remotes (`/srv/git/x`, `file:///srv/git/x`) become path ids.
///
/// `git@github.com:You/Claudash.git`, `https://user@github.com/you/claudash/` and
/// `ssh://git@github.com:22/you/claudash.git` all give `github.com/you/claudash`.
pub fn id_from_remote(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    if let Some(rest) = url.strip_prefix("file://") {
        return Some(id_from_path(rest));
    }
    let (host, path) = if let Some((_, after)) = url.split_once("://") {
        let (authority, path) = after.split_once('/').unwrap_or((after, ""));
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = strip_port(host);
        (host.to_owned(), path.to_owned())
    } else if let Some((left, path)) = scp_like(url) {
        let host = left.rsplit_once('@').map_or(left, |(_, h)| h);
        (host.to_owned(), path.to_owned())
    } else {
        return Some(id_from_path(url));
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path).trim_end_matches('/');
    let id = if path.is_empty() { host } else { format!("{host}/{path}") };
    Some(id.to_lowercase())
}

/// `user@host:path` (scp syntax): a `:` before any `/`, and not a Windows
/// drive letter (`C:\x`).
fn scp_like(url: &str) -> Option<(&str, &str)> {
    let colon = url.find(':')?;
    let slash = url.find('/').unwrap_or(usize::MAX);
    let is_drive = colon == 1 && url.as_bytes()[0].is_ascii_alphabetic();
    (colon < slash && !is_drive).then(|| (&url[..colon], &url[colon + 1..]))
}

fn strip_port(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => host,
    }
}

/// Normalize a directory path into a project id: forward slashes, no
/// trailing slash, WSL's `/mnt/c/...` as `c:/...`, and Windows paths
/// lowercased (their filesystem is case-insensitive). Unix paths keep case.
pub fn id_from_path(path: &str) -> String {
    let mut p = path.trim().replace('\\', "/");
    if let Some(rest) = p.strip_prefix("/mnt/") {
        let mut chars = rest.chars();
        if let (Some(d), next) = (chars.next(), chars.next())
            && d.is_ascii_alphabetic()
            && matches!(next, None | Some('/'))
        {
            p = format!("{}:/{}", d, rest[1..].trim_start_matches('/'));
        }
    }
    let windows = p.len() >= 2 && p.as_bytes()[1] == b':' && p.as_bytes()[0].is_ascii_alphabetic();
    let mut p = if windows { p.to_lowercase() } else { p };
    while p.len() > 1 && p.ends_with('/') && !(windows && p.len() == 3) {
        p.pop();
    }
    p
}

/// Display name: the last segment of an id or path (`claudash`).
pub fn name_from(id_or_path: &str) -> String {
    let p = id_or_path.replace('\\', "/");
    let p = p.trim_end_matches('/');
    p.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(p).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_normalize_to_one_id() {
        for url in [
            "git@github.com:Schulace/Claudash.git",
            "https://github.com/schulace/claudash",
            "https://user:pw@github.com/schulace/claudash.git/",
            "ssh://git@github.com:22/schulace/claudash.git",
            "  git@github.com:schulace/claudash  ",
        ] {
            assert_eq!(id_from_remote(url).as_deref(), Some("github.com/schulace/claudash"), "{url}");
        }
        assert_eq!(id_from_remote(""), None);
    }

    #[test]
    fn local_remotes_become_paths() {
        assert_eq!(id_from_remote("/srv/git/claudash.git").as_deref(), Some("/srv/git/claudash.git"));
        assert_eq!(id_from_remote("file:///srv/git/x").as_deref(), Some("/srv/git/x"));
        assert_eq!(id_from_remote(r"C:\repos\claudash").as_deref(), Some("c:/repos/claudash"));
    }

    #[test]
    fn paths_match_across_wsl_and_windows() {
        let win = id_from_path(r"C:\Users\Schulace\prog\claudash\");
        let wsl = id_from_path("/mnt/c/Users/Schulace/prog/claudash");
        let gitbash_style = id_from_path("c:/users/schulace/prog/claudash");
        assert_eq!(win, "c:/users/schulace/prog/claudash");
        assert_eq!(win, wsl);
        assert_eq!(win, gitbash_style);
        assert_eq!(id_from_path("/home/Me/Proj/"), "/home/Me/Proj");
        assert_eq!(id_from_path("/"), "/");
        assert_eq!(id_from_path(r"C:\"), "c:/");
    }

    #[test]
    fn locations() {
        assert_eq!(location("My-PC", r"C:\Users\Me\prog\x\"), "my-pc:c:/users/me/prog/x");
        assert_eq!(location("my-pc", "/mnt/c/Users/Me/prog/x"), location("MY-PC", r"c:\users\me\prog\x"));
        assert_eq!(location("box", "/home/Me/x"), "box:/home/Me/x");
        assert_eq!(name_from(&location("box", "/home/me/proj")), "proj");
    }

    #[test]
    fn names() {
        assert_eq!(name_from("github.com/schulace/claudash"), "claudash");
        assert_eq!(name_from("c:/users/me/prog/adfucker/"), "adfucker");
        assert_eq!(name_from(r"C:\x\y"), "y");
    }
}
