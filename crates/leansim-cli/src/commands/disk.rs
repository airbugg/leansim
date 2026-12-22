use super::human_bytes;
use super::{CliResult, Context};
use leansim_apple::disk::{self, CATEGORIES, Selection};
use std::fmt::Write;

#[derive(clap::Subcommand)]
pub enum DiskCommand {
    /// Report a simulator's allocated disk footprint
    Size(RawArgs),
    /// Show cleanup and protected system-asset categories
    DiskCategories(RawArgs),
    /// Measure reclaimable and stored data without deleting
    DiskPlan(RawArgs),
    /// Permanently delete selected per-device data
    DiskClean(RawArgs),
}

// Keep Go flag diagnostics and exit status local to these commands. In particular,
// values after -- are positional and can never confirm a deletion.
#[derive(clap::Args)]
#[command(disable_help_flag = true)]
pub struct RawArgs {
    #[arg(allow_hyphen_values = true)]
    words: Vec<String>,
    #[arg(last = true)]
    positional: Vec<String>,
}

#[derive(Default)]
struct Args {
    ids: Vec<String>,
    json: bool,
    categories: String,
    confirm: bool,
    preserve_boot_state: bool,
}

impl RawArgs {
    fn parse(self, clean: bool) -> Result<Args, String> {
        let mut args = Args::default();
        let mut seen_json = false;
        let mut words = self.words.into_iter();
        while let Some(word) = words.next() {
            if word == "--" {
                args.ids.extend(words);
                break;
            }
            if !word.starts_with('-') || word == "-" {
                args.ids.push(word);
                continue;
            }
            let option = word.strip_prefix("--").unwrap_or(&word[1..]);
            let (key, value) = option
                .split_once('=')
                .map_or((option, None), |(k, v)| (k, Some(v)));
            let boolean = |duplicate: bool| {
                let v = value.unwrap_or("true");
                let error = |msg: &str| format!("invalid value {v:?} for flag -{key}: {msg}");
                if duplicate {
                    return Err(error("can't duplicate this flag"));
                }
                super::boolean(v).map_err(|e| error(&e))
            };
            match key {
                "json" => {
                    args.json = boolean(seen_json)?;
                    seen_json = true;
                }
                "confirm" if clean => args.confirm = boolean(false)?,
                "preserve-boot-state" if clean => args.preserve_boot_state = boolean(false)?,
                "categories" if clean => {
                    args.categories = value
                        .ok_or_else(|| format!("flag needs an argument: {word}"))?
                        .into()
                }
                _ => return Err(format!("flag provided but not defined: -{key}")),
            }
        }
        args.ids.extend(self.positional);
        Ok(args)
    }
}

impl Args {
    fn udid(&self) -> Result<&str, &'static str> {
        super::one(&self.ids)
    }
}

pub fn run(command: DiskCommand, ctx: &Context) -> CliResult {
    let sets = &ctx.sets;
    match command {
        DiskCommand::Size(raw) => {
            let args = raw.parse(false)?;
            let udid = args.udid()?;
            let device = sets.find(&ctx.simctl, udid)?;
            let measurement = disk::device_disk_usage(&device)?;
            if args.json {
                super::print_json(&measurement)?;
            } else {
                println!("{udid}: {} on disk", human_bytes(measurement.bytes));
            }
        }
        DiskCommand::DiskCategories(raw) => {
            let args = raw.parse(false)?;
            if !args.ids.is_empty() {
                return Err("disk-categories takes no arguments".into());
            }
            if args.json {
                super::print_json(&CATEGORIES)?;
            } else {
                for c in CATEGORIES {
                    let availability = if c.can_clean {
                        "cleanable"
                    } else {
                        "measured only"
                    };
                    println!("{:<22} {:<28} {} · {availability}", c.id, c.name, c.risk);
                    println!("                       {}", c.downside);
                }
            }
        }
        DiskCommand::DiskPlan(raw) => {
            let args = raw.parse(false)?;
            let udid = args.udid()?;
            let plan = disk::plan(sets, &ctx.simctl, udid)?;
            if args.json {
                super::print_json(&plan)?;
            } else {
                print!("{}", plan_text(&plan));
            }
        }
        DiskCommand::DiskClean(raw) => {
            let args = raw.parse(true)?;
            let udid = args.udid()?;
            let selection = Selection::confirmed(udid, &args.categories, args.confirm)?;
            let session = leansim_apple::launchd::Session::find_for_mutation(
                &ctx.simctl,
                sets,
                udid,
                ctx.timeouts(),
            )?;
            let result = disk::clean(&session, selection, args.preserve_boot_state)?;
            if args.json {
                super::print_json(&result)?;
            } else {
                print!("{}", clean_text(&result));
            }
        }
    }
    Ok(())
}

