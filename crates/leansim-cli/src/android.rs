use clap::Parser;
use leansim_android::{self as android, pool};
use serde::Serialize;
use std::{error::Error, time::Duration};

#[derive(Parser)]
#[command(
    name = "leansim android",
    bin_name = "leansim android",
    about = "Inspect, start, slim and stop Android emulators"
)]
struct Cli {
    #[command(subcommand)]
    command: Android,
    #[arg(long, global = true)]
    json: bool,
}

#[derive(clap::Subcommand)]
enum Android {
    /// Prepare or inspect a Quick Boot template
    #[command(subcommand)]
    Template(Template),
    /// Manage verified read-only emulators
    #[command(subcommand)]
    Pool(Pool),
    /// List AVDs and verified running instances
    List,
    /// Sample qemu and, when safe, guest memory
    Measure { target: String },
    /// List the package catalog without contacting a device
    Categories,
    /// Disable selected system packages for user 0 on a verified emulator
    On {
        target: String,
        #[command(flatten)]
        selection: Selection,
    },
    /// Restore original package overrides, including after an interrupted run
    Off { target: String },
    /// Show the guest journal, installed packages and drift from the default catalog
    Status { target: String },
    /// Show phone profile data and launch arguments, without launching
    Profiles {
        #[arg(long, default_value_t = 34)]
        api: u32,
        /// macos-arm64, macos-x86_64, linux-arm64 or linux-x86_64 (Linux CI assumes no GPU)
        #[arg(long)]
        host: Option<String>,
    },
    /// Check the SDK, AVD configuration, renderer and snapshots
    Doctor { target: Option<String> },
    /// Launch an existing AVD by exact name with a phone profile
    Start {
        avd: String,
        #[arg(long, value_parser = ["dev", "ci", "ci-atd", "ci-lowram"])]
        profile: String,
        /// Discard changes and allow another instance of this AVD
        #[arg(long)]
        read_only: bool,
        /// Even console port 5554–5584 (defaults to the lowest with console, adb and gRPC free)
        #[arg(long)]
        port: Option<u16>,
        /// Wait for registration and, with an existing adb server, guest boot (default 120 s)
        #[arg(long, num_args = 0..=1, default_missing_value = "120", value_name = "SECONDS")]
        wait: Option<u64>,
        /// Allow an experimental profile
        #[arg(long)]
        experimental: bool,
    },
    /// Send SIGTERM to a verified emulator and wait for it to exit
    Stop {
        /// Exact serial or AVD name with just one running instance
        target: String,
        #[arg(long, default_value_t = 30, value_name = "SECONDS")]
        timeout: u64,
    },
}

#[derive(clap::Args)]
struct Selection {
    /// Skip these categories
    #[arg(long, value_delimiter = ',', value_name = "CATEGORY,...")]
    except: Vec<String>,
    /// Also disable Chrome, the Play Store, multi-display and Health Connect
    #[arg(long, value_parser = ["aggressive"])]
    include: Option<String>,
    /// Leave these packages alone
    #[arg(long, value_delimiter = ',', value_name = "PACKAGE,...")]
    keep: Vec<String>,
}

impl Selection {
    fn options(self) -> android::SlimOptions {
        android::SlimOptions {
            except: self.except,
            aggressive: self.include.is_some(),
            keep: self.keep,
        }
    }
}

#[derive(clap::Args)]
struct Target {
    avd: String,
    #[arg(long, value_parser = ["ci", "ci-lowram"])]
    profile: String,
}

#[derive(clap::Subcommand)]
enum Template {
    /// Cold boot, slim, settle, save and verify a stopped AVD
    Prepare {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        experimental: bool,
        #[command(flatten)]
        selection: Selection,
        #[arg(long, default_value_t = 300, value_name = "SECONDS")]
        settle: u64,
    },
    /// Compare saved hardware to effective launch settings without booting
    Check(Target),
}

