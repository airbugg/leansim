use super::one;
use super::{CliResult, Context, boolean, print_json as json};
use leansim_apple::launchd::{Services, Session, profile_error};
use leansim_core::{
    Profile, build_profile, catalog, diagnose_features, resolve_features, split_list,
};
use std::path::Path;

pub fn flag_error(e: &clap::Error) -> Option<String> {
    use clap::error::{ContextKind, ErrorKind};
    let arg = e.get(ContextKind::InvalidArg)?.to_string();
    let flag = arg
        .strip_prefix('-')?
        .trim_start_matches('-')
        .split([' ', '[', '='])
        .next()?;
    let value = e
        .get(ContextKind::InvalidValue)
        .map(|v| v.to_string())
        .unwrap_or_default();
    match e.kind() {
        ErrorKind::UnknownArgument => Some(format!("flag provided but not defined: -{flag}")),
        ErrorKind::ArgumentConflict if flag == "json" => {
            Some("invalid value \"true\" for flag -json: can't duplicate this flag".into())
        }
        ErrorKind::InvalidValue if flag == "set" && value.is_empty() => {
            Some("--set requires a device set name (such as `testing`) or a path".into())
        }
        ErrorKind::InvalidValue if value.is_empty() => {
            Some(format!("flag needs an argument: --{flag}"))
        }
        ErrorKind::ValueValidation => Some(format!(
            "invalid value {value:?} for flag -{flag}: parse error"
        )),
        _ => None,
    }
}

#[derive(clap::Args)]
pub struct Target {
    #[arg(value_name = "UDID")]
    args: Vec<String>,
    #[arg(long, require_equals = true, num_args = 0..=1, value_parser = boolean)]
    json: bool,
}
#[derive(clap::Args)]
pub struct ProfileFlags {
    #[arg(
        long,
        default_value = "",
        overrides_with = "profile",
        allow_hyphen_values = true
    )]
    pub(super) profile: String,
    #[arg(
        long,
        default_value = "",
        overrides_with = "except",
        allow_hyphen_values = true
    )]
    except: String,
    #[arg(
        long,
        default_value = "",
        overrides_with = "keep",
        allow_hyphen_values = true
    )]
    pub(super) keep: String,
}
impl ProfileFlags {
    pub(super) fn build(&self) -> leansim_apple::Result<Profile> {
        build_profile(
            (!self.profile.is_empty()).then(|| Path::new(&self.profile)),
            &self.except,
            &self.keep,
        )
        .map_err(profile_error)
    }
}
#[derive(clap::Args)]
pub struct Live {
    #[arg(value_name = "UDID_OR_ID")]
    args: Vec<String>,
    #[arg(long, require_equals = true, num_args = 0..=1, value_parser = boolean)]
    json: bool,
    #[arg(
        long,
        default_value = "",
        overrides_with = "save",
        allow_hyphen_values = true
    )]
    save: String,
}
#[derive(clap::Subcommand)]
pub enum LaunchdCommand {
    Status {
        #[command(flatten)]
        target: Target,
        #[arg(long, require_equals = true, num_args = 0..=1, value_parser = boolean, overrides_with = "dropped")]
        dropped: bool,
    },
    Verify {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        profile: ProfileFlags,
    },
    Doctor {
        #[command(flatten)]
        target: Target,
        #[arg(long, require_equals = true, num_args = 0..=1, value_parser = boolean, overrides_with = "list")]
        list: bool,
        #[arg(
            long,
            default_value = "",
            overrides_with = "requires",
            allow_hyphen_values = true
        )]
        requires: String,
    },
    Boot(Target),
    Shutdown(Target),
    /// Make simulators slim again after a macOS update
    Restore {
        #[arg(value_name = "UDID")]
        args: Vec<String>,
        #[arg(long, require_equals = true, num_args = 0..=1, value_parser = boolean)]
        json: bool,
    },
    On {
        #[arg(value_name = "UDID")]
        args: Vec<String>,
        #[command(flatten)]
        profile: ProfileFlags,
        #[arg(long, require_equals = true, num_args = 0..=1, value_parser = boolean, overrides_with = "no_reboot")]
        no_reboot: bool,
        #[arg(long, require_equals = true, num_args = 0..=1, value_parser = boolean, overrides_with = "preserve_boot_state")]
        preserve_boot_state: bool,
    },
    Off {
        #[arg(value_name = "UDID")]
        args: Vec<String>,
        #[arg(long, require_equals = true, num_args = 0..=1, value_parser = boolean, overrides_with = "preserve_boot_state")]
        preserve_boot_state: bool,
    },
    Enable(Live),
    Disable(Live),
}

