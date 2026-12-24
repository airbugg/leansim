//! Only this module can construct a slimming request. Never interpolate a
//! raw setting, package list entry, CLI argument or guest diagnostic.
use super::{CATEGORIES, Category, Entries, Journal, Name, catalog, journal};
use crate::adb::{MAX_SERVICE, Result};

pub(crate) struct Request {
    service: String,
    nonce: String,
    tags: Vec<String>,
}

fn nonce() -> Result<String> {
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    compile_error!("Android shell markers require an OS randomness source");

    let mut bytes = [0u8; 8];
    #[cfg(target_os = "macos")]
    // SAFETY: the buffer is writable for exactly bytes.len() bytes.
    unsafe {
        libc::arc4random_buf(bytes.as_mut_ptr().cast(), bytes.len());
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: the buffer is writable for exactly bytes.len() bytes.
        let n = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
        if n != bytes.len() as isize {
            return Err("cannot get randomness for Android shell markers");
        }
    }
    Ok(format!("{:016x}", u64::from_ne_bytes(bytes)))
}

impl Request {
    fn new() -> Result<Self> {
        Ok(Self {
            service: "shell:".into(),
            nonce: nonce()?,
            tags: Vec::new(),
        })
    }

    pub(crate) fn service(&self) -> &str {
        &self.service
    }

    // Leave the request untouched if this command needs a new batch.
    fn push(&mut self, tag: &str, command: &str) -> bool {
        let separator = if self.tags.is_empty() { "" } else { "; " };
        let tag = format!("{}_{tag}", self.nonce);
        let framed = format!("{separator}{command}; s=$?; echo; echo __LS_{tag}:$s");
        if self.service.len() + framed.len() > MAX_SERVICE {
            return false;
        }
        self.service.push_str(&framed);
        self.tags.push(tag);
        true
    }
}

fn shell(commands: &[(&str, &str)]) -> Result<Request> {
    let mut request = Request::new()?;
    for &(tag, command) in commands {
        if !request.push(tag, command) {
            return Err("adb request too long");
        }
    }
    Ok(request)
}

pub(super) fn list() -> Result<Request> {
    shell(&[
        ("D", "pm list packages -s -d --user 0"),
        ("E", "pm list packages -s -e --user 0"),
    ])
}

fn target(categories: &[Category], name: &str) -> Result<&'static str> {
    catalog::checked(categories, name).ok_or("unsafe Android package target")
}

pub(super) struct Batch<T> {
    pub request: Request,
    pub entries: Vec<(Name, T)>,
}

fn batches<I, T>(
    prefix: char,
    limit: usize,
    packages: impl IntoIterator<Item = (Name, I)>,
    command: impl Fn(Name, I) -> Result<(String, T)>,
) -> Result<Vec<Batch<T>>> {
    let mut batches: Vec<Batch<T>> = Vec::new();
    for (i, (name, value)) in packages.into_iter().enumerate() {
        let name = target(CATEGORIES, name)?;
        let (cmd, data) = command(name, value)?;
        let tag = format!("{prefix}{i}");
        if let Some(batch) = batches.last_mut()
            && batch.entries.len() < limit
            && batch.request.push(&tag, &cmd)
        {
            batch.entries.push((name, data));
        } else {
            batches.push(Batch {
                request: shell(&[(&tag, &cmd)])?,
                entries: vec![(name, data)],
            });
        }
    }
    Ok(batches)
}

pub(super) fn dumps(packages: impl IntoIterator<Item = (Name, bool)>) -> Result<Vec<Batch<bool>>> {
    // At ~64 KiB per dump, 16 leave ample headroom under the 4 MiB output cap.
    batches('P', 16, packages, |name, enabled| {
        Ok((format!("dumpsys package {name}"), enabled))
    })
}