#[derive(clap::Subcommand)]
enum Pool {
    /// Add verified read-only members, subject to host resources
    Up {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        experimental: bool,
        /// Members to add, or auto for at most four including running members
        #[arg(short = 'n', default_value = "auto", value_parser = count)]
        count: pool::Count,
        #[arg(long, default_value = "normal", value_parser = ["normal", "warn"])]
        pressure: String,
        /// Memory admission: estimate also requires the byte estimate to cover the member
        /// and 2 GiB reserve; pressure relies on kernel pressure and disk alone
        #[arg(long, default_value = "estimate", value_parser = ["estimate", "pressure"])]
        memory: String,
    },
    /// List verified read-only members and host usage
    Status { avd: String },
    /// Replace one member on its original ports
    Reset { serial: String },
    /// Stop verified members and list skipped instances
    Down {
        avd: String,
        #[arg(long, default_value_t = 30, value_name = "SECONDS")]
        timeout: u64,
    },
}

fn count(value: &str) -> Result<pool::Count, String> {
    if value == "auto" {
        return Ok(pool::Count::Auto);
    }
    value
        .parse::<usize>()
        .ok()
        .filter(|n| *n > 0)
        .map(pool::Count::Fixed)
        .ok_or_else(|| "expected a positive member count or auto".into())
}

fn show<T: ToString>(value: Option<T>) -> String {
    value.map_or_else(|| "unknown".into(), |v| v.to_string())
}

