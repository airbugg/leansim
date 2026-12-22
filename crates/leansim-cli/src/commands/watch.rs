use super::{CliResult, Context, boolean, launchd::ProfileFlags, wizard};
use leansim_apple::watch::{DEFAULT_INTERVAL, WatchEvent, watch};
use std::{
    io::{self, Write},
    time::Duration,
};

#[derive(clap::Subcommand)]
pub enum WatchCommand {
    Profile {
        args: Vec<String>,
    },
    Watch {
        #[arg(long,overrides_with="json",require_equals=true,num_args=0..=1,value_parser=boolean)]
        json: bool,
        #[arg(
            long,
            default_value = "3s",
            allow_hyphen_values = true,
            overrides_with = "interval"
        )]
        interval: String,
        #[command(flatten)]
        profile: ProfileFlags,
        args: Vec<String>,
    },
}

pub fn run(command: WatchCommand, ctx: &Context) -> CliResult {
    let (json, interval, profile) = match command {
        WatchCommand::Profile { args } => return wizard::run(&args),
        WatchCommand::Watch {
            json,
            interval,
            profile,
            args,
        } => {
            // simslim ignores stray arguments here, so `watch <udid>` silently
            // slims the whole fleet. Refuse instead of guessing.
            if !args.is_empty() {
                return Err("watch takes no arguments; it slims every eligible simulator in the selected device sets (use `leansim on <udid>` for one simulator)".into());
            }
            (json, parse_interval(&interval)?, profile.build()?)
        }
    };
    leansim_apple::simctl::handle_hangup()?;
    ctx.simctl.ensure_available()?;
    if !json {
        let sets = ctx.sets.names().collect::<Vec<_>>().join(", ");
        eprintln!(
            "Watching device sets [{sets}]; slimming each simulator before it boots where its runtime allows, and no-reboot as it boots. Ctrl-C to stop."
        );
    }
    // A JSON consumer that goes away is the control channel closing: stop
    // claiming work like Ctrl-C does. (simslim dies of SIGPIPE here.)
    let lost = std::sync::Mutex::new(None);
    let result = watch(
        &ctx.simctl,
        &ctx.sets,
        &profile,
        ctx.timeouts(),
        interval,
        &|msg, event| match (json, event) {
            (true, Some(event)) => {
                if let Err(e) = write_event(&mut io::stdout().lock(), event) {
                    lost.lock().unwrap().get_or_insert(e);
                    leansim_apple::simctl::stop_workers();
                }
            }
            (false, None) => {
                let _ = writeln!(io::stderr().lock(), "{msg}");
            }
            _ => {}
        },
    );
    if let Some(e) = lost.into_inner().unwrap() {
        return Err(format!("write watch event: {e}").into());
    }
    result?;
    Ok(())
}

fn write_event(out: &mut impl Write, event: WatchEvent) -> io::Result<()> {
    serde::Serialize::serialize(
        &event,
        &mut serde_json::Serializer::with_formatter(
            &mut *out,
            super::GoJson(serde_json::ser::CompactFormatter),
        ),
    )?;
    out.write_all(b"\n")?;
    out.flush()
}

fn parse_interval(raw: &str) -> Result<Duration, String> {
    let n = crate::duration_value(raw).map_err(|reason| {
        format!("invalid value {raw:?} for flag -interval: time: {reason} {raw:?}")
    })?;
    Ok(if n <= 0 {
        DEFAULT_INTERVAL
    } else {
        Duration::from_nanos(n as u64)
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, FromArgMatches};
    fn app() -> clap::Command {
        crate::Cli::command()
    }
    fn extra_sets(m: &clap::ArgMatches) -> Result<Vec<String>, String> {
        let mut sets = leansim_apple::DeviceSets::default();
        for t in crate::extra_sets(m.get_one::<String>("set").map(String::as_str))? {
            sets.register(&t);
        }
        Ok(sets.names().skip(2).map(String::from).collect())
    }
    #[test]
    fn interval_and_flags() {
        for (raw, nanos) in [
            ("0", 3000000000),
            ("-1ms", 3000000000),
            ("1m.25s", 60250000000),
            ("3µs", 3000),
            ("3.1ns", 3),
        ] {
            assert_eq!(parse_interval(raw).unwrap(), Duration::from_nanos(nanos));
        }
        assert_eq!(
            parse_interval("3").unwrap_err(),
            r#"invalid value "3" for flag -interval: time: missing unit in duration "3""#
        );
        let m = app()
            .try_get_matches_from([
                "leansim",
                "watch",
                "--interval",
                "-3s",
                "--json",
                "--profile",
                "a",
                "--keep",
                "b",
            ])
            .unwrap();
        let WatchCommand::Watch {
            json,
            interval,
            profile: ProfileFlags { profile, keep, .. },
            ..
        } = WatchCommand::from_arg_matches(&m).unwrap()
        else {
            panic!()
        };
        assert!(json);
        assert_eq!(
            (interval.as_str(), profile.as_str(), keep.as_str()),
            ("-3s", "a", "b")
        );
    }
    #[test]
    fn set_selection_and_defaults() {
        for args in [
            vec!["leansim", "--set=/a, , testing,/b,/a", "watch"],
            vec!["leansim", "watch", "--set", "/discard", "--set", "/a,/b"],
            vec!["leansim", "watch", "--set=/a, /b"],
        ] {
            let m = app().try_get_matches_from(args).unwrap();
            assert_eq!(extra_sets(&m).unwrap(), ["/a", "/b"]);
            let WatchCommand::Watch { json, interval, .. } =
                WatchCommand::from_arg_matches(&m).unwrap()
            else {
                panic!()
            };
            assert!(!json);
            assert_eq!(parse_interval(&interval).unwrap(), DEFAULT_INTERVAL);
        }
        let blank = app()
            .try_get_matches_from(["leansim", "watch", "--set= , "])
            .unwrap();
        assert!(extra_sets(&blank).is_err());
        assert!(
            app()
                .try_get_matches_from(["leansim", "watch", "--json", "--json"])
                .is_ok()
        );
    }

    #[test]
    fn json_lines_and_flush() {
        #[derive(Default)]
        struct Output(Vec<u8>, usize);
        impl Write for Output {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.write(b)
            }
            fn flush(&mut self) -> io::Result<()> {
                self.1 += 1;
                Ok(())
            }
        }
        let mut out = Output::default();
        for (event, services, error) in [
            ("slimming", None, None),
            ("slimmed_before_boot", Some(3), None),
            ("failed", None, Some("a&b\n\u{2028}\u{2029}")),
        ] {
            write_event(
                &mut out,
                WatchEvent {
                    event,
                    udid: "A",
                    set: "<set>",
                    services,
                    error,
                },
            )
            .unwrap();
        }
        assert_eq!(out.1, 3);
        assert_eq!(
            String::from_utf8(out.0).unwrap(),
            r#"{"event":"slimming","udid":"A","set":"\u003cset\u003e"}
{"event":"slimmed_before_boot","udid":"A","set":"\u003cset\u003e","services":3}
{"event":"failed","udid":"A","set":"\u003cset\u003e","error":"a\u0026b\n\u2028\u2029"}
"#
        );
    }
}
