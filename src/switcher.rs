use std::fs;

use crate::cache::{self, CacheData};
use crate::cli::{Action, DisplayManager, GraphicsMode, SwitchOptions};
use crate::error::{EnvyError, Result};
use crate::fs_ops::{self, FsTransaction};
use crate::paths::SystemPaths;
use crate::pci::{self, IgpuVendor, PciBusId};
use crate::system::{self, CommandRunner, XrandrProbeResult};
use crate::templates;

pub struct RunContext<'a> {
    pub paths: &'a SystemPaths,
    pub runner: &'a dyn CommandRunner,
    pub is_root: bool,
    pub dry_run: bool,
    pub verbose: bool,
}

impl<'a> RunContext<'a> {
    fn require_root(&self) -> Result<()> {
        if self.dry_run || self.is_root {
            Ok(())
        } else {
            Err(EnvyError::RootRequired)
        }
    }

    fn log_info(&self, message: &str) {
        if self.verbose {
            eprintln!("INFO: {message}");
        }
    }
}

pub fn execute_action(ctx: &RunContext<'_>, action: Action) -> Result<()> {
    match action {
        Action::Query => {
            println!("{}", query_mode(ctx.paths));
            Ok(())
        }
        Action::CacheQuery => {
            let content = cache::read_cache_raw(ctx.paths)?;
            println!("{content}");
            Ok(())
        }
        Action::CacheCreate => create_cache(ctx),
        Action::CacheDelete => delete_cache(ctx),
        Action::ResetSddm => reset_sddm(ctx),
        Action::Reset => reset(ctx),
        Action::Switch(options) => switch_mode(ctx, &options),
    }
}

pub fn query_mode(paths: &SystemPaths) -> GraphicsMode {
    if paths.blacklist().is_file()
        && (paths.udev_integrated().is_file() || paths.legacy_udev_integrated().is_file())
    {
        GraphicsMode::Integrated
    } else if paths.xorg_conf().is_file() && paths.modeset().is_file() {
        GraphicsMode::Nvidia
    } else {
        GraphicsMode::Hybrid
    }
}

fn create_cache(ctx: &RunContext<'_>) -> Result<()> {
    ctx.require_root()?;
    let current = query_mode(ctx.paths);
    if current != GraphicsMode::Hybrid {
        return Err(EnvyError::CacheCreateRequiresHybrid {
            current_mode: current.as_str().to_owned(),
        });
    }

    let bus_id = pci::detect_nvidia_gpu_pci_bus(ctx.paths)?;
    let json = CacheData::from_bus_id(&bus_id).to_pretty_json()?;

    FsTransaction::execute(ctx.dry_run, ctx.verbose, |tx| {
        tx.write_file(&ctx.paths.cache_file(), &json, false)
    })?;
    ctx.log_info(&format!("Cached NVIDIA PCI BusID: {bus_id}"));
    if ctx.dry_run {
        print_completion(true, false);
    }
    Ok(())
}

fn delete_cache(ctx: &RunContext<'_>) -> Result<()> {
    ctx.require_root()?;
    let cache_path = ctx.paths.cache_file();

    let removed =
        FsTransaction::execute(ctx.dry_run, ctx.verbose, |tx| tx.remove_file(&cache_path))?;
    if !removed {
        return Err(EnvyError::CacheNotFound { path: cache_path });
    }

    if ctx.dry_run {
        println!(
            "[dry-run] rmdir {} (if empty)",
            ctx.paths.cache_dir().display()
        );
        print_completion(true, false);
    } else {
        cache::remove_empty_cache_dir(ctx.paths)?;
    }
    Ok(())
}

fn reset_sddm(ctx: &RunContext<'_>) -> Result<()> {
    ctx.require_root()?;
    FsTransaction::execute(ctx.dry_run, ctx.verbose, |tx| {
        tx.write_file(
            &ctx.paths.sddm_xsetup(),
            templates::SDDM_XSETUP_DEFAULT,
            true,
        )?;
        let _ = tx.remove_file(&ctx.paths.sddm_xsetup_backup())?;
        Ok(())
    })?;
    print_completion(ctx.dry_run, false);
    Ok(())
}

