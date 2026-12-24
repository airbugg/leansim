//! A closed set of adb smart-socket requests. Never invoke an SDK tool.
use leansim_host::cancel;
use serde::Serialize;
use std::{
    env,
    io::{self, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream},
    os::fd::AsRawFd,
    time::{Duration, Instant},
};

pub(crate) type Result<T> = std::result::Result<T, &'static str>;
const BAD_ADDRESS: &str = "unsupported adb server address (expected loopback TCP)";
const NO_SERVER: &str = "no responsive adb server on the configured loopback port";
const INVALID: &str = "invalid adb server response";
const DEADLINE: &str = "adb deadline exceeded";
pub(crate) const MAX_SERVICE: usize = u16::MAX as usize;
const CAP: usize = 4 * 1024 * 1024;
pub(crate) const LIMIT: Duration = Duration::from_secs(8);

fn setting(key: &str) -> Result<Option<String>> {
    env::var_os(key)
        .filter(|s| !s.is_empty())
        .map(|s| s.into_string().map_err(|_| BAD_ADDRESS))
        .transpose()
}

pub(crate) fn endpoint(
    socket: Option<&str>,
    host: Option<&str>,
    port: Option<&str>,
) -> Result<SocketAddr> {
    let (host, port) = if let Some(spec) = socket.filter(|s| !s.is_empty()) {
        let spec = spec.strip_prefix("tcp:").ok_or(BAD_ADDRESS)?;
        spec.rsplit_once(':').unwrap_or(("127.0.0.1", spec))
    } else {
        (
            host.filter(|s| !s.is_empty()).unwrap_or("127.0.0.1"),
            port.filter(|s| !s.is_empty()).unwrap_or("5037"),
        )
    };
    let host = match host {
        "localhost" => "127.0.0.1",
        "[::1]" => "::1",
        other => other,
    };
    let ip = host.parse::<IpAddr>().map_err(|_| BAD_ADDRESS)?;
    let port = port.parse::<u16>().map_err(|_| BAD_ADDRESS)?;
    if !ip.is_loopback() || port == 0 {
        return Err(BAD_ADDRESS);
    }
    Ok(SocketAddr::new(ip, port))
}

pub(crate) fn configured() -> Result<SocketAddr> {
    if let Some(socket) = setting("ADB_SERVER_SOCKET")? {
        return endpoint(Some(&socket), None, None);
    }
    endpoint(
        None,
        setting("ANDROID_ADB_SERVER_ADDRESS")?.as_deref(),
        setting("ANDROID_ADB_SERVER_PORT")?.as_deref(),
    )
}

pub(crate) trait Stream: Read + Write + AsRawFd {
    fn nonblocking(&self) -> io::Result<()>;
}
impl Stream for TcpStream {
    fn nonblocking(&self) -> io::Result<()> {
        self.set_nonblocking(true)
    }
}

fn remaining(end: Instant) -> Result<Duration> {
    cancel::check_cancelled().map_err(|_| "adb interrupted")?;
    end.checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(DEADLINE)
}

struct Connection<S> {
    stream: S,
    end: Instant,
}
impl<S: Stream> Connection<S> {
    // Darwin may reject SO_RCVTIMEO after a peer has closed with bytes
    // still buffered. Poll only when a nonblocking operation needs to wait.
    fn transfer(
        &mut self,
        events: i16,
        mut op: impl FnMut(&mut S) -> io::Result<usize>,
    ) -> Result<usize> {
        loop {
            remaining(self.end)?;
            match op(&mut self.stream) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(_) => return Err("adb connection failed"),
            }
            let wait = remaining(self.end)?.as_millis().clamp(1, 50) as i32;
            let mut fd = libc::pollfd {
                fd: self.stream.as_raw_fd(),
                events,
                revents: 0,
            };
            // SAFETY: one initialized pollfd for a stream live through the call.
            if unsafe { libc::poll(&mut fd, 1, wait) } < 0
                && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
            {
                return Err("adb socket poll failed");
            }
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.transfer(libc::POLLIN, |s| s.read(buf))
    }

    fn exact(&mut self, mut buf: &mut [u8]) -> Result<()> {
        while !buf.is_empty() {
            let n = self.read(buf)?;
            if n == 0 {
                return Err("adb connection closed early");
            }
            buf = &mut buf[n..];
        }
        Ok(())
    }

