pub mod build;
pub mod devices;
pub mod disk;
pub mod launchd;
pub mod manage;
pub mod measure;
pub mod pool;
pub mod queue;
pub mod watch;
mod wizard;

use leansim_apple::{DeviceSets, Simctl};

pub type CliResult = Result<(), Box<dyn std::error::Error>>;

/// What every command gets: the lazy tool handle and the device sets to scan.
#[derive(Clone)]
pub struct Context {
    pub simctl: Simctl,
    pub sets: DeviceSets,
    pub boot_timeout: std::time::Duration,
    pub spawn_timeout: std::time::Duration,
}

impl Context {
    fn session(
        &self,
        d: &leansim_apple::Device,
    ) -> leansim_apple::Result<leansim_apple::launchd::Session<'_>> {
        leansim_apple::launchd::Session::listed(
            &self.simctl,
            &self.sets,
            d.clone(),
            self.timeouts(),
        )
    }
    fn counts(&self, d: &leansim_apple::Device) -> leansim_apple::Result<(usize, usize)> {
        self.session(d)?.counts()
    }
    fn timeouts(&self) -> leansim_apple::launchd::Timeouts {
        leansim_apple::launchd::Timeouts {
            boot: self.boot_timeout,
            spawn: self.spawn_timeout,
        }
    }
}

pub(super) fn boolean(raw: &str) -> Result<bool, String> {
    match raw {
        "1" | "t" | "T" | "true" | "TRUE" | "True" => Ok(true),
        "0" | "f" | "F" | "false" | "FALSE" | "False" => Ok(false),
        _ => Err("parse error".into()),
    }
}

fn human_bytes(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{:.2} GB", b as f64 / (1 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.0} MB", b as f64 / (1 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.0} KB", b as f64 / 1024.),
        _ => format!("{b} B"),
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.into()
    } else {
        s.chars().take(n.saturating_sub(1)).chain(['…']).collect()
    }
}

fn one(args: &[String]) -> Result<&str, &'static str> {
    match args {
        [id] => Ok(id),
        _ => Err("expected exactly one simulator UDID (see `leansim list`)"),
    }
}
fn dyld_warning(id: &str) -> String {
    use leansim_apple::measure;
    let runtime = measure::runtime_display_name(id);
    let update = measure::dyld_cache_update_command(id);
    format!("warning: the {runtime} simulator runtime has no dyld shared cache on this Mac, so each simulator process
loads its own copy of the system libraries and a simulator uses about 10x more memory.
Build the cache once (about a minute), then reboot the simulators that are already booted:
  {update}
")
}

/// Prints like simslim's `writeJSON`: two-space indent and a trailing newline.
pub fn print_json<T: serde::Serialize>(value: &T) -> CliResult {
    io::stdout().lock().write_all(&json_bytes(value)?)?;
    Ok(())
}

use serde_json::ser::{Formatter, PrettyFormatter};
use std::io::{self, Write};

fn json_bytes<T: serde::Serialize>(value: &T) -> serde_json::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let fmt = GoJson(PrettyFormatter::new());
    value.serialize(&mut serde_json::Serializer::with_formatter(&mut buf, fmt))?;
    buf.push(b'\n');
    Ok(buf)
}

struct GoJson<F>(F);

macro_rules! pretty {
    ($($method:ident $(($first:ident))?),*) => {$(
        fn $method<W: Write + ?Sized>(&mut self, w: &mut W $(, $first: bool)?) -> io::Result<()> {
            self.0.$method(w $(, $first)?)
        }
    )*}
}

impl<F: Formatter> Formatter for GoJson<F> {
    pretty!(
        begin_array,
        end_array,
        begin_array_value(first),
        end_array_value,
        begin_object,
        end_object,
        begin_object_key(first),
        begin_object_value,
        end_object_value
    );

    fn write_string_fragment<W: Write + ?Sized>(&mut self, w: &mut W, s: &str) -> io::Result<()> {
        let mut start = 0;
        for (i, c) in s.match_indices(['<', '>', '&', '\u{2028}', '\u{2029}']) {
            w.write_all(&s.as_bytes()[start..i])?;
            write!(w, "\\u{:04x}", c.chars().next().unwrap() as u32)?;
            start = i + c.len();
        }
        w.write_all(&s.as_bytes()[start..])
    }

    fn write_f64<W: Write + ?Sized>(&mut self, w: &mut W, value: f64) -> io::Result<()> {
        write_float(w, value)
    }

    fn write_f32<W: Write + ?Sized>(&mut self, w: &mut W, value: f32) -> io::Result<()> {
        write_float(w, value)
    }
}

// Keep serde_json's shortest, ties-to-even digits. Go switches to scientific
// notation outside [1e-6, 1e21) and never prints an integral ".0".
fn write_float(w: &mut (impl Write + ?Sized), value: impl serde::Serialize) -> io::Result<()> {
    let s = serde_json::to_string(&value)?;
    let Some((mantissa, exp)) = s.split_once('e') else {
        return w.write_all(s.trim_end_matches(".0").as_bytes());
    };
    let exp: i32 = exp.parse().map_err(io::Error::other)?;
    if !(-6..21).contains(&exp) {
        return write!(w, "{mantissa}e{exp:+}");
    }
    if mantissa.starts_with('-') {
        w.write_all(b"-")?;
    }
    let digits = mantissa.trim_start_matches('-').replace('.', "");
    let point = exp + 1;
    if point <= 0 {
        write!(w, "0.{}{digits}", "0".repeat((-point) as usize))
    } else if point as usize >= digits.len() {
        write!(w, "{digits:0<width$}", width = point as usize)
    } else {
        let (whole, part) = digits.split_at(point as usize);
        write!(w, "{whole}.{part}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_halfway_rounds_to_even() {
        // Display rounds this midpoint away from zero. Go's shortest spelling ends in 2.
        assert_eq!(
            json_bytes(&(1e15_f64 + 0.25)).unwrap(),
            b"1000000000000000.2\n"
        );
        assert_eq!(json_bytes(&-1.23456789e-6).unwrap(), b"-0.00000123456789\n");
        assert_eq!(json_bytes(&1.25e30_f32).unwrap(), b"1.25e+30\n");
    }

    #[test]
    fn go_escaping_and_numbers() {
        let actual = json_bytes(&(
            "<>&\u{2028}\u{2029}\\&",
            [1.0, -0.0, 1e-6, 1e-7, 1e20, 1e21],
        ))
        .unwrap();
        assert_eq!(
            String::from_utf8(actual).unwrap(),
            r#"[
  "\u003c\u003e\u0026\u2028\u2029\\\u0026",
  [
    1,
    -0,
    0.000001,
    1e-7,
    100000000000000000000,
    1e+21
  ]
]
"#
        );
    }
}