fn reset(ctx: &RunContext<'_>) -> Result<()> {
    ctx.require_root()?;
    FsTransaction::execute(ctx.dry_run, ctx.verbose, |tx| {
        let _ = cleanup(ctx, tx)?;
        let _ = tx.remove_file(&ctx.paths.cache_file())?;
        rebuild_initramfs(ctx)?;
        Ok(())
    })?;

    if ctx.dry_run {
        if ctx.paths.cache_dir().exists() {
            println!(
                "[dry-run] rmdir {} (if empty)",
                ctx.paths.cache_dir().display()
            );
        }
    } else {
        cache::remove_empty_cache_dir(ctx.paths)?;
    }
    print_completion(ctx.dry_run, false);
    Ok(())
}

enum XsetupCleanupState {
    Unchanged,
    Restored(Vec<u8>),
    ResetOrphanToDefault,
}

struct NvidiaPreflight {
    bus_id: PciBusId,
    igpu: IgpuVendor,
    display_manager: Option<DisplayManager>,
    xrandr_provider: String,
}

enum SwitchPlan {
    Integrated,
    Hybrid,
    Nvidia(NvidiaPreflight),
}

fn switch_mode(ctx: &RunContext<'_>, options: &SwitchOptions) -> Result<()> {
    ctx.require_root()?;

    let current_mode = query_mode(ctx.paths);
    let refreshed_cache_bus = if current_mode != GraphicsMode::Integrated {
        match pci::detect_nvidia_gpu_pci_bus(ctx.paths) {
            Ok(bus) => Some(bus),
            Err(EnvyError::NvidiaGpuNotFound) => {
                ctx.log_info("NVIDIA GPU not visible in sysfs; skipping cache refresh");
                None
            }
            Err(err) => return Err(err),
        }
    } else {
        None
    };

    // Resolve all prerequisites before touching any system files.
    let plan = match options.mode {
        GraphicsMode::Integrated => SwitchPlan::Integrated,
        GraphicsMode::Hybrid => SwitchPlan::Hybrid,
        GraphicsMode::Nvidia => SwitchPlan::Nvidia(prepare_nvidia_preflight(
            ctx,
            options,
            refreshed_cache_bus.as_ref(),
        )?),
    };

    println!("Switching to {} mode", options.mode);
    match options.mode {
        GraphicsMode::Integrated => {}
        GraphicsMode::Hybrid => match options.rtd3 {
            Some(level) => {
                println!("Enable PCI-Express Runtime D3 (RTD3) Power Management: {level}")
            }
            None => println!("Enable PCI-Express Runtime D3 (RTD3) Power Management: false"),
        },
        GraphicsMode::Nvidia => {
            println!("Enable ForceCompositionPipeline: {}", options.force_comp);
            match options.coolbits {
                Some(value) => println!("Enable Coolbits: {value}"),
                None => println!("Enable Coolbits: false"),
            }
        }
    }

    FsTransaction::execute(ctx.dry_run, ctx.verbose, |tx| {
        if let Some(bus_id) = refreshed_cache_bus.as_ref() {
            let json = CacheData::from_bus_id(bus_id).to_pretty_json()?;
            tx.write_file(&ctx.paths.cache_file(), &json, false)?;
        }

        let xsetup_state = cleanup(ctx, tx)?;

        match &plan {
            SwitchPlan::Integrated => {
                tx.write_file(&ctx.paths.blacklist(), templates::BLACKLIST_CONTENT, false)?;
                tx.write_file(
                    &ctx.paths.udev_integrated(),
                    templates::UDEV_INTEGRATED_CONTENT,
                    false,
                )?;
            }
            SwitchPlan::Hybrid => {
                let modeset =
                    templates::render_modeset_conf(options.rtd3, options.use_nvidia_current);
                tx.write_file(&ctx.paths.modeset(), &modeset, false)?;
                if options.rtd3.is_some() {
                    tx.write_file(&ctx.paths.udev_pm(), templates::UDEV_PM_CONTENT, false)?;
                }
            }
            SwitchPlan::Nvidia(nvidia_plan) => {
                write_nvidia_files(ctx, tx, options, nvidia_plan, &xsetup_state)?;
            }
        }

        rebuild_initramfs(ctx)?;
        Ok(())
    })?;

    let enable_persistenced = options.mode != GraphicsMode::Integrated;
    set_nvidia_persistenced(ctx, enable_persistenced);

    print_completion(ctx.dry_run, true);
    Ok(())
}

