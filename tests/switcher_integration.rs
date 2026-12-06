use std::cell::RefCell;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use tempfile::TempDir;

use envyctl::cli::{Action, DisplayManager, GraphicsMode, Rtd3Level, SwitchOptions};
use envyctl::error::{EnvyError, Result};
use envyctl::paths::SystemPaths;
use envyctl::switcher::{RunContext, execute_action, query_mode};
use envyctl::system::{CommandOutput, CommandRunner, IoMode};

#[derive(Debug, Default)]
struct MockRunner {
    calls: RefCell<Vec<Vec<String>>>,
    fail_program: Option<String>,
    missing_program: Option<String>,
    xrandr_stdout: Option<String>,
    xrandr_fail: bool,
}

impl MockRunner {
    fn recorded_calls(&self) -> Vec<Vec<String>> {
        self.calls.borrow().clone()
    }
}

impl CommandRunner for MockRunner {
    fn run(&self, program: &str, args: &[&str], _io_mode: IoMode) -> Result<CommandOutput> {
        let mut entry = vec![program.to_owned()];
        entry.extend(args.iter().map(|arg| (*arg).to_owned()));
        self.calls.borrow_mut().push(entry);

        if self.missing_program.as_deref() == Some(program) {
            return Err(EnvyError::CommandSpawn {
                program: program.to_owned(),
                args: args.iter().map(|arg| (*arg).to_owned()).collect(),
                source: std::io::Error::new(ErrorKind::NotFound, "not found"),
            });
        }

        if program == "xrandr" {
            if self.xrandr_fail {
                return Ok(CommandOutput {
                    status_code: Some(1),
                    success: false,
                    stdout: String::new(),
                    stderr: "Can't open display".to_owned(),
                });
            }
            return Ok(CommandOutput {
                status_code: Some(0),
                success: true,
                stdout: self.xrandr_stdout.clone().unwrap_or_default(),
                stderr: String::new(),
            });
        }

        if self.fail_program.as_deref() == Some(program) {
            return Ok(CommandOutput {
                status_code: Some(1),
                success: false,
                stdout: String::new(),
                stderr: "simulated command failure".to_owned(),
            });
        }

        Ok(CommandOutput {
            status_code: Some(0),
            success: true,
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

fn add_pci_device(root: &Path, address: &str, vendor: &str, class: &str) {
    let dir = root.join("sys/bus/pci/devices").join(address);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("vendor"), format!("{vendor}\n")).unwrap();
    fs::write(dir.join("class"), format!("{class}\n")).unwrap();
}

fn touch_bin(root: &Path, relative: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn setup_arch_root() -> (TempDir, SystemPaths) {
    let temp = TempDir::new().unwrap();
    fs::create_dir_all(temp.path().join("etc")).unwrap();
    fs::write(temp.path().join("etc/arch-release"), "").unwrap();
    touch_bin(temp.path(), "usr/bin/mkinitcpio");
    let paths = SystemPaths::with_root(temp.path());
    (temp, paths)
}

#[test]
fn hybrid_to_integrated_writes_config_and_refreshes_cache() {
    let (temp, paths) = setup_arch_root();
    add_pci_device(temp.path(), "0000:00:02.0", "0x8086", "0x030000");
    add_pci_device(temp.path(), "0000:01:00.0", "0x10de", "0x030200");

    let runner = MockRunner::default();
    let ctx = RunContext {
        paths: &paths,
        runner: &runner,
        is_root: true,
        dry_run: false,
        verbose: false,
    };

    assert_eq!(query_mode(&paths), GraphicsMode::Hybrid);

    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Integrated,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();

    assert_eq!(query_mode(&paths), GraphicsMode::Integrated);
    assert!(paths.blacklist().exists());
    assert!(paths.udev_integrated().exists());
    assert_eq!(
        fs::read_to_string(paths.cache_file()).unwrap(),
        "{\n    \"nvidia_gpu_pci_bus\": \"PCI:1:0:0\"\n}"
    );
    assert_eq!(
        runner.recorded_calls(),
        vec![
            vec!["mkinitcpio", "-P"],
            vec!["systemctl", "disable", "nvidia-persistenced.service"],
        ]
    );
}

#[test]
fn integrated_to_nvidia_uses_cache_and_backs_up_sddm_xsetup() {
    let (temp, paths) = setup_arch_root();
    // Only Intel iGPU visible (NVIDIA powered off in integrated mode).
    add_pci_device(temp.path(), "0000:00:02.0", "0x8086", "0x030000");

    fs::create_dir_all(paths.blacklist().parent().unwrap()).unwrap();
    fs::write(paths.blacklist(), "blacklist nvidia\n").unwrap();
    fs::create_dir_all(paths.udev_integrated().parent().unwrap()).unwrap();
    fs::write(paths.udev_integrated(), "# integrated\n").unwrap();
    fs::create_dir_all(paths.cache_dir()).unwrap();
    fs::write(
        paths.cache_file(),
        "{\n    \"nvidia_gpu_pci_bus\": \"PCI:1:0:0\"\n}",
    )
    .unwrap();

    fs::create_dir_all(paths.display_manager_service().parent().unwrap()).unwrap();
    fs::write(
        paths.display_manager_service(),
        "[Service]\nExecStart = \"/usr/bin/sddm\" --wayland\n",
    )
    .unwrap();
    fs::create_dir_all(paths.sddm_xsetup().parent().unwrap()).unwrap();
    let custom_xsetup = "#!/bin/sh\n# user custom sddm setup\n";
    fs::write(paths.sddm_xsetup(), custom_xsetup).unwrap();

    let runner = MockRunner::default();
    let ctx = RunContext {
        paths: &paths,
        runner: &runner,
        is_root: true,
        dry_run: false,
        verbose: false,
    };

    assert_eq!(query_mode(&paths), GraphicsMode::Integrated);

    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: None,
            force_comp: true,
            coolbits: Some(28),
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();

    assert_eq!(query_mode(&paths), GraphicsMode::Nvidia);
    assert!(!paths.blacklist().exists());
    assert!(!paths.udev_integrated().exists());

    let xorg = fs::read_to_string(paths.xorg_conf()).unwrap();
    assert!(xorg.contains("BusID \"PCI:1:0:0\""));
    assert!(xorg.contains("Driver \"modesetting\""));

    let extra = fs::read_to_string(paths.extra_xorg_conf()).unwrap();
    assert!(extra.contains("ForceCompositionPipeline"));
    assert!(extra.contains("Option \"Coolbits\" \"28\""));

    assert_eq!(
        fs::read_to_string(paths.sddm_xsetup_backup()).unwrap(),
        custom_xsetup
    );
    let new_xsetup = fs::read_to_string(paths.sddm_xsetup()).unwrap();
    assert!(new_xsetup.contains("xrandr --setprovideroutputsource 'modesetting' NVIDIA-0"));
    assert_eq!(
        fs::metadata(paths.sddm_xsetup())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );

    // Re-applying nvidia mode must preserve the original custom Xsetup backup.
    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: Some(DisplayManager::Sddm),
            force_comp: false,
            coolbits: Some(12),
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(paths.sddm_xsetup_backup()).unwrap(),
        custom_xsetup
    );
    assert!(
        !fs::read_to_string(paths.extra_xorg_conf())
            .unwrap()
            .contains("ForceCompositionPipeline")
    );

    // Reset restores original Xsetup and removes cache + generated configs.
    execute_action(&ctx, Action::Reset).unwrap();
    assert_eq!(query_mode(&paths), GraphicsMode::Hybrid);
    assert_eq!(
        fs::read_to_string(paths.sddm_xsetup()).unwrap(),
        custom_xsetup
    );
    assert!(!paths.sddm_xsetup_backup().exists());
    assert!(!paths.cache_file().exists());
    assert!(!paths.xorg_conf().exists());

    // Second reset with no cache or managed files succeeds cleanly.
    execute_action(&ctx, Action::Reset).unwrap();
}

#[test]
fn integrated_to_nvidia_without_cache_fails_before_cleanup() {
    let (temp, paths) = setup_arch_root();
    add_pci_device(temp.path(), "0000:00:02.0", "0x8086", "0x030000");

    fs::create_dir_all(paths.blacklist().parent().unwrap()).unwrap();
    fs::write(paths.blacklist(), "blacklist nvidia\n").unwrap();
    fs::create_dir_all(paths.udev_integrated().parent().unwrap()).unwrap();
    fs::write(paths.udev_integrated(), "# integrated\n").unwrap();

    let runner = MockRunner::default();
    let ctx = RunContext {
        paths: &paths,
        runner: &runner,
        is_root: true,
        dry_run: false,
        verbose: false,
    };

    let err = execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap_err();

    assert!(matches!(err, EnvyError::NvidiaGpuNotFound));
    assert!(paths.blacklist().exists());
    assert!(paths.udev_integrated().exists());
    assert!(runner.recorded_calls().is_empty());
}

#[test]
fn hybrid_rtd3_and_amd_lightdm_nvidia_switch() {
    let (temp, paths) = setup_arch_root();
    add_pci_device(temp.path(), "0000:05:00.0", "0x1002", "0x030000");
    add_pci_device(temp.path(), "0000:0a:00.0", "0x10de", "0x030000");

    let runner = MockRunner {
        xrandr_stdout: Some(
            "Provider 0: name:NVIDIA-0\nProvider 1: name:AMD Radeon Graphics\n".to_owned(),
        ),
        ..Default::default()
    };
    let ctx = RunContext {
        paths: &paths,
        runner: &runner,
        is_root: true,
        dry_run: false,
        verbose: false,
    };

    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Hybrid,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: Some(Rtd3Level::new(0).unwrap()),
            use_nvidia_current: true,
        }),
    )
    .unwrap();