fn status_text(id: &str, st: &leansim_apple::launchd::Status, dropped: bool) -> String {
    use std::fmt::Write;
    let mut text = format!(
        "{id}: {}/{} managed launchd labels disabled ({})\n",
        st.managed_disabled, st.managed_total, st.verdict
    );
    if st.lost_services > 0 {
        writeln!(
            text,
            "  leansim switched off {} services that are on again. A macOS update can cause this. Shut the simulator down and run `leansim restore {id}`.",
            st.lost_services
        )
        .unwrap();
    }
    if st.auto {
        text.push_str("  Services start on demand (`simslim auto`): an installed app that needs a slimmed service starts it.\n");
        writeln!(text, "  Run `leansim on {id}` to switch to plain slim or `leansim off {id}` to restore stock.").unwrap();
    }
    if st.managed_disabled > 0 && !st.persistent {
        text.push_str("  This runtime cannot persist launchd overrides: the state reverts to stock at the next reboot.\n");
    }
    if dropped && st.dropped.is_empty() {
        text.push_str("  Nothing dropped; every managed launchd label is enabled.\n");
    }
    for c in &st.dropped {
        writeln!(text, "  {:14} {} — {}", c.id, c.name, c.downside).unwrap();
        for l in &c.labels {
            writeln!(text, "    {l}").unwrap();
        }
    }
    text
}