pub(super) fn changes(changes: &Entries) -> Result<Vec<Batch<String>>> {
    let packages = changes.iter().map(|(&name, &value)| (name, value));
    // Successful changes return just one line per package.
    batches('C', 64, packages, |name, value| {
        let (command, label) = match value {
            0 => ("default-state", "default"),
            1 => ("enable", "enabled"),
            3 => ("disable-user", "disabled-user"),
            _ => return Err("invalid package override"),
        };
        let cmd = format!("pm {command} --user 0 {name}");
        Ok((cmd, format!("Package {name} new state: {label}\n")))
    })
}

pub(super) fn flush() -> Result<Request> {
    shell(&[
        ("S", "sleep 11"),
        ("F", "pm wait-for-background-handler --timeout 30000"),
    ])
}

pub(super) fn persist() -> Result<Request> {
    shell(&[("W", "sleep 3"), ("Y", "sync")])
}

pub(super) fn get() -> Result<Request> {
    shell(&[("G", "settings get global leansim_slim")])
}

pub(super) fn delete() -> Result<Request> {
    shell(&[("X", "settings delete global leansim_slim")])
}

pub(super) fn get_prepared() -> Result<Request> {
    shell(&[("G", "settings get global leansim_prepared")])
}

pub(super) fn delete_prepared() -> Result<Request> {
    shell(&[("X", "settings delete global leansim_prepared")])
}

pub(super) fn prepared_value(count: usize) -> String {
    format!("v1:{count}")
}

pub(super) fn put_prepared(count: usize) -> Result<Request> {
    let value = prepared_value(count);
    let body = format!("settings put global leansim_prepared {value}");
    shell(&[("W", &body)])
}

pub(super) fn put(journal: &Journal) -> Result<(Request, String)> {
    put_in(CATEGORIES, journal)
}

fn put_in(categories: &[Category], journal: &Journal) -> Result<(Request, String)> {
    if journal.originals.is_empty() {
        return Err("empty leansim_slim journal");
    }
    let mut value = format!("v2:{}:", journal.state.as_str());
    for (i, (&name, &original)) in journal.originals.iter().enumerate() {
        if i != 0 {
            value.push(',');
        }
        value.push_str(target(categories, name)?);
        value.push('=');
        value.push(match original {
            0 => '0',
            1 => '1',
            _ => return Err("invalid original override"),
        });
    }
    journal::check_size(&value)?;
    let body = format!("settings put global leansim_slim {value}");
    let req = shell(&[("W", &body)])?;
    Ok((req, value))
}