    fn send(&mut self, service: &str) -> Result<()> {
        if service.len() > MAX_SERVICE {
            return Err("adb request too long");
        }
        let frame = format!("{:04x}{service}", service.len());
        let mut bytes = frame.as_bytes();
        while !bytes.is_empty() {
            let n = self.transfer(libc::POLLOUT, |s| s.write(bytes))?;
            if n == 0 {
                return Err("adb connection closed during request");
            }
            bytes = &bytes[n..];
        }
        let mut status = [0; 4];
        self.exact(&mut status)?;
        match &status {
            b"OKAY" => Ok(()),
            b"FAIL" => Err("adb server rejected request"),
            _ => Err(INVALID),
        }
    }

    fn query(mut self, service: &str) -> Result<Vec<u8>> {
        self.send(service)?;
        let mut length = [0; 4];
        self.exact(&mut length)?;
        let mut body = vec![0; usize::from(hex(&length)?)];
        self.exact(&mut body)?;
        Ok(body)
    }

    fn output(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut buf = [0; 16384];
        loop {
            let n = self.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if out.len() + n > CAP {
                return Err("adb output limit exceeded");
            }
            out.extend_from_slice(&buf[..n]);
        }
        Ok(out)
    }
}

fn hex(bytes: &[u8]) -> Result<u16> {
    if bytes.len() != 4 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err(INVALID);
    }
    u16::from_str_radix(std::str::from_utf8(bytes).map_err(|_| INVALID)?, 16).map_err(|_| INVALID)
}

fn transport(body: &[u8], serial: &str) -> Result<u64> {
    let error = "adb emulator transport absent, offline, USB or ambiguous";
    let list = std::str::from_utf8(body).map_err(|_| error)?;
    let mut found = None;
    let mut ids = std::collections::HashSet::new();
    for row in list.lines() {
        let mut fields = row.split_ascii_whitespace();
        let selected = fields.next() == Some(serial);
        let online = fields.next() == Some("device");
        let mut id = None;
        for field in fields {
            if selected && field.starts_with("usb:") {
                return Err(error);
            }
            if let Some(raw) = field.strip_prefix("transport_id:") {
                let value = raw.parse::<u64>().map_err(|_| error)?;
                if !raw.bytes().all(|c| c.is_ascii_digit())
                    || value == 0
                    || !ids.insert(value)
                    || id.replace(value).is_some()
                {
                    return Err(error);
                }
            }
        }
        if selected && (!online || found.replace(id.ok_or(error)?).is_some()) {
            return Err(error);
        }
    }
    found.ok_or(error)
}

#[derive(Debug, Serialize)]
pub struct Guest {
    pub total_kib: u64,
    pub free_kib: Option<u64>,
    pub used_kib: Option<u64>,
    pub lost_kib: Option<i64>,
}

fn meminfo(out: &str) -> Result<Guest> {
    let kib = |key: &str| {
        let s = out
            .lines()
            .find_map(|line| line.trim_start().strip_prefix(key))?;
        let raw = s.split_whitespace().next()?.strip_suffix('K')?;
        Some(raw.replace(',', ""))
    };
    let unsigned = |key| kib(key)?.parse::<u64>().ok();
    Ok(Guest {
        total_kib: unsigned("Total RAM:").ok_or("missing guest RAM total")?,
        free_kib: unsigned("Free RAM:"),
        used_kib: unsigned("Used RAM:"),
        lost_kib: kib("Lost RAM:").and_then(|s| s.parse().ok()),
    })
}

pub(crate) fn guest<S: Stream>(
    addr: SocketAddr,
    serial: &str,
    version: &mut Option<u16>,
    connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
    current: impl FnMut() -> bool,
) -> Result<Guest> {
    read_guest(
        addr,
        serial,
        version,
        connect,
        current,
        Instant::now() + LIMIT,
        |mut selected, _| {
            selected.send("shell:dumpsys meminfo")?;
            let out = selected.output()?;
            meminfo(std::str::from_utf8(&out).map_err(|_| "invalid guest memory output")?)
        },
    )
}

