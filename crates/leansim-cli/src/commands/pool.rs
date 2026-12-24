use super::{
    CliResult, Context, boolean,
    launchd::{ProfileFlags, warn},
    print_json,
};
use leansim_apple::{
    launchd::Session,
    manage::pool::{DEFAULT_BOOT_JOBS, Outcome, PoolName, Pools, Problem, Status, Up},
};

#[derive(clap::Subcommand)]
pub enum PoolCommand {
    /// Clone a shut-down simulator into slim, booted members
    Up {
        golden: String,
        #[arg(long)]
        name: String,
        #[arg(long = "n", short = 'n')]
        count: usize,
        #[command(flatten)]
        profile: ProfileFlags,
        #[arg(long, default_value_t = DEFAULT_BOOT_JOBS)]
        boot_jobs: usize,
        #[command(flatten)]
        json: Json,
    },
    /// Show the members
    Status {
        name: String,
        #[command(flatten)]
        json: Json,
    },
    /// Replace members with fresh clones
    Reset {
        name: String,
        udid: Option<String>,
        #[command(flatten)]
        json: Json,
    },
    /// Shut down and delete the members
    Down {
        name: String,
        #[command(flatten)]
        json: Json,
    },
    /// Print what to pass to a test runner
    Args {
        name: String,
        #[arg(long = "for")]
        runner: TestRunner,
    },
}

