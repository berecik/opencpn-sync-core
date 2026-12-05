//! Chart files a host gives out, so that a client can keep a copy of its
//! own and work without the host.
//!
//! The host names groups of chart directories. For a client a group is a
//! list of files (path, size, time of change) and one stream of bytes: the
//! files one after the other in the order of the list. The client asks for
//! the stream from any byte on and gets a piece of at most [`CHUNK`]; it
//! cuts the stream into files by the sizes of the list. So small files
//! (a CM93 set has tens of thousands) cost no request each, a large file
//! never has to be in memory, and a broken copy goes on where it stopped.
//!
//! The list carries a version made of all paths, sizes and times. A piece
//! is only given for the version the client names; when the files changed
//! the client is told (409) and starts from the list again.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::{json, Value};
use sha1::{Digest, Sha1};

/// The most bytes of a group's stream given in one answer.
pub const CHUNK: u64 = 1024 * 1024;
/// The directories are looked through again when a client asks for the
/// groups and the last look is older than this.
const FRESH: Duration = Duration::from_secs(5);

/// A group of chart directories the host shares, as configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Share {
    pub name: String,
    pub dirs: Vec<PathBuf>,
}

struct Entry {
    /// As the client sees it: the directory's label and the path below it,
    /// with `/` between the parts.
    path: String,
    source: PathBuf,
    size: u64,
    /// Seconds since 1970.
    changed: u64,
    /// Where the file begins in the group's stream.
    start: u64,
}

struct Group {
    name: String,
    files: Vec<Entry>,
    bytes: u64,
    version: String,
}

/// Why a piece of a group's stream was not given.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No such group.
    Unknown,
    /// The files are not what the client's list says any more.
    Changed,
    /// Past the end of the stream.
    Beyond,
}

pub struct Shares {
    configured: Vec<Share>,
    groups: Vec<Group>,
    looked: Instant,
}

/// Files below `dir`, by path relative to it. Hidden entries and links are
/// left out: a link could lead anywhere on the host.
fn walk(dir: &Path, below: &str, out: &mut Vec<(String, PathBuf, u64, u64)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        let Ok(kind) = entry.file_type() else { continue };
        let path = if below.is_empty() { name.to_string() } else { format!("{below}/{name}") };
        if kind.is_dir() {
            walk(&entry.path(), &path, out);
        } else if kind.is_file() {
            let Ok(meta) = entry.metadata() else { continue };
            let changed = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            out.push((path, entry.path(), meta.len(), changed));
        }
    }
}

fn scan(share: &Share) -> Group {
    let mut found = Vec::new();
    let mut labels: Vec<String> = Vec::new();
    for dir in &share.dirs {
        // Two directories of one name must not land in one folder.
        let base = dir.file_name().and_then(|n| n.to_str()).unwrap_or("charts").to_string();
        let mut label = base.clone();
        let mut number = 2;
        while labels.contains(&label) {
            label = format!("{base}-{number}");
            number += 1;
        }
        walk(dir, &label, &mut found);
        labels.push(label);
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hash = Sha1::new();
    let mut files = Vec::with_capacity(found.len());
    let mut bytes = 0;
    for (path, source, size, changed) in found {
        hash.update(format!("{path}\0{size}\0{changed}\n").as_bytes());
        files.push(Entry { path, source, size, changed, start: bytes });
        bytes += size;
    }
    let version = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    Group { name: share.name.clone(), files, bytes, version }
}

impl Shares {
    pub fn new(configured: Vec<Share>) -> Shares {
        let groups = configured.iter().map(scan).collect();
        Shares { configured, groups, looked: Instant::now() }
    }

    pub fn len(&self) -> usize {
        self.groups.len()
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// The groups, for a client to choose from; looks at the directories
    /// again if the last look is not fresh.
    pub fn list(&mut self) -> Value {
        self.look();
        self.summary()
    }

    fn look(&mut self) {
        if self.looked.elapsed() > FRESH {
            self.groups = self.configured.iter().map(scan).collect();
            self.looked = Instant::now();
        }
    }

    /// The groups as last looked at.
    pub fn summary(&self) -> Value {
        Value::Array(self.groups.iter().map(|g| json!({ "name": g.name, "files": g.files.len(), "bytes": g.bytes, "version": g.version })).collect())
    }

    /// The files of a group: `[path, size, changed]` each, in the order of
    /// the stream. Looks at the directories again like [`Shares::list`].
    pub fn index(&mut self, name: &str) -> Option<Value> {
        self.look();
        let group = self.groups.iter().find(|g| g.name == name)?;
        let files: Vec<Value> = group.files.iter().map(|f| json!([f.path, f.size, f.changed])).collect();
        Some(json!({ "name": group.name, "version": group.version, "bytes": group.bytes, "chunk": CHUNK, "files": files }))
    }

    /// At most [`CHUNK`] bytes of the group's stream from byte `at` on.
    /// Empty at the very end of the stream.
    pub fn data(&self, name: &str, version: &str, at: u64) -> Result<Vec<u8>, Refusal> {
        let group = self.groups.iter().find(|g| g.name == name).ok_or(Refusal::Unknown)?;
        if group.version != version {
            return Err(Refusal::Changed);
        }
        if at > group.bytes {
            return Err(Refusal::Beyond);
        }
        let want = CHUNK.min(group.bytes - at) as usize;
        let mut out = Vec::with_capacity(want);
        // the file `at` falls into: the last one that starts at or before it
        let mut index = group.files.partition_point(|f| f.start <= at).saturating_sub(1);
        let mut at = at;
        while out.len() < want {
            let Some(entry) = group.files.get(index) else { return Err(Refusal::Changed) };
            let skip = at - entry.start;
            let take = ((entry.size - skip) as usize).min(want - out.len());
            if take > 0 {
                let before = out.len();
                out.resize(before + take, 0);
                let read = File::open(&entry.source).and_then(|mut file| {
                    // a file that shrank or grew is not the file of the list
                    if file.metadata()?.len() != entry.size {
                        return Err(std::io::ErrorKind::InvalidData.into());
                    }
                    file.seek(SeekFrom::Start(skip))?;
                    file.read_exact(&mut out[before..])
                });
                if read.is_err() {
                    return Err(Refusal::Changed);
                }
                at += take as u64;
            }
            index += 1;
        }
        Ok(out)
    }
}
