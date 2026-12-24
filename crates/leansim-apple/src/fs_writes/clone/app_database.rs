//! The simulator's app database (LaunchServices) stores each app's path, and that path holds
//! the simulator's UDID. iOS throws the file away when the checksum in its header is wrong, and
//! rebuilds it during the next boot. The format is Apple's own and undocumented; the checksum
//! rule was found by Simlock (MIT), in its ADR 0104.
//!
//! iOS 27.2 also rebuilds the file when its "simulator hash" is of another mounted runtime. A
//! restart of the Mac mounts the runtime under a new path, so a source has to run once after
//! that before its clones profit. Never patch that hash: the file's other paths are then old too.

const HEADER: usize = 100;
const CHECKSUM: std::ops::Range<usize> = 6..8;
const LENGTH: std::ops::Range<usize> = 12..16;
const SEED: u32 = 0x6e79_7267;

/// The database with every `old` UDID replaced by `new`, or `None` if its format isn't the
/// known one, it doesn't name `old`, or names it in a way this can't change. The caller then has to delete it.
pub(super) fn moved(mut data: Vec<u8>, old: &[u8], new: &[u8]) -> Option<Vec<u8>> {
    let end = u32::from_le_bytes(data.get(LENGTH)?.try_into().unwrap()) as usize;
    if !data.starts_with(b"bdsl")
        || end < HEADER
        || end > data.len()
        || old.is_empty()
        || old.len() != new.len()
        || data[CHECKSUM] != checksum(&data[HEADER..end])
    {
        return None;
    }
    let mut found = false;
    let mut at = HEADER;
    while let Some(n) = data[at..end]
        .windows(old.len())
        .position(|w| w.eq_ignore_ascii_case(old))
    {
        at += n;
        data[at..at + old.len()].copy_from_slice(new);
        at += old.len();
        found = true;
    }
    // Property lists inside store a string with a non-ASCII character as UTF-16.
    let wide = |order: fn(u8) -> [u8; 2]| old.iter().copied().flat_map(order).collect();
    let rest: [Vec<u8>; 3] = [old.into(), wide(|b| [0, b]), wide(|b| [b, 0])];
    if rest
        .iter()
        .any(|id| data.windows(id.len()).any(|w| w.eq_ignore_ascii_case(id)))
    {
        return None;
    }
    let sum = checksum(&data[HEADER..end]);
    data[CHECKSUM].copy_from_slice(&sum);
    found.then_some(data)
}

/// The low half of a CRC-32. iOS reads 0, 1 and 2 as "no checksum", so those are moved away.
fn checksum(body: &[u8]) -> [u8; 2] {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut bit = 0;
            while bit < 8 {
                c = if c & 1 == 1 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                bit += 1;
            }
            table[i] = c;
            i += 1;
        }
        table
    };
    let crc = !body
        .iter()
        .fold(!SEED, |c, &b| TABLE[(c as u8 ^ b) as usize] ^ (c >> 8));
    let low = crc as u16;
    if low <= 2 { low | 0xe000 } else { low }.to_le_bytes()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const OLD: &[u8] = b"11111111-AAAA-4AAA-8AAA-111111111111";
    const NEW: &[u8] = b"22222222-BBBB-4BBB-8BBB-222222222222";

    /// A database with `body`, whose checksum comes from `sum`, and unused bytes at its end.
    fn file(body: &[u8], sum: [u8; 2]) -> Vec<u8> {
        let mut data = vec![0; HEADER];
        data[..4].copy_from_slice(b"bdsl");
        data[CHECKSUM].copy_from_slice(&sum);
        data[LENGTH].copy_from_slice(&((HEADER + body.len()) as u32).to_le_bytes());
        data.extend(body);
        data.extend(b"unused");
        data
    }
    pub(in super::super) fn database(body: &[u8]) -> Vec<u8> {
        file(body, checksum(body))
    }
    fn path(udid: &[u8]) -> Vec<u8> {
        [b"/Devices/", udid, b"/data/App.app\0"].concat()
    }

    /// Expected values from zlib: `crc32(body, 0x6e797267) & 0xffff`.
    #[test]
    fn checksum_is_zlibs_crc_with_apples_seed() {
        assert_eq!(checksum(b"").to_vec(), 0x7267u16.to_le_bytes());
        assert_eq!(checksum(b"leansim").to_vec(), 0x7ee6u16.to_le_bytes());
        assert_eq!(checksum(&[115, 14, 0, 0]).to_vec(), 0xe000u16.to_le_bytes());
    }

    #[test]
    fn names_the_new_simulator_and_nothing_else_changes() {
        let body = [
            path(OLD),
            b"Other\0".to_vec(),
            path(&OLD.to_ascii_lowercase()),
        ]
        .concat();
        let want = [path(NEW), b"Other\0".to_vec(), path(NEW)].concat();
        assert_eq!(moved(database(&body), OLD, NEW), Some(database(&want)));
    }

    #[test]
    fn refuses_what_it_does_not_know() {
        let good = database(&path(OLD));
        assert!(moved(good.clone(), OLD, NEW).is_some());
        let mut magic = good.clone();
        magic[0] = b'x';
        let past_the_end = [good.clone(), OLD.to_vec()].concat();
        let mut long = good.clone();
        long[LENGTH].copy_from_slice(&(good.len() as u32 + 1).to_le_bytes());
        let mut short = good.clone();
        short[LENGTH].copy_from_slice(&99u32.to_le_bytes());
        let none = file(&path(OLD), [0, 0]);
        let mut changed = good.clone();
        changed[HEADER] ^= 1;
        for bad in [
            magic,
            past_the_end,
            long,
            short,
            none,
            changed,
            good[..50].into(),
            vec![],
        ] {
            assert_eq!(moved(bad, OLD, NEW), None);
        }
        assert_eq!(moved(database(b"no simulator"), OLD, NEW), None);
        for order in [|b: u8| [0, b], |b: u8| [b, 0]] {
            let wide: Vec<u8> = OLD
                .to_ascii_lowercase()
                .into_iter()
                .flat_map(order)
                .collect();
            let body = [path(OLD), wide].concat();
            assert_eq!(moved(database(&body), OLD, NEW), None);
        }
        assert_eq!(moved(good, OLD, &NEW[1..]), None);
    }
}
