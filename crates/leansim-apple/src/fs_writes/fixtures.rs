use super::*;
pub struct Temp(pub PathBuf);
// Searchable for the stat-only collision check, unreadable for enumeration.
pub struct Excluded(Temp);
impl Excluded {
    const MARKER: &str = "BBBBBBBB-BBBB-BBBB-BBBB-BBBBBBBBBBBB/data/marker";
    pub fn pool(path: &Path) -> (Self, crate::DeviceSets) {
        let outside = Temp::new();
        let roots = ["default", "testing"].map(|name| {
            outside.write(&format!("{name}/{}", Self::MARKER), "unchanged");
            outside.mode(&format!("{name}/BBBBBBBB-BBBB-BBBB-BBBB-BBBBBBBBBBBB"), 0);
            outside.mode(name, 0o100);
            outside.0.join(name)
        });
        let sets = crate::DeviceSets::only_at(vec![path.display().to_string()], roots).unwrap();
        (Self(outside), sets)
    }
}
impl Drop for Excluded {
    fn drop(&mut self) {
        for name in ["default", "testing"] {
            self.0.mode(name, 0o700);
            self.0.mode(
                &format!("{name}/BBBBBBBB-BBBB-BBBB-BBBB-BBBBBBBBBBBB"),
                0o700,
            );
            assert_eq!(
                fs::read(self.0.0.join(name).join(Self::MARKER)).unwrap(),
                b"unchanged"
            );
        }
    }
}

impl Temp {
    pub fn new() -> Self {
        static ID: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "leansim-test-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
    pub fn write(&self, name: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    pub fn mode(&self, name: &str, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(self.0.join(name), fs::Permissions::from_mode(mode)).unwrap();
    }

    pub fn symlink(&self, name: &str, target: &Path) {
        std::os::unix::fs::symlink(target, self.0.join(name)).unwrap();
    }
    pub fn move_aside(&self, path: &Path) {
        assert!(path.starts_with(&self.0));
        fs::rename(path, self.0.join("obstruction")).unwrap();
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap()
    }
}
pub fn seed(path: &Path, data: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
#[cfg(target_os = "macos")]
pub fn fixture_xattr(path: &Path, set: bool) -> Vec<u8> {
    let f = File::open(path).unwrap();
    let attr = c"user.leansim-test";
    let mut buf = [0u8; 16];
    let value = b"fixture";
    if set {
        // SAFETY: valid descriptor and C name, value has exactly the supplied size.
        assert_eq!(
            unsafe {
                libc::fsetxattr(
                    f.as_raw_fd(),
                    attr.as_ptr(),
                    value.as_ptr().cast(),
                    value.len(),
                    0,
                    0,
                )
            },
            0
        );
    }
    // SAFETY: valid descriptor and C name, buf is writable up to its length.
    let n = unsafe {
        libc::fgetxattr(
            f.as_raw_fd(),
            attr.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            0,
            0,
        )
    };
    buf[..n.max(0) as usize].to_vec()
}

pub fn hard_link(path: &Path, target: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::hard_link(target, path).unwrap();
}
pub fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
pub fn link(path: &Path, target: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, path).unwrap()
}
#[test]
fn cache_replaces_entry_without_following_symlinks() {
    let temp = Temp::new();
    let target = temp.write("original", "keep");
    temp.symlink("cache", &target);
    let path = temp.0.join("cache");
    write_cache(&path, b"new").unwrap();
    assert_eq!(fs::read(target).unwrap(), b"keep");
    assert_eq!(fs::read(path).unwrap(), b"new");
    temp.symlink("link", &temp.0);
    assert!(write_cache(&temp.0.join("link/cache"), b"bad").is_err());
}
