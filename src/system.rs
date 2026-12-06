use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::cli::DisplayManager;
use crate::error::{EnvyError, Result};
use crate::fs_ops;
use crate::paths::SystemPaths;

pub const TRUSTED_BIN_DIRS: &[&str] = &["/usr/sbin", "/usr/bin", "/sbin", "/bin"];
pub const TRUSTED_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
const SCRUBBED_ENV_VARS: &[&str] = &[
    "BASH_ENV",
    "ENV",
    "CDPATH",
    "SHELLOPTS",
    "PS4",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status_code: Option<i32>,
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoMode {
    Capture,
    Inherit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XrandrProbeResult {
    Found(String),
    NoAmdProvider,
    RejectedUnsafe(String),
    CommandUnavailable(String),
}

pub trait CommandRunner {
    fn run(&self, program: &str, args: &[&str], io_mode: IoMode) -> Result<CommandOutput>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &str, args: &[&str], io_mode: IoMode) -> Result<CommandOutput> {
        let executable =
            resolve_trusted_binary(program).ok_or_else(|| EnvyError::CommandSpawn {
                program: program.to_owned(),
                args: args.iter().map(|arg| (*arg).to_owned()).collect(),
                source: std::io::Error::new(
                    ErrorKind::NotFound,
                    format!(
                        "executable '{program}' not found in trusted system paths ({TRUSTED_PATH})"
                    ),
                ),
            })?;

        let mut command = Command::new(&executable);
        command.args(args).env("PATH", TRUSTED_PATH);
        for env_var in SCRUBBED_ENV_VARS {
            command.env_remove(env_var);
        }

        match io_mode {
            IoMode::Capture => {
                let output = command.output().map_err(|source| EnvyError::CommandSpawn {
                    program: program.to_owned(),
                    args: args.iter().map(|arg| (*arg).to_owned()).collect(),
                    source,
                })?;
                Ok(CommandOutput {
                    status_code: output.status.code(),
                    success: output.status.success(),
                    stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                })
            }
            IoMode::Inherit => {
                let status = command.stdin(Stdio::null()).status().map_err(|source| {
                    EnvyError::CommandSpawn {
                        program: program.to_owned(),
                        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
                        source,
                    }
                })?;
                Ok(CommandOutput {
                    status_code: status.code(),
                    success: status.success(),
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }
    }
}

pub fn resolve_trusted_binary(program: &str) -> Option<PathBuf> {
    if program.is_empty()
        || program.contains('/')
        || program.contains('\0')
        || matches!(program, "." | "..")
    {
        return None;
    }

    for dir in TRUSTED_BIN_DIRS {
        let candidate = Path::new(dir).join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.file_type().is_file() && (meta.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

pub fn detect_display_manager(paths: &SystemPaths) -> Result<Option<DisplayManager>> {
    let service_path = paths.display_manager_service();
    // Masked systemd services symlink to /dev/null; treat that as no display manager.
    if fs::read_link(&service_path).ok().as_deref() == Some(Path::new("/dev/null")) {
        return Ok(None);
    }
    let Some(bytes) = fs_ops::read_file_following_symlinks_bounded(&service_path)? else {
        return Ok(None);
    };
    let content = String::from_utf8_lossy(&bytes);
    Ok(parse_display_manager_unit(&content))
}

pub fn parse_display_manager_unit(content: &str) -> Option<DisplayManager> {
    let mut detected = None;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "ExecStart" {
            continue;
        }

        let value = value.trim();
        if value.is_empty() {
            detected = None;
            continue;
        }

        let stripped = value.trim_start_matches(['-', '@', '+', '!', ':']);
        let executable = extract_first_token(stripped);
        if executable.is_empty() {
            detected = None;
            continue;
        }
        if let Some(binary) = Path::new(executable)
            .file_name()
            .and_then(|name| name.to_str())
        {
            detected = DisplayManager::from_binary_name(binary);
        }
    }
    detected
}

fn extract_first_token(input: &str) -> &str {
    let trimmed = input.trim_start();
    if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or_default()
    } else if let Some(rest) = trimmed.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or_default()
    } else {
        trimmed.split_whitespace().next().unwrap_or_default()
    }
}

pub fn detect_amd_xrandr_provider(runner: &dyn CommandRunner) -> XrandrProbeResult {
    let output = match runner.run("xrandr", &["--listproviders"], IoMode::Capture) {
        Ok(out) => out,
        Err(err) => return XrandrProbeResult::CommandUnavailable(err.to_string()),
    };
    if !output.success {
        let detail = output.stderr.trim();
        let message = if detail.is_empty() {
            format!(
                "xrandr exited with status {}",
                output
                    .status_code
                    .map_or_else(|| "signal".to_owned(), |code| code.to_string())
            )
        } else {
            detail.to_owned()
        };
        return XrandrProbeResult::CommandUnavailable(message);
    }
    parse_amd_provider_from_xrandr(&output.stdout)
}

pub fn parse_amd_provider_from_xrandr(xrandr_output: &str) -> XrandrProbeResult {
    for line in xrandr_output.lines() {
        let Some((_, after_name)) = line.split_once("name:") else {
            continue;
        };
        let provider_name = after_name.trim();
        if provider_name.is_empty() {
            continue;
        }
        let upper = provider_name.to_ascii_uppercase();
        if upper.contains("NVIDIA") {
            continue;
        }
        if upper.contains("AMD") || upper.contains("ATI") || upper.contains("RADEON") {
            if is_safe_provider_name(provider_name) {
                return XrandrProbeResult::Found(provider_name.to_owned());
            }
            return XrandrProbeResult::RejectedUnsafe(provider_name.to_owned());
        }
    }
    XrandrProbeResult::NoAmdProvider
}

fn is_safe_provider_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b' ' | b'.'
                        | b'_'
                        | b':'
                        | b'/'
                        | b'@'
                        | b'('
                        | b')'
                        | b'+'
                        | b'-'
                        | b','
                        | b'['
                        | b']'
                )
        })
}

