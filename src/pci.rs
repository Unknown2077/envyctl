use std::fmt;
use std::fs;
use std::path::Path;

use crate::error::{EnvyError, Result};
use crate::paths::SystemPaths;

const VENDOR_NVIDIA: u16 = 0x10de;
const VENDOR_INTEL: u16 = 0x8086;
const VENDOR_AMD: u16 = 0x1002;

const PCI_SUBCLASS_VGA: u16 = 0x0300;
const PCI_SUBCLASS_3D: u16 = 0x0302;
const PCI_SUBCLASS_DISPLAY: u16 = 0x0380;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgpuVendor {
    Intel,
    Amd,
}

impl IgpuVendor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Intel => "intel",
            Self::Amd => "amd",
        }
    }
}

impl fmt::Display for IgpuVendor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PciBusId {
    domain: u32,
    bus: u8,
    device: u8,
    function: u8,
}

impl PciBusId {
    pub fn new(domain: u32, bus: u8, device: u8, function: u8) -> Result<Self> {
        let formatted = if domain == 0 {
            format!("PCI:{bus}:{device}:{function}")
        } else {
            format!("PCI:{bus}@{domain}:{device}:{function}")
        };
        Self::new_with_raw(domain, bus, device, function, &formatted)
    }

    fn new_with_raw(domain: u32, bus: u8, device: u8, function: u8, raw: &str) -> Result<Self> {
        if device > 31 || function > 7 {
            return Err(invalid_bus_err(raw));
        }
        Ok(Self {
            domain,
            bus,
            device,
            function,
        })
    }

    pub fn parse_sysfs_address(address: &str) -> Result<Self> {
        let parts: Vec<&str> = address.trim().split(':').collect();
        let (domain_hex, bus_hex, dev_func) = match parts.as_slice() {
            [domain, bus, df] => (*domain, *bus, *df),
            [bus, df] => ("0000", *bus, *df),
            _ => return Err(invalid_bus_err(address)),
        };

        let (dev_hex, func_hex) = dev_func
            .split_once('.')
            .ok_or_else(|| invalid_bus_err(address))?;

        let domain = parse_hex_u32_strict(domain_hex, address)?;
        let bus = parse_hex_u8_strict(bus_hex, address)?;
        let device = parse_hex_u8_strict(dev_hex, address)?;
        let function = parse_hex_u8_strict(func_hex, address)?;

        Self::new_with_raw(domain, bus, device, function, address)
    }

    pub fn parse_xorg_bus_id(raw: &str) -> Result<Self> {
        let stripped = raw
            .trim()
            .strip_prefix("PCI:")
            .ok_or_else(|| invalid_bus_err(raw))?;
        let parts: Vec<&str> = stripped.split(':').collect();
        if parts.len() != 3 {
            return Err(invalid_bus_err(raw));
        }

        let (bus_str, domain_str) = match parts[0].split_once('@') {
            Some((bus_part, domain_part)) => (bus_part, Some(domain_part)),
            None => (parts[0], None),
        };

        let domain = match domain_str {
            Some(dom) => parse_dec_u32_strict(dom, raw)?,
            None => 0,
        };
        let bus = parse_dec_u8_strict(bus_str, raw)?;
        let device = parse_dec_u8_strict(parts[1], raw)?;
        let function = parse_dec_u8_strict(parts[2], raw)?;

        Self::new_with_raw(domain, bus, device, function, raw)
    }

    pub fn to_xorg_bus_id(&self) -> String {
        if self.domain == 0 {
            format!("PCI:{}:{}:{}", self.bus, self.device, self.function)
        } else {
            format!(
                "PCI:{}@{}:{}:{}",
                self.bus, self.domain, self.device, self.function
            )
        }
    }
}

impl fmt::Display for PciBusId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_xorg_bus_id())
    }
}

fn invalid_bus_err(raw: &str) -> EnvyError {
    EnvyError::InvalidPciBusId {
        raw: raw.to_owned(),
    }
}

fn parse_hex_u32_strict(part: &str, raw: &str) -> Result<u32> {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid_bus_err(raw));
    }
    u32::from_str_radix(part, 16).map_err(|_| invalid_bus_err(raw))
}