    let modeset = fs::read_to_string(paths.modeset()).unwrap();
    assert!(modeset.contains("options nvidia-current-drm modeset=1"));
    assert!(modeset.contains("NVreg_DynamicPowerManagement=0x00"));
    assert!(paths.udev_pm().exists());

    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: Some(DisplayManager::Lightdm),
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: true,
        }),
    )
    .unwrap();

    assert!(!paths.udev_pm().exists());
    let xorg = fs::read_to_string(paths.xorg_conf()).unwrap();
    assert!(xorg.contains("BusID \"PCI:10:0:0\""));
    assert!(xorg.contains("Driver \"amdgpu\""));

    let lightdm_script = fs::read_to_string(paths.lightdm_script()).unwrap();
    assert!(
        lightdm_script.contains("xrandr --setprovideroutputsource 'AMD Radeon Graphics' NVIDIA-0")
    );
    assert_eq!(
        fs::metadata(paths.lightdm_script())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert!(paths.lightdm_config().exists());
}

#[test]
fn xrandr_injection_payload_and_unavailable_xrandr_fall_back_safely() {
    let (temp, paths) = setup_arch_root();
    add_pci_device(temp.path(), "0000:05:00.0", "0x1002", "0x030000");
    add_pci_device(temp.path(), "0000:0a:00.0", "0x10de", "0x030000");

    // 1) Malicious xrandr provider containing shell metacharacters.
    let malicious_runner = MockRunner {
        xrandr_stdout: Some("Provider 1: name:AMD $(touch /tmp/pwned)\n".to_owned()),
        ..Default::default()
    };
    let ctx = RunContext {
        paths: &paths,
        runner: &malicious_runner,
        is_root: true,
        dry_run: false,
        verbose: false,
    };
    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: Some(DisplayManager::Lightdm),
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();

    let script = fs::read_to_string(paths.lightdm_script()).unwrap();
    assert!(script.contains("xrandr --setprovideroutputsource 'modesetting' NVIDIA-0"));
    assert!(!script.contains("pwned"));

    // 2) Missing xrandr binary & failing xrandr (headless/Wayland) both fall back cleanly.
    for runner in [
        MockRunner {
            missing_program: Some("xrandr".to_owned()),
            ..Default::default()
        },
        MockRunner {
            xrandr_fail: true,
            ..Default::default()
        },
    ] {
        let ctx = RunContext {
            paths: &paths,
            runner: &runner,
            is_root: true,
            dry_run: false,
            verbose: false,
        };
        execute_action(
            &ctx,
            Action::Switch(SwitchOptions {
                mode: GraphicsMode::Nvidia,
                display_manager: Some(DisplayManager::Sddm),
                force_comp: false,
                coolbits: None,
                rtd3: None,
                use_nvidia_current: false,
            }),
        )
        .unwrap();
        let xsetup = fs::read_to_string(paths.sddm_xsetup()).unwrap();
        assert!(xsetup.contains("xrandr --setprovideroutputsource 'modesetting' NVIDIA-0"));
    }
}

