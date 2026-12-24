use super::{matching, open_at, relink, replace_from, unlink};
use crate::{Device, Error, Result, disk::dir::Dir};
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, OsStr},
    fs::File,
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path, PathBuf},
};

mod app_database;

/// About 9 MB on iOS 27.2.
const MAX_APP_DATABASE: u64 = 256 << 20;

const GENERATED: &[&str] = &[
    "Library/AppleMediaServices/Engagement/internal/database",
    "Library/Spotlight",
    "Library/chronod/replicator",
    "Library/com.apple.nsurlsessiond",
    "private/var/MobileAsset/AssetsV2/locks",
    "private/var/MobileAsset/AssetsV2/persisted",
    "private/var/db/assetsubscriptiond/history",
    "var/db/diagnostics/Persist",
    "var/db/diagnostics/Special",
];

pub(crate) struct Paths {
    source_dir: Dir,
    target_dir: Dir,
    source: PathBuf,
    target: PathBuf,
    source_logs: PathBuf,
    target_logs: PathBuf,
}

fn protected(name: &OsStr) -> bool {
    #[cfg(test)]
    if name == "job-fixtures" {
        return true;
    }
    super::launch_jobs(name)
}

fn names(dir: &Dir) -> io::Result<Vec<CString>> {
    let mut names = matching(dir, |n| n != b"." && n != b"..")?;
    names.sort_unstable();
    Ok(names)
}

fn stat(dir: &Dir, name: &CStr) -> io::Result<libc::stat> {
    dir.stat(OsStr::from_bytes(name.to_bytes()), true)
}

fn read_link(dir: &Dir, name: &CStr) -> io::Result<PathBuf> {
    let mut buf = [0u8; 4096];
    // SAFETY: name and dir remain live and the buffer is writable for its full length.
    let n = unsafe {
        libc::readlinkat(
            dir.file.as_raw_fd(),
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if n as usize == buf.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(OsStr::from_bytes(&buf[..n as usize]).into())
}

fn descend(dir: &Dir, path: &Path) -> io::Result<Option<Dir>> {
    dir.descendant(path, true)
}

fn reset(data: &Dir, base: &Path, old: &OsStr, new: &OsStr) -> Result<()> {
    let mut stores = vec![];
    for (path, kind) in [
        ("var/db/lsd", "LaunchServices"),
        ("Library/FrontBoard", "FrontBoard"),
    ] {
        let full = base.join(path);
        let Some(dir) = descend(data, Path::new(path)).map_err(|_| {
            Error::Other(format!(
                "cloned {kind} path is not a real directory: {}",
                full.display()
            ))
        })?
        else {
            continue;
        };
        let mut selected_names = vec![];
        for name in names(&dir)? {
            let n = name.to_string_lossy();
            let selected = if kind == "LaunchServices" {
                n.starts_with("com.apple.LaunchServices-") && n.contains(".csstore")
            } else {
                matches!(
                    n.as_ref(),
                    "applicationState.db"
                        | "applicationState.db-shm"
                        | "applicationState.db-wal"
                        | "applicationState.db-journal"
                )
            };
            if !selected {
                continue;
            }
            if stat(&dir, &name)?.st_mode & libc::S_IFMT != libc::S_IFREG {
                return Err(Error::Other(format!(
                    "cloned {kind} store is not a regular file: {}",
                    full.join(n.as_ref()).display()
                )));
            }
            selected_names.push(name);
        }
        stores.push((dir, kind, selected_names));
    }
    for (dir, kind, entries) in stores {
        for name in &entries {
            if kind == "LaunchServices"
                && keep_app_database(&dir, name, &entries, old, new)
                    .map_err(|e| Error::Other(format!("move cloned app database: {e}")))?
            {
                continue;
            }
            unlink(&dir, name, 0)
                .map_err(|e| Error::Other(format!("reset cloned {kind} store: {e}")))?;
        }
    }
    let mut paths: Vec<PathBuf> = GENERATED.iter().map(PathBuf::from).collect();
    let groups = Path::new("Containers/Shared/AppGroup");
    if let Some(dir) = descend(data, groups)? {
        for group in names(&dir)? {
            let part = OsStr::from_bytes(group.to_bytes());
            if protected(part) {
                continue;
            }
            if stat(&dir, &group)?.st_mode & libc::S_IFMT == libc::S_IFDIR {
                paths.push(groups.join(part).join("replicatord"));
            }
        }
    }
    paths.extend([PathBuf::from("Library/Caches"), PathBuf::from("tmp")]);
    for path in paths {
        let full = base.join(&path);
        let transient = path == Path::new("Library/Caches") || path == Path::new("tmp");
        let result = descend(data, &path).and_then(|dir| {
            dir.map_or(Ok(()), |root| {
                super::clear_children(root, &mut 0, protected)
            })
        });
        if let Err(e) = result {
            let what = if transient {
                "transient state".into()
            } else {
                format!("generated path state {}", full.display())
            };
            let reason = if matches!(e.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) {
                format!("refusing to clear non-directory target {}", full.display())
            } else {
                e.to_string()
            };
            return Err(Error::Other(format!("reset cloned {what}: {reason}")));
        }
    }
    Ok(())
}

/// Make the app database name the clone, which saves iOS rebuilding it during the first boot.
/// False, with nothing changed, when that isn't safe: then it has to be deleted.
fn keep_app_database(
    dir: &Dir,
    name: &CStr,
    all: &[CString],
    old: &OsStr,
    new: &OsStr,
) -> io::Result<bool> {
    if all.len() != 1 || !name.to_bytes().ends_with(b".csstore") {
        return Ok(false);
    }
    let mut f = open_at(&dir.file, name, libc::O_RDONLY | libc::O_NONBLOCK)?;
    let meta = f.metadata()?;
    if meta.len() > MAX_APP_DATABASE {
        return Ok(false);
    }
    let mut bytes = vec![];
    f.read_to_end(&mut bytes)?;
    let Some(moved) = app_database::moved(bytes, old.as_bytes(), new.as_bytes()) else {
        return Ok(false);
    };
    replace_from(&dir.file, name, &moved, meta.mode() & 0o777, Some(&f), None)?;
    Ok(true)
}

fn clean(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            _ => result.push(part),
        }
    }
    result
}

