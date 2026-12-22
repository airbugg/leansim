use super::CliResult;
use crossterm::{
    cursor::{Hide, Show},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use leansim_core::{Category, SlimProfile, catalog, profile_file_name};
use std::{
    collections::HashSet,
    io::{self, IsTerminal, Write},
    path::Path,
};

struct Screen;

impl Screen {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()
            .map_err(|e| io::Error::other(format!("enter raw mode: {e}")))?;
        let guard = Self;
        execute!(io::stderr(), EnterAlternateScreen, Hide)?;
        Ok(guard)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stderr(), Show, LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

// Check for termination even when waiting for the rest of an arrow sequence.
fn stdin_ready() -> io::Result<()> {
    let mut fd = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        leansim_apple::simctl::check_cancelled()?;
        // SAFETY: fd is one initialized pollfd and remains live throughout the call.
        match unsafe { libc::poll(&mut fd, 1, 100) } {
            0 => continue,
            -1 if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => continue,
            -1 => return Err(io::Error::last_os_error()),
            _ => return Ok(()),
        }
    }
}
fn next_byte() -> Option<u8> {
    stdin_ready().ok()?;
    let mut b = 0u8;
    // SAFETY: the output buffer holds exactly one byte.
    (unsafe { libc::read(libc::STDIN_FILENO, (&mut b as *mut u8).cast(), 1) } == 1).then_some(b)
}

fn key(next: &mut impl FnMut() -> Option<u8>) -> u8 {
    match next() {
        None => 3,
        Some(27) if next() == Some(b'[') => match next() {
            Some(b'A') => b'k',
            Some(b'B') => b'j',
            Some(b'C') => b'l',
            Some(b'D') => b'h',
            _ => 0,
        },
        Some(k) => k,
    }
}

#[derive(Default)]
struct Selection {
    except: HashSet<&'static str>,
    keep: HashSet<&'static str>,
}

impl Selection {
    fn row(&self, category: Option<&Category>, i: usize) -> String {
        if let Some(c) = category {
            let label = &c.labels[i];
            let mark = if self.keep.contains(label.as_str()) {
                'x'
            } else {
                ' '
            };
            let mut line = match c.service_descriptions.get(label).filter(|s| !s.is_empty()) {
                Some(desc) => format!("[{mark}] {label:44} {desc}"),
                None => format!("[{mark}] {label}"),
            };
            if line.chars().nth(76).is_some() {
                line = line.chars().take(75).chain(['…']).collect();
            }
            return line;
        }
        let c = &catalog().categories[i];
        let name = format!("{:14} {}", c.id, c.name);
        if self.except.contains(c.id.as_str()) {
            return format!("[x] {name}");
        }
        match c
            .labels
            .iter()
            .filter(|l| self.keep.contains(l.as_str()))
            .count()
        {
            0 => format!("[ ] {name}"),
            n => format!("[~] {name}  ({n} kept)"),
        }
    }

    fn checklist(
        &mut self,
        category: Option<&'static Category>,
        visible: usize,
        out: &mut impl Write,
        next: &mut impl FnMut() -> Option<u8>,
    ) -> io::Result<bool> {
        let categories = &catalog().categories;
        let (header, footer, ids) = match category {
            Some(c) => (
                format!("{} — keep individual daemons enabled.\r\nUnchecked daemons in this feature are slimmed.", c.name),
                "↑/↓ move · space keep daemon · a all · n none · ← back · q cancel",
                c.labels.iter().map(String::as_str).collect::<Vec<_>>(),
            ),
            None => (
                "leansim.Features to keep enabled — everything unchecked is slimmed.\r\n[x] whole feature kept · [~] some daemons kept".into(),
                "↑/↓ move · space keep feature · → pick daemons · a all · n none · enter save · q cancel",
                categories.iter().map(|c| c.id.as_str()).collect(),
            ),
        };
        let (mut cursor, mut top) = (0usize, 0usize);
        loop {
            top = top.min(cursor).max((cursor + 1).saturating_sub(visible));
            let end = (top + visible).min(ids.len());
            write!(out, "\x1b[H\x1b[J{header}\r\n")?;
            for i in top..end {
                let pointer = if i == cursor { "❯ " } else { "  " };
                write!(out, "{pointer}{}\r\n", self.row(category, i))?;
            }
            write!(
                out,
                "\r\n{footer}{}{}",
                if top > 0 { " ↑more" } else { "" },
                if end < ids.len() { " ↓more" } else { "" }
            )?;
            out.flush()?;
            let selected = if category.is_some() {
                &mut self.keep
            } else {
                &mut self.except
            };
            match key(next) {
                b'k' => cursor = cursor.saturating_sub(1),
                b'j' => cursor = (cursor + 1).min(ids.len().saturating_sub(1)),
                b'\r' | b'\n' => return Ok(true),
                b'q' | b'Q' | b'h' if category.is_some() => return Ok(true),
                b'q' | b'Q' | 3 => return Ok(false),
                b' ' if !ids.is_empty() => {
                    if !selected.insert(ids[cursor]) {
                        selected.remove(ids[cursor]);
                    }
                }
                b'a' | b'A' => selected.extend(ids.iter().copied()),
                b'n' | b'N' => selected.retain(|id| !ids.contains(id)),
                b'l' if category.is_none() => {
                    let saved = self.checklist(Some(&categories[cursor]), visible, out, next)?;
                    if !saved {
                        return Ok(false);
                    }
                }
                _ => {}
            }
        }
    }
}

fn wizard<G>(
    mut input: impl FnMut(&mut String) -> io::Result<usize>,
    out: &mut impl Write,
    enter: impl FnOnce() -> io::Result<(G, usize)>,
    mut next: impl FnMut() -> Option<u8>,
) -> io::Result<Option<SlimProfile>> {
    writeln!(out, "Create a slim profile.\n")?;
    let mut prompt = |label: &str| -> io::Result<String> {
        write!(out, "{label} (optional): ")?;
        out.flush()?;
        let mut line = String::new();
        input(&mut line)?;
        Ok(line.trim().into())
    };
    let mut profile = SlimProfile {
        name: prompt("Name")?,
        description: prompt("Description")?,
        ..Default::default()
    };
    let (_guard, rows) = enter()?;
    let mut selection = Selection::default();
    if !selection.checklist(None, rows.saturating_sub(4).max(3), out, &mut next)? {
        return Ok(None);
    }
    for c in &catalog().categories {
        if selection.except.contains(c.id.as_str()) {
            profile.except.push(c.id.clone());
        } else {
            profile.keep.extend(
                c.labels
                    .iter()
                    .filter(|l| selection.keep.contains(l.as_str()))
                    .cloned(),
            );
        }
    }
    Ok(Some(profile))
}

pub fn run(args: &[String]) -> CliResult {
    let dest = match args {
        [] => "",
        [path] => path,
        _ => return Err("profile takes an optional output path".into()),
    };
    let dir = Path::new(dest).is_dir();
    if !dir && Path::new(dest).exists() {
        return Err(format!("refusing to overwrite {dest}").into());
    }
    if !io::stdin().is_terminal() {
        return Err("profile is interactive; run it in a terminal".into());
    }
    // Let Screen restore the terminal on hangup too.
    leansim_apple::simctl::handle_hangup()?;
    let enter = || {
        let rows = terminal::window_size()
            .ok()
            .map(|s| s.rows)
            .filter(|&n| n >= 6)
            .unwrap_or(24);
        Ok((Screen::enter()?, rows.into()))
    };
    let mut out = io::stderr().lock();
    let Some(p) = wizard(
        |line| {
            stdin_ready()?;
            io::stdin().read_line(line)
        },
        &mut out,
        enter,
        next_byte,
    )?
    else {
        leansim_apple::simctl::check_interrupted()?;
        writeln!(out, "Cancelled; no profile written.")?;
        return Ok(());
    };
    save(
        &p,
        dest,
        dir,
        &mut io::stdout().lock(),
        &mut out,
        leansim_apple::fs_writes::create_profile,
    )
}

fn save(
    p: &SlimProfile,
    dest: &str,
    dir: bool,
    stdout: &mut impl Write,
    out: &mut impl Write,
    create: impl FnOnce(&Path, &SlimProfile) -> io::Result<()>,
) -> CliResult {
    writeln!(
        out,
        "Keeping {} feature(s) fully enabled and {} individual daemon(s); slimming the rest.",
        p.except.len(),
        p.keep.len()
    )?;
    if dest.is_empty() {
        stdout.write_all(p.to_json().as_bytes())?;
        return Ok(());
    }
    let path = if dir {
        let folder = Path::new(dest);
        folder
            .strip_prefix(".")
            .unwrap_or(folder)
            .join(profile_file_name(&p.name))
    } else {
        dest.into()
    };
    let name = path.display();
    match create(&path, p) {
        Ok(()) => writeln!(
            out,
            "Wrote {name}. Apply it with `leansim on <udid> --profile {name}`."
        )?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir => {
            stdout.write_all(p.to_json().as_bytes())?;
            return Err(format!(
                "{name} already exists; printed the profile above instead of overwriting it"
            )
            .into());
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(format!("refusing to overwrite {name}").into());
        }
        Err(e) => {
            let reason = e
                .to_string()
                .split(" (os error ")
                .next()
                .unwrap()
                .to_lowercase();
            return Err(format!("write {name}: open {name}: {reason}").into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn scripted(keys: &str) -> (Option<SlimProfile>, String) {
        struct Guard<'a>(&'a Cell<bool>);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let restored = Cell::new(false);
        let mut out = vec![];
        let mut keys = keys.bytes();
        let mut lines = &b" ci \n UI test runs \n"[..];
        let profile = wizard(
            |line| std::io::BufRead::read_line(&mut lines, line),
            &mut out,
            || Ok((Guard(&restored), 7)),
            || keys.next(),
        )
        .unwrap();
        assert!(restored.get());
        (profile, String::from_utf8(out).unwrap())
    }

    #[test]
    fn feature_keys_and_round_trip() {
        for (keys, want) in [
            ("\x1b[B \x1b[B \r", vec!["siri", "search"]),
            ("jj k \n", vec!["siri", "search"]),
            ("j \r", vec!["siri"]),
            ("  \r", vec![]),
            ("an\r", vec![]),
            ("\r", vec![]),
            ("zZ \r", vec!["widgets"]),
            ("\x1b[A \r", vec!["widgets"]),
            ("j \x1b[C \x1b[D\r", vec!["siri"]),
        ] {
            let p = scripted(keys).0.unwrap();
            assert_eq!(p.name, "ci");
            assert_eq!(p.description, "UI test runs");
            assert_eq!(p.except, want);
            assert!(p.keep.is_empty());
            let loaded = SlimProfile::parse("p", &p.to_json())
                .unwrap()
                .resolve("p")
                .unwrap();
            assert_eq!(
                loaded.except_categories,
                want.into_iter().map(String::from).collect()
            );
        }
    }

    #[test]
    fn all_in_catalog_order() {
        assert_eq!(
            scripted("A\r").0.unwrap().except,
            catalog()
                .categories
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn daemon_keys_and_scrolling() {
        for keys in ["\x1b[B\x1b[C \x1b[D\r", "jlAN q\r", "jl \r\r", "jl h\r"] {
            let (p, output) = scripted(keys);
            assert_eq!(p.unwrap().keep, ["com.apple.assistant_cdmd"]);
            assert!(output.starts_with("Create a slim profile.\n\nName (optional): Description (optional): \x1b[H\x1b[Jleansim.Features"));
            assert!(output.contains("❯ [~] siri") && output.contains("(1 kept)"));
        }
        let output = scripted("jjjj\r").1;
        assert!(output.ends_with(" ↑more ↓more"));
        assert_eq!(
            scripted("jlalh\r").0.unwrap().keep,
            catalog().categories[1].labels
        );
    }

    #[test]
    fn cancel_and_eof_restore() {
        for keys in ["q", "Q", "", "l\x03", "\x03", "lQq"] {
            assert!(scripted(keys).0.is_none());
        }
    }

    #[test]
    fn directory_name_and_conflict_prints_profile() {
        let p = SlimProfile {
            name: "CI Runs!".into(),
            ..Default::default()
        };
        let mut stdout = vec![];
        let mut stderr = vec![];
        let err = save(
            &p,
            "./profiles",
            true,
            &mut stdout,
            &mut stderr,
            |path, _| {
                assert_eq!(path, Path::new("profiles/ci-runs.json"));
                Err(io::ErrorKind::AlreadyExists.into())
            },
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "profiles/ci-runs.json already exists; printed the profile above instead of overwriting it"
        );
        assert_eq!(stdout, p.to_json().as_bytes());
        stdout.clear();
        save(&p, ".", true, &mut stdout, &mut stderr, |path, _| {
            assert_eq!(path, Path::new("ci-runs.json"));
            Ok(())
        })
        .unwrap();
        assert!(stdout.is_empty());
        assert!(String::from_utf8(stderr).unwrap().ends_with(
            "Wrote ci-runs.json. Apply it with `leansim on <udid> --profile ci-runs.json`.\n"
        ));
    }

    #[test]
    fn profile_redirect_and_collisions() {
        let p = SlimProfile {
            name: "<ci&>\u{2028}\u{2029}".into(),
            ..Default::default()
        };
        let mut stdout = vec![];
        save(
            &p,
            "",
            false,
            &mut stdout,
            &mut io::sink(),
            |_, _| unreachable!(),
        )
        .unwrap();
        assert_eq!(
            stdout,
            b"{\n  \"name\": \"\\u003cci\\u0026\\u003e\\u2028\\u2029\"\n}\n"
        );
        assert_eq!(
            run(&["one".into(), "two".into()]).unwrap_err().to_string(),
            "profile takes an optional output path"
        );
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands/wizard.rs");
        assert!(path.is_file());
        let name = path.display().to_string();
        assert_eq!(
            run(std::slice::from_ref(&name)).unwrap_err().to_string(),
            format!("refusing to overwrite {name}")
        );
    }
}