pub(crate) fn slim_request<S: Stream>(
    addr: SocketAddr,
    serial: &str,
    connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
    current: impl Fn() -> bool,
    end: Instant,
    request: &crate::slim::Request,
) -> Result<Vec<u8>> {
    let read = |mut selected: Connection<S>, _| {
        selected.send(request.service())?;
        selected.output()
    };
    read_guest(addr, serial, &mut None, connect, current, end, read)
}

pub(crate) fn wait_for_boot<S: Stream>(
    addr: SocketAddr,
    serial: &str,
    end: Instant,
    connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
    current: impl Fn() -> bool,
) -> io::Result<Option<bool>> {
    boot_id(addr, serial, end, connect, current).map(|id| id.map(|_| true))
}

pub(crate) fn boot_id<S: Stream>(
    addr: SocketAddr,
    serial: &str,
    end: Instant,
    mut connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
    current: impl Fn() -> bool,
) -> io::Result<Option<u64>> {
    // The server may know the transport only after qemu has opened its ports.
    // Once a server answers, losing it must never count as a successful boot.
    let mut version = None;
    loop {
        let result = read_guest(
            addr,
            serial,
            &mut version,
            &mut connect,
            &current,
            end.min(Instant::now() + LIMIT),
            |mut selected, id| {
                selected.send("shell:getprop sys.boot_completed")?;
                Ok((selected.output()?.trim_ascii() == b"1").then_some(id))
            },
        );
        cancel::check_cancelled()?;
        if !current() {
            return Err(io::Error::other("emulator changed during boot"));
        }
        match result {
            Ok(Some(id)) => return Ok(Some(id)),
            Err(NO_SERVER) if version.is_none() => return Ok(None),
            _ => crate::launch::pause(end, "guest boot")?,
        }
    }
}

pub(crate) fn dexopt<S: Stream>(
    addr: SocketAddr,
    serial: &str,
    end: Instant,
    connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
    current: impl Fn() -> bool,
) -> Result<Vec<u8>> {
    read_guest(
        addr,
        serial,
        &mut None,
        connect,
        current,
        end,
        |mut selected, _| {
            selected.send("shell:cmd package bg-dexopt-job")?;
            selected.output()
        },
    )
}

pub(crate) fn uptime<S: Stream>(
    addr: SocketAddr,
    serial: &str,
    end: Instant,
    connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
    current: impl Fn() -> bool,
) -> Result<Option<f64>> {
    let sample = read_guest(
        addr,
        serial,
        &mut None,
        connect,
        current,
        end,
        |mut selected, _| {
            selected.send("shell:cat /proc/uptime")?;
            let bytes = selected.output()?;
            std::str::from_utf8(&bytes)
                .ok()
                .and_then(|s| s.split_ascii_whitespace().next())
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|n| n.is_finite() && *n >= 0.0)
                .ok_or("invalid guest uptime")
        },
    );
    // Uptime is optional, but even a stalled handshake must fail the step
    // on expiry or interruption.
    remaining(end)?;
    Ok(sample.ok())
}

fn devices<S: Stream>(
    addr: SocketAddr,
    end: Instant,
    connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
) -> Result<Vec<u8>> {
    ask(addr, end, connect, "host:devices-l")
}

fn ask<S: Stream>(
    addr: SocketAddr,
    end: Instant,
    mut connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
    service: &str,
) -> Result<Vec<u8>> {
    if !addr.ip().is_loopback() {
        return Err(BAD_ADDRESS);
    }
    let stream = connect(addr, remaining(end)?).map_err(|_| NO_SERVER)?;
    stream.nonblocking().map_err(|_| NO_SERVER)?;
    Connection { stream, end }.query(service)
}

pub(crate) fn responsive<S: Stream>(
    addr: SocketAddr,
    end: Instant,
    mut connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
) -> Result<()> {
    hex(&ask(addr, end, &mut connect, "host:version")?)?;
    devices(addr, end, connect)?;
    remaining(end)?;
    Ok(())
}

pub(crate) fn online<S: Stream>(
    addr: SocketAddr,
    serial: &str,
    end: Instant,
    connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
) -> Result<u64> {
    let id = transport(&devices(addr, end, connect)?, serial)?;
    remaining(end)?;
    Ok(id)
}