pub fn detect_initramfs_command(
    paths: &SystemPaths,
) -> Option<(&'static str, &'static [&'static str])> {
    if paths.ostree_dir().exists() || paths.sysroot_ostree_dir().exists() {
        if paths.has_trusted_binary("rpm-ostree") {
            return Some(("rpm-ostree", &["initramfs", "--enable", "--arg=--force"]));
        }
        return None;
    }
    if paths.debian_version().exists() {
        if paths.has_trusted_binary("update-initramfs") {
            return Some(("update-initramfs", &["-u", "-k", "all"]));
        }
        if paths.has_trusted_binary("dracut") {
            return Some(("dracut", &["--force", "--regenerate-all"]));
        }
        return None;
    }
    if paths.redhat_release().exists() || paths.has_trusted_binary("zypper") {
        if paths.has_trusted_binary("dracut") {
            return Some(("dracut", &["--force", "--regenerate-all"]));
        }
        return None;
    }
    if paths.endeavouros_release().exists() && paths.has_trusted_binary("dracut") {
        if paths.has_trusted_binary("dracut-rebuild") {
            return Some(("dracut-rebuild", &[]));
        }
        return Some(("dracut", &["--force", "--regenerate-all"]));
    }
    if paths.altlinux_release().exists() {
        if paths.has_trusted_binary("make-initrd") {
            return Some(("make-initrd", &[]));
        }
        return None;
    }
    if paths.arch_release().exists() {
        if paths.has_trusted_binary("mkinitcpio") {
            return Some(("mkinitcpio", &["-P"]));
        }
        if paths.has_trusted_binary("dracut") {
            return Some(("dracut", &["--force", "--regenerate-all"]));
        }
        return None;
    }
    None
}

pub fn run_checked_command(
    runner: &dyn CommandRunner,
    program: &str,
    args: &[&str],
    verbose: bool,
) -> Result<()> {
    let io_mode = if verbose {
        IoMode::Inherit
    } else {
        IoMode::Capture
    };
    let output = runner.run(program, args, io_mode)?;
    if output.success {
        Ok(())
    } else {
        Err(EnvyError::CommandFailed {
            program: program.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            status: output.status_code,
            stderr: output.stderr,
        })
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn touch_bin(root: &Path, relative: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn resolve_trusted_binary_rejects_paths_with_slashes() {
        assert!(resolve_trusted_binary("/bin/sh").is_none());
        assert!(resolve_trusted_binary("./evil").is_none());
        assert!(resolve_trusted_binary("").is_none());
        assert!(resolve_trusted_binary("sh").is_some());
    }

    #[test]
    fn detect_display_manager_treats_masked_dev_null_as_none() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let paths = SystemPaths::with_root(temp.path());
        fs::create_dir_all(paths.display_manager_service().parent().unwrap()).unwrap();
        symlink(Path::new("/dev/null"), paths.display_manager_service()).unwrap();
        assert_eq!(detect_display_manager(&paths).unwrap(), None);
    }

    #[test]
    fn parses_display_manager_with_prefixes_spaces_and_quotes() {
        let unit = "[Service]\nExecStart=\nExecStart=-/usr/bin/sddm --wayland\n";
        assert_eq!(parse_display_manager_unit(unit), Some(DisplayManager::Sddm));

        let spaced = "[Service]\nExecStart = /usr/bin/sddm\n";
        assert_eq!(
            parse_display_manager_unit(spaced),
            Some(DisplayManager::Sddm)
        );

        let quoted = "[Service]\nExecStart=-\"/usr/bin/lightdm\" --test\n";
        assert_eq!(
            parse_display_manager_unit(quoted),
            Some(DisplayManager::Lightdm)
        );

        let commented = "[Service]\n#ExecStart=/usr/bin/sddm\nExecStart=/usr/sbin/gdm3\n";
        assert_eq!(
            parse_display_manager_unit(commented),
            Some(DisplayManager::Gdm3)
        );

        let unknown = "[Service]\nExecStart=/usr/bin/greetd\n";
        assert_eq!(parse_display_manager_unit(unknown), None);

        let cleared_quoted = "[Service]\nExecStart=/usr/bin/sddm\nExecStart=\"\"\n";
        assert_eq!(parse_display_manager_unit(cleared_quoted), None);
    }

    #[test]
    fn parses_amd_provider_and_rejects_shell_injection() {
        let sample = "\
Providers: number : 2
Provider 0: id: 0x1b8 cap: 0x1, Source Output crtcs: 4 outputs: 2 associated providers: 0 name:NVIDIA-0
Provider 1: id: 0x1f1 cap: 0xf, Source Output, Sink Output crtcs: 4 outputs: 2 associated providers: 0 name:AMD Radeon(TM) Graphics [Renoir, Vega] @ pci:0000:05:00.0
";
        assert_eq!(
            parse_amd_provider_from_xrandr(sample),
            XrandrProbeResult::Found(
                "AMD Radeon(TM) Graphics [Renoir, Vega] @ pci:0000:05:00.0".to_owned()
            )
        );

        let malicious = "Provider 1: name:AMD $(touch /tmp/pwned)\n";
        assert!(matches!(
            parse_amd_provider_from_xrandr(malicious),
            XrandrProbeResult::RejectedUnsafe(_)
        ));

        let intel_only = "\
Providers: number : 2
Provider 0: id: 0x1b8 cap: 0x1 name:NVIDIA-0
Provider 1: id: 0x1f1 cap: 0xf name:modesetting
";
        assert_eq!(
            parse_amd_provider_from_xrandr(intel_only),
            XrandrProbeResult::NoAmdProvider
        );
    }

    #[test]
    fn detects_distro_initramfs_commands_including_dracut_fallbacks() {
        // Arch + mkinitcpio
        let arch = TempDir::new().unwrap();
        fs::create_dir_all(arch.path().join("etc")).unwrap();
        fs::write(arch.path().join("etc/arch-release"), "").unwrap();
        touch_bin(arch.path(), "usr/bin/mkinitcpio");
        assert_eq!(
            detect_initramfs_command(&SystemPaths::with_root(arch.path())),
            Some(("mkinitcpio", &["-P"][..]))
        );

        // Arch + dracut (no mkinitcpio)
        let arch_dracut = TempDir::new().unwrap();
        fs::create_dir_all(arch_dracut.path().join("etc")).unwrap();
        fs::write(arch_dracut.path().join("etc/arch-release"), "").unwrap();
        touch_bin(arch_dracut.path(), "usr/bin/dracut");
        assert_eq!(
            detect_initramfs_command(&SystemPaths::with_root(arch_dracut.path())),
            Some(("dracut", &["--force", "--regenerate-all"][..]))
        );

        // EndeavourOS + dracut-rebuild
        let eos = TempDir::new().unwrap();
        fs::create_dir_all(eos.path().join("etc")).unwrap();
        fs::create_dir_all(eos.path().join("usr/lib")).unwrap();
        fs::write(eos.path().join("etc/arch-release"), "").unwrap();
        fs::write(eos.path().join("usr/lib/endeavouros-release"), "").unwrap();
        touch_bin(eos.path(), "usr/bin/dracut");
        touch_bin(eos.path(), "usr/bin/dracut-rebuild");
        assert_eq!(
            detect_initramfs_command(&SystemPaths::with_root(eos.path())),
            Some(("dracut-rebuild", &[][..]))
        );

        // Debian + update-initramfs and Debian + dracut
        let deb = TempDir::new().unwrap();
        fs::create_dir_all(deb.path().join("etc")).unwrap();
        fs::write(deb.path().join("etc/debian_version"), "13\n").unwrap();
        touch_bin(deb.path(), "usr/sbin/update-initramfs");
        assert_eq!(
            detect_initramfs_command(&SystemPaths::with_root(deb.path())),
            Some(("update-initramfs", &["-u", "-k", "all"][..]))
        );
        fs::remove_file(deb.path().join("usr/sbin/update-initramfs")).unwrap();
        touch_bin(deb.path(), "usr/bin/dracut");
        assert_eq!(
            detect_initramfs_command(&SystemPaths::with_root(deb.path())),
            Some(("dracut", &["--force", "--regenerate-all"][..]))
        );

        // OSTree with and without rpm-ostree
        let ostree = TempDir::new().unwrap();
        fs::create_dir_all(ostree.path().join("ostree")).unwrap();
        assert_eq!(
            detect_initramfs_command(&SystemPaths::with_root(ostree.path())),
            None
        );
        touch_bin(ostree.path(), "usr/bin/rpm-ostree");
        assert_eq!(
            detect_initramfs_command(&SystemPaths::with_root(ostree.path())),
            Some((
                "rpm-ostree",
                &["initramfs", "--enable", "--arg=--force"][..]
            ))
        );

        // RHEL/openSUSE & ALT Linux
        let suse = TempDir::new().unwrap();
        touch_bin(suse.path(), "usr/bin/zypper");
        touch_bin(suse.path(), "usr/bin/dracut");
        assert_eq!(
            detect_initramfs_command(&SystemPaths::with_root(suse.path())),
            Some(("dracut", &["--force", "--regenerate-all"][..]))
        );

        let alt = TempDir::new().unwrap();
        fs::create_dir_all(alt.path().join("etc")).unwrap();
        fs::write(alt.path().join("etc/altlinux-release"), "").unwrap();
        touch_bin(alt.path(), "usr/sbin/make-initrd");
        assert_eq!(
            detect_initramfs_command(&SystemPaths::with_root(alt.path())),
            Some(("make-initrd", &[][..]))
        );
    }
}
