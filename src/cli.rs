use std::fmt;

use clap::{ArgAction, ArgGroup, Parser, ValueEnum};

use crate::error::{EnvyError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum GraphicsMode {
    Integrated,
    Hybrid,
    Nvidia,
}

impl GraphicsMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Integrated => "integrated",
            Self::Hybrid => "hybrid",
            Self::Nvidia => "nvidia",
        }
    }
}

impl fmt::Display for GraphicsMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DisplayManager {
    Gdm,
    Gdm3,
    Sddm,
    Lightdm,
}

impl DisplayManager {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gdm => "gdm",
            Self::Gdm3 => "gdm3",
            Self::Sddm => "sddm",
            Self::Lightdm => "lightdm",
        }
    }

    pub fn from_binary_name(name: &str) -> Option<Self> {
        match name {
            "gdm" => Some(Self::Gdm),
            "gdm3" => Some(Self::Gdm3),
            "sddm" => Some(Self::Sddm),
            "lightdm" => Some(Self::Lightdm),
            _ => None,
        }
    }
}

impl fmt::Display for DisplayManager {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rtd3Level(u8);

impl Rtd3Level {
    pub const DEFAULT: Self = Self(2);

    pub fn new(value: u8) -> Result<Self> {
        if value <= 3 {
            Ok(Self(value))
        } else {
            Err(EnvyError::InvalidArguments(format!(
                "--rtd3 value must be 0, 1, 2, or 3 (got {value})"
            )))
        }
    }

    pub fn value(self) -> u8 {
        self.0
    }
}

impl fmt::Display for Rtd3Level {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchOptions {
    pub mode: GraphicsMode,
    pub display_manager: Option<DisplayManager>,
    pub force_comp: bool,
    pub coolbits: Option<u32>,
    pub rtd3: Option<Rtd3Level>,
    pub use_nvidia_current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Query,
    Switch(SwitchOptions),
    ResetSddm,
    Reset,
    CacheCreate,
    CacheDelete,
    CacheQuery,
}

#[derive(Debug, Clone, Parser)]
#[command(
    name = "envyctl",
    version,
    disable_version_flag = true,
    about = "Fast, safe GPU mode switcher for NVIDIA Optimus Linux laptops (drop-in EnvyControl rewrite)",
    group(
        ArgGroup::new("action")
            .args([
                "query",
                "switch",
                "reset_sddm",
                "reset",
                "cache_create",
                "cache_delete",
                "cache_query",
            ])
            .multiple(false)
    )
)]
pub struct CliArgs {
    #[arg(short = 'v', long = "version", action = ArgAction::Version, help = "Output the current version")]
    pub version: Option<bool>,

    #[arg(short = 'q', long = "query", help = "Query the current graphics mode")]
    pub query: bool,

    #[arg(
        short = 's',
        long = "switch",
        value_name = "MODE",
        value_enum,
        help = "Switch the graphics mode"
    )]
    pub switch: Option<GraphicsMode>,

    #[arg(
        long = "dm",
        value_name = "DISPLAY_MANAGER",
        value_enum,
        help = "Manually specify your Display Manager for Nvidia mode"
    )]
    pub dm: Option<DisplayManager>,

    #[arg(
        long = "force-comp",
        help = "Enable ForceCompositionPipeline on Nvidia mode"
    )]
    pub force_comp: bool,

    #[arg(
        long = "coolbits",
        value_name = "VALUE",
        num_args = 0..=1,
        default_missing_value = "28",
        help = "Enable Coolbits on Nvidia mode (default if omitted: 28)"
    )]
    pub coolbits: Option<u32>,

    #[arg(
        long = "rtd3",
        value_name = "VALUE",
        num_args = 0..=1,
        default_missing_value = "2",
        value_parser = parse_rtd3_level,
        help = "Setup PCI-Express Runtime D3 (RTD3) Power Management on Hybrid mode (0..=3, default: 2)"
    )]
    pub rtd3: Option<Rtd3Level>,

    #[arg(
        long = "use-nvidia-current",
        help = "Use nvidia-current instead of nvidia for kernel modules"
    )]
    pub use_nvidia_current: bool,

    #[arg(long = "reset-sddm", help = "Restore default Xsetup file")]
    pub reset_sddm: bool,

    #[arg(long = "reset", help = "Revert changes made by EnvyControl / envyctl")]
    pub reset: bool,

    #[arg(
        long = "cache-create",
        help = "Create cache used by envyctl; only works in hybrid mode"
    )]
    pub cache_create: bool,

    #[arg(long = "cache-delete", help = "Delete cache created by envyctl")]
    pub cache_delete: bool,

    #[arg(long = "cache-query", help = "Show cache created by envyctl")]
    pub cache_query: bool,

    #[arg(
        long = "dry-run",
        help = "Preview file and command actions without modifying the system"
    )]
    pub dry_run: bool,

    #[arg(long = "verbose", help = "Enable verbose logging")]
    pub verbose: bool,
}