#[test]
fn initramfs_failure_rolls_back_all_filesystem_changes() {
    let (temp, paths) = setup_arch_root();
    add_pci_device(temp.path(), "0000:00:02.0", "0x8086", "0x030000");

    fs::create_dir_all(paths.blacklist().parent().unwrap()).unwrap();
    fs::write(paths.blacklist(), "original blacklist\n").unwrap();
    fs::create_dir_all(paths.udev_integrated().parent().unwrap()).unwrap();
    fs::write(paths.udev_integrated(), "original udev\n").unwrap();
    fs::create_dir_all(paths.legacy_extra_xorg_conf().parent().unwrap()).unwrap();
    fs::write(paths.legacy_extra_xorg_conf(), "legacy xorg\n").unwrap();

    let runner = MockRunner {
        fail_program: Some("mkinitcpio".to_owned()),
        ..Default::default()
    };
    let ctx = RunContext {
        paths: &paths,
        runner: &runner,
        is_root: true,
        dry_run: false,
        verbose: false,
    };

    let err = execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Hybrid,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: Some(Rtd3Level::DEFAULT),
            use_nvidia_current: false,
        }),
    )
    .unwrap_err();

    assert!(matches!(err, EnvyError::CommandFailed { .. }));
    assert_eq!(query_mode(&paths), GraphicsMode::Integrated);
    assert_eq!(
        fs::read_to_string(paths.blacklist()).unwrap(),
        "original blacklist\n"
    );
    assert_eq!(
        fs::read_to_string(paths.udev_integrated()).unwrap(),
        "original udev\n"
    );
    assert_eq!(
        fs::read_to_string(paths.legacy_extra_xorg_conf()).unwrap(),
        "legacy xorg\n"
    );
    assert!(!paths.modeset().exists());
    assert!(!paths.udev_pm().exists());
    // systemctl must not run if initramfs failed and transaction rolled back.
    assert_eq!(runner.recorded_calls(), vec![vec!["mkinitcpio", "-P"]]);
}

