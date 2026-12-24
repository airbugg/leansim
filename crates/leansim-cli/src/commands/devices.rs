use super::truncate;
use super::{CliResult, Context, print_json};
use leansim_apple::{
    Device,
    measure::{Measurement, measure_many},
    simctl::check_cancelled,
};
use leansim_core::{Category, Profile, catalog};
use serde::Serialize;
use std::collections::HashMap;
use std::fmt::Write;

#[derive(clap::Subcommand)]
pub enum DevicesCommand {
    List {
        #[arg(long, action=clap::ArgAction::Set, default_value_t=false, overrides_with = "booted")]
        booted: bool,
        #[arg(long, action=clap::ArgAction::Set, default_value_t=false)]
        json: bool,
        args: Vec<String>,
    },
    Profiles {
        #[arg(long, action=clap::ArgAction::Set, default_value_t=false)]
        json: bool,
        ids: Vec<String>,
    },
}

pub fn run(command: DevicesCommand, ctx: &Context) -> CliResult {
    match command {
        DevicesCommand::Profiles { json, ids } => {
            let category = category(&ids)?;
            if json {
                match category {
                    Some(c) => print_json(c),
                    None => print_json(&catalog().categories),
                }
            } else {
                print!("{}", profiles_text(category));
                Ok(())
            }
        }
        DevicesCommand::List { json, booted, args } => {
            if !args.is_empty() {
                return Err("list takes no arguments".into());
            }
            let devices = ctx.sets.list(&ctx.simctl)?;
            let mut rows = summaries(
                devices,
                booted,
                json,
                |d| ctx.counts(d),
                |ids| measure_many(&ctx.sets, &ctx.simctl, ids),
            );
            check_cancelled()?;
            for row in &mut rows {
                match ctx.session(&row.device).and_then(|s| s.lost_services()) {
                    Ok(n) => row.lost_services = n,
                    Err(e) if row.status_error.is_empty() => row.status_error = e.to_string(),
                    Err(_) => {}
                }
            }
            if json {
                return print_json(&rows);
            }
            for row in rows {
                check_cancelled()?;
                println!("{}", row.line());
            }
            Ok(())
        }
    }
}

fn category(ids: &[String]) -> Result<Option<&'static Category>, String> {
    match ids {
        [] => Ok(None),
        [id] => catalog()
            .category(id)
            .map(Some)
            .ok_or_else(|| format!("unknown category {id:?} (see `leansim profiles`)")),
        _ => Err("profiles takes at most one category ID (see `leansim profiles`)".into()),
    }
}

fn profiles_text(detail: Option<&Category>) -> String {
    let mut out = String::new();
    let categories = detail
        .map(std::slice::from_ref)
        .unwrap_or(&catalog().categories);
    for c in categories {
        writeln!(out, "{:14} {}", c.id, c.name).unwrap();
        if detail.is_some() {
            writeln!(out, "               {}", c.description).unwrap();
        }
        writeln!(
            out,
            "               {} daemons · ~{} MB idle footprint when enabled",
            c.labels.len(),
            c.approx_memory_mb
        )
        .unwrap();
        writeln!(out, "               When disabled: {}", c.downside).unwrap();
        if detail.is_some() {
            out.push_str("\nDaemons:\n");
            for label in &c.labels {
                if let Some(desc) = c.service_descriptions.get(label).filter(|s| !s.is_empty()) {
                    writeln!(out, "  {label:44} {desc}").unwrap();
                } else {
                    writeln!(out, "  {label}").unwrap();
                }
            }
        }
        for service in &c.always_enabled {
            if detail.is_some() {
                writeln!(out, "  {:44} Always on — {}", service.label, service.reason).unwrap();
            } else {
                writeln!(
                    out,
                    "               Always on: {} — {}",
                    service.label, service.reason
                )
                .unwrap();
            }
        }
    }
    if detail.is_none() {
        writeln!(out, "\n{} daemons across {} categories. Core workflow and deadlock-prone daemons are never disabled.", catalog().slimmable().len(), categories.len()).unwrap();
        out.push_str("Memory estimates are iOS 26.5 clean-boot measurements; they vary by runtime and workload and are not additive.\n");
    }
    out
}

