use std::path::PathBuf;

use thiserror::Error;

pub type Result<T> = std::result::Result<T, EnvyError>;

#[derive(Debug, Error)]
pub enum EnvyError {
    #[error("this operation requires root privileges; re-run with sudo")]
    RootRequired,

    #[error("invalid CLI option combination: {0}")]
    InvalidArguments(String),

    #[error(
        "could not find an NVIDIA GPU in PCI devices; if currently in integrated mode, switch to hybrid mode first or create a cache"
    )]
    NvidiaGpuNotFound,

    #[error("could not detect an Intel or AMD integrated GPU in PCI devices")]
    IntegratedGpuNotFound,

    #[error(
        "--cache-create requires the system to be in hybrid mode (current mode: {current_mode})"
    )]
    CacheCreateRequiresHybrid { current_mode: String },

    #[error("cache file not found at {path}")]
    CacheNotFound { path: PathBuf },

    #[error("failed to parse cache file {path}: {source}")]
    CacheParse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("failed to serialize cache JSON: {source}")]
    CacheSerialize {
        #[source]
        source: serde_json::Error,
    },

    #[error("invalid PCI BusID '{raw}': expected format PCI:<bus>:<device>:<function>")]
    InvalidPciBusId { raw: String },

    #[error("invalid xrandr provider name {raw:?}")]
    InvalidXrandrProvider { raw: String },

    #[error("refusing to read or modify unsupported file type at {path}")]
    UnsupportedFileType { path: PathBuf },

    #[error("file {path} exceeds maximum allowed size ({max_bytes} bytes)")]
    FileTooLarge { path: PathBuf, max_bytes: u64 },

    #[error("{context} ({path}): {source}")]
    Io {
        context: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to execute '{}': {source}", format_command(program, args))]
    CommandSpawn {
        program: String,
        args: Vec<String>,
        #[source]
        source: std::io::Error,
    },

    #[error(
        "command '{}' failed (exit status: {}){}",
        format_command(program, args),
        status.map_or_else(|| "terminated by signal".to_owned(), |code| code.to_string()),
        format_stderr_suffix(stderr)
    )]
    CommandFailed {
        program: String,
        args: Vec<String>,
        status: Option<i32>,
        stderr: String,
    },

    #[error(
        "operation failed: {original}; rollback also encountered errors: {}",
        rollback_errors.join("; ")
    )]
    RollbackFailed {
        #[source]
        original: Box<EnvyError>,
        rollback_errors: Vec<String>,
    },
}

fn format_command(program: &str, args: &[String]) -> String {
    if args.is_empty() {
        program.to_owned()
    } else {
        format!("{program} {}", args.join(" "))
    }
}

fn format_stderr_suffix(stderr: &str) -> String {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!(": {trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_zero_arg_and_multi_arg_commands_without_trailing_space() {
        let zero_arg = EnvyError::CommandFailed {
            program: "dracut-rebuild".to_owned(),
            args: Vec::new(),
            status: Some(1),
            stderr: String::new(),
        };
        assert_eq!(
            zero_arg.to_string(),
            "command 'dracut-rebuild' failed (exit status: 1)"
        );

        let with_args = EnvyError::CommandFailed {
            program: "mkinitcpio".to_owned(),
            args: vec!["-P".to_owned()],
            status: Some(2),
            stderr: "hook failed\n".to_owned(),
        };
        assert_eq!(
            with_args.to_string(),
            "command 'mkinitcpio -P' failed (exit status: 2): hook failed"
        );
    }
}