pub fn run(command: LaunchdCommand, ctx: &Context) -> CliResult {
    use LaunchdCommand::*;
    let find = |id: &str| Session::find(&ctx.simctl, &ctx.sets, id, ctx.timeouts());
    let mutate = |id: &str| Session::find_for_mutation(&ctx.simctl, &ctx.sets, id, ctx.timeouts());
    match command {
        Status { target, dropped } => {
            let id = one(&target.args)?;
            let st = find(id)?.status(dropped)?;
            if target.json {
                return json(&st);
            }
            print!("{}", status_text(id, &st, dropped));
        }
        Verify { target, profile } => {
            let id = one(&target.args)?;
            let p = profile.build()?;
            let r = find(id)?.verify(&p)?;
            if target.json {
                json(&r)?
            } else if r.ok {
                println!("{id} matches the profile: all expected disable overrides are applied.")
            } else {
                println!(
                    "{id} does not match the profile ({} missing, {} extra):",
                    r.missing.len(),
                    r.extra.len()
                );
                for l in r.missing {
                    println!("  missing {l} (should be disabled, is enabled)")
                }
                for l in r.extra {
                    println!("  extra   {l} (disabled beyond the profile)")
                }
                println!("Re-run `leansim on` with the same profile to repair.");
            }
            if !r.ok {
                std::process::exit(1)
            }
        }
        Doctor {
            target, list: true, ..
        } => {
            if !target.args.is_empty() {
                return Err("doctor --list takes no arguments".into());
            }
            if target.json {
                return json(&catalog().features);
            }
            for f in &catalog().features {
                println!("{:16} {:38} {}", f.id, f.name, f.labels.join(", "))
            }
        }
        Doctor {
            target, requires, ..
        } => {
            let id = one(&target.args)?;
            let features = resolve_features(&split_list(&requires))?;
            if features.is_empty() {
                return Err("doctor needs at least one feature via --requires (see `leansim doctor --list`)".into());
            }
            let mut report = diagnose_features(&features, &find(id)?.read_disabled()?);
            report.udid = id.into();
            if target.json {
                json(&report)?
            } else {
                println!(
                    "{id}: {}/{} required features OK",
                    report.features.iter().filter(|f| f.ok).count(),
                    report.features.len()
                );
                for f in report.features {
                    if f.ok {
                        println!("  ok    {}", f.id)
                    } else {
                        println!("  BROKEN {} — {} disabled", f.id, f.disabled.join(", "))
                    }
                }
            }
            if !report.ok {
                std::process::exit(1)
            }
        }
        Boot(ref t) | Shutdown(ref t) => {
            let id = one(&t.args)?;
            let mut session = mutate(id)?;
            let boot = matches!(command, Boot(_));
            let msg = if !boot {
                if session.shutdown_if_booted()? {
                    format!("Shut down {id}.")
                } else {
                    format!("Simulator {id} is already shut down.")
                }
            } else if session.device().is_booted() {
                format!("Simulator {id} is already booted.")
            } else {
                if !t.json {
                    warn(&session);
                    eprintln!("Booting {id}...")
                }
                session.boot(&|m| eprintln!("{m}"))?;
                format!("Booted {id}.")
            };
            if t.json {
                #[derive(serde::Serialize)]
                struct Mutation<'a> {
                    action: &'a str,
                    udid: &'a str,
                }
                return json(&Mutation {
                    action: if boot { "boot" } else { "shutdown" },
                    udid: id,
                });
            }
            println!("{msg}");
        }
        Restore { args, json } => return restore(ctx, &args, json),
        On {
            args,
            profile,
            no_reboot,
            preserve_boot_state,
        } => {
            if no_reboot && preserve_boot_state {
                return Err("--no-reboot cannot be combined with --preserve-boot-state: shutting the simulator down discards a no-reboot slim".into());
            }
            let id = one(&args)?;
            let p = profile.build()?;
            configure(mutate(id)?, Some(p), no_reboot, preserve_boot_state)?;
        }
        Off {
            args,
            preserve_boot_state,
        } => configure(mutate(one(&args)?)?, None, false, preserve_boot_state)?,
        Enable(ref live) | Disable(ref live) => {
            let Some((id, rest)) = live.args.split_first() else {
                return Err("expected a simulator UDID (see `leansim list`), then category IDs or launchd labels (see `leansim profiles`)".into());
            };
            let ids = rest.iter().flat_map(|a| split_list(a)).collect();
            let enable = matches!(command, Enable(_));
            let s = Services::new(ids, enable, live.save.clone())?;
            let out = mutate(id)?.services(&s, &|m| {
                if !live.json {
                    eprintln!("{m}")
                }
            })?;
            if live.json {
                return json(&out);
            }
            if out.live {
                if enable {
                    println!(
                        "Enabled {} services on {id} without a reboot.",
                        out.labels.len()
                    )
                } else if out.labels.is_empty() {
                    println!("Nothing to stop on {id}.")
                } else {
                    println!(
                        "Stopped {} services on {id} without a reboot.",
                        out.labels.len()
                    )
                }
            }
            if !out.not_started.is_empty() {
                println!(
                    "  launchd starts {} of them at the next boot, not in this one: {}",
                    out.not_started.len(),
                    out.not_started.join(", ")
                )
            }
            if !out.still_enabled.is_empty() {
                println!(
                    "  {} stay enabled for another fully enabled category or the platform: {}",
                    out.still_enabled.len(),
                    out.still_enabled.join(", ")
                )
            }
            let path = out.saved;
            if path.is_empty() {
                println!(
                    "This lasts until the next `on` or `watch` pass; pass --save <profile.json> to keep it in a profile."
                )
            } else if out.live {
                println!("Saved to {path}. Apply it later with `leansim on {id} --profile {path}`.")
            } else {
                println!(
                    "Saved to {path}; nothing was applied, the simulator is not booted. Apply it with `leansim on {id} --profile {path}`."
                )
            }
        }
    }
    Ok(())
}

#[derive(serde::Serialize)]
struct Restored {
    udid: String,
    name: String,
    services: usize,
}

