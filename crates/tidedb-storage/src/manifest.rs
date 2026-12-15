//! The manifest: the list of live SSTables, the source of truth after a restart.
//!
//! It is replaced atomically: write a temp file, fsync it, rename it over the old one and
//! fsync the directory. A crash leaves either the old list or the new one, never half of it.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{Result, StorageError};

pub const FILE: &str = "MANIFEST";
pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format_version: u32,
    pub next_file_id: u64,
    pub sstables: Vec<u64>,
}

impl Manifest {
    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(FILE);
        match std::fs::read(&path) {
            Ok(data) => {
                let m: Manifest = serde_json::from_slice(&data).map_err(|e| {
                    StorageError::corrupt(&path, format!("manifest does not parse: {e}"))
                })?;
                if m.format_version != FORMAT_VERSION {
                    return Err(StorageError::corrupt(
                        &path,
                        format!("unsupported format version {}", m.format_version),
                    ));
                }
                Ok(Some(m))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, dir: &Path, fsync: bool) -> Result<()> {
        let tmp = dir.join("MANIFEST.tmp");
        let data = serde_json::to_vec_pretty(self).expect("manifest serializes");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&data)?;
            crate::sync_file(&f, fsync)?;
        }
        std::fs::rename(&tmp, dir.join(FILE))?;
        crate::sync_dir(dir, fsync)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Manifest::load(dir.path()).unwrap(), None);
        let m = Manifest {
            format_version: FORMAT_VERSION,
            next_file_id: 9,
            sstables: vec![3, 5],
        };
        m.save(dir.path(), true).unwrap();
        assert_eq!(Manifest::load(dir.path()).unwrap(), Some(m));
        assert!(!dir.path().join("MANIFEST.tmp").exists());
    }
}
