// Copyright © 2026 Wayne Davies. Free software under the GNU General Public License, version 3 or later.
// See LICENSE for the full text.
// SPDX-License-Identifier: GPL-3.0-or-later

//! Taking a snapshot.
//!
//! Three passes:
//!
//! 1. **Look**: walk the sources, apply the exclusions, and compare each file with the previous
//!    snapshot. A file whose size, modified time, status-change time and inode all match keeps
//!    the previous snapshot's chunks without being read. (A full backup skips this comparison and
//!    re-reads everything; chunks already stored are still not stored again.)
//! 2. **Read**: read the files that need it, in parallel, chunk them and store new chunks.
//! 3. **Commit**: write the trees bottom-up, flush the last pack and the index, and write the
//!    snapshot last. Nothing half-done ever counts as a snapshot.
//!
//! Sources are only ever opened for reading. A source can also be a `Remote` (an S3 bucket):
//! its listing stands in for the walk, and its objects are streamed in to be chunked.

use crate::repo::{Kind, Repo, Snapshot, Stats};
use crate::tree::{Node, NodeKind, Tree};
use crate::{cancelled, Error, Id, Result};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub plan: String,
    pub sources: Vec<PathBuf>,
    /// Patterns: `*.tmp` matches a name anywhere, `node_modules/` a folder anywhere, and a path
    /// starting `/` or `~/` that path and everything in it.
    pub excludes: Vec<String>,
    /// Leave out what .gitignore files say to.
    pub gitignore: bool,
    /// Leave out files that are only in the cloud (OneDrive, iCloud Drive placeholders), rather
    /// than make macOS download them to read them.
    pub skip_dataless: bool,
    /// Leave out what apps have marked for backups to skip, as Time Machine does: their caches
    /// and scratch data carry the `com_apple_backup_excludeItem` attribute.
    pub skip_marked: bool,
    pub max_file_size: Option<u64>,
    /// Re-read every file instead of trusting unchanged metadata.
    pub full: bool,
    /// Paths never backed up whatever the rules say (the repository itself, when it is inside a source).
    pub skip_paths: Vec<PathBuf>,
    /// Where to read each source from, when not the source itself: a mounted APFS snapshot of its
    /// volume, so every file is read as it was at one moment. The snapshot keeps the original paths.
    pub read_from: Vec<Option<PathBuf>>,
    /// Folders macOS says changed since the previous snapshot. Any other folder is taken from the
    /// previous snapshot without being looked at. None: look at everything.
    pub changes: Option<Changes>,
    /// Sources that aren't folders on this Mac, by their place in `sources`; that source's path
    /// is then just its name ("s3://bucket/prefix").
    pub remote: Vec<Option<RemoteSource>>,
}

/// A source read over the network rather than from a disk.
pub trait Remote: Send + Sync {
    /// Everything in it, with keys relative to its top ("Photos/2024/a.jpg").
    fn objects(&self) -> std::io::Result<Vec<RemoteObject>>;
    fn open(&self, key: &str) -> std::io::Result<Box<dyn std::io::Read + Send>>;
}

#[derive(Clone, Debug)]
pub struct RemoteObject {
    pub key: String,
    pub size: u64,
    /// Modified time, nanoseconds since 1970.
    pub mtime: i64,
    /// Changes whenever the contents do (S3's ETag).
    pub tag: String,
}

#[derive(Clone)]
pub struct RemoteSource(pub Arc<dyn Remote>);

impl std::fmt::Debug for RemoteSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RemoteSource")
    }
}

/// A remote object's tag as a node's inode: the snapshot format has no field for it, and the
/// inode is what already says "the same file" alongside size and modified time.
fn tag_inode(tag: &str) -> u64 {
    u64::from_le_bytes(blake3::hash(tag.as_bytes()).as_bytes()[..8].try_into().unwrap())
}

/// A bucket's listing as folders.
#[derive(Default)]
struct RDir {
    dirs: BTreeMap<String, RDir>,
    files: BTreeMap<String, RemoteObject>,
}

impl RDir {
    fn from(objects: Vec<RemoteObject>) -> RDir {
        let mut top = RDir::default();
        for o in objects {
            // "folder/" objects are only markers; empty names ("a//b") aren't folders anyone made,
            // and "." and ".." aren't names at all: kept, they would lead a restore out of its folder.
            let parts: Vec<String> = o.key.split('/').filter(|p| !p.is_empty() && *p != "." && *p != "..").map(str::to_string).collect();
            if o.key.ends_with('/') || parts.is_empty() {
                continue;
            }
            let mut d = &mut top;
            for p in &parts[..parts.len() - 1] {
                d = d.dirs.entry(p.clone()).or_default();
            }
            d.files.insert(parts[parts.len() - 1].clone(), o);
        }
        top
    }
}

/// What changed since the previous snapshot, from macOS's record of file-system events.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    /// Folders with changes, and every folder above them.
    pub touched: HashSet<PathBuf>,
    /// Folders to look through in full (macOS lost track of the details below them).
    pub rescan: Vec<PathBuf>,
}

impl Changes {
    pub fn from_events(paths: impl IntoIterator<Item = PathBuf>, rescan: Vec<PathBuf>) -> Changes {
        let mut touched = HashSet::new();
        // In the app's form (paths.rs), as the walk asks about folders.
        let paths = paths.into_iter().map(|p| PathBuf::from(crate::paths::app(&p)));
        let rescan: Vec<PathBuf> = rescan.iter().map(|p| PathBuf::from(crate::paths::app(p))).collect();
        for p in paths {
            let mut cur = Some(p.as_path());
            while let Some(c) = cur {
                if !touched.insert(c.to_path_buf()) {
                    break; // its parents are in already
                }
                cur = c.parent();
            }
        }
        for r in &rescan {
            let mut cur = Some(r.as_path());
            while let Some(c) = cur {
                touched.insert(c.to_path_buf());
                cur = c.parent();
            }
        }
        Changes { touched, rescan }
    }