fn prepare_nvidia_preflight(
    ctx: &RunContext<'_>,
    options: &SwitchOptions,
    live_bus: Option<&PciBusId>,
) -> Result<NvidiaPreflight> {
    let bus_id = resolve_nvidia_bus_id(ctx, live_bus)?;
    ctx.log_info(&format!("Resolved NVIDIA GPU PCI BusID: {bus_id}"));

    let igpu = pci::detect_igpu_vendor(ctx.paths)?.ok_or(EnvyError::IntegratedGpuNotFound)?;
    ctx.log_info(&format!("Detected integrated GPU vendor: {igpu}"));

    let display_manager = match options.display_manager {
        Some(dm) => Some(dm),
        None => {
            let detected = system::detect_display_manager(ctx.paths)?;
            if detected.is_none() {
                eprintln!(
                    "WARN: Could not detect a supported Display Manager; specify --dm <gdm|gdm3|sddm|lightdm> if needed"
                );
            }
            detected
        }
    };
    if let Some(dm) = display_manager {
        ctx.log_info(&format!("Using Display Manager: {dm}"));
    }

    let xrandr_provider = match igpu {
        IgpuVendor::Intel => "modesetting".to_owned(),
        IgpuVendor::Amd => {
            if matches!(
                display_manager,
                Some(DisplayManager::Sddm | DisplayManager::Lightdm)
            ) {
                resolve_amd_xrandr_provider(ctx)
            } else {
                "modesetting".to_owned()
            }
        }
    };

    Ok(NvidiaPreflight {
        bus_id,
        igpu,
        display_manager,
        xrandr_provider,
    })
}

fn resolve_amd_xrandr_provider(ctx: &RunContext<'_>) -> String {
    match system::detect_amd_xrandr_provider(ctx.runner) {
        XrandrProbeResult::Found(provider) => {
            ctx.log_info(&format!("Detected AMD xrandr provider: {provider}"));
            provider
        }
        XrandrProbeResult::NoAmdProvider => {
            eprintln!(
                "WARN: Could not find AMD iGPU provider in 'xrandr --listproviders' output; falling back to 'modesetting'"
            );
            "modesetting".to_owned()
        }
        XrandrProbeResult::RejectedUnsafe(raw) => {
            eprintln!(
                "WARN: Ignoring unsafe AMD xrandr provider name {raw:?}; falling back to 'modesetting'"
            );
            "modesetting".to_owned()
        }
        XrandrProbeResult::CommandUnavailable(detail) => {
            eprintln!(
                "WARN: Could not query AMD iGPU via 'xrandr --listproviders' ({detail}); falling back to 'modesetting'"
            );
            "modesetting".to_owned()
        }
    }
}

fn resolve_nvidia_bus_id(ctx: &RunContext<'_>, live_bus: Option<&PciBusId>) -> Result<PciBusId> {
    if let Some(bus) = live_bus {
        return Ok(bus.clone());
    }
    if let Some(cached) = cache::read_cache(ctx.paths)? {
        return cached.parsed_bus_id();
    }
    pci::detect_nvidia_gpu_pci_bus(ctx.paths)
}

fn write_nvidia_files(
    ctx: &RunContext<'_>,
    tx: &mut FsTransaction,
    options: &SwitchOptions,
    plan: &NvidiaPreflight,
    xsetup_state: &XsetupCleanupState,
) -> Result<()> {
    let xorg_conf = templates::render_xorg_conf(plan.igpu, &plan.bus_id);
    tx.write_file(&ctx.paths.xorg_conf(), &xorg_conf, false)?;

    let modeset = templates::render_modeset_conf(None, options.use_nvidia_current);
    tx.write_file(&ctx.paths.modeset(), &modeset, false)?;

    if let Some(extra_xorg) =
        templates::render_extra_xorg_conf(options.force_comp, options.coolbits)
    {
        tx.write_file(&ctx.paths.extra_xorg_conf(), &extra_xorg, false)?;
    }

    match plan.display_manager {
        Some(DisplayManager::Sddm) => {
            backup_sddm_xsetup_if_needed(ctx, tx, xsetup_state)?;
            let script = templates::render_xrandr_script(&plan.xrandr_provider)?;
            tx.write_file(&ctx.paths.sddm_xsetup(), &script, true)?;
        }
        Some(DisplayManager::Lightdm) => {
            let script = templates::render_xrandr_script(&plan.xrandr_provider)?;
            tx.write_file(&ctx.paths.lightdm_script(), &script, true)?;
            tx.write_file(
                &ctx.paths.lightdm_config(),
                templates::LIGHTDM_CONFIG_CONTENT,
                false,
            )?;
        }
        Some(DisplayManager::Gdm | DisplayManager::Gdm3) | None => {}
    }

    Ok(())
}

