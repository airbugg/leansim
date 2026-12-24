use super::{Operation, Report};
use crate::{Device, disk::dir::Dir, measure::dyld::first_root};
use std::{io::Read, os::unix::ffi::OsStrExt, path::Path};

const MAX: u64 = 256 << 20;

impl super::Pools<'_> {
    /// Say so if clones have to rebuild their app database, which slows down their first use.
    /// It names every system app by the path where macOS mounted the runtime. A restart of the
    /// Mac changes that path, and iOS then refuses the file.
    pub(super) fn check_app_database(&self, golden: &Device, report: Report) -> bool {
        let outdated = app_database(&golden.data_path)
            .zip(runtime_root(&self.operation(), golden))
            .is_some_and(|(data, root)| !data.windows(root.len()).any(|w| w == root));
        if outdated {
            report(&format!(
                "New clones will be slow at first: the app database of {} is from before the Mac's last restart, so iOS rebuilds it in each clone. To avoid that, run `leansim boot {0}`, wait 30 seconds and shut it down.",
                golden.udid
            ));
        }
        outdated
    }
}

fn app_database(data: &Path) -> Option<Vec<u8>> {
    let dir = Dir::open(data)
        .ok()?
        .descendant(Path::new("var/db/lsd"), false)
        .ok()??;
    let names = dir.names().ok()?;
    let mut stores = names
        .iter()
        .filter_map(|n| n.to_str())
        .filter(|n| n.starts_with("com.apple.LaunchServices-") && n.ends_with(".csstore"));
    let file = dir.regular_file(stores.next()?).ok()?;
    if stores.next().is_some() || file.metadata().ok()?.len() > MAX {
        return None;
    }
    let mut bytes = vec![];
    file.take(MAX).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn runtime_root(op: &Operation<'_>, golden: &Device) -> Option<Vec<u8>> {
    let args = ["list", "runtimes", "-j"];
    let list = op
        .runner
        .run(golden.set_token(), &args, op.timeouts.spawn)
        .ok()?;
    let root = first_root(&list, &golden.runtime_id)?;
    Some(root.as_os_str().as_bytes().to_vec())
}