    /// Whether a folder can be taken from the previous snapshot as it was.
    pub fn unchanged(&self, dir: &Path) -> bool {
        !self.touched.contains(dir) && !self.rescan.iter().any(|r| dir.starts_with(r))
    }
}

pub const PHASE_LOOK: u8 = 0;
pub const PHASE_READ: u8 = 1;
pub const PHASE_COMMIT: u8 = 2;

#[derive(Default)]
pub struct Progress {
    pub phase: AtomicU8,
    pub files_seen: AtomicU64,
    pub files_to_read: AtomicU64,
    pub files_read: AtomicU64,
    pub bytes_to_read: AtomicU64,
    pub bytes_read: AtomicU64,
    pub current: Mutex<String>,
}

/// Shared between a running job and whoever watches it.
#[derive(Default)]
pub struct Control {
    pub cancel: AtomicBool,
    pub pause: AtomicBool,
    pub progress: Progress,
}

impl Control {
    /// Waits while paused; errors once cancelled.
    pub fn checkpoint(&self) -> Result<()> {
        while self.pause.load(Relaxed) && !self.cancel.load(Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        if self.cancel.load(Relaxed) {
            return Err(cancelled());
        }
        Ok(())
    }
}

/// macOS's flag for a file whose contents are in the cloud only.
#[cfg(target_os = "macos")]
const SF_DATALESS: u32 = 0x4000_0000;

/// Whether a file's contents are only in the cloud: macOS's dataless flag, or on Windows the
/// attributes cloud files carry until they're downloaded (recall on open or on reading, offline).
fn dataless(m: &fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    return std::os::macos::fs::MetadataExt::st_flags(m) & SF_DATALESS != 0;
    #[cfg(windows)]
    return std::os::windows::fs::MetadataExt::file_attributes(m) & (0x0040_0000 | 0x0004_0000 | 0x0000_1000) != 0;
    #[allow(unreachable_code)]
    {
        let _ = m;
        false
    }
}

/// The attribute an app sets (through `CSBackupSetItemExcluded` or `tmutil addexclusion`) on an
/// item backups should skip.
#[cfg(target_os = "macos")]
const EXCLUDE_ITEM: &[u8] = b"com.apple.metadata:com_apple_backup_excludeItem\0";

/// Whether an app has marked this item for backups to skip. Only the attribute's presence
/// matters, so this asks for its size and reads nothing. Windows has no such mark.
#[cfg(target_os = "macos")]
fn marked(p: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else { return false };
    unsafe { libc::getxattr(c.as_ptr(), EXCLUDE_ITEM.as_ptr().cast(), std::ptr::null_mut(), 0, 0, libc::XATTR_NOFOLLOW) >= 0 }
}

#[cfg(not(target_os = "macos"))]
fn marked(_p: &Path) -> bool {
    false
}

/// A plan's "leave out" rules: a name ("*.tmp"), a folder name ("node_modules/") or a path
/// ("~/Library/Caches"). Public so the app can say what a change to them would leave out.
pub struct Excluder {
    names: globset::GlobSet,
    dir_names: globset::GlobSet,
    paths: globset::GlobSet,
}

impl Excluder {
    pub fn new(patterns: &[String]) -> Result<Excluder> {
        let home = crate::paths::home();
        let (mut names, mut dirs, mut paths) =
            (globset::GlobSetBuilder::new(), globset::GlobSetBuilder::new(), globset::GlobSetBuilder::new());
        let glob = |p: &str| {
            // Windows' names are the same in any case.
            globset::GlobBuilder::new(p)
                .literal_separator(true)
                .case_insensitive(cfg!(windows))
                .build()
                .map_err(|e| Error::new(format!("The rule {p:?} isn't valid: {e}")))
        };
        for p in patterns.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
            let p = if let Some(rest) = p.strip_prefix("~/") { format!("{home}/{rest}") } else { p.to_string() };
            if crate::paths::is_absolute(&p) {
                let base = p.trim_end_matches('/');
                paths.add(glob(base)?);
                paths.add(glob(&format!("{base}/**"))?);
            } else if let Some(d) = p.strip_suffix('/') {
                dirs.add(glob(d)?);
            } else {
                names.add(glob(&p)?);
            }
        }
        let b = |s: globset::GlobSetBuilder| s.build().map_err(|e| Error::new(e.to_string()));
        Ok(Excluder { names: b(names)?, dir_names: b(dirs)?, paths: b(paths)? })
    }

    pub fn excluded(&self, path: &Path, name: &str, is_dir: bool) -> bool {
        self.names.is_match(name) || (is_dir && self.dir_names.is_match(name)) || self.paths.is_match(path)
    }
}

fn gitignored(ignores: &[ignore::gitignore::Gitignore], path: &Path, is_dir: bool) -> bool {
    for g in ignores.iter().rev() {
        match g.matched(path, is_dir) {
            ignore::Match::Ignore(_) => return true,
            ignore::Match::Whitelist(_) => return false,
            ignore::Match::None => {}
        }
    }
    false
}

/// A file left out for being only in the cloud or too big.
fn skips_file(opts: &Options, m: &fs::Metadata) -> bool {
    (opts.skip_dataless && dataless(m)) || opts.max_file_size.is_some_and(|max| m.len() > max)
}

/// The rules a backup leaves things out by, for one folder: so a file there that isn't in the
/// backup can be told apart as not backed up yet, rather than never to be.
pub struct Rules<'a> {
    opts: &'a Options,
    ex: Excluder,
    ignores: Vec<ignore::gitignore::Gitignore>,
}