fn backup_sddm_xsetup_if_needed(
    ctx: &RunContext<'_>,
    tx: &mut FsTransaction,
    xsetup_state: &XsetupCleanupState,
) -> Result<()> {
    let backup_path = ctx.paths.sddm_xsetup_backup();

    match xsetup_state {
        XsetupCleanupState::ResetOrphanToDefault => {
            ctx.log_info(
                "Skipping Xsetup backup because previous Xsetup was an orphan generated script",
            );
            Ok(())
        }
        XsetupCleanupState::Restored(restored_bytes) => {
            if templates::is_generated_bytes(restored_bytes) {
                ctx.log_info("Skipping Xsetup backup because restored Xsetup is already generated");
                return Ok(());
            }
            ctx.log_info("Creating SDDM Xsetup backup");
            tx.write_bytes(&backup_path, restored_bytes, false)
        }
        XsetupCleanupState::Unchanged => {
            let Some(current_content) =
                fs_ops::read_regular_file_bounded(&ctx.paths.sddm_xsetup())?
            else {
                return Ok(());
            };
            if templates::is_generated_bytes(&current_content) {
                ctx.log_info("Skipping Xsetup backup because current Xsetup is already generated");
                return Ok(());
            }
            ctx.log_info("Creating SDDM Xsetup backup");
            tx.write_bytes(&backup_path, &current_content, false)
        }
    }
}

fn cleanup(ctx: &RunContext<'_>, tx: &mut FsTransaction) -> Result<XsetupCleanupState> {
    for target in ctx.paths.cleanup_targets() {
        let _ = tx.remove_file(&target)?;
    }

    let xsetup_path = ctx.paths.sddm_xsetup();
    let backup_path = ctx.paths.sddm_xsetup_backup();
    if let Some(backup_content) = fs_ops::read_regular_file_bounded(&backup_path)? {
        ctx.log_info("Restoring SDDM Xsetup backup");
        tx.write_bytes(&xsetup_path, &backup_content, true)?;
        let _ = tx.remove_file(&backup_path)?;
        return Ok(XsetupCleanupState::Restored(backup_content));
    }

    // Only inspect Xsetup for orphan generated content if it is a regular file (never fail on unmanaged symlinks).
    if let Ok(meta) = fs::symlink_metadata(&xsetup_path)
        && meta.file_type().is_file()
        && let Some(current_xsetup) = fs_ops::read_regular_file_bounded(&xsetup_path)?
        && templates::is_generated_bytes(&current_xsetup)
    {
        ctx.log_info("Restoring default SDDM Xsetup (generated script found without backup)");
        tx.write_file(&xsetup_path, templates::SDDM_XSETUP_DEFAULT, true)?;
        return Ok(XsetupCleanupState::ResetOrphanToDefault);
    }

    Ok(XsetupCleanupState::Unchanged)
}

fn rebuild_initramfs(ctx: &RunContext<'_>) -> Result<()> {
    let Some((program, args)) = system::detect_initramfs_command(ctx.paths) else {
        eprintln!("WARN: No supported initramfs generator detected; skipping initramfs rebuild");
        return Ok(());
    };

    if ctx.dry_run {
        if args.is_empty() {
            println!("[dry-run] run {program}");
        } else {
            println!("[dry-run] run {program} {}", args.join(" "));
        }
        return Ok(());
    }

    println!("Rebuilding the initramfs...");
    system::run_checked_command(ctx.runner, program, args, ctx.verbose)?;
    println!("Successfully rebuilt the initramfs!");
    Ok(())
}

fn set_nvidia_persistenced(ctx: &RunContext<'_>, enable: bool) {
    let verb = if enable { "enable" } else { "disable" };
    let args = [verb, "nvidia-persistenced.service"];

    if ctx.dry_run {
        println!("[dry-run] run systemctl {}", args.join(" "));
        return;
    }

    match system::run_checked_command(ctx.runner, "systemctl", &args, ctx.verbose) {
        Ok(()) => {
            let past = if enable { "enabled" } else { "disabled" };
            println!("Successfully {past} nvidia-persistenced.service");
        }
        Err(err) => {
            eprintln!("WARN: Could not {verb} nvidia-persistenced.service: {err}");
        }
    }
}

fn print_completion(dry_run: bool, suggest_reboot: bool) {
    if dry_run {
        println!("Dry run completed; no changes were made");
    } else {
        println!("Operation completed successfully");
        if suggest_reboot {
            println!("Please reboot your computer for changes to take effect!");
        }
    }
}