type Measurements = HashMap<String, leansim_apple::Result<Measurement>>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    #[serde(flatten)]
    device: Device,
    #[serde(skip_serializing_if = "Option::is_none")]
    managed_disabled: Option<usize>,
    managed_total: usize,
    #[serde(skip_serializing_if = "is_zero")]
    lost_services: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    status_error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory: Option<Measurement>,
    #[serde(skip_serializing_if = "String::is_empty")]
    memory_error: String,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn summaries(
    devices: Vec<Device>,
    booted: bool,
    json: bool,
    status: impl Fn(&Device) -> leansim_apple::Result<(usize, usize)> + Sync,
    measure: impl FnOnce(&[&str]) -> Measurements,
) -> Vec<Summary> {
    let mut devices = devices;
    if booted {
        devices.retain(Device::is_booted);
    }
    devices.sort_by(|a, b| {
        a.platform
            .as_str()
            .cmp(b.platform.as_str())
            .then_with(|| b.os_version.cmp(&a.os_version))
            .then_with(|| a.name.cmp(&b.name))
    });
    let memory = if json {
        let ids: Vec<_> = devices
            .iter()
            .filter(|d| d.is_booted())
            .map(|d| d.udid.as_str())
            .collect();
        measure(&ids)
    } else {
        Measurements::new()
    };

    let mut rows: Vec<_> = devices
        .into_iter()
        .map(|device| {
            let (memory, memory_error) =
                match memory.get(&device.udid).filter(|_| device.is_booted()) {
                    Some(Ok(m)) => (Some(m.clone()), String::new()),
                    Some(Err(e)) => (None, e.to_string()),
                    None => (None, String::new()),
                };
            Summary {
                device,
                managed_disabled: None,
                managed_total: 0,
                lost_services: 0,
                status_error: String::new(),
                memory,
                memory_error,
            }
        })
        .collect();

    // Keep the sorted order while overlapping independent launchctl reads.
    let fill = |row: &mut Summary| {
        let d = &row.device;
        // Go exposes only live counts, so a shut-down device's stored
        // overrides are never read; its total is the default profile's.
        if d.is_booted() {
            match status(d) {
                Ok((n, total)) => {
                    row.managed_disabled = Some(n);
                    row.managed_total = total;
                    return;
                }
                Err(e) => row.status_error = e.to_string(),
            }
        }
        row.managed_total = Profile::default().desired_for(d.platform).len();
    };
    let mut live = Vec::new();
    for row in &mut rows {
        if check_cancelled().is_err() {
            break;
        }
        if row.device.is_booted() {
            live.push(row);
        } else {
            fill(row);
        }
    }
    for chunk in live.chunks_mut(8) {
        if check_cancelled().is_err() {
            break;
        }
        std::thread::scope(|scope| {
            for row in chunk {
                scope.spawn(|| fill(row));
            }
        });
    }
    rows
}

