//! Pin the requested file at prompt time. Chromium reads uploads lazily, so
//! give it a private copy rather than a pathname the caller can replace.
use anyhow::{Result, ensure};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const LIMIT: u64 = 8 * 1024 * 1024;

pub(super) struct Selection {
    file: File,
    name: String,
    stamp: (u64, i64, i64),
}

fn stamp(file: &File) -> Result<(u64, i64, i64)> {
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= LIMIT,
        "Choose a regular file up to 8 MiB"
    );
    Ok((metadata.len(), metadata.ctime(), metadata.ctime_nsec()))
}

impl Selection {
    pub(super) fn open(raw: &str) -> Result<Self> {
        let path = Path::new(raw);
        ensure!(
            raw.len() <= 512
                && raw.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
                && path.is_absolute()
                && path.is_file()
                && path.canonicalize()? == path,
            "Choose a canonical absolute file, not a symlink"
        );
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        Ok(Self {
            stamp: stamp(&file)?,
            file,
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
        })
    }

    pub(super) fn approve(self) -> Result<Snapshot> {
        ensure!(
            self.stamp == stamp(&self.file)?,
            "File changed while awaiting approval"
        );
        let dir = std::env::temp_dir().join(format!("herdr-upload-{}", super::token()?));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let snapshot = Snapshot(dir.join(self.name));
        let mut output = File::create_new(&snapshot.0)?;
        let mut input = self.file.take(LIMIT + 1);
        let size = std::io::copy(&mut input, &mut output)?;
        output.flush()?;
        ensure!(
            size == self.stamp.0 && self.stamp == stamp(input.get_ref())?,
            "File changed during upload"
        );
        Ok(snapshot)
    }
}

pub(super) struct Snapshot(pub(super) PathBuf);
impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = fs::remove_dir(self.0.parent().unwrap());
    }
}

#[test]
fn refuses_changed_file_and_cleans_approved_copy() {
    let path = std::env::temp_dir().join(super::token().unwrap());
    fs::write(&path, b"first").unwrap();
    let selection = Selection::open(path.to_str().unwrap()).unwrap();
    fs::write(&path, b"second").unwrap();
    assert!(selection.approve().is_err());
    let snapshot = Selection::open(path.to_str().unwrap())
        .unwrap()
        .approve()
        .unwrap();
    fs::remove_file(path).unwrap();
    let copy = snapshot.0.clone();
    assert_eq!(fs::read(&copy).unwrap(), b"second");
    drop(snapshot);
    assert!(!copy.exists());
}
