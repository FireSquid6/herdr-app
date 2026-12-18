//! ADM-backed private workspaces. Layout documents contain no runtime addresses or grants.
mod adm;
mod attachment;
mod rfb;
pub(crate) use attachment::Attachment;
mod transport;
pub(crate) use transport::{Desktop, Route, attachment_control, run_worker};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[cfg(unix)]
type Socket = std::os::unix::net::UnixStream;
#[cfg(windows)]
type Socket = uds_windows::UnixStream;

const MAX_JSON: u64 = 192 << 10;
const MAX_PNG: usize = 3 << 20;

pub(crate) fn secret() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|err| anyhow::anyhow!("Cannot generate desktop credential: {err}"))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

fn is_secret(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn dimensions(width: u16, height: u16, remote: bool) -> Result<()> {
    let pixels = u32::from(width) * u32::from(height);
    ensure!(
        width > 0 && height > 0 && width <= 4096 && height <= 4096,
        "Invalid desktop resolution"
    );
    ensure!(
        pixels <= if remote { 1280 * 720 } else { 3840 * 2160 },
        "Resolution exceeds desktop pixel budget"
    );
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub id: String,
    pub machine: Option<String>,
    pub peer: Option<String>,
    pub width: u16,
    pub height: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<Attachment>,
}

pub(crate) fn local_namespace() -> Result<String> {
    let home = std::path::absolute(crate::mods::app_dir())?;
    Ok(format!("local:{}", home.display()))
}

impl Record {
    pub fn valid(&self) -> bool {
        is_secret(&self.id)
            && self.machine.is_some() == self.peer.is_some()
            && self.attachment.as_ref().is_none_or(|attachment| self.machine.is_none() && attachment.valid())
            && dimensions(self.width, self.height, self.peer.is_some()).is_ok()
    }
}

fn registry(external: bool) -> PathBuf {
    crate::mods::app_dir().join(if external { "desktop-attachments.json" } else { "desktop-owners.json" })
}

fn read_records(external: bool) -> Result<BTreeMap<String, Record>> {
    let data = match std::fs::read(registry(external)) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.into()),
    };
    let records: BTreeMap<String, Record> = serde_json::from_slice(&data)?;
    ensure!(
        records.values().all(|record| record.valid() && record.attachment.is_some() == external),
        "Invalid desktop registry"
    );
    let ids: std::collections::BTreeSet<_> = records.values().map(|record| &record.id).collect();
    ensure!(ids.len() == records.len(), "Duplicate desktop ownership record");
    Ok(records)
}

pub(crate) fn records() -> Result<BTreeMap<String, Record>> {
    let mut records = read_records(false)?;
    for (pane, attachment) in read_records(true)? {
        ensure!(records.insert(pane, attachment).is_none(), "Duplicate desktop pane record");
    }
    Ok(records)
}

pub(crate) fn persist(records: &BTreeMap<String, Record>, external: bool) -> Result<()> {
    let path = registry(external);
    let records: BTreeMap<_, _> = records.iter()
        .filter(|(_, record)| record.attachment.is_some() == external)
        .collect();
    let temp = path.with_file_name(format!(".desktop-owners-{}", secret()?));
    let result = (|| -> Result<()> {
        use std::io::Write as _;
        let mut file = private_file(&temp)?;
        file.write_all(&serde_json::to_vec(&records)?)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, &path)?;
        #[cfg(unix)]
        std::fs::File::open(path.parent().unwrap())?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

pub(crate) fn private_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

#[test]
fn owned_desktop_records_keep_the_existing_wire_shape() {
    let saved = serde_json::json!({
        "id": "0".repeat(32), "machine": null, "peer": null, "width": 1280, "height": 720
    });
    let record: Record = serde_json::from_value(saved.clone()).unwrap();
    assert!(record.valid());
    assert_eq!(serde_json::to_value(record).unwrap(), saved);
}

#[test]
fn runtime_ids_are_not_paths_and_route_must_be_pinned() {
    let mut record = Record {
        id: "0".repeat(32),
        machine: Some("remote".into()),
        peer: None,
        width: 1280,
        height: 720,
        attachment: None,
    };
    assert!(!record.valid());
    record.peer = Some("id".into());
    assert!(record.valid());
    record.id.replace_range(..1, "/");
    assert!(!record.valid());
}