impl Summary {
    fn line(&self) -> String {
        let d = &self.device;
        let runtime = format!("{} {}", d.platform.as_str(), d.os_version);
        let tag = match self.managed_disabled {
            Some(n) => format!("booted · {n}/{} slim", self.managed_total),
            None if d.is_booted() => "booted".into(),
            None => "shutdown".into(),
        };
        let mut line = format!(
            "{}  {:22} {runtime:14} {tag}",
            d.udid,
            truncate(&d.name, 22)
        );
        if self.lost_services > 0 {
            write!(line, " · {} services on again", self.lost_services).unwrap();
        }
        if !d.set_token().is_empty() {
            write!(line, "  ({})", d.set).unwrap();
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::json_bytes;
    use leansim_apple::Error;
    use leansim_core::Platform;

    fn device(name: &str, state: &str, platform: Platform, version: &str) -> Device {
        Device {
            udid: name.into(),
            name: name.into(),
            state: state.into(),
            platform,
            os_version: version.into(),
            set: "default".into(),
            data_path: "/omitted".into(),
            runtime_id: "omitted".into(),
        }
    }

    #[test]
    fn truncate_preserves_unicode() {
        assert_eq!(truncate("模拟器名称", 4), "模拟器…");
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("Phone 📱", 7), "Phone 📱");
    }

    #[test]
    fn list_queries_live_devices_together_even_when_shutdown_rows_separate_them() {
        use std::sync::{Condvar, Mutex};
        let mut devices = vec![
            device("Z", "Booted", Platform::Ios, "27.2"),
            device("A", "Booted", Platform::Ios, "27.2"),
        ];
        devices.extend((0..9).map(|n| device(&format!("B{n}"), "Shutdown", Platform::Ios, "27.2")));
        let started = Mutex::new(0);
        let ready = Condvar::new();
        let rows = summaries(
            devices,
            false,
            false,
            |d| {
                if d.is_booted() {
                    let mut count = started.lock().unwrap();
                    *count += 1;
                    ready.notify_all();
                    let (_count, timeout) = ready
                        .wait_timeout_while(count, std::time::Duration::from_secs(3), |n| *n < 2)
                        .unwrap();
                    assert!(!timeout.timed_out());
                }
                Ok((usize::from(d.name == "Z"), 173))
            },
            |_| panic!(),
        );
        assert_eq!(rows[0].managed_disabled, Some(0));
        assert_eq!(rows[10].managed_disabled, Some(1));
    }

    #[test]
    fn list_human_text_and_sort_order() {
        let mut phone = device("Phone", "Booted", Platform::Ios, "26.5");
        phone.set = "testing".into();
        let devices = vec![
            device("TV", "Booted", Platform::TvOs, "26.5"),
            phone,
            device("Old", "Booting", Platform::Ios, "9.0"),
            device("A", "Shutdown", Platform::Ios, "26.5"),
        ];
        let rows = summaries(
            devices,
            false,
            false,
            |d| {
                assert!(d.is_booted() || d.state == "Shutdown");
                if d.name == "TV" {
                    Err(Error::Other("offline".into()))
                } else {
                    Ok((0, 173))
                }
            },
            |_| panic!("no memory reads on human output"),
        );
        assert_eq!(
            rows.iter()
                .map(|r| r.device.name.as_str())
                .collect::<Vec<_>>(),
            ["Old", "A", "Phone", "TV"]
        );
        assert_eq!(
            rows[0].line(),
            "Old  Old                    iOS 9.0        shutdown"
        );
        assert_eq!(
            rows[2].line(),
            "Phone  Phone                  iOS 26.5       booted · 0/173 slim  (testing)"
        );
        assert!(rows[3].line().ends_with(" booted"));
        let transitions = summaries(
            vec![
                device("A", "Booting", Platform::Ios, "18.5"),
                device("B", "Shutting Down", Platform::Ios, "18.5"),
            ],
            false,
            false,
            |_| panic!(),
            |_| panic!(),
        );
        for row in transitions {
            assert!(row.line().ends_with(" shutdown"));
        }
    }

    // simslim 0.18.0's DeviceSummary drops Status.Auto even with a valid manifest.
    #[test]
    fn list_matches_go_for_an_on_demand_device() {
        let mut phone = device("Phone", "Booted", Platform::Ios, "18.5");
        phone.udid = "00000000-0000-0000-0000-0000000000A1".into();
        let rows = summaries(
            vec![phone],
            false,
            true,
            |_| Ok((1, 173)),
            |ids| {
                HashMap::from([(
                    ids[0].into(),
                    Err(Error::Other(format!(
                        "simulator {} does not appear to be booted",
                        ids[0]
                    ))),
                )])
            },
        );
        assert_eq!(
            rows[0].line(),
            "00000000-0000-0000-0000-0000000000A1  Phone                  iOS 18.5       booted · 1/173 slim"
        );
        assert_eq!(
            json_bytes(&rows).unwrap(),
            br#"[
  {
    "udid": "00000000-0000-0000-0000-0000000000A1",
    "name": "Phone",
    "state": "Booted",
    "platform": "iOS",
    "osVersion": "18.5",
    "set": "default",
    "managedDisabled": 1,
    "managedTotal": 173,
    "memoryError": "simulator 00000000-0000-0000-0000-0000000000A1 does not appear to be booted"
  }
]
"#
        );
    }

