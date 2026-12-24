pub use leansim_host::proc::*;
use std::io;

fn log_id(path: &std::path::Path) -> Option<&str> {
    let id = path
        .to_str()?
        .strip_prefix("/private/var/tmp/com.apple.CoreSimulator.SimDevice.")?
        .strip_suffix("/launchd.log")?;
    crate::device::valid_udid(id).then_some(id)
}

pub fn launchd_id(pid: Pid) -> io::Result<String> {
    let mut found = None;
    for fd in records(pid)? {
        crate::simctl::check_cancelled()?;
        if fd.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
            continue;
        }
        match vnode(pid, fd.proc_fd) {
            Ok((v, true)) => {
                let path = vnode_path(&v);
                if let Some(id) = log_id(&path) {
                    let id = id.to_ascii_uppercase();
                    if found.as_ref().is_some_and(|prev| prev != &id) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "ambiguous launchd_sim log descriptors",
                        ));
                    }
                    found = Some(id);
                }
            }
            Ok(_) => (),
            Err(e) if matches!(e.raw_os_error(), Some(libc::EBADF | libc::ENOENT)) => continue,
            Err(e) => return Err(e),
        }
    }
    found.ok_or_else(|| io::Error::other("missing launchd_sim log descriptor"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launchd_log_requires_an_exact_device_path() {
        let id = "01234567-89AB-CDEF-0123-456789ABCDEF";
        let path = format!("/private/var/tmp/com.apple.CoreSimulator.SimDevice.{id}/launchd.log");
        assert_eq!(log_id(path.as_ref()), Some(id));
        for bad in [
            path.replace(id, "all"),
            path.replace("/private", ""),
            path.replace(id, &format!("{id}/extra")),
            format!("{path}.1"),
            format!("{path}/"),
            format!("/x{path}"),
        ] {
            assert_eq!(log_id(bad.as_ref()), None);
        }
    }

    #[test]
    fn vnode_reports_the_open_file_and_write_access() {
        use std::os::fd::AsRawFd;
        let temp = crate::fs_writes::fixtures::Temp::new();
        let file = temp.write("descriptor", "data");
        let pid = std::process::id() as Pid;
        for write in [false, true] {
            let held = std::fs::File::options()
                .read(true)
                .write(write)
                .open(&file)
                .unwrap();
            let fd = held.as_raw_fd();
            assert!(records(pid).unwrap().iter().any(|f| f.proc_fd == fd));
            let (v, writable) = vnode(pid, fd).unwrap();
            assert_eq!(vnode_path(&v), file);
            assert_eq!(writable, write);
        }
    }
}
