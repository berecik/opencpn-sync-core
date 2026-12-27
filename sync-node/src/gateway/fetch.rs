//! The other end of [`super::shares`]: a host keeps a copy of a chart
//! group that another host shares, so each can draw its charts alone.
//!
//! Blocking, for a thread of its own. A copy that was broken off goes on
//! where it stopped: files already there with the size and time the other
//! host names are left alone. While a copy is not whole a marker file in
//! its folder says so.
//!
//! The other host is not trusted: a path of its list is used only if it
//! stays below the copy's folder, its answers are read up to a limit, and a
//! folder that holds something else than a copy is left alone.
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{json, Value};

/// How long the other host may take to answer.
const PATIENCE: Duration = Duration::from_secs(15);
/// Says what a folder is a copy of and whether the copy is whole.
pub const MARKER: &str = ".chart-copy.json";
/// The other host's files changing under the copy starts it over, this
/// many times at most.
const RESTARTS: usize = 3;
/// The most bytes read of one answer: a piece of the stream, or the list of
/// a very large group.
const ANSWER_LIMIT: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub enum Problem {
    /// No connection, or it broke.
    Network(io::Error),
    /// The other host answered this status.
    Status(u16),
    /// The other host answered something that cannot be used.
    Answer(&'static str),
    /// Writing the copy failed.
    Disk(io::Error),
    /// The folder holds files that are not a copy of this group.
    Occupied,
    /// The caller asked to stop.
    Stopped,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Problem::Network(e) => write!(f, "no answer from the host: {e}"),
            Problem::Status(401) => write!(f, "the host asks for a token"),
            Problem::Status(404) => write!(f, "the host shares no such chart group"),
            Problem::Status(409) => write!(f, "the charts keep changing on the host"),
            Problem::Status(status) => write!(f, "the host answered {status}"),
            Problem::Answer(what) => write!(f, "{what}"),
            Problem::Disk(e) => write!(f, "cannot write the copy: {e}"),
            Problem::Occupied => write!(f, "the folder holds other files, not a copy of this chart group"),
            Problem::Stopped => write!(f, "stopped"),
        }
    }
}

/// What a copy took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Copied {
    /// Files of the group.
    pub files: usize,
    /// Files and bytes that had to be fetched.
    pub fetched: usize,
    pub bytes: u64,
}

fn escape(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn get(host: &str, token: &str, path: &str, query: &[(&str, &str)]) -> Result<Vec<u8>, Problem> {
    let address = host.to_socket_addrs().map_err(Problem::Network)?.next().ok_or(Problem::Answer("no such host"))?;
    let mut stream = TcpStream::connect_timeout(&address, PATIENCE).map_err(Problem::Network)?;
    stream.set_read_timeout(Some(PATIENCE)).map_err(Problem::Network)?;
    stream.set_write_timeout(Some(PATIENCE)).map_err(Problem::Network)?;
    let mut target = path.to_string();
    let mut query = query.to_vec();
    if !token.is_empty() {
        query.push(("token", token));
    }
    for (index, (key, value)) in query.iter().enumerate() {
        target += if index == 0 { "?" } else { "&" };
        target += &format!("{key}={}", escape(value));
    }
    write!(stream, "GET {target} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").map_err(Problem::Network)?;
    let mut answer = Vec::new();
    (&mut stream).take(ANSWER_LIMIT + 1).read_to_end(&mut answer).map_err(Problem::Network)?;
    if answer.len() as u64 > ANSWER_LIMIT {
        return Err(Problem::Answer("the host answered more than can be used"));
    }
    let end = answer.windows(4).position(|w| w == b"\r\n\r\n").ok_or(Problem::Answer("the host answered nonsense"))?;
    let head = String::from_utf8_lossy(&answer[..end]).into_owned();
    let status: u16 = head.split(' ').nth(1).and_then(|s| s.parse().ok()).ok_or(Problem::Answer("the host answered nonsense"))?;
    if status != 200 {
        return Err(Problem::Status(status));
    }
    let body = answer.split_off(end + 4);
    let length = head.lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()));
    if length.is_some_and(|length| length != body.len()) {
        return Err(Problem::Network(io::ErrorKind::UnexpectedEof.into()));
    }
    Ok(body)
}

/// A name for the group's folder that leads nowhere else.
pub fn folder_name(group: &str) -> String {
    let name: String = group.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let name = name.trim();
    match name.strip_prefix('.') {
        _ if name.is_empty() => "charts".to_string(),
        Some(rest) => format!("_{rest}"),
        None => name.to_string(),
    }
}

/// A path from the other host's list is used only if it stays below the
/// folder.
fn plain(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
        && Path::new(path).components().all(|part| matches!(part, std::path::Component::Normal(_)))
}

/// A folder may be made a copy of `group` when it is not there, is empty or
/// is a copy of that group already: making a copy removes every other file
/// in it.
fn free_for(folder: &Path, group: &str) -> bool {
    let marked = fs::read(folder.join(MARKER)).ok().and_then(|text| serde_json::from_slice::<Value>(&text).ok()).is_some_and(|marker| marker["group"] == group);
    marked || fs::read_dir(folder).map_or(true, |mut entries| entries.next().is_none())
}

fn changed(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs()))
}

fn clean(dir: &Path, keep: &dyn Fn(&Path) -> bool) -> io::Result<bool> {
    let mut empty = true;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            if clean(&path, keep)? {
                fs::remove_dir(&path)?;
                continue;
            }
        } else if !keep(&path) {
            fs::remove_file(&path)?;
            continue;
        }
        empty = false;
    }
    Ok(empty)
}