fn plan_text(plan: &disk::Plan) -> String {
    let mut out = format!(
        "{}: {} currently cleanable\n",
        plan.udid,
        human_bytes(plan.cleanable_bytes)
    );
    for row in &plan.categories {
        let note = if row.category.can_clean {
            ""
        } else {
            " (iOS-managed; measured only)"
        };
        writeln!(
            out,
            "  {:<22} {:>8}{note}",
            row.category.id,
            human_bytes(row.bytes)
        )
        .unwrap();
    }
    out.push_str("  Stored data (read only)\n");
    for row in &plan.storage {
        writeln!(out, "    {:<20} {:>8}", row.id, human_bytes(row.bytes)).unwrap();
    }
    out
}

fn clean_text(result: &disk::CleanupResult) -> String {
    format!(
        "Cleaned {} and reclaimed {}. Generated contents stay deleted; on-demand assets may download again when needed.\n",
        result.udid,
        human_bytes(result.reclaimed_bytes)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn json(value: &impl serde::Serialize) -> serde_json::Result<String> {
        let data = super::super::json_bytes(value)?;
        Ok(String::from_utf8(data).unwrap().trim_end().to_owned())
    }

    #[test]
    fn skipped_log_link_matches_go_output() {
        let udid = "00000000-0000-0000-0000-000000000012";
        let mut plan = disk::Plan {
            udid: udid.into(),
            skipped: vec!["data/Library/Logs".into()],
            cleanable_bytes: 0,
            total_bytes: 0,
            categories: CATEGORIES
                .into_iter()
                .map(|category| disk::Measurement {
                    category,
                    bytes: 0,
                    targets: 0,
                })
                .collect(),
            storage: disk::STORAGE,
        };
        let result = disk::CleanupResult {
            udid: udid.into(),
            skipped: plan.skipped.clone(),
            category_ids: vec!["logs"],
            before_bytes: 0,
            after_bytes: 0,
            reclaimed_bytes: 0,
            was_booted: false,
            boot_state_restored: false,
        };
        assert_eq!(
            plan_text(&plan),
            "00000000-0000-0000-0000-000000000012: 0 B currently cleanable
  caches                      0 B
  logs                        0 B
  temporary                   0 B
  linguistic-data             0 B
  required-siri-assets        0 B (iOS-managed; measured only)
  Stored data (read only)
    installed-apps            0 B
    documents                 0 B
    app-data                  0 B
    user-media                0 B
"
        );
        assert_eq!(
            clean_text(&result),
            "Cleaned 00000000-0000-0000-0000-000000000012 and reclaimed 0 B. Generated contents stay deleted; on-demand assets may download again when needed.\n"
        );
        let with_link = super::super::json_bytes(&plan).unwrap();
        plan.skipped.clear();
        assert_eq!(with_link, super::super::json_bytes(&plan).unwrap());
        assert_eq!(
            super::super::json_bytes(&result).unwrap(),
            br#"{
  "udid": "00000000-0000-0000-0000-000000000012",
  "categoryIds": [
    "logs"
  ],
  "beforeBytes": 0,
  "afterBytes": 0,
  "reclaimedBytes": 0,
  "wasBooted": false,
  "bootStateRestored": false
}
"#
        );
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(8 << 10), "8 KB");
        assert_eq!(human_bytes(5 << 19), "2 MB");
        assert_eq!(human_bytes(3 << 29), "1.50 GB");
    }

    #[test]
    fn go_json() {
        assert_eq!(
            json(&"<>&\u{2028}\u{2029}").unwrap(),
            r#""\u003c\u003e\u0026\u2028\u2029""#
        );
        let categories = json(&CATEGORIES).unwrap();
        assert!(categories.starts_with(
            "[\n  {\n    \"id\": \"caches\",\n    \"name\": \"System \\u0026 App Caches\","
        ));
        assert!(
            categories
                .ends_with("    \"defaultSelected\": false,\n    \"canClean\": false\n  }\n]")
        );
        assert_eq!(
            json(&disk::DiskMeasurement { bytes: 4861673472 }).unwrap(),
            "{\n  \"bytes\": 4861673472\n}"
        );
    }

    fn parse(words: &[&str]) -> Result<Args, String> {
        let args = std::iter::once("disk-clean")
            .chain(words.iter().copied())
            .map(String::from)
            .collect::<Vec<_>>();
        let cli = crate::parse(&args)?;
        let Some(crate::Command::Disk(DiskCommand::DiskClean(raw))) = cli.command else {
            panic!()
        };
        raw.parse(true)
    }

    #[test]
    fn flags_and_argument_errors() {
        for (flag, expected) in [("--confirm", true), ("--confirm=false", false)] {
            let args = parse(&[
                "--categories",
                "logs,caches",
                "UDID",
                flag,
                "--preserve-boot-state",
                "--json",
            ])
            .unwrap();
            assert_eq!(args.udid(), Ok("UDID"));
            assert_eq!(args.categories, "logs,caches");
            assert_eq!(args.confirm, expected);
            assert!(args.json && args.preserve_boot_state);
        }
        for ids in [&[][..], &["a", "b"]] {
            assert_eq!(
                parse(ids).unwrap().udid(),
                Err("expected exactly one simulator UDID (see `leansim list`)")
            );
        }
        assert_eq!(
            parse(&["--json", "--json"]).err().unwrap(),
            "invalid value \"true\" for flag -json: can't duplicate this flag"
        );
        assert_eq!(
            parse(&["--categories"]).err().unwrap(),
            "flag needs an argument: --categories"
        );
        assert_eq!(
            parse(&["--foo"]).err().unwrap(),
            "flag provided but not defined: -foo"
        );
        assert!(parse(&["-json=1"]).unwrap().json);
        assert!(!parse(&["UDID", "--", "--confirm"]).unwrap().confirm);
        assert!(
            !parse(&["--categories", "--confirm", "UDID"])
                .unwrap()
                .confirm
        );
    }

    #[test]
    fn trailing_globals_respect_option_values_and_terminator() {
        let words = "disk-clean UDID --categories logs --boot-timeout 1m --spawn-timeout=3s --set testing --confirm";
        let cli = crate::parse(
            &words
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(cli.boot_timeout, ["1m"]);
        assert_eq!(cli.spawn_timeout, ["3s"]);
        assert_eq!(cli.set.as_deref(), Some("testing"));
        let Some(crate::Command::Disk(DiskCommand::DiskClean(raw))) = cli.command else {
            panic!()
        };
        let args = raw.parse(true).unwrap();
        assert!(args.confirm);
        assert_eq!(args.udid(), Ok("UDID"));
        assert_eq!(args.categories, "logs");
        for key in ["--categories", "--set", "--boot-timeout", "--spawn-timeout"] {
            assert!(parse(&["UDID", key, "--", "--categories", "logs", "--confirm"]).is_err());
        }
        let args = parse(&["UDID", "--categories", "--set", "--confirm"]).unwrap();
        assert_eq!(args.categories, "--set");
        let args = parse(&["UDID", "--categories", "logs", "--", "--confirm"]).unwrap();
        assert!(!args.confirm);
        assert!(args.udid().is_err());
    }

    #[test]
    fn empty_boolean_never_confirms() {
        assert!(parse(&["--confirm="]).is_err());
        let args = parse(&["--json=", "--preserve-boot-state="]).unwrap();
        assert!(args.json && args.preserve_boot_state && !args.confirm);
        for word in ["--confirm", "--confirm=true", "--confirm=1"] {
            assert!(parse(&[word]).unwrap().confirm);
        }
    }
}