fn print_json(value: impl Serialize) -> Result<(), serde_json::Error> {
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

fn slim(target: &str, action: android::SlimAction, json: bool) -> Result<u8, Box<dyn Error>> {
    let report = android::slim(target, &action)?;
    let applying = matches!(action, android::SlimAction::On(_));
    let failed = !report.failed.is_empty() || (applying && !report.still_enabled.is_empty());
    if json {
        print_json(report)?;
    } else {
        println!("{}  {}", report.avd, report.serial);
        if let Some(journal) = report.journal {
            println!("Journal  {}", journal.state.as_str());
            for (name, original) in journal.originals {
                println!("  {name}  original override {original}");
            }
        } else {
            println!("No guest journal");
        }
        if let Some(installed) = report.installed {
            for category in android::CATEGORIES {
                println!("{}", category.name);
                for &name in category.packages {
                    if let Some(p) = installed.get(name) {
                        let state = if p.enabled { "enabled" } else { "disabled" };
                        println!("  {name}  {state}  override {}", p.user_override);
                    } else {
                        println!("  {name}  not installed as a system package");
                    }
                }
            }
        }
        for (label, names) in [
            ("Changed", report.changed),
            ("Failed", report.failed),
            ("Journaled but re-enabled", report.re_enabled),
            ("Still enabled", report.still_enabled),
        ] {
            if !names.is_empty() {
                println!("{label}  {}", names.join(", "));
            }
        }
    }
    Ok(u8::from(failed))
}

fn show_check(check: &pool::Check) {
    println!("{}  {}  {}", check.avd, check.profile, check.status);
    if !check.mismatches.is_empty() {
        println!("Mismatched  {}", check.mismatches.join(", "));
    }
    if !check.unknown.is_empty() {
        println!("Unknown  {}", check.unknown.join(", "));
    }
}

fn show_verified(member: &pool::Verified) {
    println!(
        "{}  pid {}  guest ready in {:.2}s  {}  guest uptime (s) {}",
        member.serial,
        member.pid,
        member.ready_seconds,
        member.load_proof,
        show(member.guest_uptime_seconds)
    );
    println!("Disabled  {}", member.disabled.join(", "));
}

fn show_up(report: &pool::Up, json: bool) -> Result<u8, Box<dyn Error>> {
    if json {
        print_json(report)?;
    } else {
        let memory = match report.memory {
            pool::Memory::Estimate => "estimate",
            pool::Memory::Pressure => "pressure",
        };
        println!("Memory admission  {memory}");
        for member in &report.started {
            show_verified(member);
        }
        if let Some(reason) = report.refused {
            println!("Admission refused  {reason}");
        }
        if let Some(failure) = &report.failed {
            println!("{failure}");
        }
    }
    let failed = report.started.is_empty() || report.failed.is_some();
    Ok(u8::from(failed))
}

fn show_down(report: &pool::Down, json: bool) -> Result<u8, Box<dyn Error>> {
    if json {
        print_json(report)?;
    } else {
        for m in &report.stopped {
            println!("Stopped {}  pid {}", m.serial, m.pid);
        }
        for m in &report.skipped {
            println!(
                "Left running {}  pid {}  no read-only proof",
                m.serial, m.pid
            );
        }
        for m in &report.failed {
            println!("Failed to stop {}  pid {}  {}", m.serial, m.pid, m.reason);
        }
        if report.interrupted {
            println!("Interrupted, remaining instances left running");
        }
    }
    Ok(u8::from(!report.failed.is_empty() || report.interrupted))
}

fn template(command: Template, json: bool) -> Result<u8, Box<dyn Error>> {
    match command {
        Template::Check(target) => {
            let check = pool::check(&target.avd, &target.profile)?;
            if json {
                print_json(check)?;
            } else {
                show_check(&check);
            }
        }
        Template::Prepare {
            target,
            experimental,
            selection,
            settle,
        } => {
            let report = pool::prepare(
                &target.avd,
                &target.profile,
                experimental,
                selection.options(),
                Duration::from_secs(settle),
            )?;
            if json {
                print_json(report)?;
            } else {
                let s = report.settle;
                println!("Dexopt  {}  {:.2}s", s.dexopt, s.dexopt_seconds);
                println!("Settle  {}  {:.2}s quiet", s.outcome, s.quiet_seconds);
                show_verified(&report.verification);
                show_check(&report.check);
            }
        }
    }
    Ok(0)
}

fn run_pool(command: Pool, json: bool) -> Result<u8, Box<dyn Error>> {
    match command {
        Pool::Up {
            target,
            experimental,
            count,
            pressure,
            memory,
        } => {
            let mode = if pressure == "warn" {
                pool::Pressure::Warn
            } else {
                pool::Pressure::Normal
            };
            let memory = if memory == "pressure" {
                pool::Memory::Pressure
            } else {
                pool::Memory::Estimate
            };
            let (avd, profile) = (&target.avd, &target.profile);
            let report = pool::up(avd, profile, experimental, count, mode, memory)?;
            return show_up(&report, json);
        }
        Pool::Status { avd } => {
            let members = pool::status(&avd)?;
            if json {
                print_json(members)?;
            } else {
                if members.is_empty() {
                    println!("No verified pool members");
                }
                for m in members {
                    let label = format!("{}  pid {}  {}", m.serial, m.pid, m.profile);
                    println!(
                        "{label}  {:.1}s up  {} bytes footprint  {:.1}% CPU",
                        m.uptime_seconds, m.phys_footprint, m.cpu_percent
                    );
                }
            }
        }
        Pool::Reset { serial } => {
            let report = pool::reset(&serial)?;
            if json {
                print_json(report)?;
            } else {
                show_verified(&report.member);
                println!("Reset in {:.2}s", report.reset_seconds);
            }
        }
        Pool::Down { avd, timeout } => {
            let report = pool::down(&avd, Duration::from_secs(timeout))?;
            return show_down(&report, json);
        }
    }
    Ok(0)
}

pub fn run(args: &[String]) -> Result<u8, Box<dyn Error>> {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            e.print()?;
            return Ok(e.exit_code() as u8);
        }
    };
    match cli.command {
        Android::Categories => {
            if cli.json {
                print_json(android::CATEGORIES)?;
            } else {
                for c in android::CATEGORIES {
                    let mode = if c.default { "default" } else { "opt-in" };
                    println!("{}  ({mode})", c.name);
                    if let Some(warning) = c.warning {
                        println!("  {warning}");
                    }
                    for name in c.packages {
                        println!("  {name}");
                    }
                }
            }
        }
        Android::Template(command) => return template(command, cli.json),
        Android::Pool(command) => return run_pool(command, cli.json),
        Android::On { target, selection } => {
            let action = android::SlimAction::On(selection.options());
            return slim(&target, action, cli.json);
        }
        Android::Off { target } => return slim(&target, android::SlimAction::Off, cli.json),
        Android::Status { target } => return slim(&target, android::SlimAction::Status, cli.json),
        Android::List => {
            let avds = android::list()?;
            if cli.json {
                print_json(avds)?;
            } else {
                if avds.is_empty() {
                    println!("No AVDs found");
                }
                for a in avds {
                    let instances = a
                        .running
                        .iter()
                        .map(|i| format!("{} (pid {})", i.serial, i.pid))
                        .collect::<Vec<_>>()
                        .join(", ");
                    println!(
                        "{}  API {}  {}  {}",
                        a.name,
                        show(a.api),
                        show(a.abi),
                        if instances.is_empty() {
                            "no verified instance"
                        } else {
                            &instances
                        }
                    );
                }
            }
        }
        Android::Measure { target } => {
            let m = android::measure(&target)?;
            if cli.json {
                print_json(m)?;
            } else {
                println!("{}  {}  pid {}", m.avd, m.serial, m.pid);
                println!(
                    "Host  {} bytes footprint  {:.1}% CPU  {:.2}s CPU time  {:.1}s elapsed",
                    m.phys_footprint, m.cpu_percent, m.cpu_seconds, m.elapsed_seconds
                );
                if let Some(v) = m.adb_server_version {
                    println!("adb server protocol {v}");
                }
                if let Some(g) = m.guest {
                    println!(
                        "Guest RAM (KiB)  total {}  free {}  used {}  lost {}",
                        g.total_kib,
                        show(g.free_kib),
                        show(g.used_kib),
                        show(g.lost_kib)
                    );
                }
                if let Some(reason) = m.adb_skipped {
                    println!("adb skipped — {reason}");
                }
            }
        }
        Android::Profiles { api, host } => {
            let host = match host {
                Some(host) => host,
                None => format!(
                    "{}-{}",
                    std::env::consts::OS,
                    android::host_arch().ok_or("unknown host architecture, specify --host")?
                ),
            };
            let profiles = android::profiles(api, &host)?;
            if cli.json {
                print_json(profiles)?;
            } else {
                println!("API {api}  {}", profiles[0].host);
                for p in profiles {
                    println!(
                        "{}{}  {}  {}  {}x{}{}  slimming {}",
                        p.name,
                        if p.experimental {
                            " (experimental)"
                        } else {
                            ""
                        },
                        p.abi,
                        p.images.join(" / "),
                        p.width,
                        p.height,
                        p.density.map(|n| format!(" @ {n} dpi")).unwrap_or_default(),
                        p.slimming
                    );
                    if let Some(flags) = p.flags {
                        println!("  {}", flags.join(" "));
                    }
                    if let Some(reason) = p.unavailable {
                        println!("  unavailable — {reason}");
                    }
                }
            }
        }
        Android::Start {
            avd,
            profile,
            read_only,
            port,
            wait,
            experimental,
        } => {
            let options = android::StartOptions {
                profile: &profile,
                read_only,
                port,
                wait: wait.map(Duration::from_secs),
                experimental,
            };
            let s = android::start(&avd, &options)?;
            if cli.json {
                print_json(s)?;
            } else {
                println!("{}  {}  launcher pid {}", s.avd, s.serial, s.launcher_pid);
                if let Some(reason) = s.display_reason {
                    println!("Display  {} — {reason}", s.display);
                }
                if let (Some(pid), Some(seconds)) = (s.qemu_pid, s.ready_seconds) {
                    let guest = match s.guest_ready {
                        Some(true) => "guest ready",
                        _ => "host only (no adb server)",
                    };
                    println!("Ready in {seconds:.2}s  qemu pid {pid}  {guest}");
                }
            }
        }
        Android::Stop { target, timeout } => {
            let s = android::stop(&target, Duration::from_secs(timeout))?;
            if cli.json {
                print_json(s)?;
            } else {
                println!("Stopped {}  {}  pid {}", s.avd, s.serial, s.pid);
            }
        }
        Android::Doctor { target } => {
            let d = android::doctor(target.as_deref())?;
            if cli.json {
                print_json(d)?;
            } else {
                println!(
                    "SDK {}  platform-tools {}  emulator {}  native ABI {}",
                    show(d.sdk.as_deref().map(|p| p.display())),
                    show(d.platform_tools_version),
                    show(d.emulator_version),
                    show(d.native_abi)
                );
                for a in d.devices {
                    println!(
                        "{}  {}  API {}  {}  native {}  ATD {}",
                        a.name,
                        a.serial.as_deref().unwrap_or("no verified instance"),
                        show(a.api),
                        show(a.abi),
                        show(a.native),
                        a.atd
                    );
                    println!(
                        "  Running version {}  engine {}",
                        show(a.emulator_version),
                        show(a.engine)
                    );
                    println!(
                        "  GPU configured {}  recorded at start {}  software fallback at start {}",
                        show(a.configured_gpu),
                        show(a.recorded_gpu),
                        show(a.software_fallback)
                    );
                    println!(
                        "  RAM (MiB) configured {}  recorded {}  phone floor {}  below floor {}  source {}",
                        show(a.configured_ram_mib),
                        show(a.actual_ram_mib),
                        show(a.floor_mib),
                        show(a.below_floor),
                        show(a.below_floor_source)
                    );
                    if a.snapshots.is_empty() {
                        println!("  No snapshot metadata found");
                    }
                    for s in a.snapshots {
                        if s.metadata_unreadable {
                            println!("  Snapshot {}  metadata unreadable", s.name);
                            continue;
                        }
                        println!(
                            "  Snapshot {}  fingerprint mismatch vs {}  {}  {}",
                            s.name,
                            s.compared_to,
                            show(s.fingerprint_mismatch),
                            s.mismatches.join(", ")
                        );
                    }
                }
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_up_exit_status_distinguishes_refusal_from_failure() {
        for json in [false, true] {
            let mut report = pool::Up {
                refused: Some("critical memory pressure"),
                ..pool::Up::default()
            };
            assert_eq!(show_up(&report, json).unwrap(), 1);
            report.started.push(pool::Verified {
                serial: "emulator-5554".into(),
                pid: 42,
                ready_seconds: 1.0,
                guest_ready: true,
                guest_uptime_seconds: None,
                load_proof: "load_succeeded",
                disabled: vec![],
            });
            assert_eq!(show_up(&report, json).unwrap(), 0);
            report.refused = None;
            assert_eq!(show_up(&report, json).unwrap(), 0);
            report.failed = Some("pool up failed during snapshot load".into());
            assert_eq!(show_up(&report, json).unwrap(), 1);
            let value = serde_json::to_value(&report).unwrap();
            assert_eq!(value["memory"], "estimate");
            assert_eq!(value["started"][0]["serial"], "emulator-5554");
            assert_eq!(value["failed"], "pool up failed during snapshot load");
            report.started.clear();
            assert_eq!(show_up(&report, json).unwrap(), 1);
        }
    }

    #[test]
    fn pool_down_exit_status_includes_stop_failures() {
        for json in [false, true] {
            let mut report = pool::Down::default();
            report.stopped.push(android::Stopped {
                avd: "Pixel".into(),
                serial: "emulator-5554".into(),
                pid: 42,
            });
            assert_eq!(show_down(&report, json).unwrap(), 0);
            report.failed.push(pool::StopFailure {
                serial: "emulator-5556".into(),
                pid: 43,
                reason: "timed out".into(),
            });
            assert_eq!(show_down(&report, json).unwrap(), 1);
            let value = serde_json::to_value(&report).unwrap();
            assert_eq!(value["stopped"][0]["pid"], 42);
            assert_eq!(value["failed"][0]["serial"], "emulator-5556");
            assert_eq!(value["failed"][0]["pid"], 43);
            assert_eq!(value["failed"][0]["reason"], "timed out");
            report.failed.clear();
            report.interrupted = true;
            assert_eq!(show_down(&report, json).unwrap(), 1);
            let value = serde_json::to_value(&report).unwrap();
            assert_eq!(value["interrupted"], true);
        }
    }

    #[test]
    fn template_and_pool_options() {
        let parse = |s: &str| Cli::try_parse_from(s.split_whitespace());
        for args in [
            "template prepare Pixel --profile ci --include aggressive --except printing",
            "template check Pixel --profile ci-lowram",
            "pool up Pixel --profile ci-lowram --experimental -n 3 --pressure warn",
            "pool up Pixel --profile ci -n auto",
            "pool up Pixel --profile ci --pressure warn --memory pressure",
            "pool status Pixel",
            "pool reset emulator-5554",
            "pool down Pixel --timeout 3",
        ] {
            assert!(parse(&format!("android {args} --json")).unwrap().json);
        }
        for args in [
            "template check Pixel --profile dev",
            "template prepare Pixel --profile ci-atd",
            "template prepare Pixel --profile ci --include all",
            "pool up Pixel --profile ci -n 0",
            "pool up Pixel --profile ci --pressure critical",
            "pool up Pixel --profile ci --memory none",
            "pool reset",
        ] {
            assert!(parse(&format!("android {args}")).is_err());
        }
    }

    #[test]
    fn slimming_options() {
        let parse = |s: &str| Cli::try_parse_from(s.split_whitespace());
        let cli = parse(
            "android on Pixel --except assistant,printing --include aggressive \
             --keep com.android.music,com.android.chrome --json",
        )
        .unwrap();
        assert!(cli.json);
        match cli.command {
            Android::On { target, selection } => {
                let Selection {
                    except,
                    include,
                    keep,
                } = selection;
                assert_eq!(target, "Pixel");
                assert_eq!(except, ["assistant", "printing"]);
                assert_eq!(include.as_deref(), Some("aggressive"));
                assert_eq!(keep, ["com.android.music", "com.android.chrome"]);
            }
            _ => panic!("expected on"),
        }
        assert!(parse("android on Pixel --include all").is_err());
        assert!(parse("android off Pixel --except printing").is_err());
        assert!(parse("android status").is_err());
        assert!(parse("android status emulator-5556 --json").unwrap().json);
    }

    #[test]
    fn launch_and_stop_options() {
        let parse = |s: &str| Cli::try_parse_from(s.split_whitespace());
        assert!(parse("android start Pixel").is_err());
        assert!(parse("android start Pixel --profile bad").is_err());
        for (flag, expected) in [("", None), ("--wait", Some(120)), ("--wait 7", Some(7))] {
            let args = format!("android start Pixel --profile ci {flag} --json");
            let cli = parse(&args).unwrap();
            assert!(cli.json);
            let Android::Start { wait, .. } = cli.command else {
                panic!("expected start");
            };
            assert_eq!(wait, expected);
        }
        for (flag, expected) in [("", 30), ("--timeout 5", 5)] {
            let args = format!("android stop emulator-5554 {flag}");
            let cli = parse(&args).unwrap();
            let Android::Stop { timeout, .. } = cli.command else {
                panic!("expected stop");
            };
            assert_eq!(timeout, expected);
        }
    }
}
