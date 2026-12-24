mod android;
pub mod commands;

use clap::{CommandFactory, Parser};
use commands::{Context, devices, launchd, measure};
use leansim_apple::{DeviceSets, Simctl};
use std::io::Write as _;
use std::process::ExitCode;
use std::time::Duration;

const SET_ERROR: &str = "--set requires a device set name (such as `testing`) or a path";

#[derive(Parser)]
#[command(
    name = "leansim",
    disable_help_flag = true,
    disable_help_subcommand = true
)]
struct Cli {
    #[arg(skip)]
    leading_boot: bool,
    #[arg(skip)]
    leading_spawn: bool,
    #[arg(
        long,
        global = true,
        overrides_with = "set",
        allow_hyphen_values = true
    )]
    set: Option<String>,
    #[arg(long, global = true, allow_hyphen_values = true)]
    only_set: Vec<String>,
    #[arg(long, global = true, allow_hyphen_values = true)]
    boot_timeout: Vec<String>,
    #[arg(long, global = true, allow_hyphen_values = true)]
    spawn_timeout: Vec<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand)]
enum Command {
    Help,
    #[command(flatten)]
    Devices(devices::DevicesCommand),
    #[command(flatten)]
    Disk(commands::disk::DiskCommand),
    #[command(flatten)]
    Launchd(launchd::LaunchdCommand),
    #[command(flatten)]
    Manage(commands::manage::ManageCommand),
    #[command(flatten)]
    Measure(measure::MeasureCommand),
    #[command(subcommand)]
    Pool(commands::pool::PoolCommand),
    #[command(flatten)]
    Watch(commands::watch::WatchCommand),
    #[command(external_subcommand)]
    Unknown(Vec<String>),
}

fn parse(args: &[String]) -> Result<Cli, String> {
    // urfave accepts single-dash long flags and Go boolean spellings.
    let mut normalized = vec!["leansim".to_string()];
    // Disk commands collect raw arguments. Keep global flags ahead of the
    // subcommand so a variadic positional cannot swallow a timeout or set.
    let mut disk = Vec::new();
    let mut only = Vec::new();
    let mut json = false;
    let mut command = None;
    let mut leading_boot = false;
    let mut leading_spawn = false;
    let mut input = args.iter();
    while let Some(arg) = input.next() {
        if command.is_none()
            && matches!(
                arg.as_str(),
                "size" | "disk-plan" | "disk-clean" | "disk-categories"
            )
        {
            command = Some(arg.as_str());
            disk.push(arg.clone());
            continue;
        }
        let output = if disk.is_empty() {
            &mut normalized
        } else {
            &mut disk
        };
        if arg == "--" {
            output.push(arg.clone());
            output.extend(input.cloned());
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            command.get_or_insert(arg.as_str());
            output.push(arg.clone());
            continue;
        }
        let flag = arg.strip_prefix("--").unwrap_or(&arg[1..]);
        let (name, raw) = flag.split_once('=').unwrap_or((flag, ""));
        if command.is_none() {
            leading_boot |= name == "boot-timeout";
            leading_spawn |= name == "spawn-timeout";
        }
        if name == "only-set" {
            // Keep occurrences on both sides of the command in one clap argument.
            let value = if flag.contains('=') {
                raw
            } else {
                input
                    .next()
                    .filter(|v| v.as_str() != "--")
                    .ok_or("--only-set requires a device set name or path")?
            };
            only.push(format!("--only-set={value}"));
            continue;
        }
        if matches!(name, "set" | "boot-timeout" | "spawn-timeout")
            || matches!(
                (command, name),
                (Some("watch"), "interval")
                    | (
                        Some("watch" | "on" | "verify" | "pool"),
                        "profile" | "keep" | "except"
                    )
                    | (Some("pool"), "name" | "n" | "boot-jobs" | "for")
                    | (Some("doctor"), "requires")
                    | (Some("enable" | "disable"), "save")
            )
        {
            normalized.push(format!("--{flag}"));
            if !flag.contains('=') {
                let Some(value) = input.next().filter(|s| s.as_str() != "--") else {
                    return Err(if arg == "--set" {
                        SET_ERROR.into()
                    } else {
                        format!("flag needs an argument: {arg}")
                    });
                };
                normalized.push(value.clone());
            }
            continue;
        }
        if matches!(flag, "help" | "h")
            && command.is_some_and(|cmd| Cli::command().find_subcommand(cmd).is_some())
        {
            return Ok(Cli {
                leading_boot,
                leading_spawn,
                command: Some(Command::Help),
                set: None,
                only_set: vec![],
                boot_timeout: vec![],
                spawn_timeout: vec![],
            });
        }
        let empty_bool = raw.is_empty()
            && flag.contains('=')
            && matches!(
                name,
                "json" | "booted" | "dropped" | "list" | "no-reboot" | "preserve-boot-state"
            );
        if !disk.is_empty() {
            if command == Some("disk-clean") && name == "categories" && !flag.contains('=') {
                let value = input
                    .next()
                    .filter(|s| s.as_str() != "--")
                    .ok_or_else(|| format!("flag needs an argument: {arg}"))?;
                disk.push(format!("--categories={value}"));
            } else {
                disk.push(if empty_bool {
                    format!("--{name}")
                } else {
                    arg.clone()
                });
            }
            continue;
        }
        if match command {
            None => true,
            Some("list") => !matches!(name, "booted" | "json"),
            Some("profiles") => name != "json",
            Some(other) => Cli::command().find_subcommand(other).is_none(),
        } {
            return Err(format!("flag provided but not defined: -{name}"));
        }
        if matches!(command, Some("list" | "profiles")) && matches!(name, "booted" | "json") {
            let raw = if raw.is_empty() { "true" } else { raw };
            let invalid = format!("invalid value {raw:?} for flag -{name}");
            if name == "json" && std::mem::replace(&mut json, true) {
                return Err(format!("{invalid}: can't duplicate this flag"));
            }
            let enabled = commands::boolean(raw).map_err(|e| format!("{invalid}: {e}"))?;
            normalized.push(format!("--{name}={enabled}"));
        } else {
            normalized.push(if empty_bool {
                format!("--{name}")
            } else {
                format!("--{flag}")
            });
        }
    }
    normalized.splice(1..1, only);
    normalized.extend(disk);
    let mut cli = Cli::try_parse_from(normalized)
        .map_err(|e| launchd::flag_error(&e).unwrap_or_else(|| e.to_string()))?;
    if cli.set.is_some() && !cli.only_set.is_empty() {
        return Err("--set and --only-set cannot be used together".into());
    }
    cli.leading_boot = leading_boot;
    cli.leading_spawn = leading_spawn;
    Ok(cli)
}

