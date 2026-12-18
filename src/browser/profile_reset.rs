use super::policy::profile_path;
use std::{
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

const RETIRED: &[u8] = b"herdr retired CEF profile\n";

// Chromium can still have asynchronous disk work after the request context
// drops. Never reuse its pathname, even across an app crash or restart.
fn generations(root: &Path, workspace: &str) -> impl Iterator<Item = PathBuf> {
    let base = profile_path(root, workspace);
    (0..).map(move |generation| {
        if generation == 0 {
            base.clone()
        } else {
            base.with_extension(format!("cef-{generation}"))
        }
    })
}

fn retired_dir(path: &Path) -> PathBuf {
    path.with_file_name(format!(
        "{}.retired",
        path.file_name().unwrap().to_string_lossy()
    ))
}

fn is_retired(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(false),
        Ok(meta)
            if meta.is_file()
                && meta.len() == RETIRED.len() as u64
                && fs::read(path)? == RETIRED =>
        {
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
        _ => Err(io::Error::other("Invalid browser profile path")),
    }
}

pub(crate) fn active_path(root: &Path, workspace: &str) -> io::Result<PathBuf> {
    for path in generations(root, workspace) {
        if !is_retired(&path)? {
            return Ok(path);
        }
        match fs::symlink_metadata(retired_dir(&path)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
            Ok(_) => {
                return Err(io::Error::other(
                    "Browser data clearing is incomplete; run Clear Workspace Browser Data again",
                ));
            }
        }
    }
    unreachable!()
}

pub(super) struct ProfileReset {
    // Pin the checked parent across CEF callbacks.
    root: File,
    workspace: String,
    core: String,
}

impl ProfileReset {
    pub(super) fn open(root: &Path, workspace: &str, core: &str) -> io::Result<Self> {
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(root)?;
        let reset = Self {
            root,
            workspace: workspace.into(),
            core: core.into(),
        };
        reset.verify_owner()?;
        Ok(reset)
    }

    pub(super) fn verify_owner(&self) -> io::Result<()> {
        let core = &self.core;
        let marker = profile_path(&self.anchored(), &self.workspace).with_extension("owner");
        let owner = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(marker)?;
        let metadata = owner.metadata()?;
        if core.is_empty() || !metadata.is_file() || metadata.len() != core.len() as u64 {
            return Err(io::Error::other(
                "The profile is not approved for this local core",
            ));
        }
        let mut id = Vec::new();
        owner.take(core.len() as u64 + 1).read_to_end(&mut id)?;
        if id != core.as_bytes() {
            return Err(io::Error::other(
                "The profile is not approved for this local core",
            ));
        }
        Ok(())
    }

    fn anchored(&self) -> PathBuf {
        fd_path(&self.root)
    }

    pub(super) fn root_path(&self) -> io::Result<PathBuf> {
        self.anchored().canonicalize()
    }

    pub(super) fn target(&self) -> io::Result<PathBuf> {
        for path in generations(&self.anchored(), &self.workspace) {
            if !is_retired(&path)? {
                return Ok(path.file_name().unwrap().into());
            }
        }
        unreachable!()
    }

    pub(super) fn clear(&self, target: &Path) -> io::Result<()> {
        if self.target()?.file_name() != target.file_name() {
            return Err(io::Error::other("The workspace browser profile changed"));
        }
        for path in generations(&self.anchored(), &self.workspace) {
            let retired = retired_dir(&path);
            if is_retired(&path)? {
                remove_retired(&self.root, &retired)?;
                continue;
            }
            if path.file_name() != target.file_name() {
                return Err(io::Error::other("The workspace browser profile changed"));
            }
            if !path.try_exists()? {
                return Ok(());
            }
            open_profile_dir(&self.root, path.file_name().unwrap())?;
            if !is_retired(&retired)? {
                let mut marker = File::create_new(&retired)?;
                marker.write_all(RETIRED)?;
                marker.sync_all()?;
            }
            // Atomically replace the old directory with a file. Any late CEF
            // I/O cannot recreate a profile at the retired pathname.
            let from = CString::new(path.file_name().unwrap().as_bytes())?;
            let to = CString::new(retired.file_name().unwrap().as_bytes())?;
            let fd = self.root.as_raw_fd();
            if unsafe { libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), libc::RENAME_EXCHANGE) }
                != 0
            {
                return Err(io::Error::last_os_error());
            }
            self.root.sync_all()?;
            return remove_retired(&self.root, &retired);
        }
        unreachable!()
    }
}