impl<'a> Rules<'a> {
    /// For `dir`, a folder inside one of `opts.sources`; its .gitignore files from the source down apply.
    pub fn for_dir(opts: &'a Options, dir: &Path) -> Result<Rules<'a>> {
        let mut ignores = vec![];
        if let Some(src) = opts.sources.iter().find(|s| dir.starts_with(s)).filter(|_| opts.gitignore) {
            // Read where the files are: in the app's form on macOS, the native one on Windows.
            let mut d = crate::paths::native(&src.to_string_lossy());
            let rest: Vec<_> = dir.strip_prefix(src).unwrap_or(Path::new("")).components().collect();
            for c in std::iter::once(None).chain(rest.into_iter().map(Some)) {
                if let Some(c) = c {
                    d.push(c);
                }
                if d.join(".gitignore").is_file() {
                    let mut b = ignore::gitignore::GitignoreBuilder::new(&d);
                    b.add(d.join(".gitignore"));
                    if let Ok(g) = b.build() {
                        ignores.push(g);
                    }
                }
            }
        }
        Ok(Rules { opts, ex: Excluder::new(&opts.excludes)?, ignores })
    }

    /// Whether a backup leaves out the item at `path`, whose metadata is `m`.
    pub fn skips(&self, path: &Path, m: &fs::Metadata) -> bool {
        self.skips_at(path, &crate::paths::native(&path.to_string_lossy()), m)
    }

    /// As `skips`, for an item the backup knows as `logical` but reads at `physical` (they differ
    /// when a source is read through a snapshot's mount). The backup itself asks this, so what
    /// the restore screen marks as not backed up can't drift from what a backup leaves out.
    fn skips_at(&self, logical: &Path, physical: &Path, m: &fs::Metadata) -> bool {
        let name = logical.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let ft = m.file_type();
        let is_dir = ft.is_dir();
        // Sockets, pipes and devices aren't files anyone restores.
        !(is_dir || ft.is_file() || ft.is_symlink())
            || self.opts.skip_paths.iter().any(|s| logical.starts_with(s))
            || self.ex.excluded(logical, &name, is_dir)
            // .gitignore files and apps' marks are read where the item really is.
            || (self.opts.gitignore && gitignored(&self.ignores, physical, is_dir))
            || (self.opts.skip_marked && marked(physical))
            || (ft.is_file() && skips_file(self.opts, m))
    }
}

enum Entry {
    Dir(ScanDir),
    /// A file, and its place in the read list when it needs reading.
    File(Node, Option<usize>),
    Link(Node),
    /// A folder taken whole from the previous snapshot.
    Kept(Node),
}

struct ScanDir {
    node: Node,
    entries: Vec<Entry>,
}

struct Job {
    path: PathBuf,
    /// The path as people know it (not inside a snapshot's mount).
    shown: PathBuf,
    size: u64,
    /// The previous snapshot's version, kept if this one can't be read.
    previous: Option<Node>,
    /// A remote source's object: which source, and its key there.
    remote: Option<(usize, String)>,
}

struct Walk<'a> {
    repo: &'a Repo,
    opts: &'a Options,
    ctl: &'a Control,
    /// What to leave out; its .gitignore files are those of the folders being walked.
    rules: Rules<'a>,
    jobs: Vec<Job>,
    stats: Stats,
    /// (read from, shown as): a source read through a snapshot's mount.
    map: Option<(PathBuf, PathBuf)>,
}

/// A Windows file time (100 ns steps since 1601) as nanoseconds since 1970.
#[cfg(windows)]
fn unix_ns(t: u64) -> i64 {
    (t as i64 - 116_444_736_000_000_000) * 100
}

/// (modified, status-changed, inode, mode) as a snapshot keeps them. Windows has no status-change
/// time or inode in a file's listing: the creation time stands in for the one, and nothing for the
/// other, so there a file counts as unchanged by its size and its modified and creation times. Its
/// mode is read-only or not, as a Unix mode.
fn stamps(m: &fs::Metadata) -> (i64, i64, u64, u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (m.mtime() * 1_000_000_000 + m.mtime_nsec(), m.ctime() * 1_000_000_000 + m.ctime_nsec(), m.ino(), m.mode() & 0o7777)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let mode = if m.is_dir() {
            0o755
        } else if m.permissions().readonly() {
            0o444
        } else {
            0o644
        };
        (unix_ns(m.last_write_time()), unix_ns(m.creation_time()), 0, mode)
    }
}

/// A file's modified time as a snapshot keeps it, in nanoseconds since 1970.
pub fn modified_ns(m: &fs::Metadata) -> i64 {
    stamps(m).0
}

fn node_from(name: String, kind: NodeKind, m: &fs::Metadata) -> Node {
    let (mtime, ctime, inode, mode) = stamps(m);
    Node {
        name,
        kind,
        size: if kind == NodeKind::File { m.len() } else { 0 },
        mtime,
        ctime,
        inode,
        files: 0,
        mode,
        content: vec![],
        subtree: None,
        target: None,
    }
}