fn parse_hex_u8_strict(part: &str, raw: &str) -> Result<u8> {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid_bus_err(raw));
    }
    u8::from_str_radix(part, 16).map_err(|_| invalid_bus_err(raw))
}

fn parse_dec_u32_strict(part: &str, raw: &str) -> Result<u32> {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid_bus_err(raw));
    }
    part.parse().map_err(|_| invalid_bus_err(raw))
}

fn parse_dec_u8_strict(part: &str, raw: &str) -> Result<u8> {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid_bus_err(raw));
    }
    part.parse().map_err(|_| invalid_bus_err(raw))
}

#[derive(Debug, Clone)]
struct PciDevice {
    address: String,
    vendor: u16,
    subclass: u16,
    boot_vga: bool,
}

pub fn detect_nvidia_gpu_pci_bus(paths: &SystemPaths) -> Result<PciBusId> {
    let devices = scan_pci_devices(&paths.pci_devices_dir())?;
    for device in devices {
        if device.vendor == VENDOR_NVIDIA
            && matches!(device.subclass, PCI_SUBCLASS_VGA | PCI_SUBCLASS_3D)
        {
            return PciBusId::parse_sysfs_address(&device.address);
        }
    }
    Err(EnvyError::NvidiaGpuNotFound)
}

pub fn detect_igpu_vendor(paths: &SystemPaths) -> Result<Option<IgpuVendor>> {
    let devices = scan_pci_devices(&paths.pci_devices_dir())?;
    let mut candidates: Vec<(bool, bool, String, IgpuVendor)> = Vec::new();

    for device in devices {
        if !matches!(device.subclass, PCI_SUBCLASS_VGA | PCI_SUBCLASS_DISPLAY) {
            continue;
        }
        let vendor = match device.vendor {
            VENDOR_INTEL => IgpuVendor::Intel,
            VENDOR_AMD => IgpuVendor::Amd,
            _ => continue,
        };
        let is_vga = device.subclass == PCI_SUBCLASS_VGA;
        candidates.push((device.boot_vga, is_vga, device.address, vendor));
    }

    // Prefer boot_vga == 1, then primary VGA (0x0300) over Display (0x0380), then PCI address order.
    candidates.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| right.1.cmp(&left.1))
            .then_with(|| left.2.cmp(&right.2))
    });

    Ok(candidates.first().map(|entry| entry.3))
}