/// Makes `into/<group>` a copy of the group `group` that the gateway at
/// `host` ("address:port") shares; returns the folder and what it took.
/// Files the other host no longer has are removed from the copy.
/// A folder that holds other files than a copy of this group is refused.
/// `progress` hears the bytes fetched so far and the bytes to fetch, and
/// answers whether to go on.
pub fn copy_group(host: &str, token: &str, group: &str, into: &Path, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<(PathBuf, Copied), Problem> {
    let folder = into.join(folder_name(group));
    let mut restarts = 0;
    loop {
        match copy_once(host, token, group, &folder, progress) {
            Err(Problem::Status(409)) if restarts < RESTARTS => restarts += 1,
            result => return result.map(|copied| (folder, copied)),
        }
    }
}

fn copy_once(host: &str, token: &str, group: &str, folder: &Path, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<Copied, Problem> {
    if !free_for(folder, group) {
        return Err(Problem::Occupied);
    }
    let index: Value = serde_json::from_slice(&get(host, token, "/charts/index", &[("group", group)])?).map_err(|_| Problem::Answer("the host answered nonsense"))?;
    let version = index["version"].as_str().ok_or(Problem::Answer("the host's list has no version"))?;
    let mut files = Vec::new();
    for file in index["files"].as_array().ok_or(Problem::Answer("the host's list has no files"))? {
        match (file[0].as_str(), file[1].as_u64(), file[2].as_u64()) {
            (Some(path), Some(size), Some(time)) if plain(path) && folder.join(path).starts_with(folder) => files.push((path, size, time)),
            _ => return Err(Problem::Answer("the host names a file outside the chart folder")),
        }
    }
    // sizes and times that cannot be true would overflow below
    if files.iter().try_fold(0u64, |sum, &(_, size, _)| sum.checked_add(size)).is_none() || files.iter().any(|&(.., time)| UNIX_EPOCH.checked_add(Duration::from_secs(time)).is_none()) {
        return Err(Problem::Answer("the host's list cannot be true"));
    }
    fs::create_dir_all(folder).map_err(Problem::Disk)?;
    let mark = |complete: bool| fs::write(folder.join(MARKER), json!({ "group": group, "version": version, "complete": complete }).to_string()).map_err(Problem::Disk);
    mark(false)?;

    // where each missing file begins in the stream
    let mut wanted = Vec::new();
    let (mut start, mut total) = (0u64, 0u64);
    for &(path, size, time) in &files {
        if changed(&folder.join(path)) != Some((size, time)) {
            wanted.push((path, size, time, start));
            total += size;
        }
        start += size;
    }

    let mut done = 0u64;
    if !progress(done, total) {
        return Err(Problem::Stopped);
    }
    let (mut piece, mut piece_at) = (Vec::new(), 0u64);
    for &(path, size, time, start) in &wanted {
        let local = folder.join(path);
        if let Some(parent) = local.parent() {
            fs::create_dir_all(parent).map_err(Problem::Disk)?;
        }
        let part = local.with_extension(format!("{}part", local.extension().map(|e| format!("{}.", e.to_string_lossy())).unwrap_or_default()));
        let written = (|| {
            let mut out = File::create(&part).map_err(Problem::Disk)?;
            let (mut at, end) = (start, start + size);
            while at < end {
                if at < piece_at || at >= piece_at + piece.len() as u64 {
                    piece = get(host, token, "/charts/data", &[("group", group), ("v", version), ("at", &at.to_string())])?;
                    piece_at = at;
                    if piece.is_empty() {
                        return Err(Problem::Answer("the host stopped short of a file"));
                    }
                }
                let from = (at - piece_at) as usize;
                let take = ((end - at) as usize).min(piece.len() - from);
                out.write_all(&piece[from..from + take]).map_err(Problem::Disk)?;
                at += take as u64;
                done += take as u64;
                if !progress(done, total) {
                    return Err(Problem::Stopped);
                }
            }
            out.set_modified(UNIX_EPOCH + Duration::from_secs(time)).map_err(Problem::Disk)
        })();
        if let Err(problem) = written {
            let _ = fs::remove_file(&part);
            return Err(problem);
        }
        fs::rename(&part, &local).map_err(Problem::Disk)?;
    }

    let keep: std::collections::HashSet<PathBuf> = files.iter().map(|(path, ..)| folder.join(path)).chain([folder.join(MARKER)]).collect();
    clean(folder, &|path| keep.contains(path)).map_err(Problem::Disk)?;
    mark(true)?;
    Ok(Copied { files: files.len(), fetched: wanted.len(), bytes: total })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_below_the_folder() {
        for good in ["a", "CM93/00300000/A/cell.A", "dir with space/chart.kap", "a..b/c"] {
            assert!(plain(good), "{good}");
        }
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a//b", "a/./b", "a\\b", "a/"] {
            assert!(!plain(bad), "{bad}");
        }
    }

    #[test]
    fn lists_that_cannot_be_true_are_refused_not_fatal() {
        // sizes that overflow the sum, a time past what the clock can hold
        assert!([u64::MAX, 2].iter().try_fold(0u64, |sum, &size| sum.checked_add(size)).is_none());
        assert!(UNIX_EPOCH.checked_add(Duration::from_secs(u64::MAX)).is_none());
    }
}