pub(crate) fn departed<S: Stream>(
    addr: SocketAddr,
    serial: &str,
    old: u64,
    end: Instant,
    connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
) -> Result<bool> {
    let table = devices(addr, end, connect)?;
    // Offline is still present. Require absence of both serial and ID,
    // including an old ID now associated with a different row.
    for row in std::str::from_utf8(&table).map_err(|_| INVALID)?.lines() {
        let mut fields = row.split_ascii_whitespace();
        let Some(first) = fields.next() else {
            continue;
        };
        if first == serial {
            return Ok(false);
        }
        fields.next().ok_or(INVALID)?;
        for value in fields.filter_map(|v| v.strip_prefix("transport_id:")) {
            if value.parse::<u64>().map_err(|_| INVALID)? == old {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn read_guest<S: Stream, T>(
    addr: SocketAddr,
    serial: &str,
    version: &mut Option<u16>,
    mut connect: impl FnMut(SocketAddr, Duration) -> io::Result<S>,
    mut current: impl FnMut() -> bool,
    end: Instant,
    read: impl FnOnce(Connection<S>, u64) -> Result<T>,
) -> Result<T> {
    if !addr.ip().is_loopback() {
        return Err(BAD_ADDRESS);
    }
    if !serial.strip_prefix("emulator-").is_some_and(|s| {
        s.parse::<u16>()
            .is_ok_and(|p| (5554..=5682).contains(&p) && p % 2 == 0 && p.to_string() == s)
    }) {
        return Err("unverified emulator serial");
    }
    let mut open = || {
        let stream = connect(addr, remaining(end)?).map_err(|e| match e.kind() {
            io::ErrorKind::ConnectionRefused => NO_SERVER,
            _ => "adb connection failed",
        })?;
        stream
            .nonblocking()
            .map_err(|_| "adb socket setup failed")?;
        Ok(Connection { stream, end })
    };
    *version = Some(hex(&open()?.query("host:version")?)?);
    let id = transport(&open()?.query("host:devices-l")?, serial)?;
    let mut selected = open()?;
    selected.send(&format!("host:transport-id:{id}"))?;
    // Keep this connection bound to the selected transport through the
    // second lookup. A replacement server cannot redirect an existing stream.
    if transport(&open()?.query("host:devices-l")?, serial)? != id {
        return Err("adb transport changed");
    }
    if !current() {
        return Err("emulator changed before guest request");
    }
    let guest = read(selected, id);
    if !current() {
        return Err("emulator changed during guest request");
    }
    remaining(end)?;
    guest
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn reject_oversized_service_before_sending() {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        stream.nonblocking().unwrap();
        let mut c = Connection {
            stream,
            end: Instant::now() + LIMIT,
        };
        assert_eq!(c.send(&"x".repeat(65536)), Err("adb request too long"));
        drop(c);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn trickle_cannot_renew_the_read_budget() {
        let (stream, mut tx) = UnixStream::pair().unwrap();
        stream.nonblocking().unwrap();
        let start = Instant::now();
        let mut c = Connection {
            stream,
            end: start + Duration::from_millis(100),
        };
        let sender = std::thread::spawn(move || {
            for _ in 0..100 {
                if tx.write_all(b"a").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        assert_eq!(c.exact(&mut [0; 100]), Err(DEADLINE));
        drop(c);
        sender.join().unwrap();
        assert!(start.elapsed() < Duration::from_millis(900));
    }

    #[test]
    fn departed_skips_blank_device_rows() {
        let addr = SocketAddr::from(([127, 0, 0, 1], 5037));
        let check = |table: &str| {
            let (stream, mut peer) = UnixStream::pair().unwrap();
            write!(peer, "OKAY{:04x}{table}", table.len()).unwrap();
            let mut stream = Some(stream);
            let end = Instant::now() + LIMIT;
            departed(addr, "emulator-5554", 7, end, |_, _| {
                Ok(stream.take().unwrap())
            })
        };
        let other = "emulator-5556 device product:p transport_id:8\n";
        assert_eq!(check(&format!("\n{other}  \n\t\n")), Ok(true));
        assert_eq!(check("\n"), Ok(true));
        assert_eq!(check("emulator-5554 offline transport_id:7\n\n"), Ok(false));
        assert_eq!(check("\nemulator-5556 device transport_id:7\n"), Ok(false));
        assert_eq!(check("emulator-5556\n"), Err(INVALID));
    }
}