fn extra_sets(value: Option<&str>) -> Result<Vec<String>, String> {
    let Some(value) = value else {
        return Ok(vec![]);
    };
    let sets = leansim_core::split_list(value);
    if sets.is_empty() {
        return Err(SET_ERROR.into());
    }
    Ok(sets)
}

fn timeout(
    flag: &str,
    raw: &[String],
    env: impl Fn(&str) -> Option<String>,
    minutes: u64,
    example: &str,
) -> Result<Duration, String> {
    let key = flag.to_uppercase().replace('-', "_");
    let mut nanos = (minutes * 60_000_000_000) as i64;
    for prefix in ["LEANSIM", "SIMSLIM"] {
        let var = format!("{prefix}_{key}");
        if let Some(s) = env(&var).filter(|s| !s.is_empty()) {
            nanos = parse_duration(&s).map_err(|e| format!("could not parse {s:?} as time.Duration value from environment variable {var:?} for flag {flag}: {e}"))?;
            break;
        }
    }
    for s in raw {
        nanos =
            parse_duration(s).map_err(|e| format!("invalid value {s:?} for flag -{flag}: {e}"))?;
    }
    if nanos <= 0 {
        return Err(format!(
            "--{flag} must be a positive duration (such as `{example}`)"
        ));
    }
    Ok(Duration::from_nanos(nanos as u64))
}

// time.ParseDuration truncates each fractional component to nanoseconds.
fn duration_value(raw: &str) -> Result<i64, String> {
    const INVALID: &str = "invalid duration";
    let mut s = raw.strip_prefix(['-', '+']).unwrap_or(raw);
    if s == "0" {
        return Ok(0);
    }
    if s.is_empty() {
        return Err(INVALID.into());
    }
    let mut total = 0i128;
    let digit = |c: char| c.is_ascii_digit();
    while !s.is_empty() {
        let whole = s.len() - s.trim_start_matches(digit).len();
        let n = if whole == 0 {
            0
        } else {
            s[..whole].parse::<u64>().map_err(|_| INVALID)?
        };
        s = &s[whole..];
        let (mut fraction, mut scale) = (0u64, 1.);
        let rest = s.strip_prefix('.').unwrap_or(s);
        let count = rest.len() - rest.trim_start_matches(digit).len();
        if whole + count == 0 {
            return Err(INVALID.into());
        }
        for b in rest[..count].bytes() {
            let next = fraction as u128 * 10 + u128::from(b - b'0');
            if next > 1 << 63 {
                break;
            }
            fraction = next as u64;
            scale *= 10.;
        }
        s = &rest[count..];
        let (u, tail) = s.split_at(s.find(|c| digit(c) || c == '.').unwrap_or(s.len()));
        s = tail;
        let unit: i128 = match u {
            "ns" => 1,
            "us" | "µs" | "μs" => 1000,
            "ms" => 1_000_000,
            "s" => 1_000_000_000,
            "m" => 60_000_000_000,
            "h" => 3_600_000_000_000,
            "" => return Err("missing unit in duration".into()),
            _ => return Err(format!("unknown unit {u:?} in duration")),
        };
        total += n as i128 * unit + (fraction as f64 * (unit as f64 / scale)) as i128;
        if total > 1 << 63 {
            return Err(INVALID.into());
        }
    }
    i64::try_from(if raw.starts_with('-') { -total } else { total }).map_err(|_| INVALID.into())
}