    #[test]
    fn booted_filter_and_summary_contract() {
        let devices = vec![
            device("Watch", "Booted", Platform::WatchOs, "11.5"),
            device("Other", "Shutdown", Platform::Ios, "26.5"),
        ];
        let rows = summaries(
            devices,
            true,
            true,
            |_| Ok((0, 172)),
            |ids| {
                assert_eq!(ids, ["Watch"]);
                HashMap::from([("Watch".into(), Err(Error::Other("failed & retried".into())))])
            },
        );
        assert_eq!(
            String::from_utf8(json_bytes(&rows).unwrap()).unwrap(),
            r#"[
  {
    "udid": "Watch",
    "name": "Watch",
    "state": "Booted",
    "platform": "watchOS",
    "osVersion": "11.5",
    "set": "default",
    "managedDisabled": 0,
    "managedTotal": 172,
    "memoryError": "failed \u0026 retried"
  }
]
"#
        );
    }

    #[test]
    fn shutdown_omits_live_fields_and_empty_is_an_array() {
        let device = device("A", "Shutdown", Platform::VisionOs, "2.5");
        for booted in [false, true] {
            let rows = summaries(
                vec![device.clone()],
                booted,
                true,
                |_| Ok((42, 172)),
                |ids| {
                    assert!(ids.is_empty());
                    Measurements::new()
                },
            );
            let encoded = serde_json::to_string(&rows).unwrap();
            if booted {
                assert_eq!(encoded, "[]");
            } else {
                assert_eq!(
                    encoded,
                    r#"[{"udid":"A","name":"A","state":"Shutdown","platform":"visionOS","osVersion":"2.5","set":"default","managedTotal":172}]"#
                );
            }
        }
    }

    #[test]
    fn list_keeps_independent_status_and_memory_errors() {
        let rows = summaries(
            vec![
                device("A", "Booted", Platform::Ios, "26.5"),
                device("B", "Booted", Platform::Ios, "26.5"),
            ],
            false,
            true,
            |d| {
                if d.name == "A" {
                    Err(Error::Other("status <failed>".into()))
                } else {
                    Ok((2, 173))
                }
            },
            |ids| {
                assert_eq!(ids, ["A", "B"]);
                HashMap::from([
                    (
                        "A".into(),
                        Ok(Measurement {
                            processes: 1,
                            bytes: 4096,
                            cpu: 1.,
                            ..Default::default()
                        }),
                    ),
                    ("B".into(), Err(Error::Other("memory & error".into()))),
                ])
            },
        );
        let text = String::from_utf8(json_bytes(&rows).unwrap()).unwrap();
        assert!(text.contains(
            r#""managedTotal": 173,
    "statusError": "status \u003cfailed\u003e",
    "memory": {
      "processes": 1,
      "bytes": 4096,
      "cpu": 1
    }"#
        ));
        assert!(text.contains(
            r#""managedDisabled": 2,
    "managedTotal": 173,
    "memoryError": "memory \u0026 error""#
        ));
    }

    #[test]
    fn list_shows_a_simulator_that_lost_its_slimming() {
        let phone = device("A", "Shutdown", Platform::Ios, "26.5");
        let mut rows = summaries(vec![phone], false, false, |_| panic!(), |_| panic!());
        assert!(!serde_json::to_string(&rows).unwrap().contains("lost"));
        rows[0].lost_services = 173;
        assert!(
            rows[0]
                .line()
                .ends_with(" shutdown · 173 services on again")
        );
        assert!(
            serde_json::to_string(&rows)
                .unwrap()
                .contains(r#""lostServices":173"#)
        );
    }

    #[test]
    fn profiles_detail_and_summary() {
        let text = profiles_text(category(&["widgets".into()]).unwrap());
        assert!(text.starts_with("widgets        Widgets & Wallpaper\n               Home and lock screen posters, widgets, and Live Activities.\n"));
        assert!(text.contains("\nDaemons:\n  com.apple.PosterBoard                        Renders Home and Lock Screen wallpaper scenes.\n"));
        let overview = profiles_text(None);
        assert!(overview.contains("173 daemons across 16 categories."));
        assert!(overview.contains("Always on: "));
        assert!(!overview.contains("\nDaemons:"));
        assert_eq!(
            category(&["nope".into()]).unwrap_err(),
            "unknown category \"nope\" (see `leansim profiles`)"
        );
        assert!(category(&["siri".into(), "widgets".into()]).is_err());
    }
}