impl Request {
    // shell: merges stdout and stderr. A nonzero exit belongs to one command,
    // but a framing error makes every command boundary in the batch suspect.
    pub(super) fn replies<'a>(&self, mut out: &'a str) -> Option<Vec<Option<&'a str>>> {
        let mut blocks = Vec::with_capacity(self.tags.len());
        for tag in &self.tags {
            let (body, rest) = out.split_once("__LS_")?;
            let body = body.strip_suffix('\n')?;
            let (marker, rest) = rest.split_once('\n')?;
            let status = marker.strip_prefix(tag)?.strip_prefix(':')?;
            let code = status.parse::<u8>().ok()?;
            if status != code.to_string() {
                return None;
            }
            blocks.push((code == 0).then_some(body));
            out = rest;
        }
        out.is_empty().then_some(blocks)
    }

    // Reads, journal updates and the flush require every block to succeed.
    pub(super) fn frames<'a>(&self, out: &'a str) -> Result<Vec<&'a str>> {
        self.replies(out)
            .and_then(|blocks| blocks.into_iter().collect())
            .ok_or("invalid or unsuccessful Android shell marker")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slim::Phase;

    const PKG: &str = "com.android.music";
    const OTHER: &str = "com.android.stk";

    fn service(request: &Request) -> String {
        assert_eq!(request.nonce.len(), 16);
        assert!(request.nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        request.service().replace(&request.nonce, "NONCE")
    }

    #[test]
    fn framed_services() {
        assert_eq!(
            service(&list().unwrap()),
            "shell:pm list packages -s -d --user 0; s=$?; echo; echo __LS_NONCE_D:$s; \
             pm list packages -s -e --user 0; s=$?; echo; echo __LS_NONCE_E:$s"
        );
        let read = dumps([(PKG, true), (OTHER, false)]).unwrap();
        assert_eq!(
            service(&read[0].request),
            "shell:dumpsys package com.android.music; s=$?; echo; echo __LS_NONCE_P0:$s; \
             dumpsys package com.android.stk; s=$?; echo; echo __LS_NONCE_P1:$s"
        );
        let disable = changes(&Entries::from([(PKG, 3)])).unwrap();
        assert_eq!(
            service(&disable[0].request),
            "shell:pm disable-user --user 0 com.android.music; s=$?; echo; echo __LS_NONCE_C0:$s"
        );
        let restore = changes(&Entries::from([(PKG, 0), (OTHER, 1)])).unwrap();
        assert_eq!(
            service(&restore[0].request),
            "shell:pm default-state --user 0 com.android.music; s=$?; echo; echo __LS_NONCE_C0:$s; \
             pm enable --user 0 com.android.stk; s=$?; echo; echo __LS_NONCE_C1:$s"
        );
        assert_eq!(
            service(&flush().unwrap()),
            "shell:sleep 11; s=$?; echo; echo __LS_NONCE_S:$s; \
             pm wait-for-background-handler --timeout 30000; s=$?; echo; echo __LS_NONCE_F:$s"
        );
        assert_eq!(
            service(&persist().unwrap()),
            "shell:sleep 3; s=$?; echo; echo __LS_NONCE_W:$s; sync; s=$?; echo; echo __LS_NONCE_Y:$s"
        );
        assert_eq!(
            service(&get().unwrap()),
            "shell:settings get global leansim_slim; s=$?; echo; echo __LS_NONCE_G:$s"
        );
        assert_eq!(
            service(&delete().unwrap()),
            "shell:settings delete global leansim_slim; s=$?; echo; echo __LS_NONCE_X:$s"
        );
        assert_eq!(
            service(&get_prepared().unwrap()),
            "shell:settings get global leansim_prepared; s=$?; echo; echo __LS_NONCE_G:$s"
        );
        assert_eq!(
            service(&delete_prepared().unwrap()),
            "shell:settings delete global leansim_prepared; s=$?; echo; echo __LS_NONCE_X:$s"
        );
        assert_eq!(
            service(&put_prepared(12).unwrap()),
            "shell:settings put global leansim_prepared v1:12; s=$?; echo; echo __LS_NONCE_W:$s"
        );
        let j = Journal {
            state: Phase::Applying,
            originals: Entries::from([(PKG, 0)]),
        };
        assert_eq!(
            service(&put(&j).unwrap().0),
            "shell:settings put global leansim_slim v2:applying:com.android.music=0; \
             s=$?; echo; echo __LS_NONCE_W:$s"
        );
    }

    #[test]
    fn revalidate_even_injected_catalog_and_journal_entries() {
        let invalid = Category {
            name: "bad",
            default: true,
            warning: None,
            packages: &[
                "single",
                "com.bad;id",
                "com.é",
                "com._bad",
                "com.2bad",
                "a..b",
                ".a",
                "a.",
                "com.android.providers.contacts",
                "com.google.android.inputmethod.latin",
                "com.android.launcher3",
                "com.google.android.bluetooth",
                "com.google.android.sdksandbox",
                "com.android.sdksandbox",
                "com.google.android.trichromelibrary",
                "com.google.android.trichromelibrary_123",
                "com.google.android.webview",
                "com.google.android.webview.beta",
                "com.google.android.providers.calendar",
                "com.android.networkstack",
                "com.android.networkstack.tethering",
                "com.google.android.networkstack",
                "com.google.android.networkstack.permissionconfig",
                "com.android.connectivity.resources",
                "com.google.android.connectivity.resources",
                "com.android.wifi.resources",
                "com.google.android.wifi.resources",
                "com.android.ext.services",
                "com.google.android.ext.services",
                "com.android.ext.shared",
                "com.google.android.ext.shared",
                "com.android.modulemetadata",
                "com.google.android.modulemetadata",
                "com.android.server.telecom",
                "com.android.location.fused",
                "com.android.inputdevices",
                "com.android.intentresolver",
                "com.android.externalstorage",
                "com.android.documentsui",
                "com.google.android.documentsui",
                "com.android.photopicker",
                "com.google.android.photopicker",
                "com.android.keychain",
                "com.android.certinstaller",
                "com.android.proxyhandler",
                "com.android.localtransport",
                "com.android.fallback",
            ],
        };
        let injected = &[invalid];
        for &name in injected[0].packages {
            let j = Journal {
                state: Phase::Applied,
                originals: Entries::from([(name, 0)]),
            };
            assert!(put_in(injected, &j).is_err());
            assert!(dumps([(PKG, true), (name, false)]).is_err());
            assert!(changes(&Entries::from([(name, 3)])).is_err());
        }
        assert!(dumps([("valid.unknown", true)]).is_err());
        assert!(changes(&Entries::from([("valid.unknown", 0)])).is_err());
        assert!(changes(&Entries::from([(PKG, 2)])).is_err());
        assert!(dumps([("com.android.DeviceAsWebcam", true)]).is_ok());
    }

    #[test]
    fn split_before_the_service_limit_including_prefix_and_separator() {
        let overhead = shell(&[("P0", "")]).unwrap().service().len();
        let max = MAX_SERVICE - overhead;
        assert!(shell(&[("P0", &"x".repeat(max))]).is_ok());
        assert!(shell(&[("P0", &"x".repeat(max + 1))]).is_err());

        let packages = [(PKG, ()), (OTHER, ())];
        let overhead = shell(&[("P0", ""), ("P1", "")]).unwrap().service().len();
        let len = (MAX_SERVICE - overhead) / 2 + 1;
        let long = |_, ()| Ok(("x".repeat(len), ()));
        let split = batches('P', 16, packages, long).unwrap();
        assert_eq!(split.len(), 2);
        assert!(service(&split[0].request).ends_with("__LS_NONCE_P0:$s"));
        assert!(service(&split[1].request).ends_with("__LS_NONCE_P1:$s"));
        assert_ne!(split[0].request.nonce, split[1].request.nonce);
    }

    #[test]
    fn require_every_marker_in_order_and_complete() {
        let req = list().unwrap();
        let d = format!("__LS_{}_D:0\n", req.nonce);
        let e = format!("__LS_{}_E:0\n", req.nonce);
        let good = format!("a\n\n{d}b\n{e}");
        assert_eq!(req.frames(&good).unwrap(), ["a\n", "b"]);
        assert!(list().unwrap().frames(&good).is_err());
        for bad in [
            String::new(),
            format!("\n{d}"),
            format!("\n{d}\n{}", e.trim_end()),
            format!("\n{d}\n{d}\n{e}"),
            format!("\n{e}\n{d}"),
            format!("package:partial{d}\n{e}"),
            format!("\n{d}partial{e}"),
            format!("\n{d}\n__LS_unknown:0\n\n{e}"),
            format!("\n{d}\n{e}extra"),
            format!("\n{d}\n{e}\n"),
        ] {
            assert!(req.replies(&bad).is_none());
        }
    }

    #[test]
    fn only_a_well_framed_nonzero_status_is_local() {
        let req = shell(&[("C0", "a"), ("C1", "b"), ("C2", "c")]).unwrap();
        let n = &req.nonce;
        let reply = |middle: &str| format!("a\n\n__LS_{n}_C0:0\n{middle}c\n\n__LS_{n}_C2:0\n");
        let out = reply(&format!("b\n\n__LS_{n}_C1:1\n"));
        let replies = req.replies(&out).unwrap();
        assert_eq!(replies, [Some("a\n"), None, Some("c\n")]);
        assert!(req.frames(&out).is_err());
        for middle in [
            format!("b\n\n__LS_{n}_C1:?\n"),
            format!("b__LS_{n}_C1:0\n"),
            "b\n".into(),
            String::new(),
        ] {
            assert!(req.replies(&reply(&middle)).is_none());
        }
    }
}
