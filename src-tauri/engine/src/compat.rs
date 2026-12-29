// Copyright © 2026 Wayne Davies. Free software under the GNU General Public License, version 3 or later.
// See LICENSE for the full text.
// SPDX-License-Identifier: GPL-3.0-or-later

//! Backups made by Keepr 1.5.4 stay readable, and the same files are recognised as already
//! backed up, whatever versions the encryption, compression and chunking libraries reach.
//!
//! `tests/fixtures/repo-1.5.4` is a real encrypted repository, and the constants below were
//! printed by the same code. Don't regenerate either to make a failing test pass: a failure here
//! means people's existing backups would stop opening, or upload again in full.

use crate::backend::Folder;
use crate::backup::{self, Control, Options, Remote, RemoteObject, RemoteSource};
use crate::repo::{Chunker, Repo, Secret};
use crate::restore::{self, Conflict, Target};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const PASSWORD: &str = "an old password";
const RECOVERY: &str = "HDDY603E-2EDZCDEX-3HXANWH3-HT6AFDX7-3A7EYK8Y-AY0874H1-CQAG";
const ROOT: &str = "s3://bucket/top";

const CUTS: [usize; 23] = [
    4194304, 1517219, 1372104, 1144958, 306153, 1248338, 1071638, 2110673, 1250734, 482527, 1604462, 1616174, 1529157, 1107651, 2787612,
    957239, 1212271, 575694, 1144802, 1405298, 1062191, 4194304, 713201,
];

/// Bytes that look random and are the same every time.
fn noise(seed: &str, len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    blake3::Hasher::new().update(seed.as_bytes()).finalize_xof().fill(&mut out);
    out
}

fn files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("notes/long.txt", "The same line, over and over.\n".repeat(700).into_bytes()),
        ("photo.jpg", noise("photo", 5000)),
        ("empty.txt", vec![]),
    ]
}

struct Bucket;

impl Remote for Bucket {
    fn objects(&self) -> io::Result<Vec<RemoteObject>> {
        Ok(files().into_iter().map(|(k, d)| RemoteObject { key: k.into(), size: d.len() as u64, mtime: 1, tag: "t".into() }).collect())
    }
    fn open(&self, key: &str) -> io::Result<Box<dyn io::Read + Send>> {
        let d = files().into_iter().find(|f| f.0 == key).ok_or(io::ErrorKind::NotFound)?.1;
        Ok(Box::new(io::Cursor::new(d)))
    }
}

fn options() -> Options {
    Options {
        plan: "p".into(),
        sources: vec![PathBuf::from(ROOT)],
        remote: vec![Some(RemoteSource(Arc::new(Bucket)))],
        ..Default::default()
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/repo-1.5.4")
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy(&e.path(), &t);
        } else {
            fs::copy(e.path(), t).unwrap();
        }
    }
}

/// How the chunker cuts zeros, noise and repeated text, one after the other.
fn cuts() -> Vec<usize> {
    let mut data = vec![0; 5 << 20];
    data.extend(noise("chunks", 24 << 20));
    data.extend("A line of a log file, much like the next.\n".repeat(100_000).into_bytes());
    let c = Chunker::default();
    backup::chunks(io::Cursor::new(data), &c).map(|c| c.unwrap().len()).collect()
}

#[test]
fn an_old_backup_opens_and_restores() {
    for secret in [Secret::Password(PASSWORD), Secret::RecoveryKey(RECOVERY)] {
        let dir = tempfile::tempdir().unwrap();
        copy(&fixture(), dir.path());
        let repo = Repo::open(Arc::new(Folder::new(dir.path())), secret).unwrap();
        let ctl = Control::default();
        assert_eq!(crate::check::run(&repo, 1.0, &ctl).unwrap().problems, Vec::<String>::new());
        let snap = repo.snapshots().unwrap().remove(0);
        let out = tempfile::tempdir().unwrap();
        let to = Target::Folder(out.path().into());
        let r = restore::run(&repo, &snap, &[ROOT.into()], &to, Conflict::Replace, &ctl).unwrap();
        assert_eq!((r.files, r.errors.len()), (3, 0));
        for (name, data) in files() {
            assert_eq!(fs::read(out.path().join("top").join(name)).unwrap(), data, "{name}");
        }
    }
}

#[test]
fn files_in_an_old_backup_are_not_stored_again() {
    let dir = tempfile::tempdir().unwrap();
    copy(&fixture(), dir.path());
    let repo = Arc::new(Repo::open(Arc::new(Folder::new(dir.path())), Secret::Password(PASSWORD)).unwrap());
    // No previous snapshot to compare with, so every file is read and cut up again.
    let s = backup::run(&repo, &options(), None, &Control::default()).unwrap();
    assert_eq!((s.stats.files, s.stats.read_bytes), (3, files().iter().map(|f| f.1.len() as u64).sum()));
    assert_eq!((s.stats.added_bytes, s.stats.stored_bytes), (0, 0));
}

#[test]
fn files_are_cut_in_the_same_places() {
    assert_eq!(cuts(), CUTS);
}

/// Writes the fixture and prints the constants. Kept to show how they were made (see the top).
#[test]
#[ignore]
fn record() {
    assert!(!fixture().exists(), "already recorded");
    let made = Repo::init(Arc::new(Folder::new(fixture())), Some(PASSWORD)).unwrap();
    let repo = Arc::new(made.repo);
    let mut s = backup::run(&repo, &options(), None, &Control::default()).unwrap();
    // Not this computer's name.
    let id = s.id;
    s.host = "old-computer".into();
    repo.save_snapshot(&mut s).unwrap();
    repo.forget(&id).unwrap();
    println!("RECOVERY {:?}\nCUTS {:?}", made.recovery_key, cuts());
}
