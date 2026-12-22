use super::*;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

pub fn clear_directory_contents(data: &Dir, path: &Path, identity: (u64, u64)) -> io::Result<()> {
    clear(data, path, identity, &mut 0)
}

pub struct Temp(pub PathBuf);

impl Temp {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "leansim-disk-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        clear_children(Dir::open(&self.0).unwrap(), &mut 0, |_| false).unwrap();
        fs::remove_dir(&self.0).unwrap();
    }
}

pub fn deep_tree(root: &Path, depth: usize) {
    mkdir(root);
    let mut dir = Dir::open(root).unwrap();
    for i in 0..depth {
        let name = if i == depth / 2 { "Caches" } else { "d" };
        let c = component(name.as_ref()).unwrap();
        // SAFETY: a single valid name and the held descriptor of our temporary tree.
        if unsafe { libc::mkdirat(dir.file.as_raw_fd(), c.as_ptr(), 0o700) } != 0 {
            panic!("mkdirat at depth {i}: {}", io::Error::last_os_error());
        }
        let stat = dir.stat(name.as_ref(), true).unwrap();
        dir = dir.child(name.as_ref(), &stat).unwrap();
    }
}
pub fn mkdir(path: &Path) {
    fs::create_dir_all(path).unwrap();
}
pub fn state(device: &Path, id: &str, state: u32) {
    fs::write(device.join("device.plist"),format!(r#"<plist version="1.0"><dict><key>UDID</key><string>{id}</string><key>state</key><integer>{state}</integer></dict></plist>"#)).unwrap();
}
pub fn write(path: &Path, kib: usize) {
    mkdir(path.parent().unwrap());
    fs::write(path, vec![42; kib * 1024]).unwrap();
}
pub fn link(source: &Path, path: &Path) {
    mkdir(path.parent().unwrap());
    symlink(source, path).unwrap();
}
pub fn move_aside(path: &Path) {
    fs::rename(path, path.with_extension("moved")).unwrap();
}
pub fn swap(path: &Path, outside: &Path) {
    move_aside(path);
    link(outside, path);
}
pub fn hard_link(source: &Path, path: &Path) {
    mkdir(path.parent().unwrap());
    fs::hard_link(source, path).unwrap();
}
pub fn sparse(path: &Path) {
    fs::File::create(path).unwrap().set_len(1 << 30).unwrap();
}
pub fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