impl Walk<'_> {
    /// The path a snapshot knows an item by, in the app's form (paths.rs), for one read at `p`.
    fn logical(&self, p: &Path) -> PathBuf {
        match &self.map {
            Some((from, to)) => match p.strip_prefix(from) {
                #[cfg(windows)]
                Ok(rest) => {
                    let rest = rest.to_string_lossy().replace('\\', "/");
                    let to = to.to_string_lossy();
                    PathBuf::from(if rest.is_empty() { to.into_owned() } else { crate::paths::join(&to, &rest) })
                }
                #[cfg(not(windows))]
                Ok(rest) => to.join(rest),
                Err(_) => p.to_path_buf(),
            },
            None => p.to_path_buf(),
        }
    }

    /// A folder unchanged since the previous snapshot, by macOS's record.
    fn keep(&mut self, logical: &Path, prev: Option<&Node>) -> Option<Entry> {
        let ch = self.opts.changes.as_ref()?;
        let p = prev?;
        if self.opts.full || p.kind != NodeKind::Dir || p.subtree.is_none() || !ch.unchanged(logical) {
            return None;
        }
        self.stats.dirs += 1;
        self.stats.files += p.files;
        self.stats.bytes += p.size;
        Some(Entry::Kept(p.clone()))
    }

    fn note(&mut self, msg: String) {
        self.stats.error_count += 1;
        if self.stats.errors.len() < 50 {
            self.stats.errors.push(msg);
        }
    }

    /// The previous snapshot's version of an item that can't be looked at now, kept and counted.
    fn fallback(&mut self, prev: &Node) -> Entry {
        match prev.kind {
            NodeKind::Dir => {
                self.stats.dirs += 1;
                self.stats.files += prev.files;
                self.stats.bytes += prev.size;
            }
            NodeKind::File => {
                self.stats.files += 1;
                self.stats.bytes += prev.size;
            }
            NodeKind::Symlink => {}
        }
        Entry::Kept(prev.clone())
    }

    fn file(&mut self, name: String, path: &Path, m: &fs::Metadata, prev: Option<&Node>) -> Option<Entry> {
        if skips_file(self.opts, m) {
            return None;
        }
        let node = node_from(name, NodeKind::File, m);
        let shown = self.logical(path);
        Some(self.consider(node, prev, Job { path: path.to_path_buf(), shown, size: m.len(), previous: prev.cloned(), remote: None }))
    }

    /// A file found: kept as it was when it looks unchanged, else queued to be read.
    fn consider(&mut self, mut node: Node, prev: Option<&Node>, job: Job) -> Entry {
        self.stats.files += 1;
        self.stats.bytes += node.size;
        let unchanged = !self.opts.full
            && prev.is_some_and(|p| {
                p.kind == NodeKind::File && p.size == node.size && p.mtime == node.mtime && p.ctime == node.ctime && p.inode == node.inode
            })
            && prev.is_some_and(|p| p.content.iter().all(|c| self.repo.has(c)));
        if unchanged {
            node.content = prev.unwrap().content.clone();
            return Entry::File(node, None);
        }
        if prev.is_none() {
            self.stats.new_files += 1;
        } else if prev.is_some_and(|p| p.size != node.size || p.mtime != node.mtime || p.inode != node.inode) {
            self.stats.changed_files += 1;
        }
        self.ctl.progress.files_to_read.fetch_add(1, Relaxed);
        self.ctl.progress.bytes_to_read.fetch_add(node.size, Relaxed);
        self.jobs.push(job);
        Entry::File(node, Some(self.jobs.len() - 1))
    }

    /// A folder of a remote source, from its listing.
    fn remote_dir(&mut self, name: String, shown: &Path, d: RDir, prev: Option<Arc<Tree>>, src: usize) -> Result<ScanDir> {
        self.ctl.checkpoint()?;
        self.stats.dirs += 1;
        let node = Node {
            name,
            kind: NodeKind::Dir,
            size: 0,
            files: 0,
            mtime: 0,
            ctime: 0,
            inode: 0,
            mode: 0o755,
            content: vec![],
            subtree: None,
            target: None,
        };
        let mut entries = Vec::new();
        let RDir { dirs, files } = d;
        for (n, o) in files {
            let p = shown.join(&n);
            if dirs.contains_key(&n) {
                self.note(format!("{}: a folder has the same name, so this file is left out", p.display()));
                continue;
            }
            if self.rules.ex.excluded(&p, &n, false) || self.opts.max_file_size.is_some_and(|max| o.size > max) {
                continue;
            }
            self.ctl.progress.files_seen.fetch_add(1, Relaxed);
            let prev_node = prev.as_ref().and_then(|t| t.get(&n)).cloned();
            let node = Node {
                name: n,
                kind: NodeKind::File,
                size: o.size,
                files: 0,
                mtime: o.mtime,
                ctime: o.mtime,
                inode: tag_inode(&o.tag),
                mode: 0o644,
                content: vec![],
                subtree: None,
                target: None,
            };
            let job = Job { path: p.clone(), shown: p, size: o.size, previous: prev_node.clone(), remote: Some((src, o.key)) };
            let e = self.consider(node, prev_node.as_ref(), job);
            entries.push(e);
        }
        for (n, sub) in dirs {
            let p = shown.join(&n);
            if self.rules.ex.excluded(&p, &n, true) {
                continue;
            }
            self.ctl.progress.files_seen.fetch_add(1, Relaxed);
            let prev_tree = match prev.as_ref().and_then(|t| t.get(&n)).and_then(|n| n.subtree) {
                Some(id) => self.repo.load_tree(&id).ok(),
                None => None,
            };
            entries.push(Entry::Dir(self.remote_dir(n, &p, sub, prev_tree, src)?));
        }
        self.count_removed(&entries, &prev);
        Ok(ScanDir { node, entries })
    }

    /// Counts what the previous snapshot had here and this one doesn't.
    fn count_removed(&mut self, entries: &[Entry], prev: &Option<Arc<Tree>>) {
        let Some(t) = prev else { return };
        let here: HashSet<&str> = entries
            .iter()
            .map(|e| match e {
                Entry::Dir(d) => d.node.name.as_str(),
                Entry::File(n, _) | Entry::Link(n) | Entry::Kept(n) => n.name.as_str(),
            })
            .collect();
        for n in t.nodes.iter().filter(|n| !here.contains(n.name.as_str())) {
            self.stats.removed_files += match n.kind {
                NodeKind::File => 1,
                NodeKind::Dir => n.files,
                NodeKind::Symlink => 0,
            };
        }
    }

    /// A folder, looked through; `prev` is its node in the previous snapshot.
    fn dir(&mut self, name: String, path: &Path, m: &fs::Metadata, prev: Option<&Node>) -> Result<Entry> {
        self.ctl.checkpoint()?;
        // A listing that fails, at the start or part-way, counts as unreadable.
        let listing = fs::read_dir(path).and_then(|rd| {
            rd.map(|e| e.map(|e| (e.file_name().to_string_lossy().to_string(), e.path()))).collect::<std::io::Result<Vec<_>>>()
        });
        let mut names: Vec<(String, PathBuf)> = match listing {
            Ok(n) => n,
            Err(e) => {
                // Saved empty, the folder would look as if all in it had been deleted, and a backup
                // going by macOS's change record would keep that empty version from then on. So
                // its last good version is kept, as for a file that can't be read.
                let lp = self.logical(path);
                match prev.filter(|p| p.kind == NodeKind::Dir) {
                    Some(p) => {
                        self.note(format!("{}: {e}; the previous version is kept", lp.display()));
                        return Ok(self.fallback(p));
                    }
                    None => {
                        self.note(format!("{}: {e}", lp.display()));
                        vec![]
                    }
                }
            }
        };
        self.stats.dirs += 1;
        let node = node_from(name, NodeKind::Dir, m);
        let prev = prev.and_then(|n| n.subtree).and_then(|id| self.repo.load_tree(&id).ok());
        let pushed = if self.opts.gitignore && path.join(".gitignore").is_file() {
            let mut b = ignore::gitignore::GitignoreBuilder::new(path);
            b.add(path.join(".gitignore"));
            match b.build() {
                Ok(g) => {
                    self.rules.ignores.push(g);
                    true
                }
                Err(_) => false,
            }
        } else {
            false
        };
        names.sort();
        let mut entries = Vec::with_capacity(names.len());
        for (name, p) in names {
            let lp = self.logical(&p);
            let prev_node = prev.as_ref().and_then(|t| t.get(&name)).cloned();
            let m = match fs::symlink_metadata(&p) {
                Ok(m) => m,
                Err(e) => {
                    // Not to be looked at now: its last good version, if there is one.
                    let kept = if prev_node.is_some() { "; the previous version is kept" } else { "" };
                    self.note(format!("{}: {e}{kept}", lp.display()));
                    if let Some(pn) = &prev_node {
                        let e = self.fallback(pn);
                        entries.push(e);
                    }
                    continue;
                }
            };
            if self.rules.skips_at(&lp, &p, &m) {
                continue;
            }
            let ft = m.file_type();
            self.ctl.progress.files_seen.fetch_add(1, Relaxed);
            if ft.is_dir() {
                if let Some(kept) = self.keep(&lp, prev_node.as_ref()) {
                    entries.push(kept);
                    continue;
                }
                let e = self.dir(name, &p, &m, prev_node.as_ref())?;
                entries.push(e);
            } else if ft.is_file() {
                if let Some(e) = self.file(name, &p, &m, prev_node.as_ref()) {
                    entries.push(e);
                }
            } else if ft.is_symlink() {
                let mut n = node_from(name, NodeKind::Symlink, &m);
                n.target = fs::read_link(&p).ok().map(|t| t.to_string_lossy().to_string());
                // A Windows link says whether it leads to a folder; restore makes it the same way.
                #[cfg(windows)]
                if std::os::windows::fs::MetadataExt::file_attributes(&m) & 0x10 != 0 {
                    n.mode = 0o755;
                }
                entries.push(Entry::Link(n));
            }
        }
        if pushed {
            self.rules.ignores.pop();
        }
        self.count_removed(&entries, &prev);
        Ok(Entry::Dir(ScanDir { node, entries }))
    }
}