#[derive(Default, serde::Serialize)]
struct Restores {
    restored: Vec<Restored>,
    /// Has to be shut down first.
    running: Vec<Restored>,
    failed: Vec<Failed>,
}

#[derive(serde::Serialize)]
struct Failed {
    udid: String,
    name: String,
    error: String,
}

fn restore(ctx: &Context, ids: &[String], as_json: bool) -> CliResult {
    let mut devices = ctx.sets.list(&ctx.simctl)?;
    if !ids.is_empty() {
        devices.retain(|d| ids.iter().any(|id| d.udid.eq_ignore_ascii_case(id)));
    }
    let mut out = Restores::default();
    for id in ids {
        if let Err(e) = ctx.sets.find(&ctx.simctl, id) {
            devices.retain(|d| !d.udid.eq_ignore_ascii_case(id));
            out.failed.push(Failed {
                udid: id.clone(),
                name: "Simulator".into(),
                error: e.to_string(),
            });
        }
    }
    for d in devices {
        let row = |services| Restored {
            udid: d.udid.clone(),
            name: d.name.clone(),
            services,
        };
        let mut one = || -> leansim_apple::Result<()> {
            let lost = ctx.session(&d)?.lost_services()?;
            if lost == 0 {
                return Ok(());
            }
            if d.state != "Shutdown" {
                out.running.push(row(lost));
                return Ok(());
            }
            let s = Session::find_for_mutation(&ctx.simctl, &ctx.sets, &d.udid, ctx.timeouts())?;
            out.restored.push(row(s.restore_lost()?));
            Ok(())
        };
        if let Err(e) = one() {
            out.failed.push(Failed {
                udid: d.udid.clone(),
                name: d.name.clone(),
                error: e.to_string(),
            });
        }
        leansim_apple::simctl::check_cancelled()?;
    }
    if as_json {
        json(&out)?;
    } else {
        for r in &out.restored {
            println!(
                "{} ({}) is slim again: {} services are off from its next boot.",
                r.name, r.udid, r.services
            );
        }
        for r in &out.running {
            println!(
                "{} ({}) is running with {} services on again. Shut it down, then run this again.",
                r.name, r.udid, r.services
            );
        }
        for f in &out.failed {
            println!("{} ({}) could not be restored: {}", f.name, f.udid, f.error);
        }
        if out.restored.is_empty() && out.running.is_empty() && out.failed.is_empty() {
            println!("Nothing to restore.");
        }
    }
    if out.running.is_empty() && out.failed.is_empty() {
        return Ok(());
    }
    Err("not every simulator is slim again; see above".into())
}

