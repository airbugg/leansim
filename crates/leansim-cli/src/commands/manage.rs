use super::{CliResult, Context, print_json};
use leansim_apple::{
    launchd::Timeouts,
    manage::{Manager, normalize_name, quote},
};
use serde::Serialize;

#[derive(clap::Args)]
pub struct Args {
    #[arg(value_name = "ARG")]
    args: Vec<String>,
    #[arg(long, require_equals = true, num_args = 0..=1, value_parser = super::boolean)]
    json: bool,
}

#[derive(clap::Subcommand)]
pub enum ManageCommand {
    /// Clone apps, data, settings, and the service profile
    Clone(Args),
    /// Repair source-bound state in an existing clone
    RepairClone(Args),
    /// Rename a simulator
    Rename(Args),
    /// Erase a simulator's apps, data, and settings
    Erase(Args),
    /// Permanently delete a simulator
    Delete(Args),
}

#[derive(Serialize)]
struct Mutation<'a> {
    action: &'static str,
    udid: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    name: &'a str,
    #[serde(rename = "sourceUdid", skip_serializing_if = "str::is_empty")]
    source: &'a str,
}

impl Mutation<'_> {
    fn human(&self) -> String {
        let Self {
            action,
            udid,
            name,
            source,
        } = *self;
        match action {
            "clone" => format!("Cloned {source} as {} ({udid}).", quote(name)),
            "rename" => format!("Renamed {udid} to {}.", quote(name)),
            "repair-clone" => format!(
                "Repaired clone {udid} and verified no links or open files into specified source {source}."
            ),
            "erase" => format!("Erased simulator {udid}."),
            "delete" => format!("Deleted simulator {udid}."),
            _ => unreachable!(),
        }
    }
}

pub fn run(command: ManageCommand, ctx: &Context, timeouts: Timeouts) -> CliResult {
    use ManageCommand::*;
    let (action, Args { args, json }) = match command {
        Clone(a) => ("clone", a),
        RepairClone(a) => ("repair-clone", a),
        Rename(a) => ("rename", a),
        Erase(a) => ("erase", a),
        Delete(a) => ("delete", a),
    };
    let manager = Manager::new(&ctx.simctl, &ctx.sets, timeouts);
    let created;
    let mut result = Mutation {
        action,
        udid: "",
        name: "",
        source: "",
    };
    match (action, args.as_slice()) {
        ("clone", [id, name]) => {
            result.name = normalize_name(name)?;
            created = manager.clone_device(id, result.name)?;
            result.udid = &created;
            result.source = id;
        }
        ("rename", [id, name]) => {
            result.name = normalize_name(name)?;
            manager.rename(id, result.name)?;
            result.udid = id;
        }
        ("repair-clone", [source, id]) => {
            manager.repair_clone(source, id)?;
            result.source = source;
            result.udid = id;
        }
        ("erase" | "delete", [id]) => {
            if action == "erase" {
                manager.erase(id)?
            } else {
                manager.delete(id)?
            }
            result.udid = id;
        }
        ("clone" | "rename", _) => {
            return Err(format!("{action} expects a simulator UDID and a new name").into());
        }
        ("repair-clone", _) => {
            return Err("repair-clone expects the source UDID and cloned simulator UDID".into());
        }
        _ => return Err("expected exactly one simulator UDID (see `leansim list`)".into()),
    }
    if json {
        return print_json(&result);
    }
    println!("{}", result.human());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_management_flags_and_arguments() {
        use crate::{Cli, Command};
        use clap::Parser;
        for action in ["clone", "repair-clone", "rename", "erase", "delete"] {
            let cli = Cli::try_parse_from(["leansim", action, "U", "--json"]).unwrap();
            let Some(Command::Manage(cmd)) = cli.command else {
                panic!()
            };
            use ManageCommand::*;
            let (Clone(a) | RepairClone(a) | Rename(a) | Erase(a) | Delete(a)) = cmd;
            assert!(a.json);
            assert_eq!(a.args, ["U"]);
        }
        let cli =
            Cli::try_parse_from(["leansim", "clone", "--json=false", "U", "My Phone"]).unwrap();
        let Some(Command::Manage(ManageCommand::Clone(a))) = cli.command else {
            panic!()
        };
        assert!(!a.json);
        assert_eq!(a.args, ["U", "My Phone"]);
    }

    #[test]
    fn mutation_outputs_match_go() {
        for (action, name, source, want, human) in [
            (
                "clone",
                "QA",
                "s",
                r#"{"action":"clone","udid":"d","name":"QA","sourceUdid":"s"}"#,
                "Cloned s as \"QA\" (d).",
            ),
            (
                "repair-clone",
                "",
                "s",
                r#"{"action":"repair-clone","udid":"d","sourceUdid":"s"}"#,
                "Repaired clone d and verified no links or open files into specified source s.",
            ),
            (
                "rename",
                "QA",
                "",
                r#"{"action":"rename","udid":"d","name":"QA"}"#,
                "Renamed d to \"QA\".",
            ),
            (
                "erase",
                "",
                "",
                r#"{"action":"erase","udid":"d"}"#,
                "Erased simulator d.",
            ),
            (
                "delete",
                "",
                "",
                r#"{"action":"delete","udid":"d"}"#,
                "Deleted simulator d.",
            ),
        ] {
            let m = Mutation {
                action,
                udid: "d",
                name,
                source,
            };
            assert_eq!(serde_json::to_string(&m).unwrap(), want);
            assert_eq!(m.human(), human);
        }
    }
    #[test]
    fn names_escape_for_json_and_human_output() {
        let name = "Démo 📱 \"<&>\u{2028}\u{2029}\\";
        assert_eq!(
            String::from_utf8(super::super::json_bytes(&name).unwrap())
                .unwrap()
                .trim_end(),
            r#""Démo 📱 \"\u003c\u0026\u003e\u2028\u2029\\""#
        );
        assert_eq!(quote(name), r#""Démo 📱 \"<&>\u2028\u2029\\""#);
    }
}
