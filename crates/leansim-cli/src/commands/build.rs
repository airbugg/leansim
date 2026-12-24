//! `leansim build`: run a build command with Xcode's compilation cache in a shared folder.

use clap::Parser;
use leansim_apple::build;
use leansim_core::build::{
    BuildSettings, PREFIX_MAPPING_XCODE, SwiftSharing, cache_limit, is_archive, shell_quote,
    xcode_at_least,
};
use std::error::Error;
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

#[derive(Parser)]
#[command(
    name = "leansim build",
    bin_name = "leansim build",
    about = "Run a build command with one Xcode compilation cache for all your build folders",
    after_help = "Before Xcode 27.2, Swift files come from the cache only if the build folder (DerivedData) has the same path as before. C and Objective-C files don't need that."
)]
struct Cli {
    /// Also share results between checkouts in different folders. For test builds:
    /// breakpoints may not resolve. Needs Xcode 27.2 or later
    #[arg(long)]
    worktrees: bool,
    /// Skip work that simulator test builds don't need: dSYM files, the index and, if the
    /// destination is one simulator, other architectures. A `generic/platform` destination
    /// still builds them all. Not for an XCFramework or anything else you distribute
    #[arg(long)]
    test_build: bool,
    /// Folder for the cache. Use one that only you can write to
    #[arg(long, value_name = "ABS PATH")]
    cache_dir: Option<PathBuf>,
    /// Size that Xcode trims the cache to
    #[arg(long, value_name = "SIZE", default_value = "20G", value_parser = cache_limit)]
    cache_limit: u32,
    /// Print the environment as shell `export` lines instead of running a command
    #[arg(long, conflicts_with = "command")]
    print_env: bool,
    /// The build command, after `--`
    #[arg(last = true, required_unless_present = "print_env")]
    command: Vec<OsString>,
}

/// Returns only for `--help` and `--print-env`. Otherwise the command replaces this process,
/// so its exit status, signals and terminal are its own.
pub fn run(args: &[OsString]) -> Result<u8, Box<dyn Error>> {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) if e.use_stderr() => {
            return Err(e
                .to_string()
                .trim_start_matches("error: ")
                .trim_end()
                .into());
        }
        Err(e) => {
            e.print()?;
            return Ok(0);
        }
    };
    let words: Vec<_> = cli.command.iter().map(|s| s.to_string_lossy()).collect();
    if is_archive(&words) {
        return Err(
            "leansim build is not for release archives. Run this command without it".into(),
        );
    }
    let xcode = build::selected_xcode_version();
    let maps_prefixes = xcode
        .as_deref()
        .is_some_and(|version| xcode_at_least(version, PREFIX_MAPPING_XCODE));
    if cli.worktrees {
        let version = xcode
            .ok_or("--worktrees needs Xcode 27.2 or later, and the selected Xcode's version could not be read")?;
        if !maps_prefixes {
            return Err(format!(
                "--worktrees needs Xcode 27.2 or later. The selected Xcode is {version}"
            )
            .into());
        }
        eprintln!("leansim: warning: with --worktrees, breakpoints may not resolve in this build");
    }
    if std::env::var_os("USE_CCACHE").is_some_and(|v| v == "1") {
        eprintln!(
            "leansim: warning: USE_CCACHE=1 is set. React Native's ccache wrapper turns off Xcode's cache for C and C++ files"
        );
    }

    let dir = build::settings_dir()?;
    // Collecting components drops repeated and trailing slashes. `//` starts an xcconfig comment.
    let cache_dir: PathBuf = cli
        .cache_dir
        .unwrap_or_else(|| dir.join("CompilationCache.noindex"))
        .components()
        .collect();
    let settings = BuildSettings {
        cache_dir: cache_dir.to_str().ok_or("the cache folder is not UTF-8")?,
        cache_limit_gb: cli.cache_limit,
        swift_sharing: match (cli.worktrees, maps_prefixes) {
            (true, _) => SwiftSharing::Checkouts,
            (false, true) => SwiftSharing::BuildFolders,
            (false, false) => SwiftSharing::SameBuildFolder,
        },
        test_build: cli.test_build,
    };
    let existing = std::env::var_os("XCODE_XCCONFIG_FILE").filter(|v| !v.is_empty());
    let file = build::write_settings(&dir, &settings, existing.as_ref().map(AsRef::as_ref))?;
    let name = "XCODE_XCCONFIG_FILE";

    let Some((program, args)) = cli.command.split_first() else {
        let value = file.to_str().ok_or("the settings path is not UTF-8")?;
        println!("export {name}={}", shell_quote(value));
        return Ok(0);
    };
    let error = Command::new(program).args(args).env(name, file).exec();
    Err(format!("cannot run {}: {error}", program.display()).into())
}