fn scan_pci_devices(dir: &Path) -> Result<Vec<PciDevice>> {
    let entries = fs::read_dir(dir).map_err(|source| EnvyError::Io {
        context: "failed to read PCI devices directory".to_owned(),
        path: dir.to_path_buf(),
        source,
    })?;

    let mut device_paths: Vec<(String, std::path::PathBuf)> = Vec::new();
    for entry_res in entries {
        let entry = entry_res.map_err(|source| EnvyError::Io {
            context: "failed to read PCI device entry".to_owned(),
            path: dir.to_path_buf(),
            source,
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        device_paths.push((name, entry.path()));
    }
    device_paths.sort_by(|left, right| left.0.cmp(&right.0));

    let mut devices = Vec::new();
    for (address, path) in device_paths {
        let Some(vendor_raw) = read_hex_u32(&path.join("vendor")) else {
            continue;
        };
        let Ok(vendor) = u16::try_from(vendor_raw) else {
            continue;
        };
        let Some(class_code) = read_hex_u32(&path.join("class")) else {
            continue;
        };
        let subclass = ((class_code >> 8) & 0xffff) as u16;
        let boot_vga = fs::read_to_string(path.join("boot_vga"))
            .map(|value| value.trim() == "1")
            .unwrap_or(false);
        devices.push(PciDevice {
            address,
            vendor,
            subclass,
            boot_vga,
        });
    }

    Ok(devices)
}

fn read_hex_u32(path: &Path) -> Option<u32> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))?;
    u32::from_str_radix(hex, 16).ok()
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn write_pci_device(
        root: &Path,
        address: &str,
        vendor: &str,
        class: &str,
        boot_vga: Option<&str>,
    ) {
        let dir = root.join("sys/bus/pci/devices").join(address);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("vendor"), format!("{vendor}\n")).unwrap();
        fs::write(dir.join("class"), format!("{class}\n")).unwrap();
        if let Some(flag) = boot_vga {
            fs::write(dir.join("boot_vga"), format!("{flag}\n")).unwrap();
        }
    }

    #[test]
    fn parses_sysfs_hex_to_decimal_xorg_bus_id() {
        let parsed = PciBusId::parse_sysfs_address("0000:01:00.0").unwrap();
        assert_eq!(parsed.to_xorg_bus_id(), "PCI:1:0:0");

        let hex_bus = PciBusId::parse_sysfs_address("0000:0a:1f.2").unwrap();
        assert_eq!(hex_bus.to_xorg_bus_id(), "PCI:10:31:2");

        let multi_domain = PciBusId::parse_sysfs_address("0001:02:00.0").unwrap();
        assert_eq!(multi_domain.to_xorg_bus_id(), "PCI:2@1:0:0");
    }

    #[test]
    fn validates_and_roundtrips_xorg_bus_id_strictly() {
        let bus = PciBusId::parse_xorg_bus_id("PCI:1:0:0").unwrap();
        assert_eq!(bus.to_xorg_bus_id(), "PCI:1:0:0");

        let multi = PciBusId::parse_xorg_bus_id("PCI:2@1:3:4").unwrap();
        assert_eq!(multi.to_xorg_bus_id(), "PCI:2@1:3:4");

        // Leading plus signs must be rejected.
        assert!(PciBusId::parse_xorg_bus_id("PCI:+1:+0:+0").is_err());

        // Range errors must preserve the caller's original raw string (including @domain).
        let err = PciBusId::parse_xorg_bus_id("PCI:2@1:32:0").unwrap_err();
        assert!(err.to_string().contains("PCI:2@1:32:0"));

        assert!(PciBusId::parse_xorg_bus_id("PCI:1:0:8").is_err());
        assert!(PciBusId::parse_xorg_bus_id("PCI:1:0:0\"\nEndSection").is_err());
    }

    #[test]
    fn detects_intel_display_controller_and_nvidia_from_sysfs() {
        let temp = TempDir::new().unwrap();
        write_pci_device(temp.path(), "0000:00:02.0", "0X8086", "0x038000", None);
        write_pci_device(temp.path(), "0000:01:00.0", "0x10de", "0x030200", None);

        let paths = SystemPaths::with_root(temp.path());
        assert_eq!(detect_igpu_vendor(&paths).unwrap(), Some(IgpuVendor::Intel));
        assert_eq!(
            detect_nvidia_gpu_pci_bus(&paths).unwrap().to_xorg_bus_id(),
            "PCI:1:0:0"
        );
    }

    #[test]
    fn prefers_boot_vga_igpu_over_lower_bus_discrete_gpu() {
        let temp = TempDir::new().unwrap();
        // Intel dGPU on lower PCI bus (boot_vga=0), AMD Ryzen iGPU on higher bus (boot_vga=1).
        write_pci_device(temp.path(), "0000:01:00.0", "0x8086", "0x030000", Some("0"));
        write_pci_device(temp.path(), "0000:05:00.0", "0x1002", "0x030000", Some("1"));

        let paths = SystemPaths::with_root(temp.path());
        assert_eq!(detect_igpu_vendor(&paths).unwrap(), Some(IgpuVendor::Amd));
    }

    #[test]
    fn detects_amd_igpu_and_handles_missing_nvidia() {
        let temp = TempDir::new().unwrap();
        write_pci_device(temp.path(), "0000:05:00.0", "0x1002", "0x030000", None);

        let paths = SystemPaths::with_root(temp.path());
        assert_eq!(detect_igpu_vendor(&paths).unwrap(), Some(IgpuVendor::Amd));
        assert!(matches!(
            detect_nvidia_gpu_pci_bus(&paths),
            Err(EnvyError::NvidiaGpuNotFound)
        ));
    }
}
