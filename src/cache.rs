use std::fs;
use std::io::ErrorKind;

use serde::{Deserialize, Serialize};
use serde_json::ser::{PrettyFormatter, Serializer};

use crate::error::{EnvyError, Result};
use crate::fs_ops;
use crate::paths::SystemPaths;
use crate::pci::PciBusId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheData {
    pub nvidia_gpu_pci_bus: String,
}

impl CacheData {
    pub fn from_bus_id(bus_id: &PciBusId) -> Self {
        Self {
            nvidia_gpu_pci_bus: bus_id.to_xorg_bus_id(),
        }
    }

    pub fn parsed_bus_id(&self) -> Result<PciBusId> {
        PciBusId::parse_xorg_bus_id(&self.nvidia_gpu_pci_bus)
    }

    pub fn to_pretty_json(&self) -> Result<String> {
        let mut buffer = Vec::new();
        let formatter = PrettyFormatter::with_indent(b"    ");
        let mut serializer = Serializer::with_formatter(&mut buffer, formatter);
        self.serialize(&mut serializer)
            .map_err(|source| EnvyError::CacheSerialize { source })?;
        String::from_utf8(buffer).map_err(|err| EnvyError::Io {
            context: "cache JSON was not valid UTF-8".to_owned(),
            path: std::path::PathBuf::from("cache.json"),
            source: std::io::Error::new(ErrorKind::InvalidData, err),
        })
    }
}

pub fn read_cache(paths: &SystemPaths) -> Result<Option<CacheData>> {
    let cache_path = paths.cache_file();
    let Some(bytes) = fs_ops::read_regular_file_bounded(&cache_path)? else {
        return Ok(None);
    };
    let content = String::from_utf8(bytes).map_err(|err| EnvyError::Io {
        context: "cache file is not valid UTF-8".to_owned(),
        path: cache_path.clone(),
        source: std::io::Error::new(ErrorKind::InvalidData, err),
    })?;

    let data: CacheData =
        serde_json::from_str(&content).map_err(|source| EnvyError::CacheParse {
            path: cache_path,
            source,
        })?;
    // Validate PCI bus syntax on read so corrupted/tampered cache fails fast.
    let _ = data.parsed_bus_id()?;
    Ok(Some(data))
}

pub fn read_cache_raw(paths: &SystemPaths) -> Result<String> {
    let cache_path = paths.cache_file();
    let Some(bytes) = fs_ops::read_regular_file_bounded(&cache_path)? else {
        return Err(EnvyError::CacheNotFound { path: cache_path });
    };
    String::from_utf8(bytes).map_err(|err| EnvyError::Io {
        context: "cache file is not valid UTF-8".to_owned(),
        path: cache_path,
        source: std::io::Error::new(ErrorKind::InvalidData, err),
    })
}

pub fn remove_empty_cache_dir(paths: &SystemPaths) -> Result<()> {
    let dir = paths.cache_dir();
    match fs::remove_dir(&dir) {
        Ok(()) => Ok(()),
        Err(source)
            if matches!(
                source.kind(),
                ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(source) => Err(EnvyError::Io {
            context: "failed to remove cache directory".to_owned(),
            path: dir,
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn serializes_with_envycontrol_four_space_indent() {
        let bus = PciBusId::parse_xorg_bus_id("PCI:1:0:0").unwrap();
        let json = CacheData::from_bus_id(&bus).to_pretty_json().unwrap();
        assert_eq!(json, "{\n    \"nvidia_gpu_pci_bus\": \"PCI:1:0:0\"\n}");
    }

    #[test]
    fn reads_and_validates_cache_file() {
        let temp = TempDir::new().unwrap();
        let paths = SystemPaths::with_root(temp.path());
        assert_eq!(read_cache(&paths).unwrap(), None);

        fs::create_dir_all(paths.cache_dir()).unwrap();
        fs::write(
            paths.cache_file(),
            "{\n    \"nvidia_gpu_pci_bus\": \"PCI:1:0:0\"\n}",
        )
        .unwrap();

        let loaded = read_cache(&paths).unwrap().expect("cache exists");
        assert_eq!(
            loaded.parsed_bus_id().unwrap().to_xorg_bus_id(),
            "PCI:1:0:0"
        );
    }

    #[test]
    fn rejects_invalid_bus_id_and_symlink_cache() {
        let temp = TempDir::new().unwrap();
        let paths = SystemPaths::with_root(temp.path());
        fs::create_dir_all(paths.cache_dir()).unwrap();
        fs::write(paths.cache_file(), "{\"nvidia_gpu_pci_bus\": \"INVALID\"}").unwrap();

        assert!(matches!(
            read_cache(&paths),
            Err(EnvyError::InvalidPciBusId { .. })
        ));

        fs::remove_file(paths.cache_file()).unwrap();
        let target = temp.path().join("real-cache.json");
        fs::write(&target, "{\"nvidia_gpu_pci_bus\": \"PCI:1:0:0\"}").unwrap();
        symlink(&target, paths.cache_file()).unwrap();
        assert!(matches!(
            read_cache(&paths),
            Err(EnvyError::UnsupportedFileType { .. })
        ));
    }
}
