use std::process::ExitCode;

use clap::{CommandFactory, Parser};

use envyctl::cli::CliArgs;
use envyctl::paths::SystemPaths;
use envyctl::switcher::{RunContext, execute_action};
use envyctl::system::SystemCommandRunner;

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

fn main() -> ExitCode {
    let args = CliArgs::parse();
    let action = match args.resolve_action() {
        Ok(Some(action)) => action,
        Ok(None) => {
            let _ = CliArgs::command().print_help();
            return ExitCode::FAILURE;
        }
        Err(err) => {
            eprintln!("ERROR: {err}");
            return ExitCode::FAILURE;
        }
    };

    let paths = SystemPaths::new();
    let runner = SystemCommandRunner;
    let ctx = RunContext {
        paths: &paths,
        runner: &runner,
        is_root: is_root(),
        dry_run: args.dry_run,
        verbose: args.verbose,
    };

    match execute_action(&ctx, action) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ERROR: {err}");
            ExitCode::FAILURE
        }
    }
}