fn parse_rtd3_level(raw: &str) -> std::result::Result<Rtd3Level, String> {
    let parsed: u8 = raw
        .parse()
        .map_err(|_| format!("'{raw}' is not a valid RTD3 mode (expected 0, 1, 2, or 3)"))?;
    Rtd3Level::new(parsed).map_err(|_| format!("value must be 0, 1, 2, or 3 (got {parsed})"))
}

impl CliArgs {
    pub fn resolve_action(&self) -> Result<Option<Action>> {
        let action = if self.query {
            Action::Query
        } else if let Some(mode) = self.switch {
            self.validate_switch_modifiers(mode)?;
            Action::Switch(SwitchOptions {
                mode,
                display_manager: self.dm,
                force_comp: self.force_comp,
                coolbits: self.coolbits,
                rtd3: self.rtd3,
                use_nvidia_current: self.use_nvidia_current,
            })
        } else if self.reset_sddm {
            Action::ResetSddm
        } else if self.reset {
            Action::Reset
        } else if self.cache_create {
            Action::CacheCreate
        } else if self.cache_delete {
            Action::CacheDelete
        } else if self.cache_query {
            Action::CacheQuery
        } else {
            self.reject_orphan_switch_modifiers()?;
            return Ok(None);
        };

        if !matches!(action, Action::Switch(_)) {
            self.reject_orphan_switch_modifiers()?;
        }

        Ok(Some(action))
    }

    fn validate_switch_modifiers(&self, mode: GraphicsMode) -> Result<()> {
        if mode != GraphicsMode::Nvidia {
            if self.dm.is_some() {
                return Err(EnvyError::InvalidArguments(
                    "--dm can only be used with '--switch nvidia'".to_owned(),
                ));
            }
            if self.force_comp {
                return Err(EnvyError::InvalidArguments(
                    "--force-comp can only be used with '--switch nvidia'".to_owned(),
                ));
            }
            if self.coolbits.is_some() {
                return Err(EnvyError::InvalidArguments(
                    "--coolbits can only be used with '--switch nvidia'".to_owned(),
                ));
            }
        }

        if mode != GraphicsMode::Hybrid && self.rtd3.is_some() {
            return Err(EnvyError::InvalidArguments(
                "--rtd3 can only be used with '--switch hybrid'".to_owned(),
            ));
        }

        if mode == GraphicsMode::Integrated && self.use_nvidia_current {
            return Err(EnvyError::InvalidArguments(
                "--use-nvidia-current cannot be used with '--switch integrated'".to_owned(),
            ));
        }

        Ok(())
    }