fn parse_duration(raw: &str) -> Result<i64, String> {
    duration_value(raw).map_err(|reason| format!("time: {reason} {raw:?}"))
}

impl Cli {
    fn device_sets(&self) -> Result<DeviceSets, String> {
        if !self.only_set.is_empty() {
            let mut names = Vec::new();
            for value in &self.only_set {
                let tokens = leansim_core::split_list(value);
                if tokens.is_empty() {
                    return Err("--only-set requires a device set name or path".into());
                }
                names.extend(tokens);
            }
            return DeviceSets::only(names).map_err(|e| e.to_string());
        }
        let mut sets = DeviceSets::default();
        for token in extra_sets(self.set.as_deref())? {
            sets.register(&token);
        }
        Ok(sets)
    }

    fn resolve_with(
        &self,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<leansim_apple::launchd::Timeouts, String> {
        // urfave resolves environment defaults before entering the subcommand.
        let env = |key: &str| {
            if (self.leading_boot && key.ends_with("_BOOT_TIMEOUT"))
                || (self.leading_spawn && key.ends_with("_SPAWN_TIMEOUT"))
            {
                None
            } else {
                env(key)
            }
        };
        Ok(leansim_apple::launchd::Timeouts {
            boot: timeout("boot-timeout", &self.boot_timeout, env, 10, "15m")?,
            spawn: timeout("spawn-timeout", &self.spawn_timeout, env, 2, "2m")?,
        })
    }
}

fn version(commit: &str) -> String {
    format!(
        "leansim {}\nbuild {} (commit {commit})\n",
        leansim_core::catalog().upstream.trim_start_matches('v'),
        env!("CARGO_PKG_VERSION"),
    )
}

fn run(args: &[String]) -> Result<u8, Box<dyn std::error::Error>> {
    match args.first().map(String::as_str) {
        Some("android") => {
            let status = android::run(args)?;
            leansim_apple::simctl::check_interrupted()?;
            return Ok(status);
        }
        Some("-v" | "--version" | "version") => {
            print!("{}", version(env!("LEANSIM_COMMIT")));
            return Ok(0);
        }
        Some("-h" | "--help" | "help") => {
            print!("{USAGE}");
            return Ok(0);
        }
        None => {
            print!("{USAGE}");
            return Ok(2);
        }
        _ => (),
    }
    let cli = parse(args)?;
    if matches!(cli.command, Some(Command::Help)) {
        print!("{USAGE}");
        return Ok(0);
    }
    let env = |key: &str| std::env::var(key).ok();
    let sets = cli.device_sets()?;
    let timeouts = cli.resolve_with(env)?;
    let ctx = Context {
        simctl: Simctl::lazy(timeouts.boot, timeouts.spawn),
        sets,
        boot_timeout: timeouts.boot,
        spawn_timeout: timeouts.spawn,
    };
    match cli.command {
        Some(Command::Disk(c)) => commands::disk::run(c, &ctx)?,
        Some(Command::Devices(c)) => devices::run(c, &ctx)?,
        Some(Command::Launchd(c)) => launchd::run(c, &ctx)?,
        Some(Command::Manage(c)) => commands::manage::run(c, &ctx, timeouts)?,
        Some(Command::Watch(c)) => {
            let watching = matches!(c, commands::watch::WatchCommand::Watch { .. });
            commands::watch::run(c, &ctx)?;
            if watching {
                return Ok(0);
            }
        }
        Some(Command::Measure(c)) => measure::run(c, &ctx)?,
        Some(Command::Pool(c)) => commands::pool::run(c, &ctx)?,
        other => {
            if let Some(Command::Unknown(args)) = other {
                eprintln!("unknown command {:?}\n", args[0]);
            }
            print!("{USAGE}");
            return Ok(2);
        }
    }
    leansim_apple::simctl::check_interrupted()?;
    Ok(0)
}

fn main() -> ExitCode {
    let raw: Vec<_> = std::env::args_os().skip(1).collect();
    let result = if raw.first().is_some_and(|arg| arg == "queue") {
        commands::queue::run(&raw)
    } else if raw.first().is_some_and(|arg| arg == "build") {
        // The user's command inherits this process, so leave its limits and signals alone.
        commands::build::run(&raw)
    } else {
        leansim_apple::disk::raise_descriptor_limit();
        leansim_apple::simctl::install_signal_handlers()
            .map_err(Into::into)
            .and_then(|_| run(&std::env::args().skip(1).collect::<Vec<_>>()))
    };
    match result {
        Ok(code) => code.into(),
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "leansim: {e}"); // stderr may be closed
            ExitCode::FAILURE
        }
    }
}