/// Cuts a file into chunks. Where it cuts decides what is recognised as already backed up, so it
/// must never change for a given chunker (compat.rs).
pub(crate) fn chunks<R: std::io::Read>(f: R, c: &crate::repo::Chunker) -> impl Iterator<Item = Result<Vec<u8>>> {
    fastcdc::v2020::StreamCDC::new(f, c.min as usize, c.avg as usize, c.max as usize)
        .map(|c| c.map(|c| c.data).map_err(|e| Error::new(e.to_string())))
}

/// Reads a file and stores its chunks.
fn read_file(repo: &Repo, ctl: &Control, job: &Job, remote: &[Option<RemoteSource>]) -> Result<Vec<Id>> {
    let f: Box<dyn std::io::Read + Send> = match &job.remote {
        Some((i, key)) => remote.get(*i).cloned().flatten().ok_or_else(|| Error::new("no remote source"))?.0.open(key)?,
        None => Box::new(fs::File::open(&job.path)?),
    };
    let c = &repo.config.chunker;
    let mut ids = Vec::new();
    let mut got = 0u64;
    for chunk in chunks(f, c) {
        ctl.checkpoint()?;
        let chunk = chunk?;
        ctl.progress.bytes_read.fetch_add(chunk.len() as u64, Relaxed);
        got += chunk.len() as u64;
        ids.push(repo.add(Kind::Data, &chunk)?.0);
    }
    // A download cut off early would otherwise look like a shorter file. (A local file may
    // really change size while it's read, when there's no still copy.)
    if job.remote.is_some() && got != job.size {
        return Err(Error::new(format!("only {got} of {} bytes arrived", job.size)));
    }
    Ok(ids)
}

