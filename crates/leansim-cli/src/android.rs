use clap::Parser;
use leansim_android as android;
use serde::Serialize;
use std::error::Error;

#[derive(Parser)]
#[command(
    name = "leansim android",
    bin_name = "leansim android",
    about = "Inspect Android emulators without changing them"
)]
struct Cli {
    #[command(subcommand)]
    command: Android,
    #[arg(long, global = true)]
    json: bool,
}

#[derive(clap::Subcommand)]
enum Android {
    /// List AVDs and verified running instances
    List,
    /// Sample qemu and, when safe, guest memory
    Measure { target: String },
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
}

fn show<T: ToString>(value: Option<T>) -> String {
    value.map_or_else(|| "unknown".into(), |v| v.to_string())
}

fn print_json(value: impl Serialize) -> Result<(), serde_json::Error> {
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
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
                        "{}  {}  API {}  {}  native {}",
                        a.name,
                        a.serial.as_deref().unwrap_or("no verified instance"),
                        show(a.api),
                        show(a.abi),
                        show(a.native)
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
