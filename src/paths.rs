use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct SystemPaths {
    root: PathBuf,
}

impl Default for SystemPaths {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemPaths {
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/"),
        }
    }

    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn resolve(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.resolve("var/cache/envycontrol")
    }

    pub fn cache_file(&self) -> PathBuf {
        self.resolve("var/cache/envycontrol/cache.json")
    }

    pub fn blacklist(&self) -> PathBuf {
        self.resolve("etc/modprobe.d/blacklist-nvidia.conf")
    }

    pub fn udev_integrated(&self) -> PathBuf {
        self.resolve("etc/udev/rules.d/50-remove-nvidia.rules")
    }

    pub fn legacy_udev_integrated(&self) -> PathBuf {
        self.resolve("lib/udev/rules.d/50-remove-nvidia.rules")
    }

    pub fn udev_pm(&self) -> PathBuf {
        self.resolve("etc/udev/rules.d/80-nvidia-pm.rules")
    }

    pub fn legacy_udev_pm(&self) -> PathBuf {
        self.resolve("lib/udev/rules.d/80-nvidia-pm.rules")
    }

    pub fn xorg_conf(&self) -> PathBuf {
        self.resolve("etc/X11/xorg.conf")
    }

    pub fn extra_xorg_conf(&self) -> PathBuf {
        self.resolve("etc/X11/xorg.conf.d/10-nvidia.conf")
    }

    pub fn legacy_extra_xorg_conf(&self) -> PathBuf {
        self.resolve("etc/X11/xorg.conf.d/90-nvidia.conf")
    }

    pub fn modeset(&self) -> PathBuf {
        self.resolve("etc/modprobe.d/nvidia.conf")
    }

    pub fn sddm_xsetup(&self) -> PathBuf {
        self.resolve("usr/share/sddm/scripts/Xsetup")
    }

    pub fn sddm_xsetup_backup(&self) -> PathBuf {
        self.resolve("usr/share/sddm/scripts/Xsetup.bak")
    }

    pub fn lightdm_script(&self) -> PathBuf {
        self.resolve("etc/lightdm/nvidia.sh")
    }

    pub fn lightdm_config(&self) -> PathBuf {
        self.resolve("etc/lightdm/lightdm.conf.d/20-nvidia.conf")
    }

    pub fn pci_devices_dir(&self) -> PathBuf {
        self.resolve("sys/bus/pci/devices")
    }

    pub fn display_manager_service(&self) -> PathBuf {
        self.resolve("etc/systemd/system/display-manager.service")
    }

    pub fn ostree_dir(&self) -> PathBuf {
        self.resolve("ostree")
    }

    pub fn sysroot_ostree_dir(&self) -> PathBuf {
        self.resolve("sysroot/ostree")
    }

    pub fn debian_version(&self) -> PathBuf {
        self.resolve("etc/debian_version")
    }

    pub fn redhat_release(&self) -> PathBuf {
        self.resolve("etc/redhat-release")
    }

    pub fn endeavouros_release(&self) -> PathBuf {
        self.resolve("usr/lib/endeavouros-release")
    }

    pub fn altlinux_release(&self) -> PathBuf {
        self.resolve("etc/altlinux-release")
    }

    pub fn arch_release(&self) -> PathBuf {
        self.resolve("etc/arch-release")
    }

    pub fn has_trusted_binary(&self, binary_name: &str) -> bool {
        if binary_name.is_empty()
            || binary_name.contains('/')
            || binary_name.contains('\0')
            || matches!(binary_name, "." | "..")
        {
            return false;
        }

        const RELATIVE_BIN_DIRS: &[&str] = &["usr/sbin", "usr/bin", "sbin", "bin"];
        let is_host_root = self.root == Path::new("/");

        for dir in RELATIVE_BIN_DIRS {
            let dir_path = self.root.join(dir);
            if !is_host_root && escapes_custom_root(&self.root, &dir_path) {
                continue;
            }
            let candidate = dir_path.join(binary_name);
            if !is_host_root && escapes_custom_root(&self.root, &candidate) {
                continue;
            }
            if is_executable_regular_file(&candidate) {
                return true;
            }
        }
        false
    }

    pub fn cleanup_targets(&self) -> Vec<PathBuf> {
        vec![
            self.blacklist(),
            self.udev_integrated(),
            self.udev_pm(),
            self.xorg_conf(),
            self.extra_xorg_conf(),
            self.modeset(),
            self.lightdm_script(),
            self.lightdm_config(),
            self.legacy_extra_xorg_conf(),
            self.legacy_udev_integrated(),
            self.legacy_udev_pm(),
        ]
    }
}

fn is_executable_regular_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.file_type().is_file() && (meta.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

fn escapes_custom_root(root: &Path, path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    let Ok(target) = fs::read_link(path) else {
        return true;
    };
    if target.is_absolute() {
        return true;
    }
    let Ok(canon_root) = fs::canonicalize(root) else {
        return true;
    };
    match fs::canonicalize(path) {
        Ok(resolved) => !resolved.starts_with(&canon_root),
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_root_resolves_standard_paths() {
        let paths = SystemPaths::new();
        assert_eq!(
            paths.cache_file(),
            Path::new("/var/cache/envycontrol/cache.json")
        );
        assert_eq!(
            paths.blacklist(),
            Path::new("/etc/modprobe.d/blacklist-nvidia.conf")
        );
        assert_eq!(paths.modeset(), Path::new("/etc/modprobe.d/nvidia.conf"));
        assert_eq!(
            paths.sddm_xsetup(),
            Path::new("/usr/share/sddm/scripts/Xsetup")
        );
    }

    #[test]
    fn custom_root_keeps_all_paths_confined() {
        let paths = SystemPaths::with_root("/tmp/fake-root");
        for target in paths.cleanup_targets() {
            assert!(target.starts_with("/tmp/fake-root"));
        }
        assert_eq!(
            paths.pci_devices_dir(),
            Path::new("/tmp/fake-root/sys/bus/pci/devices")
        );
    }

    #[test]
    fn has_trusted_binary_requires_execute_bit_and_blocks_root_escape() {
        use std::os::unix::fs::symlink;
        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let paths = SystemPaths::with_root(temp.path());
        let bin_dir = temp.path().join("usr/bin");
        fs::create_dir_all(&bin_dir).unwrap();

        let non_exec = bin_dir.join("mkinitcpio");
        fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!paths.has_trusted_binary("mkinitcpio"));

        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(paths.has_trusted_binary("mkinitcpio"));
        assert!(!paths.has_trusted_binary("../mkinitcpio"));

        // Absolute symlink to host /usr/bin/sh must not escape custom test root.
        let escape_link = bin_dir.join("escaped");
        symlink(Path::new("/bin/sh"), &escape_link).unwrap();
        assert!(!paths.has_trusted_binary("escaped"));
    }
}