pub fn run(repo: &Arc<Repo>, opts: &Options, parent: Option<&Snapshot>, ctl: &Control) -> Result<Snapshot> {
    let started = Instant::now();
    let _lock = repo.lock(false)?;
    let before = (repo.counters.added_bytes.load(Relaxed), repo.counters.stored_bytes.load(Relaxed), repo.counters.dup_bytes.load(Relaxed));

    // 1. Look.
    ctl.progress.phase.store(PHASE_LOOK, Relaxed);
    let prev_root = match parent {
        Some(p) => Some(repo.load_tree(&p.tree)?),
        None => None,
    };
    let rules = Rules { opts, ex: Excluder::new(&opts.excludes)?, ignores: vec![] };
    let mut w = Walk { repo, opts, ctl, rules, jobs: vec![], stats: Stats::default(), map: None };
    let mut roots = Vec::new();
    // Each source by its app path (paths.rs), which names it in the snapshot.
    let sources: Vec<PathBuf> = opts
        .sources
        .iter()
        .enumerate()
        .map(|(i, s)| if opts.remote.get(i).is_some_and(Option::is_some) { s.clone() } else { PathBuf::from(crate::paths::app(s)) })
        .collect();
    for (i, src) in sources.iter().enumerate() {
        let key = src.to_string_lossy().to_string();
        let prev = prev_root.as_ref().and_then(|t| t.get(&key)).cloned();
        if let Some(r) = opts.remote.get(i).cloned().flatten() {
            *ctl.progress.current.lock().unwrap() = format!("Listing {key}");
            let objects = r.0.objects().map_err(|e| Error::new(format!("{key} can't be listed: {e}")))?;
            let prev_tree = match prev.and_then(|n| n.subtree) {
                Some(id) => Some(repo.load_tree(&id)?),
                None => None,
            };
            roots.push(Entry::Dir(w.remote_dir(key, src, RDir::from(objects), prev_tree, i)?));
            continue;
        }
        let read = opts.read_from.get(i).cloned().flatten().unwrap_or_else(|| crate::paths::native(&key));
        w.map = (read != *src).then(|| (read.clone(), src.clone()));
        // A source that isn't there fails the backup: a snapshot without it would look like
        // everything in it had been deleted.
        let m = fs::metadata(&read).map_err(|e| Error::new(format!("{key} can't be read ({e}). Is its drive or share connected?")))?;
        if m.is_dir() {
            if let Some(kept) = w.keep(src, prev.as_ref()) {
                let Entry::Kept(mut n) = kept else { unreachable!() };
                n.name = key;
                roots.push(Entry::Kept(n));
                continue;
            }
            roots.push(w.dir(key, &read, &m, prev.as_ref())?);
        } else if let Some(e) = w.file(key, &read, &m, prev.as_ref()) {
            roots.push(e);
        }
    }

    // 2. Read.
    ctl.progress.phase.store(PHASE_READ, Relaxed);
    let jobs = std::mem::take(&mut w.jobs);
    // On the backup pool: half the cores, below normal priority (priority.rs).
    let results: Vec<Result<Vec<Id>>> = crate::priority::pool().install(|| {
        jobs.par_iter()
            .map(|job| {
                if ctl.cancel.load(Relaxed) {
                    return Err(cancelled());
                }
                *ctl.progress.current.lock().unwrap() = job.shown.to_string_lossy().to_string();
                let r = read_file(repo, ctl, job, &opts.remote);
                ctl.progress.files_read.fetch_add(1, Relaxed);
                r
            })
            .collect()
    });
    ctl.checkpoint()?;
    let mut stats = w.stats;
    let mut read_bytes = 0;
    let mut contents: Vec<Option<Vec<Id>>> = Vec::with_capacity(results.len());
    for (job, r) in jobs.iter().zip(results) {
        match r {
            Ok(ids) => {
                read_bytes += job.size;
                contents.push(Some(ids));
            }
            Err(e) if e == cancelled() => return Err(e),
            Err(e) => {
                let kept = if job.previous.is_some() { "; the previous version is kept" } else { "" };
                stats.error_count += 1;
                if stats.errors.len() < 50 {
                    stats.errors.push(format!("{}: {e}{kept}", job.shown.display()));
                }
                contents.push(None);
            }
        }
    }

    // 3. Commit.
    ctl.progress.phase.store(PHASE_COMMIT, Relaxed);
    fn build(repo: &Repo, entries: Vec<Entry>, contents: &mut [Option<Vec<Id>>], jobs: &[Job]) -> Result<Tree> {
        let mut t = Tree::default();
        for e in entries {
            match e {
                Entry::Dir(d) => {
                    let sub = build(repo, d.entries, contents, jobs)?;
                    let mut n = d.node;
                    // A folder's node carries what is below it, so an unchanged one can be kept
                    // next time without opening it.
                    for c in &sub.nodes {
                        match c.kind {
                            NodeKind::File => {
                                n.files += 1;
                                n.size += c.size;
                            }
                            NodeKind::Dir => {
                                n.files += c.files;
                                n.size += c.size;
                            }
                            NodeKind::Symlink => {}
                        }
                    }
                    n.subtree = Some(repo.save_tree(&sub)?);
                    t.nodes.push(n);
                }
                Entry::File(mut n, None) => {
                    n.content.shrink_to_fit();
                    t.nodes.push(n)
                }
                Entry::File(mut n, Some(i)) => match contents[i].take() {
                    Some(ids) => {
                        n.content = ids;
                        t.nodes.push(n);
                    }
                    // Unreadable now: the last good version, if there is one.
                    None => {
                        if let Some(p) = jobs[i].previous.clone() {
                            t.nodes.push(p);
                        }
                    }
                },
                Entry::Link(n) | Entry::Kept(n) => t.nodes.push(n),
            }
        }
        t.sort();
        Ok(t)
    }
    let root = build(repo, roots, &mut contents, &jobs)?;
    let tree = repo.save_tree(&root)?;
    repo.flush()?;

    stats.read_bytes = read_bytes;
    stats.added_bytes = repo.counters.added_bytes.load(Relaxed) - before.0;
    stats.stored_bytes = repo.counters.stored_bytes.load(Relaxed) - before.1;
    stats.dup_bytes = repo.counters.dup_bytes.load(Relaxed) - before.2;
    stats.duration_ms = started.elapsed().as_millis() as u64;
    let mut snap = Snapshot {
        id: Id::default(),
        time: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        plan: opts.plan.clone(),
        host: crate::repo::hostname(),
        sources: sources.iter().map(|s| s.to_string_lossy().to_string()).collect(),
        tree,
        parent: parent.map(|p| p.id),
        kind: if opts.full || parent.is_none() { "full".into() } else { "incremental".into() },
        stats,
    };
    repo.save_snapshot(&mut snap)?;
    Ok(snap)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::backend::Folder;
    use crate::crypto::Kdf;

    pub fn setup(pw: Option<&str>) -> (tempfile::TempDir, tempfile::TempDir, Arc<Repo>) {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let repo = Arc::new(Repo::init_with(Arc::new(Folder::new(dst.path())), pw, Kdf::fast()).unwrap().repo);
        (src, dst, repo)
    }

    pub fn opts(src: &Path) -> Options {
        Options { plan: "p".into(), sources: vec![src.to_path_buf()], ..Default::default() }
    }

    fn write(p: &Path, s: &[u8]) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    /// A bucket in memory: key → (contents, ETag).
    struct Fake(Mutex<BTreeMap<String, (Vec<u8>, String)>>);

    impl Remote for Fake {
        fn objects(&self) -> std::io::Result<Vec<RemoteObject>> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .map(|(k, (d, t))| RemoteObject { key: k.clone(), size: d.len() as u64, mtime: 1, tag: t.clone() })
                .collect())
        }
        fn open(&self, key: &str) -> std::io::Result<Box<dyn std::io::Read + Send>> {
            let d = self.0.lock().unwrap().get(key).map(|x| x.0.clone()).ok_or(std::io::ErrorKind::NotFound)?;
            Ok(Box::new(std::io::Cursor::new(d)))
        }
    }

    #[test]
    fn bucket_keys_cant_climb_out() {
        let o = |k: &str| RemoteObject { key: k.into(), size: 1, mtime: 1, tag: "t".into() };
        let d = RDir::from(vec![o("../evil"), o("a/./../b"), o(".."), o("ok.txt")]);
        assert_eq!(d.files.keys().collect::<Vec<_>>(), ["evil", "ok.txt"]);
        assert_eq!(d.dirs.keys().collect::<Vec<_>>(), ["a"]);
        assert_eq!(d.dirs["a"].files.keys().collect::<Vec<_>>(), ["b"]);
    }

    /// A source's name in a snapshot: its app path (paths.rs).
    pub fn key(p: &Path) -> String {
        crate::paths::app(p)
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_folder_keeps_its_previous_version() {
        let (src, _dst, repo) = setup(None);
        write(&src.path().join("locked/a.txt"), b"alpha");
        write(&src.path().join("b.txt"), b"beta");
        let s1 = run(&repo, &opts(src.path()), None, &Control::default()).unwrap();
        let locked = src.path().join("locked");
        fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
        let s2 = run(&repo, &opts(src.path()), Some(&s1), &Control::default());
        fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let s2 = s2.unwrap();
        if fs::read_dir(&locked).is_ok() && s2.stats.error_count == 0 {
            return; // running as root: nothing is unreadable
        }
        assert_eq!(s2.stats.error_count, 1, "{:?}", s2.stats.errors);
        assert_eq!((s2.stats.files, s2.stats.removed_files), (2, 0));
        let a = format!("{}/locked/a.txt", src.path().display());
        assert!(crate::browse::node_at(&repo, &s2, &a).unwrap().is_some());
    }

    #[test]
    fn backs_up_a_bucket() {
        let (_src, _dst, repo) = setup(None);
        let fake = Arc::new(Fake(Mutex::new(BTreeMap::new())));
        let put = |k: &str, d: &[u8], t: &str| fake.0.lock().unwrap().insert(k.into(), (d.to_vec(), t.into()));
        put("docs/a.txt", b"alpha", "e1");
        put("docs/", b"", "marker");
        put("b.txt", b"beta", "e2");
        let o = Options {
            plan: "p".into(),
            sources: vec![PathBuf::from("s3://bucket/top")],
            remote: vec![Some(RemoteSource(fake.clone()))],
            ..Default::default()
        };
        let s1 = run(&repo, &o, None, &Control::default()).unwrap();
        assert_eq!((s1.stats.files, s1.stats.new_files, s1.stats.read_bytes), (2, 2, 9));
        let n = crate::browse::node_at(&repo, &s1, "s3://bucket/top/docs/a.txt").unwrap().unwrap();
        assert_eq!(n.size, 5);

        // Same tags: nothing read. A new tag: read again. Gone: counted as removed.
        put("docs/a.txt", b"alpha2", "e3");
        fake.0.lock().unwrap().remove("b.txt");
        let s2 = run(&repo, &o, Some(&s1), &Control::default()).unwrap();
        assert_eq!((s2.stats.changed_files, s2.stats.removed_files, s2.stats.read_bytes), (1, 1, 6));
        let s3 = run(&repo, &o, Some(&s2), &Control::default()).unwrap();
        assert_eq!(s3.stats.read_bytes, 0);

        let out = tempfile::tempdir().unwrap();
        let t = crate::restore::Target::Folder(out.path().into());
        crate::restore::run(&repo, &s3, &["s3://bucket/top/docs".into()], &t, crate::restore::Conflict::Replace, &Control::default())
            .unwrap();
        assert_eq!(fs::read(out.path().join("top/docs/a.txt")).unwrap(), b"alpha2");
        assert!(crate::restore::destination(&s3, "s3://bucket/top/docs", &crate::restore::Target::Original).is_err());
    }

    #[test]
    fn incremental_reads_only_what_changed() {
        let (src, _dst, repo) = setup(Some("pw"));
        write(&src.path().join("a.txt"), b"alpha");
        write(&src.path().join("sub/b.txt"), &vec![3u8; 3_000_000]);
        let ctl = Control::default();
        let s1 = run(&repo, &opts(src.path()), None, &ctl).unwrap();
        assert_eq!(s1.stats.files, 2);
        assert_eq!(s1.stats.new_files, 2);
        assert_eq!(s1.kind, "full");

        std::thread::sleep(std::time::Duration::from_millis(20));
        write(&src.path().join("a.txt"), b"alpha, changed");
        let ctl = Control::default();
        let s2 = run(&repo, &opts(src.path()), Some(&s1), &ctl).unwrap();
        assert_eq!(s2.kind, "incremental");
        assert_eq!(ctl.progress.files_to_read.load(Relaxed), 1);
        assert_eq!(s2.stats.changed_files, 1);
        assert_eq!(s2.stats.read_bytes, 14);

        // A full backup reads everything but stores nothing new.
        let mut o = opts(src.path());
        o.full = true;
        let ctl = Control::default();
        let s3 = run(&repo, &o, Some(&s2), &ctl).unwrap();
        assert_eq!(ctl.progress.files_to_read.load(Relaxed), 2);
        assert_eq!(s3.stats.added_bytes, 0);
        fs::remove_file(src.path().join("a.txt")).unwrap();
        let s4 = run(&repo, &opts(src.path()), Some(&s3), &Control::default()).unwrap();
        assert_eq!(s4.stats.removed_files, 1);
        assert_eq!(s3.tree, s2.tree);
        assert_eq!(repo.snapshots().unwrap().len(), 4);
    }

    #[test]
    fn rules_tell_left_out_from_not_yet_backed_up() {
        let (src, _dst, _repo) = setup(None);
        write(&src.path().join(".gitignore"), b"*.log\n");
        write(&src.path().join("proj/run.log"), b"l");
        write(&src.path().join("proj/x.tmp"), b"t");
        write(&src.path().join("proj/main.rs"), b"fn main(){}");
        let mut o = opts(src.path());
        o.excludes = vec!["*.tmp".into()];
        o.gitignore = true;
        let dir = src.path().join("proj");
        let rules = Rules::for_dir(&o, &dir).unwrap();
        let skips = |n: &str| rules.skips(&dir.join(n), &fs::symlink_metadata(dir.join(n)).unwrap());
        assert!(skips("run.log"));
        assert!(skips("x.tmp"));
        assert!(!skips("main.rs"));
    }

    #[test]
    fn exclusions_and_missing_sources() {
        let (src, _dst, repo) = setup(None);
        write(&src.path().join("keep.txt"), b"k");
        write(&src.path().join("x.tmp"), b"t");
        write(&src.path().join("node_modules/m.js"), b"m");
        write(&src.path().join("proj/.gitignore"), b"build/\n*.log\n");
        write(&src.path().join("proj/build/out.o"), b"o");
        write(&src.path().join("proj/run.log"), b"l");
        write(&src.path().join("proj/main.rs"), b"fn main(){}");
        let mut o = opts(src.path());
        o.excludes = vec!["*.tmp".into(), "node_modules/".into(), format!("{}/proj/main.rs", key(src.path()))];
        o.gitignore = true;
        let s = run(&repo, &o, None, &Control::default()).unwrap();
        let root = repo.load_tree(&s.tree).unwrap();
        let top = repo.load_tree(&root.nodes[0].subtree.unwrap()).unwrap();
        let names: Vec<_> = top.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["keep.txt", "proj"]);
        let proj = repo.load_tree(&top.get("proj").unwrap().subtree.unwrap()).unwrap();
        let names: Vec<_> = proj.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec![".gitignore"]);

        let o = opts(&src.path().join("not-there"));
        let e = run(&repo, &o, None, &Control::default()).unwrap_err();
        assert!(e.0.contains("connected"), "{e}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn skips_what_apps_mark() {
        let (src, _dst, repo) = setup(None);
        write(&src.path().join("keep.txt"), b"k");
        write(&src.path().join("cache/c.bin"), b"c");
        write(&src.path().join("scratch.bin"), b"s");
        for n in ["cache", "scratch.bin"] {
            let c = std::ffi::CString::new(src.path().join(n).to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::setxattr(c.as_ptr(), EXCLUDE_ITEM.as_ptr().cast(), b"x".as_ptr().cast(), 1, 0, 0) }, 0);
        }
        let names = |o: &Options| {
            let s = run(&repo, o, None, &Control::default()).unwrap();
            let root = repo.load_tree(&s.tree).unwrap();
            let top = repo.load_tree(&root.nodes[0].subtree.unwrap()).unwrap();
            top.nodes.iter().map(|n| n.name.clone()).collect::<Vec<_>>()
        };
        let mut o = opts(src.path());
        assert_eq!(names(&o), vec!["cache", "keep.txt", "scratch.bin"]);
        o.skip_marked = true;
        assert_eq!(names(&o), vec!["keep.txt"]);
    }

    #[test]
    fn trusts_macos_about_unchanged_folders() {
        let (src, _dst, repo) = setup(None);
        write(&src.path().join("one/a"), b"a");
        write(&src.path().join("two/b"), b"b");
        let s1 = run(&repo, &opts(src.path()), None, &Control::default()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(&src.path().join("one/a"), b"a, unreported");
        write(&src.path().join("two/b"), b"b, reported");
        let mut o = opts(src.path());
        o.changes = Some(Changes::from_events([src.path().join("two")], vec![]));
        let ctl = Control::default();
        let s2 = run(&repo, &o, Some(&s1), &ctl).unwrap();
        assert_eq!(ctl.progress.files_to_read.load(Relaxed), 1);
        assert_eq!(s2.stats.files, 2, "the kept folder's files still count");
        let root = repo.load_tree(&s2.tree).unwrap();
        let top = repo.load_tree(&root.nodes[0].subtree.unwrap()).unwrap();
        assert_eq!(top.get("one").unwrap().files, 1);
        assert_eq!(top.get("one"), repo.load_tree(&repo.load_tree(&s1.tree).unwrap().nodes[0].subtree.unwrap()).unwrap().get("one"));
    }

    #[test]
    fn reads_through_a_snapshot_mount_but_records_the_real_paths() {
        let (src, _dst, repo) = setup(None);
        let mnt = tempfile::tempdir().unwrap();
        write(&mnt.path().join("x.txt"), b"as it was");
        let mut o = opts(src.path());
        o.read_from = vec![Some(mnt.path().to_path_buf())];
        o.excludes = vec![format!("{}/skip", key(src.path()))];
        write(&mnt.path().join("skip/y"), b"y");
        let s = run(&repo, &o, None, &Control::default()).unwrap();
        let root = repo.load_tree(&s.tree).unwrap();
        assert_eq!(root.nodes[0].name, key(src.path()));
        let top = repo.load_tree(&root.nodes[0].subtree.unwrap()).unwrap();
        let names: Vec<_> = top.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["x.txt"]);
    }

    #[test]
    fn cancelling_leaves_no_snapshot() {
        let (src, _dst, repo) = setup(None);
        write(&src.path().join("a"), b"a");
        let ctl = Control::default();
        ctl.cancel.store(true, Relaxed);
        assert_eq!(run(&repo, &opts(src.path()), None, &ctl).unwrap_err(), cancelled());
        assert!(repo.snapshots().unwrap().is_empty());
    }
}