const USAGE: &str = include_str!("usage.txt");

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn app_registers_device_sets() {
        for (input, want) in [
            ("profiles", vec![]),
            ("--set /a profiles", vec!["/a"]),
            ("profiles --set /a", vec!["/a"]),
            ("profiles --set=/a", vec!["/a"]),
            ("--set /a,/b profiles", vec!["/a", "/b"]),
            ("--set /a --set /b profiles", vec!["/b"]),
        ] {
            let cli = parse(&args(input)).unwrap();
            assert_eq!(extra_sets(cli.set.as_deref()).unwrap(), want);
        }
        assert_eq!(extra_sets(Some("/a, ,/b")).unwrap(), ["/a", "/b"]);
        assert_eq!(extra_sets(Some("   ")).unwrap_err(), SET_ERROR);
        assert_eq!(parse(&args("profiles --set")).err().unwrap(), SET_ERROR);
    }

    #[test]
    fn only_set_is_global_repeatable_and_exclusive() {
        for command in [
            "list",
            "top",
            "measure",
            "status",
            "verify",
            "doctor",
            "size",
            "disk-plan",
            "disk-clean",
            "boot",
            "shutdown",
            "restore",
            "on",
            "off",
            "enable",
            "disable",
            "clone",
            "repair-clone",
            "rename",
            "erase",
            "delete",
            "pool status p",
            "watch",
        ] {
            let cli = parse(&args(&format!(
                "--only-set . {command} --only-set=./src,./src/commands"
            )))
            .unwrap();
            assert_eq!(
                cli.device_sets().unwrap().names().collect::<Vec<_>>(),
                [".", "./src", "./src/commands"]
            );
        }
        for input in [
            "--only-set /a list --set /b",
            "--set /a watch --only-set /b",
            "list --only-set",
        ] {
            assert!(parse(&args(input)).is_err());
        }
        for input in [
            "list --only-set=",
            "watch --only-set=,,",
            "--only-set . list --only-set=",
            "watch --only-set /nonexistent/leansim-missing",
        ] {
            let cli = parse(&args(input)).unwrap();
            assert!(cli.device_sets().unwrap_err().contains("--only-set"));
        }
    }

    #[test]
    fn app_timeouts() {
        for (flag, minutes, example) in [("boot-timeout", 10, "15m"), ("spawn-timeout", 2, "2m")] {
            let read = |input: &str, env: Option<&str>| {
                let cli = parse(&args(input)).unwrap();
                timeout(
                    flag,
                    if flag == "boot-timeout" {
                        &cli.boot_timeout
                    } else {
                        &cli.spawn_timeout
                    },
                    |k| env.filter(|_| k.starts_with("SIMSLIM_")).map(String::from),
                    minutes,
                    example,
                )
            };
            assert_eq!(
                read("profiles", None).unwrap(),
                Duration::from_secs(minutes * 60)
            );
            assert_eq!(
                read("profiles", Some("12m")).unwrap(),
                Duration::from_secs(720)
            );
            for input in [
                format!("--{flag} 90s profiles"),
                format!("profiles --{flag} 1m30s"),
                format!("profiles --{flag}=1.5m"),
            ] {
                assert_eq!(read(&input, Some("12m")).unwrap(), Duration::from_secs(90));
            }
            for bad in ["0", "-1m", "9", "invalid", "1day", "999999999999999999999s"] {
                assert!(read(&format!("profiles --{flag} {bad}"), None).is_err());
            }
            assert_eq!(
                timeout(
                    flag,
                    &[],
                    |k| Some(
                        if k.starts_with("LEANSIM_") {
                            "5m"
                        } else {
                            "10m"
                        }
                        .into()
                    ),
                    minutes,
                    example
                )
                .unwrap(),
                Duration::from_secs(300)
            );
        }
    }

    #[test]
    fn app_flag_parsing() {
        for input in [
            "profiles --json siri",
            "profiles siri --json",
            "profiles -json siri",
        ] {
            let Some(Command::Devices(devices::DevicesCommand::Profiles { json, ids })) =
                parse(&args(input)).unwrap().command
            else {
                panic!()
            };
            assert!(json);
            assert_eq!(ids, ["siri"]);
        }
        for input in [
            "profiles --json --json siri",
            "profiles --nope",
            "profiles --boot-timeout xxx --boot-timeout=1m",
            "unknown --help",
            "profiles does-not-exist",
            "list extra",
        ] {
            assert!(run(&args(input)).is_err());
        }
        let Some(Command::Devices(devices::DevicesCommand::List { json, booted, .. })) =
            parse(&args("list --booted --json")).unwrap().command
        else {
            panic!()
        };
        assert!(json && booted);
    }

    #[test]
    fn top_and_measure_accept_go_boolean_flags() {
        for (flag, want) in [("--json=false", false), ("-json=T", true), ("--json", true)] {
            for command in ["top", "measure"] {
                let cli = parse(&args(&format!("{command} {flag}"))).unwrap();
                let Some(Command::Measure(
                    measure::MeasureCommand::Top { json, .. }
                    | measure::MeasureCommand::Measure { json, .. },
                )) = cli.command
                else {
                    panic!()
                };
                assert_eq!(json, want);
            }
        }
    }

    #[test]
    fn go_global_defaults_are_resolved_before_subcommands() {
        let bad = |key: &str| key.ends_with("_BOOT_TIMEOUT").then(|| "bad".into());
        let cli = parse(&args("--boot-timeout 5m profiles")).unwrap();
        assert_eq!(
            cli.resolve_with(bad).unwrap().boot,
            Duration::from_secs(300)
        );
        let cli = parse(&args("profiles --boot-timeout 5m")).unwrap();
        assert!(cli.resolve_with(bad).is_err());
    }

    #[test]
    fn go_consumes_option_values_before_global_flags_and_help() {
        for line in [
            "verify U --profile --set",
            "on U --except --boot-timeout",
            "watch --keep --spawn-timeout",
            "doctor U --requires -h",
            "enable U siri --save --help",
        ] {
            let cli = parse(&args(line)).unwrap();
            assert!(!matches!(cli.command, Some(Command::Help)));
            assert!(
                cli.set.is_none() && cli.boot_timeout.is_empty() && cli.spawn_timeout.is_empty()
            );
        }
        assert!(matches!(
            parse(&args("status --json= --dropped= U")).unwrap().command,
            Some(Command::Launchd(launchd::LaunchdCommand::Status {
                dropped: true,
                ..
            }))
        ));
    }

    #[test]
    fn watch_interval_keeps_negative_values() {
        let Some(Command::Watch(commands::watch::WatchCommand::Watch { interval, .. })) =
            parse(&args("watch -interval -3s")).unwrap().command
        else {
            panic!()
        };
        assert_eq!(interval, "-3s");
    }

    #[test]
    fn all_commands_have_help_without_dispatch() {
        let app = Cli::command();
        for cmd in app.get_subcommands() {
            let name = cmd.get_name();
            if name == "help" {
                continue;
            }
            assert!(
                USAGE.lines().any(|line| line
                    .strip_prefix("  ")
                    .is_some_and(|s| s.split_whitespace().next() == Some(name))),
                "{name}"
            );
            for flag in ["--help", "-h"] {
                assert!(matches!(
                    parse(&args(&format!("{name} {flag}"))).unwrap().command,
                    Some(Command::Help)
                ));
            }
        }
    }

    #[test]
    fn version_keeps_the_upstream_line_for_scripts() {
        for commit in ["abcd1234", "abcd1234-dirty", "unknown"] {
            assert_eq!(
                version(commit),
                format!(
                    "leansim 0.18.0\nbuild {} (commit {commit})\n",
                    env!("CARGO_PKG_VERSION")
                )
            );
        }
    }

    #[test]
    fn dispatch_usage_and_version() {
        for s in [
            "help",
            "-h",
            "--help",
            "help list",
            "version",
            "--version",
            "-v",
        ] {
            assert_eq!(run(&args(s)).unwrap(), 0);
        }
        for s in ["", "unknown", "--set testing"] {
            assert_eq!(run(&args(s)).unwrap(), 2);
        }
    }
}
