use leansim_apple::device::{state_probe, valid_udid};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn main() -> Result<(), &'static str> {
    const USAGE: &str = "usage: state_probe <udid> <seconds>";
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [id, seconds] = args.as_slice() else {
        return Err(USAGE);
    };
    if !valid_udid(id) {
        return Err(USAGE);
    }
    let duration = Duration::from_secs(seconds.parse().map_err(|_| USAGE)?);
    let sets = leansim_apple::DeviceSets::default();
    let start = Instant::now();
    let mut next = start;
    while start.elapsed() < duration {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let (state, alive, bridge, verdict) = state_probe(&sets, id);
        let raw = state.map_or_else(|| "-".into(), |n| n.to_string());
        let status = |live| match live {
            Some(true) => "yes",
            Some(false) => "no",
            None => "unknown",
        };
        println!(
            "{ms} state={raw} launchd_sim={} CoreSimulatorBridge={} {verdict}",
            status(alive),
            status(bridge)
        );
        next += Duration::from_millis(100);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    Ok(())
}
