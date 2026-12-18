use super::adm::Adm;
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attachment {
    pub id: String,
    directory: PathBuf,
    identity: DirectoryIdentity,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct DirectoryIdentity {
    device: u64,
    inode: u64,
    created: SystemTime,
}

impl DirectoryIdentity {
    #[cfg(target_os = "linux")]
    fn read(path: &Path) -> Result<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = std::fs::symlink_metadata(path).context("External ADM session is gone")?;
        ensure!(
            metadata.is_dir() && metadata.mode() & 0o777 == 0o700,
            "ADM session directory is not private"
        );
        // Named IDs are reusable; ADM's public directory identifies the original instance.
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            created: metadata
                .created()
                .context("Cannot identify the original ADM session directory")?,
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn read(_: &Path) -> Result<Self> {
        anyhow::bail!("External ADM attachment requires Linux")
    }
}

fn session_id(id: &str) -> bool {
    if let Some(suffix) = id.strip_prefix("s-") {
        return suffix.len() == 6 && suffix.bytes().all(|c| c.is_ascii_alphanumeric());
    }
    id.strip_prefix("n-").is_some_and(|name| {
        name.len() <= 30
            && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    })
}

impl Attachment {
    pub fn discover(id: String, namespace: &str) -> Result<Self> {
        ensure!(
            cfg!(target_os = "linux"),
            "External ADM attachment requires Linux"
        );
        ensure!(session_id(&id), "Use an exact session ID from adm list");
        let info = Adm::command(&["info", &id], None, None)?;
        ensure!(info["id"] == id, "ADM session ID mismatch");
        let directory = PathBuf::from(
            info["directory"]
                .as_str()
                .context("ADM did not report a session directory")?,
        );
        let attachment = Self::bind(id, directory)?;
        let path = attachment.directory.canonicalize()?;
        let owned = Adm::owned_root(namespace);
        ensure!(
            !path.starts_with(owned.canonicalize().unwrap_or(owned)),
            "Use Desktop recovery for Herdr-owned sessions"
        );
        attachment.info(&attachment.adm())?;
        Ok(attachment)
    }

    pub(super) fn bind(id: String, directory: PathBuf) -> Result<Self> {
        ensure!(
            Self::valid_target(&id, &directory),
            "Invalid ADM session directory"
        );
        let identity = DirectoryIdentity::read(&directory)?;
        Ok(Self {
            id,
            directory,
            identity,
        })
    }

    fn valid_target(id: &str, directory: &Path) -> bool {
        session_id(id)
            && directory.is_absolute()
            && directory.file_name().is_some_and(|name| name == id)
            && !directory
                .components()
                .any(|part| part == std::path::Component::ParentDir)
    }

    pub fn valid(&self) -> bool {
        Self::valid_target(&self.id, &self.directory)
    }

    pub(super) fn adm(&self) -> Adm {
        Adm::selected(&self.directory, &self.id)
    }

    pub(super) fn verify(&self) -> Result<()> {
        ensure!(
            DirectoryIdentity::read(&self.directory)? == self.identity,
            "External ADM session was replaced; select it again to attach"
        );
        Ok(())
    }

    pub(super) fn info(&self, adm: &Adm) -> Result<Value> {
        self.verify()?;
        let info = adm.info()?;
        self.verify()?;
        ensure!(
            info["status"] == "running",
            "External ADM session is not running"
        );
        ensure!(
            info["capabilities"]["stream"] == true,
            "External ADM session has no private stream"
        );
        Ok(info)
    }
}

#[test]
fn external_desktop_ids_are_canonical_and_never_paths_or_options() {
    for id in ["s-aB1234", "n-running-desktop"] {
        assert!(session_id(id));
    }
    for id in [
        "--help",
        "../n-other",
        "n-../other",
        "n-",
        "s-a/bcd1",
        "n-UPPER",
        "session",
    ] {
        assert!(!session_id(id), "accepted {id}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn external_desktop_cannot_reconnect_to_a_reused_id_or_symlink() {
    use std::os::unix::fs::{DirBuilderExt as _, symlink};
    let temp = crate::test_tmp().join(format!("herdr-adm-{}", super::secret().unwrap()));
    std::fs::create_dir(&temp).unwrap();
    let id = "n-reusable";
    let directory = temp.join(id);
    let old = temp.join("old");
    let mkdir = |path: &Path| std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    mkdir(&directory);
    let attachment = Attachment::bind(id.into(), directory.clone()).unwrap();
    assert!(attachment.verify().is_ok());
    std::fs::rename(&directory, &old).unwrap();
    assert!(attachment.verify().is_err());
    symlink(&old, &directory).unwrap();
    assert!(attachment.verify().is_err());
    std::fs::remove_file(&directory).unwrap();
    mkdir(&directory);
    assert!(attachment.verify().is_err());
    std::fs::remove_dir_all(temp).unwrap();
}