    fn reject_orphan_switch_modifiers(&self) -> Result<()> {
        let orphan = if self.dm.is_some() {
            Some("--dm")
        } else if self.force_comp {
            Some("--force-comp")
        } else if self.coolbits.is_some() {
            Some("--coolbits")
        } else if self.rtd3.is_some() {
            Some("--rtd3")
        } else if self.use_nvidia_current {
            Some("--use-nvidia-current")
        } else {
            None
        };

        if let Some(flag) = orphan {
            return Err(EnvyError::InvalidArguments(format!(
                "{flag} requires '--switch <MODE>'"
            )));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_invocation_resolves_to_none() {
        let args = CliArgs::try_parse_from(["envyctl"]).expect("bare parse should succeed");
        assert_eq!(args.resolve_action().expect("valid"), None);
    }

    #[test]
    fn parses_query_and_cache_commands() {
        let query = CliArgs::try_parse_from(["envyctl", "-q"]).expect("parse -q");
        assert_eq!(query.resolve_action().unwrap(), Some(Action::Query));

        let cache = CliArgs::try_parse_from(["envyctl", "--cache-query"]).expect("parse cache");
        assert_eq!(cache.resolve_action().unwrap(), Some(Action::CacheQuery));
    }

    #[test]
    fn parses_optional_rtd3_and_coolbits_values() {
        let rtd3_default =
            CliArgs::try_parse_from(["envyctl", "-s", "hybrid", "--rtd3", "--dry-run"])
                .expect("default rtd3");
        assert_eq!(rtd3_default.rtd3, Some(Rtd3Level::DEFAULT));
        assert!(rtd3_default.dry_run);

        let rtd3_zero =
            CliArgs::try_parse_from(["envyctl", "-s", "hybrid", "--rtd3", "0"]).expect("rtd3 0");
        assert_eq!(rtd3_zero.rtd3, Some(Rtd3Level::new(0).unwrap()));

        let coolbits_default = CliArgs::try_parse_from([
            "envyctl",
            "-s",
            "nvidia",
            "--coolbits",
            "--force-comp",
            "--dm",
            "sddm",
        ])
        .expect("default coolbits");
        assert_eq!(coolbits_default.coolbits, Some(28));
        assert!(coolbits_default.force_comp);
        assert_eq!(coolbits_default.dm, Some(DisplayManager::Sddm));

        let coolbits_zero =
            CliArgs::try_parse_from(["envyctl", "-s", "nvidia", "--coolbits=0"]).expect("zero");
        assert_eq!(coolbits_zero.coolbits, Some(0));
    }

    #[test]
    fn rejects_invalid_rtd3_and_conflicting_actions() {
        assert!(CliArgs::try_parse_from(["envyctl", "-s", "hybrid", "--rtd3", "4"]).is_err());
        assert!(CliArgs::try_parse_from(["envyctl", "-q", "--reset"]).is_err());
        assert!(CliArgs::try_parse_from(["envyctl", "-s", "hybrid", "--reset"]).is_err());

        let invalid_combo =
            CliArgs::try_parse_from(["envyctl", "-s", "integrated", "--rtd3"]).expect("parses");
        assert!(invalid_combo.resolve_action().is_err());

        let orphan_dm = CliArgs::try_parse_from(["envyctl", "-q", "--dm", "sddm"]).expect("parses");
        assert!(orphan_dm.resolve_action().is_err());

        let orphan_rtd3 = CliArgs::try_parse_from(["envyctl", "--rtd3"]).expect("parses");
        assert!(orphan_rtd3.resolve_action().is_err());

        let invalid_current =
            CliArgs::try_parse_from(["envyctl", "-s", "integrated", "--use-nvidia-current"])
                .expect("parses");
        assert!(invalid_current.resolve_action().is_err());

        assert!(CliArgs::try_parse_from(["envyctl", "-s", "hybrid", "--rtd3=-1"]).is_err());
        assert!(CliArgs::try_parse_from(["envyctl", "-s", "nvidia", "--coolbits=-1"]).is_err());
        assert!(CliArgs::try_parse_from(["envyctl", "-s", "nvidia", "--coolbits", "abc"]).is_err());

        let dry_only = CliArgs::try_parse_from(["envyctl", "--dry-run"]).expect("parses");
        assert_eq!(dry_only.resolve_action().unwrap(), None);

        let rtd3_err = CliArgs::try_parse_from(["envyctl", "-s", "hybrid", "--rtd3", "4"])
            .unwrap_err()
            .to_string();
        assert!(!rtd3_err.contains("invalid CLI option combination"));
    }
}