fn relative(base: &Path, target: &Path) -> PathBuf {
    let common = base
        .components()
        .zip(target.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut path: PathBuf = base.components().skip(common).map(|_| "..").collect();
    path.extend(target.components().skip(common));
    if path.as_os_str().is_empty() {
        ".".into()
    } else {
        path
    }
}

fn descriptor_path(file: &File) -> io::Result<PathBuf> {
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes a NUL-terminated path of at most PATH_MAX bytes.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let path = CStr::from_bytes_until_nul(&buf).map_err(io::Error::other)?;
    Ok(OsStr::from_bytes(path.to_bytes()).into())
}

fn canonical_prefix(path: &Path) -> io::Result<PathBuf> {
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(mut root) => {
                let rest = path.strip_prefix(ancestor).unwrap();
                if !rest.as_os_str().is_empty() {
                    root.push(rest)
                }
                return Ok(clean(&root));
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

fn suffix(path: &Path, root: &Path) -> Option<PathBuf> {
    let mut parts = path.iter();
    for component in root.iter() {
        if !parts.next()?.eq_ignore_ascii_case(component) {
            return None;
        }
    }
    Some(parts.collect())
}

fn identity(meta: &std::fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

type Links = BTreeMap<(libc::dev_t, libc::ino_t), (u64, u64, PathBuf)>;

impl Paths {
    pub(crate) fn target(&self) -> &Path {
        &self.target
    }
    pub(crate) fn references_source(&self, path: &Path) -> bool {
        self.rebased(path).is_some()
    }

    fn rebased(&self, path: &Path) -> Option<PathBuf> {
        let roots = [
            (&self.source, &self.target),
            (&self.source_logs, &self.target_logs),
        ];
        let mapped = |p: &Path| {
            roots.iter().find_map(|(from, to)| {
                let rest = suffix(p, from)?;
                let mut result = to.to_path_buf();
                if !rest.as_os_str().is_empty() {
                    result.push(rest)
                }
                Some(result)
            })
        };
        if let Some(dest) = mapped(path) {
            return Some(dest);
        }
        let canonical = canonical_prefix(path).ok()?;
        if let Some(dest) = mapped(&canonical) {
            return Some(dest);
        }
        let device = self.source_dir.identity;
        let logs = self.source_logs.metadata().ok().map(|m| identity(&m));
        for ancestor in canonical.ancestors() {
            let Ok(meta) = ancestor.metadata() else {
                continue;
            };
            let id = identity(&meta);
            let root = if id == device {
                &self.target
            } else if Some(id) == logs {
                &self.target_logs
            } else {
                continue;
            };
            return Some(root.join(canonical.strip_prefix(ancestor).ok()?));
        }
        None
    }
    #[cfg(test)]
    pub(crate) fn test_source_paths(&self) -> [PathBuf; 2] {
        [
            self.source.join("data/linked.db"),
            self.source_logs.join("system.log"),
        ]
    }

    pub(crate) fn new(source: &Device, target: &Device) -> Result<Self> {
        // CoreSimulator writes logs under the account's home, whatever HOME says.
        let logs = leansim_host::account_home()
            .ok_or_else(|| {
                Error::Other("locate CoreSimulator logs: cannot determine the account home".into())
            })?
            .join("Library/Logs/CoreSimulator");
        for d in [source, target] {
            if !d.data_path.is_absolute()
                || !d.data_path.ends_with(Path::new(&d.udid).join("data"))
                || d.data_path.iter().any(|c| protected(c) || c == "..")
            {
                return Err(Error::Io(io::ErrorKind::InvalidInput.into()));
            }
        }

        if source.udid.eq_ignore_ascii_case(&target.udid) {
            return Err(Error::Other(
                "clone source and destination UDIDs must be distinct".into(),
            ));
        }
        Ok(Self::from_dirs(
            crate::disk::open_parent(source)?,
            crate::disk::open_parent(target)?,
            &logs,
        )?)
    }
    #[cfg(test)]
    fn pin(source: &Path, target: &Path, logs: &Path) -> io::Result<Self> {
        Self::from_dirs(Dir::open(source)?, Dir::open(target)?, logs)
    }
    fn from_dirs(source_dir: Dir, target_dir: Dir, logs: &Path) -> io::Result<Self> {
        let source = descriptor_path(&source_dir.file)?;
        let target = descriptor_path(&target_dir.file)?;
        if source.parent() != target.parent()
            || source_dir.identity == target_dir.identity
            || source.iter().chain(target.iter()).any(protected)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            source_logs: canonical_prefix(&logs.join(source.file_name().unwrap()))?,
            target_logs: canonical_prefix(&logs.join(target.file_name().unwrap()))?,
            source_dir,
            target_dir,
            source,
            target,
        })
    }
    pub(crate) fn sanitize(&self) -> Result<()> {
        let root = &self.target_dir;
        let data = descend(root, Path::new("data"))?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        reset(
            &data,
            &self.target.join("data"),
            self.source.file_name().unwrap(),
            self.target.file_name().unwrap(),
        )?;
        self.walk(root, Path::new(""), true, &mut Links::new())?;
        self.verify()
    }
    pub(crate) fn verify(&self) -> Result<()> {
        let root = &self.target_dir;
        let mut links = Links::new();
        self.walk(root, Path::new(""), false, &mut links)?;
        for (_, (total, seen, path)) in links {
            if seen < total {
                return Err(Error::Other(format!(
                    "cloned file {} is hard-linked outside the clone",
                    path.display()
                )));
            }
        }
        Ok(())
    }
    fn walk(&self, dir: &Dir, base: &Path, repair: bool, links: &mut Links) -> Result<()> {
        for name in names(dir)? {
            let part = OsStr::from_bytes(name.to_bytes());
            let rel = base.join(part);
            let tmp = rel == Path::new("data/tmp");
            let info = match stat(dir, &name) {
                Err(e) if tmp && e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            let path = self.target.join(&rel);
            let job = rel.iter().any(protected);
            let edit = repair && !job;
            match info.st_mode & libc::S_IFMT {
                libc::S_IFDIR if !tmp => {
                    let child = dir.child(part, &info)?;
                    self.walk(&child, &rel, repair, links)?;
                }
                libc::S_IFLNK => self.link(dir, &name, &path, edit, job)?,
                libc::S_IFREG => {
                    if !repair && info.st_nlink > 1 {
                        let entry = links
                            .entry((info.st_dev, info.st_ino))
                            .or_insert_with(|| (u64::from(info.st_nlink), 0, path.clone()));
                        entry.1 += 1;
                    }
                    if (edit || (!repair && job))
                        && path
                            .extension()
                            .is_some_and(|s| s.eq_ignore_ascii_case("plist"))
                    {
                        self.plist(dir, &name, edit).map_err(|e| {
                            Error::Other(format!(
                                "{} cloned property list {}: {e}",
                                if edit { "rebase" } else { "verify" },
                                path.display()
                            ))
                        })?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
    fn plist(&self, dir: &Dir, name: &CStr, edit: bool) -> io::Result<()> {
        let old = self.source.file_name().unwrap().as_bytes();
        let new = self.target.file_name().unwrap().as_bytes();
        let mut f = open_at(&dir.file, name, libc::O_RDONLY | libc::O_NONBLOCK)?;
        let meta = f.metadata()?;
        if !meta.is_file() || old.len() != new.len() || old.is_empty() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut data = vec![];
        f.read_to_end(&mut data)?;
        let wide = |id: &[u8]| id.iter().flat_map(|&b| [0, b]).collect::<Vec<_>>();
        let mut changed = false;
        for (old, new) in [(old, new), (&wide(old), &wide(new))] {
            let mut offset = 0;
            while let Some(n) = data[offset..]
                .windows(old.len())
                .position(|s| s.eq_ignore_ascii_case(old))
            {
                if !edit {
                    return Err(io::Error::other("still contains the source simulator UDID"));
                }
                offset += n;
                data[offset..offset + old.len()].copy_from_slice(new);
                offset += old.len();
                changed = true;
            }
        }
        if changed {
            replace_from(&dir.file, name, &data, meta.mode() & 0o777, Some(&f), None)?
        }
        Ok(())
    }
    fn link(&self, dir: &Dir, name: &CStr, path: &Path, edit: bool, job: bool) -> Result<()> {
        let target = read_link(dir, name)?;
        let parent = path.parent().unwrap();
        let raw = parent.join(&target);
        let resolved = clean(&raw);
        let mapped = self.rebased(&resolved).or_else(|| {
            canonical_prefix(&raw)
                .ok()
                .filter(|p| p != &resolved)
                .and_then(|p| self.rebased(&p))
        });
        if edit && let Some(mut mapped) = mapped {
            if target.is_relative() {
                mapped = relative(parent, &mapped)
            }
            return relink(&dir.file, name, &mapped).map_err(|e| {
                Error::Other(format!("rebase cloned symlink {}: {e}", path.display()))
            });
        }
        let id = self.source.file_name().unwrap();
        if mapped.is_some()
            || (job
                && target
                    .as_os_str()
                    .as_bytes()
                    .windows(id.len())
                    .any(|w| w.eq_ignore_ascii_case(id.as_bytes())))
            || resolved
                .iter()
                .chain(target.iter())
                .any(|part| part.eq_ignore_ascii_case(id))
        {
            return Err(Error::Other(format!(
                "cloned symlink {} still resolves into the source simulator: {}",
                path.display(),
                target.display()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) use tests::fixture;

#[cfg(test)]
mod tests;