pub(super) fn warn(s: &Session) {
    if s.missing_dyld_cache() {
        eprint!("{}", super::dyld_warning(&s.device().runtime_id));
    }
}
fn configure(mut s: Session, p: Option<Profile>, live: bool, preserve: bool) -> CliResult {
    let id = &s.device().udid;
    let down = s.device().state == "Shutdown";
    let restore = down && preserve;
    let progress = |m: &str| eprintln!("{m}");
    if let Some(profile) = &p {
        warn(&s);
        let n = profile.desired_for(s.device().platform).len();
        if live {
            eprintln!(
                "Slimming {id} for this boot session: stopping {n} background services without a reboot."
            );
            if s.no_reboot(profile, &progress)? {
                println!("Done. Simulator slimmed for this boot session without a reboot.")
            } else {
                println!(
                    "Already slim. Confirmed every profiled daemon is stopped for this boot session."
                )
            }
            if s.persistent() {
                println!(
                    "The disable overrides are also stored, so the next boot should come up slim; `leansim verify` after a reboot confirms it."
                )
            } else {
                println!(
                    "{} {} cannot persist overrides: the simulator returns to stock at its next boot, so re-run this command after every boot.",
                    s.device().platform.as_str(),
                    s.device().os_version
                )
            }
            return Ok(());
        }
        if down {
            eprintln!(
                "Slimming {id}: disabling {n} background services while it is off, then booting it slim."
            )
        } else {
            eprintln!(
                "Slimming {id}: disabling {n} background services. The simulator will reboot to apply the changes."
            )
        }
    } else if down {
        eprintln!("Restoring {id} to stock while it is off, then booting it.")
    } else {
        eprintln!("Restoring {id} to stock. The simulator will reboot to apply the changes.")
    }
    if !s.configure(p.as_ref(), preserve, &progress)? {
        println!(
            "Already {}. {}",
            if p.is_some() { "slim" } else { "stock" },
            if restore {
                "Original shutdown state restored."
            } else {
                "Nothing to change."
            }
        );
    } else {
        println!(
            "{}",
            match (p.is_some(), restore, down) {
                (true, true, _) => "Done. Simulator reconfigured slim and returned to shutdown.",
                (true, _, true) => "Done. Simulator reconfigured slim and booted.",
                (true, _, _) => "Done. Simulator reconfigured and rebooted slim.",
                (false, true, _) =>
                    "Done. All daemons re-enabled and simulator returned to shutdown.",
                (false, _, true) => "Done. All daemons re-enabled and simulator booted.",
                (false, _, _) => "Done. All daemons re-enabled and simulator rebooted.",
            }
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, parse_duration as duration};
    use clap::Parser;
    use std::time::Duration;
    // Captured from simslim 0.18.0 with only com.apple.searchd disabled.
    #[test]
    fn status_matches_go_with_and_without_auto() {
        use crate::commands::json_bytes;
        use leansim_apple::launchd::{Dropped, Status};

        let id = "00000000-0000-0000-0000-0000000000A1";
        let mut st = Status {
            managed_disabled: 1,
            managed_total: 173,
            booted: true,
            persistent: true,
            auto: false,
            verdict: "partially slim",
            lost_services: 0,
            dropped: vec![],
        };
        assert_eq!(
            json_bytes(&st).unwrap(),
            br#"{
  "managedDisabled": 1,
  "managedTotal": 173,
  "booted": true,
  "persistent": true,
  "verdict": "partially slim"
}
"#
        );
        let first = "00000000-0000-0000-0000-0000000000A1: 1/173 managed launchd labels disabled (partially slim)\n";
        assert_eq!(status_text(id, &st, false), first);
        st.auto = true;
        assert_eq!(
            json_bytes(&st).unwrap(),
            br#"{
  "managedDisabled": 1,
  "managedTotal": 173,
  "booted": true,
  "persistent": true,
  "auto": true,
  "verdict": "partially slim"
}
"#
        );
        let auto = format!(
            "{first}  Services start on demand (`simslim auto`): an installed app that needs a slimmed service starts it.\n  Run `leansim on {id}` to switch to plain slim or `leansim off {id}` to restore stock.\n"
        );
        assert_eq!(status_text(id, &st, false), auto);
        let search = catalog().category("search").unwrap();
        st.dropped.push(Dropped {
            id: &search.id,
            name: &search.name,
            downside: &search.downside,
            labels: vec!["com.apple.searchd".into()],
        });
        assert_eq!(json_bytes(&st).unwrap(), br#"{
  "managedDisabled": 1,
  "managedTotal": 173,
  "booted": true,
  "persistent": true,
  "auto": true,
  "verdict": "partially slim",
  "dropped": [
    {
      "id": "search",
      "name": "Spotlight \u0026 Search",
      "downside": "Spotlight and Settings search return no results, and Recents in Files and the document picker fails to load.",
      "labels": [
        "com.apple.searchd"
      ]
    }
  ]
}
"#);
        assert_eq!(
            status_text(id, &st, true),
            format!(
                "{auto}  search         Spotlight & Search — Spotlight and Settings search return no results, and Recents in Files and the document picker fails to load.\n    com.apple.searchd\n"
            )
        );
    }

    #[test]
    fn doctor_list_and_usage_skip_resolution() {
        let run = |args: &[&str]| {
            let args = ["--boot-timeout=1ns", "--spawn-timeout=1ns"]
                .into_iter()
                .chain(args.iter().copied())
                .map(String::from)
                .collect::<Vec<_>>();
            crate::run(&args)
        };
        run(&["doctor", "--list"]).unwrap();
        let err = run(&["on"]).unwrap_err();
        assert_eq!(
            err.to_string(),
            "expected exactly one simulator UDID (see `leansim list`)"
        );
    }

    #[test]
    fn go_duration_syntax() {
        for (s, want) in [
            ("0", 0),
            ("-1m", -60_000_000_000),
            ("+1h2m3.5s", 3723500000000),
            ("1.s", 1_000_000_000),
            (".25ms", 250000),
            ("4us5µs6μs7ns", 15007),
            ("0.9ns", 0),
            ("9223372036854775807ns", i64::MAX),
        ] {
            assert_eq!(duration(s), Ok(want), "{s}");
        }
        for s in [
            "",
            "1",
            "1d",
            "-",
            "1e3s",
            "..3s",
            "1.2.3m",
            "2 m",
            "9223372036854775808ns",
        ] {
            assert_eq!(duration(s).ok(), None, "{s}")
        }
    }
    #[test]
    fn global_timeouts_and_precedence() {
        let parse = |args: &[&str]| Cli::try_parse_from(args).unwrap();
        let default = parse(&["leansim", "status"]);
        let opts = default.resolve_with(|_| None).unwrap();
        assert_eq!(opts.boot, Duration::from_secs(600));
        assert_eq!(opts.spawn, Duration::from_secs(120));
        let opts = default
            .resolve_with(|k| match k {
                "LEANSIM_BOOT_TIMEOUT" => Some("12m".into()),
                "SIMSLIM_BOOT_TIMEOUT" | "SIMSLIM_SPAWN_TIMEOUT" => Some("3m".into()),
                _ => None,
            })
            .unwrap();
        assert_eq!(opts.boot, Duration::from_secs(720));
        assert_eq!(opts.spawn, Duration::from_secs(180));
        let opts = parse(&[
            "leansim",
            "--boot-timeout",
            "15m",
            "on",
            "X",
            "--spawn-timeout=90s",
        ])
        .resolve_with(|_| Some("1m".into()))
        .unwrap();
        assert_eq!(opts.boot, Duration::from_secs(900));
        assert_eq!(opts.spawn, Duration::from_secs(90));
        for flag in ["--boot-timeout", "--spawn-timeout"] {
            for value in ["0", "-1m", "bad"] {
                assert!(
                    parse(&["leansim", "on", flag, value])
                        .resolve_with(|_| None)
                        .is_err()
                )
            }
        }
    }
    #[test]
    fn usage_errors() {
        for (args, expected) in [
            (
                vec!["disable", "U", "--all"],
                "flag provided but not defined: -all",
            ),
            (
                vec!["status", "U", "--json", "--json"],
                "invalid value \"true\" for flag -json: can't duplicate this flag",
            ),
            (
                vec!["doctor", "--requires"],
                "flag needs an argument: --requires",
            ),
            (
                vec!["verify", "--json=no"],
                "invalid value \"no\" for flag -json: parse error",
            ),
        ] {
            let e = Cli::try_parse_from(std::iter::once("leansim").chain(args))
                .err()
                .unwrap();
            assert_eq!(flag_error(&e).as_deref(), Some(expected));
        }
    }
    #[test]
    fn mixed_ids_and_flags() {
        let cli = Cli::try_parse_from([
            "leansim",
            "enable",
            "U",
            "icloud,photos",
            "--json",
            "com.apple.cloudd",
        ])
        .unwrap();
        let Some(crate::Command::Launchd(LaunchdCommand::Enable(l))) = cli.command else {
            panic!()
        };
        assert!(l.json);
        assert_eq!(
            l.args[1..]
                .iter()
                .flat_map(|a| split_list(a))
                .collect::<Vec<_>>(),
            ["icloud", "photos", "com.apple.cloudd"]
        );
        assert!(Cli::try_parse_from(["leansim", "disable", "all", "--all"]).is_err());
        assert!(Cli::try_parse_from(["leansim", "on", "U", "--json"]).is_err());
    }
}