#[derive(clap::Args)]
pub struct Json {
    #[arg(long, require_equals = true, num_args = 0..=1, value_parser = boolean)]
    json: bool,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum TestRunner {
    Detox,
    Xcodebuild,
}

pub fn run(command: PoolCommand, ctx: &Context) -> CliResult {
    let mut pools = Pools::new(&ctx.simctl, &ctx.sets, ctx.timeouts())?;
    let report = |line: &str| eprintln!("{line}");
    let (outcome, json) = match command {
        PoolCommand::Up {
            golden,
            name,
            count,
            profile,
            boot_jobs,
            json,
        } => {
            let request = Up {
                golden: &golden,
                name: PoolName::parse(&name)?,
                count,
                boot_jobs,
                profile: profile.build()?,
            };
            warn(&Session::find(
                &ctx.simctl,
                &ctx.sets,
                &golden,
                ctx.timeouts(),
            )?);
            (pools.up(request, &report)?, json)
        }
        PoolCommand::Reset { name, udid, json } => {
            let name = PoolName::parse(&name)?;
            (pools.reset(&name, udid.as_deref(), &report)?, json)
        }
        PoolCommand::Down { name, json } => (pools.down(&PoolName::parse(&name)?)?, json),
        PoolCommand::Status { name, json } => {
            let status = pools.status(&PoolName::parse(&name)?)?;
            if json.json {
                return print_json(&status);
            }
            print!("{}", status_text(&status));
            return Ok(());
        }
        PoolCommand::Args { name, runner } => {
            let members = pools.members_for_tests(&PoolName::parse(&name)?)?;
            println!("{}", runner_args(runner, &name, &members));
            if matches!(runner, TestRunner::Xcodebuild) && members.len() > 1 {
                eprintln!(
                    "Not verified: Xcode may still clone these simulators, and such clones start stock. While tests run, check with `leansim list --only-set testing`."
                );
            }
            return Ok(());
        }
    };
    if json.json {
        print_json(&outcome)?;
    } else {
        print!("{}", outcome_text(&outcome));
    }
    leansim_apple::simctl::check_interrupted()?;
    if outcome.ok() {
        return Ok(());
    }
    Err(format!("pool {} needs attention; see the report", outcome.name).into())
}

/// An entry for `devices` in Detox's config and its flag, or xcodebuild's flags.
/// `PoolName` allows no character that JSON or a shell would need escaped,
/// except spaces.
fn runner_args(runner: TestRunner, name: &str, members: &[String]) -> String {
    match runner {
        TestRunner::Detox => format!(
            "{{ \"type\": \"ios.simulator\", \"device\": {{ \"name\": \"{name}\" }} }}\n--maxWorkers {}",
            members.len()
        ),
        TestRunner::Xcodebuild => {
            let mut args = if members.len() == 1 {
                String::from("-parallel-testing-enabled NO")
            } else {
                String::from("-parallel-testing-enabled YES -parallelize-tests-among-destinations")
            };
            for id in members {
                args.push_str(" -destination id=");
                args.push_str(id);
            }
            args
        }
    }
}

fn problem(p: &Problem) -> String {
    match &p.udid {
        Some(id) => format!("{id}: {}", p.reason),
        None => p.reason.clone(),
    }
}

fn outcome_text(out: &Outcome) -> String {
    let mut lines = vec![];
    for id in &out.deleted {
        lines.push(format!("Deleted {id}"));
    }
    for p in &out.failed {
        lines.push(format!("Failed: {}", problem(p)));
    }
    for p in &out.left_alone {
        lines.push(format!("Left alone: {}", problem(p)));
    }
    for why in &out.pending {
        lines.push(format!("Not finished: {why}"));
    }
    if let Some(why) = &out.stopped {
        lines.push(format!("Stopped adding simulators: {why}"));
    }
    if out.wanted > 0 {
        lines.push(format!("{} of {} ready:", out.ready.len(), out.wanted));
        lines.extend(out.ready.iter().map(|id| format!("  {id}")));
    } else if out.ok() {
        lines.push(format!("Pool {} is down.", out.name));
    }
    lines.join("\n") + "\n"
}

fn status_text(status: &Status) -> String {
    let ready = status.members.iter().filter(|m| m.state == "ready").count();
    let mut text = format!(
        "{}: {ready} of {} ready (clones of {}, set {})\n",
        status.name, status.count, status.golden, status.set
    );
    for m in &status.members {
        let id = m.udid.as_deref().unwrap_or("(no simulator yet)");
        text.push_str(&format!("  {id}  {}", m.state));
        if let Some(why) = &m.reason {
            text.push_str(&format!(" ({why})"));
        }
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Command, parse};

    fn pool(line: &[&str]) -> Result<PoolCommand, String> {
        let args: Vec<_> = line.iter().map(|s| s.to_string()).collect();
        let Cli {
            command: Some(Command::Pool(command)),
            ..
        } = parse(&args)?
        else {
            panic!("not a pool command")
        };
        Ok(command)
    }

    #[test]
    fn parses_every_verb() {
        let PoolCommand::Up {
            golden,
            name,
            count,
            boot_jobs,
            json,
            ..
        } = pool(&[
            "pool",
            "up",
            "U",
            "--name",
            "Slim Pool",
            "-n",
            "4",
            "--except",
            "store",
            "--json",
        ])
        .unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (golden.as_str(), name.as_str(), count, boot_jobs, json.json),
            ("U", "Slim Pool", 4, 2, true)
        );
        assert!(matches!(
            pool(&["pool", "reset", "p", "U"]).unwrap(),
            PoolCommand::Reset { udid: Some(id), json: Json { json: false }, .. } if id == "U"
        ));
        assert!(pool(&["pool", "status", "p"]).is_ok());
        assert!(pool(&["pool", "down", "p", "--json"]).is_ok());
        assert!(pool(&["pool", "args", "p", "--for", "detox"]).is_ok());
        for bad in [
            &["pool", "up", "U", "--name", "p"][..],
            &["pool", "up", "U", "-n", "2"],
            &["pool", "up", "U", "--name", "p", "-n", "-1"],
            &["pool", "args", "p"],
            &["pool", "args", "p", "--for", "jest"],
            &["pool", "down"],
            &["pool"],
        ] {
            assert!(pool(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn runner_arguments() {
        let ids = ["A".to_string(), "B".to_string()];
        assert_eq!(
            runner_args(TestRunner::Detox, "Slim Pool", &ids),
            "{ \"type\": \"ios.simulator\", \"device\": { \"name\": \"Slim Pool\" } }\n--maxWorkers 2"
        );
        assert_eq!(
            runner_args(TestRunner::Xcodebuild, "Slim Pool", &ids),
            "-parallel-testing-enabled YES -parallelize-tests-among-destinations -destination id=A -destination id=B"
        );
        assert_eq!(
            runner_args(TestRunner::Xcodebuild, "Slim Pool", &ids[..1]),
            "-parallel-testing-enabled NO -destination id=A"
        );
    }

    #[test]
    fn reports_name_every_outcome() {
        let mut out = Outcome {
            name: "p".into(),
            ..Outcome::default()
        };
        assert_eq!(outcome_text(&out), "Pool p is down.\n");
        out.wanted = 3;
        out.ready = vec!["A".into()];
        out.stopped = Some("memory pressure is critical".into());
        out.pending = vec!["a clone may still appear".into()];
        assert!(out.ok());
        out.failed.push(Problem {
            udid: Some("B".into()),
            reason: "boot".into(),
        });
        assert!(!out.ok());
        assert_eq!(
            outcome_text(&out),
            "Failed: B: boot\nNot finished: a clone may still appear\nStopped adding simulators: memory pressure is critical\n1 of 3 ready:\n  A\n"
        );
    }
}
