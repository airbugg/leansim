//! What leansim switched off, noted in the simulator's own folder. iOS keeps the list itself in
//! /private/var/tmp, which a macOS update can empty.

use super::*;

const NAME: &CStr = c"leansim.json";

pub(crate) fn read_slim_record(device: &Dir) -> io::Result<Option<Vec<u8>>> {
    optional(open_at(
        &device.file,
        NAME,
        libc::O_RDONLY | libc::O_NONBLOCK,
    ))?
    .map(read_state)
    .transpose()
}

pub(crate) fn write_slim_record(device: &Dir, bytes: &[u8]) -> io::Result<()> {
    check_size(bytes.len() as u64)?;
    replace_from(&device.file, NAME, bytes, 0o600, None, None)
}

pub(crate) fn remove_slim_record(device: &Dir) -> io::Result<()> {
    unlink_at(device, NAME, 0).map(drop)
}