fn fd_path(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn remove_retired(root: &File, path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => remove_tree(root, path.file_name().unwrap()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        _ => Err(io::Error::other("Invalid retired browser profile path")),
    }
}

fn open_profile_dir(parent: &File, name: &OsStr) -> io::Result<File> {
    let basename = CString::new(name.as_bytes())?;
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64;
    // A bind mount could point into a different workspace even on the same filesystem.
    how.resolve = libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent.as_raw_fd(),
            basename.as_ptr(),
            &raw const how,
            size_of::<libc::open_how>(),
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        return Err(match error.raw_os_error() {
            Some(libc::EXDEV) => {
                io::Error::other("Browser data clearing does not cross mount points")
            }
            Some(libc::ENOSYS) => {
                io::Error::other("Browser data clearing requires Linux 5.6 or newer")
            }
            _ => error,
        });
    }
    Ok(unsafe { File::from_raw_fd(fd as libc::c_int) })
}

fn remove_tree(parent: &File, name: &OsStr) -> io::Result<()> {
    let dir = open_profile_dir(parent, name)?;
    for entry in fs::read_dir(fd_path(&dir))? {
        let entry = entry?;
        let result = if entry.file_type()?.is_dir() {
            remove_tree(&dir, &entry.file_name())
        } else {
            // Unlink files and symlinks without opening their targets.
            fs::remove_file(entry.path())
        };
        if let Err(error) = result
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
    }
    fs::remove_dir(fd_path(parent).join(name))
}

#[cfg(test)]
mod browser_profile_reset_tests {
    use super::*;
    use std::{
        os::unix::fs::symlink,
        sync::atomic::{AtomicUsize, Ordering},
    };

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "herdr-clear-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn profile(&self, workspace: &str, core: &str) -> PathBuf {
            let path = profile_path(&self.0, workspace);
            fs::create_dir(&path).unwrap();
            fs::write(path.with_extension("owner"), core).unwrap();
            fs::write(path.join("Cookies"), workspace).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn clears_only_owned_profile_and_never_reuses_its_path() {
        let scratch = Scratch::new();
        let path = scratch.profile("../selected", "core");
        let other = scratch.profile("other", "core");
        let storage = path.join("Site Storage");
        fs::create_dir(&storage).unwrap();
        fs::write(storage.join("data"), "old profile data").unwrap();
        symlink(&other, storage.join("linked-storage")).unwrap();
        assert!(ProfileReset::open(&scratch.0, "../selected", "wrong-core").is_err());
        let reset = ProfileReset::open(&scratch.0, "../selected", "core").unwrap();
        reset.clear(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), RETIRED);
        assert!(!retired_dir(&path).exists());
        assert!(fs::write(path.join("late-cookie"), "late").is_err());
        assert_eq!(fs::read_to_string(other.join("Cookies")).unwrap(), "other");
        let next = active_path(&scratch.0, "../selected").unwrap();
        assert_ne!(path, next);
        fs::create_dir(&next).unwrap();
        assert!(
            reset.clear(&path).is_err(),
            "stale confirmation cannot clear the new generation"
        );
        fs::write(next.join("Cookies"), "second generation").unwrap();
        reset.clear(&next).unwrap();
        assert_ne!(next, active_path(&scratch.0, "../selected").unwrap());
        assert_eq!(
            fs::read_to_string(path.with_extension("owner")).unwrap(),
            "core"
        );
    }

    #[test]
    fn rejects_symlink_profiles_and_recovers_an_interrupted_retirement() {
        let scratch = Scratch::new();
        let path = scratch.profile("selected", "core");
        let other = scratch.profile("other", "core");
        let retired = retired_dir(&path);
        fs::rename(&path, &retired).unwrap();
        symlink(&other, &path).unwrap();
        let reset = ProfileReset::open(&scratch.0, "selected", "core").unwrap();
        assert!(reset.target().is_err());
        fs::remove_file(&path).unwrap();
        fs::write(&path, RETIRED).unwrap();
        assert!(
            active_path(&scratch.0, "selected").is_err(),
            "no reopening before cleanup"
        );
        reset.clear(&reset.target().unwrap()).unwrap();
        assert!(!retired.exists());
        assert_eq!(fs::read_to_string(other.join("Cookies")).unwrap(), "other");
        let alias = scratch.0.join("alias");
        symlink(&scratch.0, &alias).unwrap();
        assert!(ProfileReset::open(&alias, "selected", "core").is_err());
    }
}