#[test]
fn enforces_root_but_allows_dry_run_without_root() {
    let (temp, paths) = setup_arch_root();
    add_pci_device(temp.path(), "0000:00:02.0", "0x8086", "0x030000");
    add_pci_device(temp.path(), "0000:01:00.0", "0x10de", "0x030200");

    let runner = MockRunner::default();
    let non_root = RunContext {
        paths: &paths,
        runner: &runner,
        is_root: false,
        dry_run: false,
        verbose: false,
    };

    let err = execute_action(
        &non_root,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Integrated,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap_err();
    assert!(matches!(err, EnvyError::RootRequired));
    assert!(!paths.cache_file().exists());

    let dry_run = RunContext {
        paths: &paths,
        runner: &runner,
        is_root: false,
        dry_run: true,
        verbose: false,
    };
    execute_action(
        &dry_run,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Integrated,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();
    assert!(!paths.blacklist().exists());
    assert!(!paths.cache_file().exists());
    assert!(runner.recorded_calls().is_empty());
}

#[test]
fn cache_lifecycle_and_reset_sddm() {
    let (temp, paths) = setup_arch_root();
    add_pci_device(temp.path(), "0000:00:02.0", "0x8086", "0x030000");
    add_pci_device(temp.path(), "0000:01:00.0", "0x10de", "0x030200");

    let runner = MockRunner::default();
    let ctx = RunContext {
        paths: &paths,
        runner: &runner,
        is_root: true,
        dry_run: false,
        verbose: false,
    };

    assert!(matches!(
        execute_action(&ctx, Action::CacheQuery),
        Err(EnvyError::CacheNotFound { .. })
    ));

    execute_action(&ctx, Action::CacheCreate).unwrap();
    assert!(paths.cache_file().exists());
    execute_action(&ctx, Action::CacheQuery).unwrap();

    // Extra file in cache dir must survive cache deletion cleanly.
    let extra_file = paths.cache_dir().join("extra.txt");
    fs::write(&extra_file, "keep me").unwrap();
    execute_action(&ctx, Action::CacheDelete).unwrap();
    assert!(!paths.cache_file().exists());
    assert!(extra_file.exists());
    fs::remove_file(&extra_file).unwrap();

    // Re-create & delete when empty removes cache directory too.
    execute_action(&ctx, Action::CacheCreate).unwrap();
    execute_action(&ctx, Action::CacheDelete).unwrap();
    assert!(!paths.cache_dir().exists());

    assert!(matches!(
        execute_action(&ctx, Action::CacheDelete),
        Err(EnvyError::CacheNotFound { .. })
    ));

    // --reset-sddm writes default Xsetup and cleans stale Xsetup.bak.
    fs::create_dir_all(paths.sddm_xsetup_backup().parent().unwrap()).unwrap();
    fs::write(paths.sddm_xsetup_backup(), "stale backup\n").unwrap();
    execute_action(&ctx, Action::ResetSddm).unwrap();
    assert!(
        fs::read_to_string(paths.sddm_xsetup())
            .unwrap()
            .starts_with("#!/bin/sh\n# Xsetup")
    );
    assert!(!paths.sddm_xsetup_backup().exists());
    assert_eq!(
        fs::metadata(paths.sddm_xsetup())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
}

#[test]
fn legacy_udev_query_multi_domain_pci_and_non_systemd_support() {
    let (temp, paths) = setup_arch_root();
    // Display controller (0x0380) Intel iGPU + multi-domain NVIDIA GPU.
    add_pci_device(temp.path(), "0000:00:02.0", "0x8086", "0x038000");
    add_pci_device(temp.path(), "0001:0a:00.0", "0x10de", "0x030200");

    // Legacy udev integrated detection.
    fs::create_dir_all(paths.blacklist().parent().unwrap()).unwrap();
    fs::write(paths.blacklist(), "blacklist nvidia\n").unwrap();
    fs::create_dir_all(paths.legacy_udev_integrated().parent().unwrap()).unwrap();
    fs::write(paths.legacy_udev_integrated(), "# legacy\n").unwrap();
    fs::write(paths.legacy_udev_pm(), "# legacy pm\n").unwrap();
    assert_eq!(query_mode(&paths), GraphicsMode::Integrated);

    // --cache-create must fail while in integrated mode.
    let no_systemd = MockRunner {
        missing_program: Some("systemctl".to_owned()),
        ..Default::default()
    };
    let ctx = RunContext {
        paths: &paths,
        runner: &no_systemd,
        is_root: true,
        dry_run: false,
        verbose: false,
    };
    assert!(matches!(
        execute_action(&ctx, Action::CacheCreate),
        Err(EnvyError::CacheCreateRequiresHybrid { .. })
    ));

    // Switch integrated -> hybrid without systemctl must succeed and remove legacy udev files.
    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Hybrid,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();
    assert!(!paths.legacy_udev_integrated().exists());
    assert!(!paths.legacy_udev_pm().exists());

    // Hybrid -> integrated caches multi-domain BusID PCI:10@1:0:0.
    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Integrated,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(paths.cache_file()).unwrap(),
        "{\n    \"nvidia_gpu_pci_bus\": \"PCI:10@1:0:0\"\n}"
    );

    // Hide NVIDIA from sysfs and switch integrated -> nvidia via cached multi-domain BusID.
    fs::remove_dir_all(temp.path().join("sys/bus/pci/devices/0001:0a:00.0")).unwrap();
    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: Some(DisplayManager::Gdm),
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();
    assert!(
        fs::read_to_string(paths.xorg_conf())
            .unwrap()
            .contains("BusID \"PCI:10@1:0:0\"")
    );
}

#[test]
fn sddm_missing_orphan_non_utf8_and_symlink_backup_safety() {
    let (temp, paths) = setup_arch_root();
    add_pci_device(temp.path(), "0000:00:02.0", "0x8086", "0x030000");
    add_pci_device(temp.path(), "0000:01:00.0", "0x10de", "0x030200");
    let runner = MockRunner::default();
    let ctx = RunContext {
        paths: &paths,
        runner: &runner,
        is_root: true,
        dry_run: false,
        verbose: false,
    };

    // 1) Missing Xsetup -> nvidia writes Xsetup with no .bak; switching back restores default Xsetup.
    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: Some(DisplayManager::Sddm),
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();
    assert!(paths.sddm_xsetup().exists());
    assert!(!paths.sddm_xsetup_backup().exists());

    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Hybrid,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(paths.sddm_xsetup()).unwrap(),
        envyctl::templates::SDDM_XSETUP_DEFAULT
    );

    // 2) Non-UTF-8 custom Xsetup survives backup & reset verbatim.
    let non_utf8: &[u8] = b"#!/bin/sh\n# custom \xff\xfe\n";
    fs::write(paths.sddm_xsetup(), non_utf8).unwrap();
    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: Some(DisplayManager::Sddm),
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();
    assert_eq!(fs::read(paths.sddm_xsetup_backup()).unwrap(), non_utf8);
    execute_action(&ctx, Action::Reset).unwrap();
    assert_eq!(fs::read(paths.sddm_xsetup()).unwrap(), non_utf8);

    // 3) Symlinked Xsetup.bak must be rejected (never copied into root-executed Xsetup).
    let secret = temp.path().join("etc/shadow-mock");
    fs::write(&secret, "sensitive").unwrap();
    symlink(&secret, paths.sddm_xsetup_backup()).unwrap();
    let err = execute_action(&ctx, Action::Reset).unwrap_err();
    assert!(matches!(err, EnvyError::UnsupportedFileType { .. }));
    assert_eq!(fs::read(paths.sddm_xsetup()).unwrap(), non_utf8);
}

#[test]
fn preflight_missing_igpu_corrupt_cache_and_arch_dracut() {
    // Arch using dracut (no mkinitcpio).
    let temp = TempDir::new().unwrap();
    fs::create_dir_all(temp.path().join("etc")).unwrap();
    fs::write(temp.path().join("etc/arch-release"), "").unwrap();
    touch_bin(temp.path(), "usr/bin/dracut");
    let paths = SystemPaths::with_root(temp.path());

    // Only NVIDIA GPU, no Intel/AMD iGPU.
    add_pci_device(temp.path(), "0000:01:00.0", "0x10de", "0x030200");
    fs::create_dir_all(paths.blacklist().parent().unwrap()).unwrap();
    fs::write(paths.blacklist(), "keep\n").unwrap();
    fs::create_dir_all(paths.udev_integrated().parent().unwrap()).unwrap();
    fs::write(paths.udev_integrated(), "keep\n").unwrap();
    fs::create_dir_all(paths.cache_dir()).unwrap();
    fs::write(paths.cache_file(), "{corrupt json").unwrap();

    let runner = MockRunner::default();
    let ctx = RunContext {
        paths: &paths,
        runner: &runner,
        is_root: true,
        dry_run: false,
        verbose: false,
    };

    // Corrupt cache fails before cleanup in integrated mode.
    let err = execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap_err();
    assert!(matches!(err, EnvyError::CacheParse { .. }));
    assert!(paths.blacklist().exists());

    // Valid cache + missing iGPU fails before cleanup.
    fs::write(
        paths.cache_file(),
        "{\n    \"nvidia_gpu_pci_bus\": \"PCI:1:0:0\"\n}",
    )
    .unwrap();
    let err = execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap_err();
    assert!(matches!(err, EnvyError::IntegratedGpuNotFound));
    assert!(paths.blacklist().exists());
    assert!(runner.recorded_calls().is_empty());

    // Switching integrated -> hybrid on Arch with non-executable mkinitcpio falls back to dracut.
    let non_exec_mkinitcpio = temp.path().join("usr/bin/mkinitcpio");
    fs::write(&non_exec_mkinitcpio, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&non_exec_mkinitcpio, fs::Permissions::from_mode(0o644)).unwrap();

    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Hybrid,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();
    assert_eq!(
        runner.recorded_calls(),
        vec![
            vec!["dracut", "--force", "--regenerate-all"],
            vec!["systemctl", "enable", "nvidia-persistenced.service"],
        ]
    );
}

#[test]
fn masked_dm_symlinked_xsetup_orphan_reapply_and_directory_query_safety() {
    let (temp, paths) = setup_arch_root();
    add_pci_device(temp.path(), "0000:00:02.0", "0x8086", "0x030000");
    add_pci_device(temp.path(), "0000:01:00.0", "0x10de", "0x030200");

    // 1) Masked display-manager.service -> /dev/null must not block nvidia switch.
    fs::create_dir_all(paths.display_manager_service().parent().unwrap()).unwrap();
    symlink(Path::new("/dev/null"), paths.display_manager_service()).unwrap();

    // 2) Symlinked Xsetup without .bak must not break integrated/hybrid/nvidia(no-sddm)/reset.
    fs::create_dir_all(paths.sddm_xsetup().parent().unwrap()).unwrap();
    let external_xsetup = temp.path().join("etc/external-xsetup");
    fs::write(&external_xsetup, "#!/bin/sh\n# external\n").unwrap();
    symlink(&external_xsetup, paths.sddm_xsetup()).unwrap();

    let runner = MockRunner::default();
    let ctx = RunContext {
        paths: &paths,
        runner: &runner,
        is_root: true,
        dry_run: false,
        verbose: false,
    };

    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: None,
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();
    assert_eq!(query_mode(&paths), GraphicsMode::Nvidia);
    assert!(
        fs::symlink_metadata(paths.sddm_xsetup())
            .unwrap()
            .file_type()
            .is_symlink()
    );

    execute_action(&ctx, Action::Reset).unwrap();
    assert_eq!(query_mode(&paths), GraphicsMode::Hybrid);

    // 3) Re-applying nvidia --dm sddm over orphan generated Xsetup (no .bak) must NOT create Xsetup.bak.
    fs::remove_file(paths.sddm_xsetup()).unwrap();
    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: Some(DisplayManager::Sddm),
            force_comp: false,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();
    assert!(!paths.sddm_xsetup_backup().exists());

    execute_action(
        &ctx,
        Action::Switch(SwitchOptions {
            mode: GraphicsMode::Nvidia,
            display_manager: Some(DisplayManager::Sddm),
            force_comp: true,
            coolbits: None,
            rtd3: None,
            use_nvidia_current: false,
        }),
    )
    .unwrap();
    assert!(!paths.sddm_xsetup_backup().exists());

    // 4) query_mode must ignore directories at config paths.
    execute_action(&ctx, Action::Reset).unwrap();
    fs::create_dir_all(paths.blacklist()).unwrap();
    fs::create_dir_all(paths.udev_integrated()).unwrap();
    assert_eq!(query_mode(&paths), GraphicsMode::Hybrid);
}
