use super::*;
use Reason::{Alone, Budget, Disk, Full, Guard, Jobs, Memory, Order, Processor, Window};
use Verdict::*;

fn policy() -> Policy {
    Policy::parse(
        Some(r#"{"aloneHours":"23:30-00:30","drainMinutes":1,"aloneShortMinutes":1,"overtakeMinutes":1}"#),
        12000,
    )
    .unwrap()
}

fn host() -> Host {
    Host {
        pressure: 1,
        free_disk_mb: 40 * 1024,
        booted: vec![],
        alone_left: Some(600),
        hold: None,
        empty_since: Default::default(),
        overuse: Default::default(),
        warning: None,
        starting: false,
    }
}

fn job(seq: u64, sims: u32) -> Entry {
    Entry {
        id: seq.to_string(),
        project: seq.to_string(),
        seq,
        queued_at: 0,
        heartbeat_at: 0,
        next_since: None,
        grow: None,
        reason: None,
        waited: BTreeMap::new(),
        state: EntryState::Waiting {
            owner: None,
            child: None,
        },
        needs: Needs {
            sims,
            memory_mb: 500,
            disk_gb: 2,
            ..Needs::default()
        },
    }
}

fn alone(seq: u64) -> Entry {
    let mut e = job(seq, 1);
    e.needs.alone = true;
    e.needs.max_time_seconds = Some(600);
    e
}

fn short(seq: u64) -> Entry {
    let mut e = alone(seq);
    e.needs.max_time_seconds = Some(60);
    e
}

fn grant(e: &mut Entry, at: u64) {
    grant_with_window(e, at, host().alone_left);
}

fn grant_with_window(e: &mut Entry, at: u64, left: Option<u64>) {
    e.state = EntryState::Granted {
        at,
        wall_at: (at, 1),
        grown: vec![],
        owner: None,
        child: None,
        expires_at: None,
        ttl: None,
        cancelled: false,
        short_rest_seconds: e.needs.short_rest_seconds(&policy(), left),
    };
    e.reason = None;
}

fn running(sims: u32) -> Entry {
    let mut e = job(0, sims);
    grant(&mut e, 0);
    e
}

fn queue(entries: Vec<Entry>) -> State {
    State {
        entries,
        ..State::new(String::new())
    }
}

fn step(s: &mut State, now: u64, h: &Host) -> BTreeMap<String, Verdict> {
    for e in &mut s.entries {
        e.heartbeat_at = now;
    }
    tick(now, &policy(), Some(h), s).verdicts
}

#[test]
fn defaults_depend_on_capacity_and_bad_settings_fail_closed() {
    let p = Policy::parse(None, 15001).unwrap();
    assert_eq!((p.max_sims, p.fill_to, p.memory_budget_mb), (4, 3, 5000));
    assert_eq!(
        Policy::parse(Some(r#"{"maxSims":1}"#), 3000)
            .unwrap()
            .fill_to,
        1
    );
    assert_eq!(policy().window_seconds(), Some(3600));
    for bad in [
        r#"{"fillTo":5}"#,
        r#"{"overtakeMinutes":0}"#,
        r#"{"drainMinutes":18446744073709551615}"#,
        r#"{"aloneHours":"23:00-23:00"}"#,
        r#"{"aloneHours":"1:00-24:00"}"#,
        r#"{"aloneHours":"10:60-11:30"}"#,
    ] {
        assert!(Policy::parse(Some(bad), 1000).is_err(), "{bad}");
    }
}

#[test]
fn normal_fifo_precedes_background_and_silent_waiters_keep_their_place() {
    let mut b = job(1, 1);
    b.needs.background = true;
    let mut s = queue(vec![job(3, 1), b, job(2, 1)]);
    assert_eq!(step(&mut s, 0, &host())["2"], Start);
    s.entries[0].heartbeat_at = 60;
    let d = tick(60, &policy(), Some(&host()), &mut s);
    assert_eq!(d.verdicts["3"], Start);
    assert!(d.next.is_none());
    assert_eq!(step(&mut s, 61, &host())["2"], Start);
}

#[test]
fn oldest_eligible_grant_takes_earliest_boot_unknown_and_equal_starts_stay_outside() {
    let mut h = host();
    let mut second = job(1, 1);
    grant(&mut second, 2);
    let s = queue(vec![second, running(1), job(2, 1)]);
    for started in [Some((3, 0)), Some((1, 0)), None, Some((0, 1))] {
        h.booted.push(Booted {
            kind: Kind::Simulator,
            started,
            memory_mb: 0,
        });
    }
    let used = matched(&policy(), &h, &s.entries).outside;
    assert_eq!((used.sims, used.memory_mb), (2, 1900));
    assert_eq!(decide(0, &policy(), Some(&h), &s).verdicts["2"], Wait(Full));
}

#[test]
fn background_stops_at_fill_and_excess_grants_never_wrap() {
    let mut b = job(1, 1);
    b.needs.background = true;
    let mut s = queue(vec![running(3), b]);
    assert_eq!(step(&mut s, 0, &host())["1"], Wait(Full));
    s.entries[1].needs.background = false;
    assert_eq!(step(&mut s, 1, &host())["1"], Start);
    s.entries[0].needs.sims = u32::MAX;
    assert_eq!(step(&mut s, 2, &host())["1"], Wait(Full));
}

#[test]
fn pressure_requires_a_full_calm_interval_and_emulators_use_measured_memory() {
    let mut s = queue(vec![job(1, 1)]);
    let mut h = host();
    h.pressure = 2;
    let mut p = policy();
    p.calm_seconds = 0;
    assert_eq!(decide(1, &p, Some(&h), &s).verdicts["1"], Wait(Memory));
    assert_eq!(step(&mut s, 1, &h)["1"], Wait(Memory));
    h.pressure = 1;
    assert_eq!(step(&mut s, 15, &h)["1"], Wait(Memory));
    assert_eq!(step(&mut s, 16, &h)["1"], Start);
    h.booted.push(Booted {
        kind: Kind::Emulator,
        memory_mb: u64::MAX,
        started: None,
    });
    assert_eq!(step(&mut s, 17, &h)["1"], Wait(Budget));
    assert_eq!(
        decide(18, &policy(), None, &s).verdicts["1"],
        Wait(Reason::Host)
    );
}

#[test]
fn disk_reserves_grants_and_each_start_above_the_floor() {
    let mut s = queue(vec![running(0), job(1, 0), job(2, 0)]);
    let mut h = host();
    h.free_disk_mb = 24 * 1024;
    let v = step(&mut s, 0, &h);
    assert_eq!(v["1"], Start);
    assert_eq!(v["2"], Wait(Disk));
    h.free_disk_mb -= 1;
    assert_eq!(step(&mut s, 1, &h)["1"], Wait(Disk));
    s.entries[0].needs.disk_gb = u64::MAX;
    assert_eq!(step(&mut s, 2, &h)["1"], Wait(Disk));
}

#[test]
fn a_job_says_what_would_stop_it_even_without_the_other_jobs() {
    let mut big = job(1, policy().max_sims);
    big.needs.disk_gb = 30;
    let mut later = job(2, 1);
    later.needs.background = true;
    let mut s = queue(vec![running(1), big, later]);
    let v = step(&mut s, 20, &host());
    assert_eq!(v["1"], Wait(Disk), "no job that ends can help it");
    assert_eq!(v["2"], Start);
}

#[test]
fn settle_spaces_simulator_starts_but_allows_zero_sim_work() {
    let mut s = queue(vec![job(1, 1), job(2, 1), job(3, 0)]);
    s.last_sim_start = Some(0);
    let v = step(&mut s, 9, &host());
    assert_eq!(v["1"], Wait(Order));
    assert_eq!(v["3"], Start);
    let v = step(&mut s, 10, &host());
    assert_eq!(v["1"], Start);
    assert_eq!(v["2"], Wait(Order));
}

#[test]
fn only_normal_jobs_can_pass_before_deadline_and_settling_does_not_restart_it() {
    let mut b = job(3, 0);
    b.needs.background = true;
    let mut s = queue(vec![running(1), job(1, 4), job(2, 1), b]);
    let v = step(&mut s, 0, &host());
    assert_eq!(v["2"], Start);
    assert_eq!(v["3"], Wait(Order));
    s.last_sim_start = Some(45);
    step(&mut s, 50, &host());
    assert_eq!(step(&mut s, 59, &host())["2"], Start);
    assert_eq!(step(&mut s, 60, &host())["2"], Wait(Order));
    s.entries.remove(0);
    assert_eq!(step(&mut s, 61, &host())["1"], Start);
}

#[test]
fn outside_limits_never_protect_a_blocked_head_even_against_background() {
    let mut b = job(3, 0);
    b.needs.background = true;
    let mut s = queue(vec![running(1), job(1, 4), job(2, 3), b]);
    let mut h = host();
    h.booted.push(Booted {
        kind: Kind::Simulator,
        started: None,
        memory_mb: 0,
    });
    assert_eq!(step(&mut s, 0, &h)["3"], Wait(Order));
    assert_eq!(s.entries[2].next_since, Some(0));
    s.entries[2].needs.disk_gb = 21;
    assert_eq!(step(&mut s, 60, &h)["3"], Start);
}

#[test]
fn drain_rests_for_all_exclusive_waiters_then_resumes() {
    let mut s = queue(vec![running(0), alone(1), alone(2), job(3, 0)]);
    for (t, v) in [
        (0, Wait(Alone)),
        (59, Wait(Alone)),
        (60, Start),
        (119, Start),
        (120, Wait(Alone)),
    ] {
        assert_eq!(step(&mut s, t, &host())["3"], v);
    }
    s.entries.remove(0);
    let v = step(&mut s, 121, &host());
    assert_eq!(v["1"], Start);
    assert_eq!(v["3"], Wait(Alone));
}

#[test]
fn missing_host_preserves_drain() {
    let mut s = queue(vec![running(0), alone(1)]);
    step(&mut s, 1, &host());
    tick(30, &policy(), None, &mut s);
    assert_eq!(s.drain, Some(1));
}

#[test]
fn exclusive_grant_blocks_without_markers() {
    let mut active = alone(0);
    grant(&mut active, 0);
    let mut s = queue(vec![active, job(1, 1), alone(2), job(3, 0)]);
    s.entries[1].next_since = Some(0);
    s.drain = Some(60);
    let v = step(&mut s, 61, &host());
    assert!(v.values().all(|v| *v == Wait(Alone)));
    assert!(s.drain.is_none());
    assert!(decide(61, &policy(), Some(&host()), &s).next.is_none());
}

#[test]
fn short_windows_and_outside_boots_do_not_drain() {
    let mut h = host();
    let mut s = queue(vec![running(0), alone(1), job(2, 0)]);
    s.drain = Some(0);
    h.alone_left = Some(599);
    let v = step(&mut s, 0, &h);
    assert_eq!(v["1"], Wait(Window));
    assert_eq!(v["2"], Start);
    assert!(s.drain.is_none());
    s.drain = Some(0);
    h.alone_left = Some(600);
    h.booted.push(Booted {
        kind: Kind::Simulator,
        started: None,
        memory_mb: 0,
    });
    assert_eq!(step(&mut s, 1, &h)["2"], Start);
    assert!(s.drain.is_none());
}

#[test]
fn changed_limits_refuse_even_without_host_and_name_the_limit() {
    let mut s = queue(vec![alone(1)]);
    let mut p = policy();
    for (field, limit) in [
        ("maxSims", 5),
        ("memoryBudgetMb", 4001),
        ("aloneMaxMinutes", 7201),
        ("aloneHours", 3601),
    ] {
        let mut n = alone(1).needs;
        match field {
            "maxSims" => n.sims = limit as u32,
            "memoryBudgetMb" => n.memory_mb = limit,
            _ => n.max_time_seconds = Some(limit),
        }
        s.entries[0].needs = n;
        assert!(matches!(&decide(0,&p,None,&s).verdicts["1"],TooBig(m) if m.contains(field)));
    }
    p.fill_to = 1;
    let mut n = job(1, 2).needs;
    n.background = true;
    assert!(n.too_big(&p).unwrap().contains("fillTo"));
}

#[test]
fn nested_only_shares_a_sufficient_live_grant() {
    let n = job(1, 1).needs;
    assert!(check_nested(Command::Run, n, n).is_ok());
    for c in [Command::Acquire, Command::Submit] {
        assert!(check_nested(c, n, n).is_err());
    }
    assert!(check_nested(Command::Run, alone(1).needs, n).is_err());
    assert!(check_nested(Command::Run, job(1, 2).needs, n).is_err());
}

#[test]
fn state_round_trips_and_metrics_bound_projects_and_include_zeroes() {
    let mut s = queue(
        (0..33)
            .map(|i| {
                let mut e = job(i, 0);
                grant(&mut e, 0);
                e
            })
            .collect(),
    );
    s.entries.push(job(33, 0));
    tick(0, &policy(), None, &mut s);
    tick(4, &policy(), Some(&host()), &mut s);
    tick(4, &policy(), Some(&host()), &mut s);
    let mut value = serde_json::to_value(&s).unwrap();
    assert!(value.get("shortRestUntil").is_none());
    let restored: State = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(restored.short_rest_until, 0);
    assert!(
        value["entries"][0]["state"]["granted"]
            .get("shortRestSeconds")
            .is_none()
    );
    value["extra"] = true.into();
    assert!(serde_json::from_value::<State>(value).is_err());
    let empty = metrics(4, 3, 5, &State::new("boot".into()), &Default::default());
    for line in [
        "mac_sim_goal 5",
        "mac_sim_limit 3",
        "mac_sim_leases{project=\"other\"} 0",
        "mac_sim_leased{project=\"other\"} 0",
        "mac_sim_oldest_wait_seconds 0",
    ] {
        assert!(empty.lines().any(|l| l == line), "{line}");
    }
    let mut held = queue(vec![job(0, 3)]);
    grant(&mut held.entries[0], 0);
    let text = metrics(4, 3, 5, &held, &Default::default());
    assert!(text.contains("mac_sim_leases{project=\"0\"} 1\n"));
    assert!(text.contains("mac_sim_leased{project=\"0\"} 3\n"));
    assert!(!text.contains("other"));
    let text = metrics(4, 3, 5, &restored, &Default::default());
    assert!(text.contains("mac_sim_wait_seconds_total{reason=\"host\"} 4\n"));
    assert!(text.contains("mac_sim_leases{project=\"other\"} 3\n"));
    assert_eq!(text.matches("mac_sim_refusals_total{").count(), 4);
    assert_eq!(text.matches("mac_sim_jobs_waiting{").count(), 11);
}

#[test]
fn random_arrivals_start_safely_and_finite_backlogs_clear() {
    for mut seed in [7_u64, 43, 101, 999, 2026] {
        let endless_short = seed == 2026;
        let cleared = |s: &State| {
            s.entries
                .iter()
                .all(|e| endless_short && (e.needs.alone || e.needs.background))
        };
        let mut draw = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut s = queue(vec![]);
        let mut h = host();
        let mut expected = 0;
        let mut last = 0;
        let mut abnormal = None;
        for i in 0..2000 {
            let now = last + 1 + draw(10);
            s.entries.retain(|e| {
                if let EntryState::Granted { at, .. } = e.state
                    && (now - at >= 40 || draw(5) == 0)
                {
                    e.on_remove(now, &mut s.short_rest_until);
                    return false;
                }
                true
            });
            let active = i < 400;
            h.booted.clear();
            h.free_disk_mb = 40 * 1024;
            h.pressure = 1;
            h.alone_left = Some(600);
            if active {
                h.pressure = if draw(15) == 0 { 2 } else { 1 };
                if h.pressure != 1 {
                    abnormal = Some(now);
                }
                h.free_disk_mb = (18 + draw(23)) * 1024;
                h.alone_left = Some(draw(1000));
                for _ in 0..draw(4) {
                    h.booted.push(Booted {
                        kind: Kind::Emulator,
                        started: None,
                        memory_mb: 950 + draw(800),
                    });
                }
                if draw(3) != 0 {
                    let mut e = match draw(12) {
                        0 => alone(i),
                        1 => short(i),
                        _ => job(i, draw(5) as u32),
                    };
                    e.needs.background = !e.needs.alone && e.needs.sims <= 3 && draw(4) == 0;
                    e.needs.memory_mb = 100 + draw(3800);
                    e.needs.disk_gb = draw(10);
                    e.queued_at = now;
                    s.entries.push(e);
                }
            } else if endless_short {
                // Keep arriving outside the window until every ordinary job gets through.
                h.alone_left = None;
                let mut e = short(i);
                e.queued_at = now;
                s.entries.push(e);
            }
            for e in &s.entries {
                if matches!(e.state, EntryState::Waiting { .. }) {
                    expected += now - last.max(e.queued_at);
                }
            }
            let v = step(&mut s, now, &h);
            last = now;
            assert_eq!(s.counters.wait_seconds.values().sum::<u64>(), expected);
            let mut starts = vec![];
            let mut sims = h.booted.len() as u32;
            let mut memory = h.booted.iter().map(|b| b.memory_mb).sum::<u64>();
            let mut disk = 20;
            let mut grants = 0;
            let mut exclusive = false;
            for (idx, e) in s.entries.iter().enumerate() {
                if matches!(e.state, EntryState::Waiting { .. }) {
                    assert_eq!(e.waited.values().sum::<u64>(), now - e.queued_at);
                    if v[&e.id] != Start {
                        continue;
                    }
                    starts.push(idx);
                }
                grants += 1;
                exclusive |= e.needs.alone;
                sims += e.needs.sims;
                memory += e.needs.memory_mb;
                disk += e.needs.disk_gb;
            }
            // With nonnegative costs the whole set bounds every prefix of every permutation.
            for idx in starts.into_iter().rev() {
                let e = &mut s.entries[idx];
                assert!(sims <= if e.needs.background { 3 } else { 4 });
                assert!(memory <= 4000 && disk * 1024 <= h.free_disk_mb);
                assert!(abnormal.is_none_or(|t| now - t >= 15));
                assert!(
                    !exclusive
                        || (grants == 1
                            && h.booted.is_empty()
                            && (e.needs.max_time_seconds == Some(60) || h.alone_left >= Some(600)))
                );
                if e.needs.sims > 0 {
                    assert!(s.last_sim_start.is_none_or(|t| now - t >= 10));
                    s.last_sim_start = Some(now);
                }
                grant_with_window(e, now, h.alone_left);
            }
            if !active && cleared(&s) {
                break;
            }
        }
        assert!(cleared(&s));
    }
}

#[test]
fn late_polls_do_not_extend_rest() {
    let mut s = queue(vec![running(0), alone(1), job(2, 0)]);
    step(&mut s, 0, &host());
    assert_eq!(step(&mut s, 85, &host())["2"], Start);
    assert_eq!(step(&mut s, 120, &host())["2"], Wait(Alone));
}

#[test]
fn steady_small_arrivals_cannot_starve_a_normal_job_needing_all_slots() {
    let mut s = queue(vec![running(1), job(1, 4)]);
    for t in (0..=100).step_by(5) {
        s.entries.retain(|e| match e.state {
            EntryState::Granted { at, .. } => t - at < 25,
            _ => true,
        });
        s.entries.push(job(t + 2, 1));
        let v = step(&mut s, t, &host());
        if v["1"] == Start {
            return;
        }
        for e in &mut s.entries {
            if v.get(&e.id) == Some(&Start) {
                grant(e, t);
                s.last_sim_start = Some(t);
            }
        }
    }
    panic!("head never started");
}

#[test]
fn a_pressure_spike_restarts_neither_deadline() {
    let mut spike = host();
    spike.pressure = 2;
    let mut s = queue(vec![running(1), job(1, 4), job(2, 0)]);
    step(&mut s, 0, &host());
    step(&mut s, 30, &spike);
    assert_eq!(step(&mut s, 60, &host())["2"], Wait(Order));

    let mut s = queue(vec![running(0), alone(1), job(2, 0)]);
    step(&mut s, 0, &host());
    step(&mut s, 30, &spike);
    assert_eq!(step(&mut s, 60, &host())["2"], Start);
}

#[test]
fn settling_requires_simulators_and_a_positive_interval() {
    let s = queue(vec![job(1, 0), job(2, 1), job(3, 1)]);
    let mut p = policy();
    let d = decide(0, &p, Some(&host()), &s);
    assert_eq!(d.verdicts["2"], Start);
    assert_eq!(d.verdicts["3"], Wait(Order));
    p.settle_seconds = 0;
    assert_eq!(decide(0, &p, Some(&host()), &s).verdicts["3"], Start);
}

#[test]
fn background_waits_for_settling_normal_job() {
    let mut s = queue(vec![job(1, 1), job(2, 0)]);
    s.entries[1].needs.background = true;
    s.last_sim_start = Some(0);
    assert_eq!(step(&mut s, 5, &host())["2"], Wait(Order));
}

#[test]
fn a_job_that_only_settles_keeps_its_memory() {
    let mut s = queue(vec![job(1, 1), job(2, 0)]);
    s.entries[0].needs.memory_mb = 3800;
    s.last_sim_start = Some(0);
    let v = step(&mut s, 5, &host());
    assert_eq!((&v["1"], &v["2"]), (&Wait(Order), &Wait(Budget)));
}

#[test]
fn shrinking_gives_back_a_share_and_never_takes_more() {
    let mut n = job(1, 3).needs;
    n.shrink(4);
    assert_eq!((n.sims, n.memory_mb, n.disk_gb), (3, 500, 2));
    n.shrink(1);
    assert_eq!((n.sims, n.memory_mb, n.disk_gb), (1, 167, 1));
}

#[test]
fn short_runs_are_opt_in_and_still_need_a_positive_limit() {
    let mut n = short(1).needs;
    for settings in [None, Some(r#"{"aloneShortMinutes":0}"#)] {
        let p = Policy::parse(settings, 12000).unwrap();
        assert!(n.too_big(&p).unwrap().contains("aloneHours"));
    }
    assert!(Policy::parse(Some(r#"{"aloneShortMinutes":121}"#), 12000).is_err());
    let p = Policy::parse(
        Some(r#"{"aloneShortMinutes":1,"aloneMaxMinutes":2}"#),
        12000,
    )
    .unwrap();
    let mut h = host();
    h.alone_left = None;
    assert_eq!(
        decide(0, &p, Some(&h), &queue(vec![short(1)])).verdicts["1"],
        Start
    );
    for t in [None, Some(0), Some(61)] {
        n.max_time_seconds = t;
        assert!(n.too_big(&p).is_some());
    }
    n.max_time_seconds = Some(60);
    n.background = true;
    assert!(n.too_big(&p).is_none());
}

#[test]
fn short_drain_can_fail_rest_and_try_again() {
    let mut h = host();
    h.alone_left = Some(59);
    let mut s = queue(vec![running(0), short(1), job(2, 0)]);
    for (t, v) in [
        (0, Wait(Alone)),
        (59, Wait(Alone)),
        (60, Start),
        (119, Start),
        (120, Wait(Alone)),
    ] {
        assert_eq!(step(&mut s, t, &h)["2"], v);
    }
    s.entries.remove(0);
    assert_eq!(step(&mut s, 121, &h)["1"], Start);
}

#[test]
fn settling_alone_reserves_nothing_during_a_drain_pause() {
    let mut s = queue(vec![short(1), job(2, 0)]);
    s.drain = Some(0);
    s.last_sim_start = Some(59);
    let v = step(&mut s, 61, &host());
    assert_eq!((&v["1"], &v["2"]), (&Wait(Order), &Start));
    assert_eq!(step(&mut s, 69, &host())["1"], Start);
}

#[test]
fn short_rest_from_finish_yields_even_to_background_then_recovers_fifo() {
    let mut h = host();
    h.alone_left = None;
    let mut s = queue(vec![short(1), short(2)]);
    assert_eq!(step(&mut s, 0, &h)["1"], Start);
    grant_with_window(&mut s.entries[0], 0, h.alone_left);
    step(&mut s, 1, &h);
    assert_eq!(s.short_rest_until, 0);
    s.entries.remove(0).on_remove(40, &mut s.short_rest_until);
    assert_eq!(step(&mut s, 41, &h)["2"], Start);
    for t in [42, 70, 99] {
        let mut b = job(t + 1, 0);
        b.needs.background = true;
        s.entries.extend([job(t, 0), b]);
        let v = step(&mut s, t, &h);
        assert_eq!(v["2"], Wait(Alone));
        assert_eq!(v[&t.to_string()], Start);
        assert_eq!(v[&(t + 1).to_string()], Start);
        assert!(s.drain.is_none());
        s.entries.truncate(1);
    }
    s.entries.extend([running(0), job(3, 0)]);
    assert_eq!(step(&mut s, 100, &h)["3"], Wait(Alone));
    s.entries.remove(1);
    assert_eq!(step(&mut s, 101, &h)["2"], Start);
}

#[test]
fn resting_short_waiter_does_not_keep_a_drain_during_settling_or_host_failure() {
    let mut h = host();
    h.alone_left = None;
    let mut s = queue(vec![short(1)]);
    s.short_rest_until = 60;
    s.last_sim_start = Some(0);
    for sample in [None, Some(&h)] {
        s.drain = Some(0);
        let v = tick(5, &policy(), sample, &mut s).verdicts;
        assert_ne!(v["1"], Start);
        assert!(s.drain.is_none());
    }
    assert_eq!(step(&mut s, 10, &h)["1"], Start);
}

#[test]
fn window_ignores_short_rest_and_preserves_the_earlier_drain() {
    let mut s = queue(vec![running(0), alone(1)]);
    step(&mut s, 0, &host());
    s.entries.remove(1);
    s.short_rest_until = 120;
    s.entries.extend([short(2), job(3, 0)]);
    assert_eq!(step(&mut s, 40, &host())["3"], Wait(Alone));
    assert_eq!(step(&mut s, 60, &host())["3"], Start);
    s.entries.remove(0);
    assert_eq!(step(&mut s, 61, &host())["2"], Start);
    grant(&mut s.entries[0], 61);
    let mut h = host();
    h.alone_left = Some(51);
    step(&mut s, 70, &h);
    s.entries.remove(0).on_remove(70, &mut s.short_rest_until);
    assert_eq!(s.short_rest_until, 120);
}

#[test]
fn growth_keeps_order_and_reserves_only_the_extra_places() {
    let mut held = running(2);
    held.grow = Some(Grow {
        owner: Owner {
            pid: 1,
            start: (1, 0),
        },
        needs: job(0, 2).needs,
    });
    let mut s = queue(vec![job(1, 1), held]);
    let h = host();
    let p = policy();
    let v = step(&mut s, 1, &h);
    assert_eq!(v["0"], Start);
    assert_eq!(v["1"], Wait(Full));

    s.entries[1].heartbeat_at = 0;
    let d = decide(60, &p, Some(&h), &s);
    assert_eq!(d.verdicts["0"], Wait(Order));
    assert_eq!(d.verdicts["1"], Start);
}

#[test]
fn growth_blocks_overtaking_only_if_other_grants_can_free_enough() {
    let mut held = running(2);
    held.grow = Some(Grow {
        owner: Owner {
            pid: 1,
            start: (1, 0),
        },
        needs: job(0, 2).needs,
    });
    let mut blocker = job(1, 1);
    grant(&mut blocker, 0);
    let mut s = queue(vec![held, blocker, job(2, 1)]);
    let mut h = host();
    assert_eq!(step(&mut s, 0, &h)["2"], Start);
    assert_eq!(step(&mut s, 60, &h)["2"], Wait(Order));
    h.free_disk_mb = 23 * 1024;
    s.entries[2].needs.disk_gb = 0;
    s.entries[1].needs.disk_gb = 0;
    assert_eq!(step(&mut s, 61, &h)["2"], Start);
}

fn polite(seq: u64) -> Entry {
    let mut e = short(seq);
    e.needs.background = true;
    e
}

#[test]
fn background_alone_jobs_hold_nobody_back_and_go_last() {
    let mut low = job(4, 1);
    low.needs.background = true;
    let mut s = queue(vec![running(1), polite(1), polite(2), job(3, 1), low]);
    let v = step(&mut s, 20, &host());
    assert_eq!(v["1"], Wait(Alone));
    assert_eq!(v["3"], Start);
    assert!(s.drain.is_none());

    // Without the normal job, the later background job still goes first.
    s.entries.remove(3);
    assert_eq!(step(&mut s, 40, &host())["4"], Start);

    // On an empty Mac they run one at a time, also straight after each other.
    s.entries.truncate(3);
    s.entries.remove(0);
    let v = step(&mut s, 60, &host());
    assert_eq!((&v["1"], &v["2"]), (&Start, &Wait(Alone)));
    grant(&mut s.entries[0], 60);
    s.entries.remove(0).on_remove(80, &mut s.short_rest_until);
    assert_eq!(s.short_rest_until, 0);
    assert_eq!(step(&mut s, 80, &host())["2"], Start);
}

#[test]
fn a_background_alone_job_passes_one_that_the_disk_blocks() {
    let mut big = job(2, 1);
    big.needs.disk_gb = 30;
    let mut s = queue(vec![polite(1), big]);
    let v = step(&mut s, 20, &host());
    assert_eq!(v["2"], Wait(Disk));
    assert_eq!(
        v["1"], Start,
        "a job that nothing here can help holds no one back"
    );
}

#[test]
fn fill_to_does_not_limit_a_job_that_runs_alone() {
    let mut p = policy();
    p.fill_to = 1;
    let mut e = polite(1);
    e.needs.sims = p.max_sims;
    assert_eq!(e.needs.too_big(&p), None);
    let mut s = queue(vec![e]);
    s.entries[0].heartbeat_at = 20;
    assert_eq!(tick(20, &p, Some(&host()), &mut s).verdicts["1"], Start);
}

#[test]
fn an_urgent_job_goes_first_and_the_others_keep_their_order() {
    let mut s = queue(vec![running(1), job(3, 1), job(5, 1), job(8, 1), job(9, 1)]);
    let before = s.entries[0].seq;
    s.entries[1].next_since = Some(7);
    assert!(s.move_first("8"));
    assert_eq!(s.entries[3].next_since, Some(7));
    let mut line: Vec<_> = s.entries[1..].iter().map(|e| (e.seq, &*e.id)).collect();
    line.sort();
    assert_eq!(line, [(3, "8"), (5, "3"), (8, "5"), (9, "9")]);
    assert_eq!(s.entries[0].seq, before);
    let running = s.entries[0].id.clone();
    assert!(!s.move_first(&running) && !s.move_first("none"));
}

#[test]
fn settings_of_other_versions_are_ignored_and_limits_have_their_own_file() {
    let p = Policy::with_limits(
        Some(r#"{"maxSims":2,"fromTheFuture":1}"#),
        Some(r#"{"maxJobs":1,"maxSims":9,"fromTheFuture":1}"#),
        1000,
    )
    .unwrap();
    assert_eq!((p.max_sims, p.max_jobs), (2, Some(1)));
    let p = Policy::parse(None, 1000).unwrap();
    assert!(p.max_jobs.is_none() && p.max_busy_percent.is_none() && p.guard_url.is_none());
    for bad in [
        r#"{"maxJobs":0}"#,
        r#"{"maxBusyPercent":101}"#,
        r#"{"guardMs":0}"#,
        r#"{"guardMs":60000}"#,
        r#"{"guardUrl":"http://192.168.0.1:80/"}"#,
        r#"{"guardUrl":"https://127.0.0.1:80/"}"#,
        r#"{"guardUrl":"http://127.0.0.1/"}"#,
        r#"{"guardUrl":"http://127.0.0.1:80/\r\nX: y"}"#,
        "{",
    ] {
        assert!(Policy::with_limits(None, Some(bad), 1000).is_err(), "{bad}");
    }
    assert_eq!(local_url("http://localhost:81").unwrap().2, "/");
    assert_eq!(local_url("http://[::1]:81/a").unwrap().0, "[::1]:81");
    assert!(local_url("http://127.0.0.1:81@example.com/").is_none());
}

#[test]
fn jobs_without_simulators_have_their_own_limit_and_block_no_simulator() {
    let mut p = policy();
    p.max_jobs = Some(1);
    let mut s = queue(vec![running(0), job(1, 0), job(2, 1), job(3, 0)]);
    for now in [0, 3600] {
        for e in &mut s.entries {
            e.heartbeat_at = now;
        }
        let d = tick(now, &p, Some(&host()), &mut s);
        assert_eq!(d.verdicts["1"], Wait(Jobs));
        assert_eq!(d.verdicts["2"], Start);
        assert_eq!(d.verdicts["3"], Wait(Jobs));
    }
    // Background jobs never pass a normal one that waits.
    s.entries[2].needs.background = true;
    assert_ne!(decide(3600, &p, Some(&host()), &s).verdicts["2"], Start);
    s.entries[2].needs.background = false;
    // A running job that asks for more memory has its place already.
    s.entries[0].grow = Some(Grow {
        owner: Owner {
            pid: 9,
            start: (1, 0),
        },
        needs: job(9, 0).needs,
    });
    assert_eq!(decide(3600, &p, Some(&host()), &s).verdicts["0"], Start);
    s.entries.remove(0);
    let d = decide(3600, &p, Some(&host()), &s);
    assert_eq!((&d.verdicts["1"], &d.verdicts["3"]), (&Start, &Wait(Jobs)));
}

#[test]
fn a_hold_stops_starts_only_and_older_builds_can_read_the_state() {
    let mut s = queue(vec![running(1), job(1, 1), job(2, 0)]);
    for (reason, word) in [(Processor, "processor"), (Guard, "guard")] {
        let mut h = host();
        h.hold = Some(reason);
        let d = tick(10, &policy(), Some(&h), &mut s);
        assert_eq!(d.verdicts["1"], Wait(reason));
        assert_eq!(d.verdicts["2"], Wait(reason));
        assert_eq!(s.entries[1].reason, Some(Memory));
        assert!(!serde_json::to_string(&s).unwrap().contains(word));
        let text = metrics(0, 3, 5, &s, &d);
        assert!(text.contains(&format!("mac_sim_jobs_waiting{{reason=\"{word}\"}} 2\n")));
        assert!(!text.contains(&format!("mac_sim_wait_seconds_total{{reason=\"{word}\"}}")));
    }
    assert_eq!(step(&mut s, 10, &host())["1"], Start);
}

fn guarded() -> Policy {
    let limits = r#"{"maxBusyPercent":90,"guardUrl":"http://127.0.0.1:1/","guardCalmSeconds":60}"#;
    Policy::with_limits(None, Some(limits), 1000).unwrap()
}

#[test]
fn saturation_holds_after_a_while_and_ends_with_the_first_free_reading() {
    let p = guarded();
    let ticks = |busy, idle| Ticks { busy, idle };
    let mut g = super::Guard {
        at: 100,
        ticks: ticks(u32::MAX - 10, 0), // the counters wrap
        ..Default::default()
    };
    g = g.next(105, ticks(84, 5), Some(true), true, &p);
    assert_eq!((g.busy_since, g.hold(105, &p)), (Some(100), None));
    g = g.next(130, ticks(184, 5), Some(true), true, &p);
    assert_eq!(g.hold(130, &p), Some(Processor));
    // One free reading ends it, however high the load average still is.
    let free = g.next(135, ticks(263, 26), Some(true), true, &p);
    assert_eq!(free.hold(135, &p), None);
    // Nobody measured before: a busy Mac holds at once, a free one doesn't.
    let start = super::Guard::default();
    assert_eq!(
        start
            .next(500, ticks(95, 5), Some(true), false, &p)
            .hold(500, &p),
        Some(Processor)
    );
    assert_eq!(
        start
            .next(500, ticks(50, 50), Some(true), false, &p)
            .hold(500, &p),
        None
    );
    assert_eq!(
        g.next(140, ticks(500, 5), None, true, &policy())
            .hold(140, &policy()),
        None
    );
}

#[test]
fn a_service_holds_after_two_bad_answers_until_it_is_fine_for_a_while() {
    let p = guarded();
    let mut g = super::Guard::default();
    let mut answer = |now, good| {
        g = g.next(now, Ticks::default(), Some(good), true, &p);
        g.hold(now, &p)
    };
    assert_eq!(answer(10, false), None);
    assert_eq!(answer(15, true), None);
    assert_eq!(answer(20, false), None);
    assert_eq!(answer(25, false), Some(Guard));
    assert_eq!(answer(30, true), Some(Guard));
    assert_eq!(answer(85, true), Some(Guard));
    assert_eq!(answer(88, false), Some(Guard)); // starts the wait again
    assert_eq!(answer(90, true), Some(Guard));
    assert_eq!(answer(150, true), None);
    // Down for good: after five minutes it no longer holds, until it has recovered.
    assert_eq!(answer(200, false), None);
    assert_eq!(answer(205, false), Some(Guard));
    assert_eq!(answer(504, false), Some(Guard));
    assert_eq!(answer(505, false), None);
    assert_eq!(answer(510, true), None);
    assert_eq!(answer(515, false), None);
    assert_eq!(answer(520, true), None);
    assert_eq!(answer(580, true), None);
    assert_eq!(answer(585, false), None);
    assert_eq!(answer(590, false), Some(Guard));
}

#[test]
fn a_simulator_counts_by_what_it_uses_beyond_its_share() {
    let booted = |mb| Booted {
        kind: Kind::Simulator,
        started: Some((20, 0)),
        memory_mb: mb,
    };
    let mut s = queue(vec![running(2), job(1, 1)]);
    s.entries[0].needs.memory_mb = 1900;
    s.entries[1].needs.memory_mb = 950;
    let mut p = policy();
    p.memory_budget_mb = 5000;
    let mut h = host();
    // Within the share of 950 each, or still starting: the grant counts.
    h.booted = vec![booted(900), booted(0)];
    assert_eq!(decide(50, &p, Some(&h), &s).verdicts["1"], Start);
    h.booted = vec![booted(3000), booted(3000)];
    assert_eq!(decide(50, &p, Some(&h), &s).verdicts["1"], Wait(Budget));
    // The grant asked for more than the emulator uses.
    h.booted = vec![Booted {
        kind: Kind::Emulator,
        ..booted(3400)
    }];
    s.entries[0].needs.sims = 1;
    s.entries[0].needs.memory_mb = 4000;
    assert_eq!(decide(50, &p, Some(&h), &s).verdicts["1"], Start);
}

#[test]
fn a_full_budget_is_told_apart_but_stored_as_builds_that_still_wait_can_read_it() {
    let mut s = queue(vec![job(1, 1)]);
    let mut p = policy();
    p.memory_budget_mb = s.entries[0].needs.memory_mb;
    let mut h = host();
    h.booted.push(Booted {
        kind: Kind::Simulator,
        started: None,
        memory_mb: 0,
    });
    let d = tick(50, &p, Some(&h), &mut s);
    assert_eq!(d.verdicts["1"], Wait(Budget));
    assert!(!serde_json::to_string(&s).unwrap().contains("budget"));
    let text = metrics(50, 3, 5, &s, &d);
    assert!(text.contains("mac_sim_jobs_waiting{reason=\"budget\"} 1\n"));
    assert!(text.contains("mac_sim_jobs_waiting{reason=\"memory\"} 0\n"));
}

#[test]
fn an_emulator_that_is_the_job_itself_belongs_to_its_grant() {
    let mut emulator = job(1, 1);
    grant(&mut emulator, 50);
    let EntryState::Granted { child, .. } = &mut emulator.state else {
        unreachable!()
    };
    *child = Some(Owner {
        pid: 7,
        start: (20, 0),
    });
    let mut s = queue(vec![running(1), emulator]);
    let mut h = host();
    // Its process is older than its grant, but younger than the other job's place.
    h.booted.push(Booted {
        kind: Kind::Emulator,
        started: Some((20, 0)),
        memory_mb: 900,
    });
    assert_eq!(outside_count(&policy(), &h, &s.entries), 0);
    h.booted.push(Booted {
        kind: Kind::Simulator,
        started: Some((30, 0)),
        memory_mb: 0,
    });
    assert_eq!(outside_count(&policy(), &h, &s.entries), 0);
    assert!(decide(60, &policy(), Some(&h), &s).empty.is_empty());
    s.entries.remove(1);
    assert_eq!(outside_count(&policy(), &h, &s.entries), 1);
    h.booted.clear();
    let d = decide(60, &policy(), Some(&h), &s);
    assert_eq!(d.empty.values().sum::<u32>(), 1);
    assert!(metrics(60, 3, 5, &s, &d).contains("mac_sim_places_empty 1\n"));
}

#[test]
fn an_alone_job_that_yields_gets_a_bounded_turn_after_a_long_wait() {
    let mut p = policy();
    (p.drain_minutes, p.alone_wait_minutes) = (10, Some(60));
    let yielding = |seq| {
        let mut e = alone(seq);
        e.needs.background = true;
        e
    };
    // Two of them, a job that never ends, and always a new normal job.
    let mut s = queue(vec![running(1), yielding(1), yielding(2), job(3, 1)]);
    let mut held = vec![];
    for minute in 0..600 {
        for e in &mut s.entries {
            e.heartbeat_at = minute * 60;
        }
        let v = tick(minute * 60, &p, Some(&host()), &mut s).verdicts;
        assert_ne!(v["1"], Start);
        if v["3"] != Start {
            held.push(minute);
        }
    }
    // After an hour, then only after having yielded for as long as it had waited.
    let expected: Vec<_> = [60, 180, 420].iter().flat_map(|m| *m..m + 10).collect();
    assert_eq!(held, expected);

    // Once the other job ends, the oldest starts, before the normal job.
    s.entries.remove(0);
    for e in &mut s.entries {
        e.heartbeat_at = 3600;
    }
    let v = decide(3600, &p, Some(&host()), &s).verdicts;
    assert_eq!((&v["1"], &v["3"]), (&Start, &Wait(Alone)));
    assert_ne!(v["2"], Start);
    // Outside its hours, a long job leaves the turn to one that may run now.
    let mut day = host();
    day.alone_left = None;
    s.entries.push(running(1));
    (s.drain, s.drain_rest_until) = (None, 0);
    s.entries[1].needs.max_time_seconds = Some(60);
    let v = decide(3600, &p, Some(&day), &s).verdicts;
    assert_eq!((&v["2"], &v["3"]), (&Wait(Alone), &Wait(Alone)));
    s.entries.pop();
    p.alone_wait_minutes = None;
    assert_eq!(decide(3600, &p, Some(&host()), &s).verdicts["3"], Start);
}

const DAY: u64 = 1_800_000_000;

/// A look at awake second `now` with an answer in each of the last minutes, oldest first.
fn look(now: u64, answers: &[Option<u64>]) -> warning::Look {
    let n = answers.len() as u64;
    warning::Look {
        now,
        wall: DAY + now,
        available: 25,
        swap_outs: 7,
        answers: (0..)
            .zip(answers)
            .map(|(i, &ms)| warning::Answer {
                at: DAY + now - 60 * (n - i) + 30,
                ms,
            })
            .collect(),
    }
}

const FAST: [Option<u64>; 3] = [Some(500); 3];

/// All conditions hold at second 1000, just so.
fn warned() -> Warning {
    Warning::default()
        .next(look(970, &FAST))
        .next(look(1000, &FAST))
}

#[test]
fn a_simulator_may_start_at_the_warning_only_if_every_condition_holds() {
    use warning::No;
    let w = warned();
    assert_eq!(w.allows(1000, 2, false), Ok(()));
    for level in [0, 1, 3, 4, 5] {
        assert_eq!(w.allows(1000, level, false), Err(No::Level));
    }
    assert_eq!(w.allows(1000, 2, true), Err(No::Starting));
    assert_eq!(w.allows(1010, 2, false), Ok(()));
    assert_eq!(w.allows(1011, 2, false), Err(No::Reading));
    assert_eq!(Warning::default().allows(5, 2, false), Err(No::Reading));
    let mut low = look(1000, &FAST);
    low.available = 24;
    assert_eq!(w.next(low).allows(1000, 2, false), Err(No::Available));
    for answers in [
        vec![],
        vec![Some(9); 2],
        vec![Some(501), Some(9), Some(9)],
        vec![Some(9), Some(501), Some(9)],
        vec![Some(9), Some(9), Some(501)],
        vec![Some(9), None, Some(9)],
    ] {
        let w = w.next(look(1000, &answers));
        assert_eq!(w.allows(1000, 2, false), Err(No::Service), "{answers:?}");
    }
    // Only the last three count.
    let w3 = w.next(look(1000, &[Some(900), Some(9), Some(9), Some(9)]));
    assert_eq!(w3.allows(1000, 2, false), Ok(()));
    // An answer is missing, the last one is old, or the clock was changed.
    for (i, shift) in [(0, -31), (2, -61), (2, 31)] {
        let mut l = look(1000, &FAST);
        l.answers[i].at = l.answers[i].at.saturating_add_signed(shift);
        assert_eq!(
            w.next(l).allows(1000, 2, false),
            Err(No::Service),
            "{i} {shift}"
        );
    }
}

#[test]
fn swapping_stops_starts_at_the_warning() {
    use warning::No;
    let swapped = |now| warning::Look {
        swap_outs: 8,
        ..look(now, &FAST)
    };
    // Also if nobody looked for a while: it may have been just now.
    for now in [1030, 5000] {
        let w = warned().next(swapped(now));
        assert!(w.paused(now) && w.untold);
        let w = w.next(swapped(now + 599));
        assert_eq!(w.allows(now + 599, 2, false), Err(No::Paused));
        let w = w.next(swapped(now + 600));
        assert_eq!(w.allows(now + 600, 2, false), Ok(()));
    }
    // The first look after a start of the Mac says nothing about the time before.
    let w = Warning::default().next(look(1000, &FAST));
    assert_eq!(w.allows(1000, 2, false), Err(No::SwapOuts));
    assert!(!w.paused(1000) && !w.untold);
    let w = w.next(look(1029, &FAST));
    assert_eq!(w.allows(1029, 2, false), Err(No::SwapOuts));
    assert_eq!(w.allows(1030, 2, false), Ok(()));
    // After a sleep, awake seconds don't tell how old the answers are.
    assert!(!w.outdated(1034, DAY + 1035) && w.outdated(1034, DAY + 1036));
}

#[test]
fn two_slow_answers_stop_starts_at_the_warning_for_ten_minutes() {
    use warning::No;
    for slow in [Some(1001), None] {
        let mut l = look(1000, &[slow, slow, Some(9), Some(9), Some(9)]);
        // The second one came 210 seconds ago.
        let w = warned().next(l.clone());
        assert_eq!(w.allows(1000, 2, false), Err(No::Paused));
        assert!(w.paused(1389) && !w.paused(1390));
        // With a time in the future, it would never end.
        let mut future = l.clone();
        future.answers[1].at += DAY;
        assert!(!warned().next(future).paused(1000));
        // One alone doesn't.
        l.answers[1].ms = Some(1000);
        assert_eq!(warned().next(l).allows(1000, 2, false), Ok(()));
    }
}

#[test]
fn answers_are_read_only_if_every_line_is_clear() {
    let read = |s| warning::answers(s).map(|a| a.iter().map(|a| (a.at, a.ms)).collect::<Vec<_>>());
    assert_eq!(read("5,20\n65,\n"), Some(vec![(5, Some(20)), (65, None)]));
    assert_eq!(read(""), Some(vec![]));
    for bad in ["5", "5,x\n", "x,5\n", "5,20\n\n", "5,20,1\n", "5,-1\n"] {
        assert_eq!(read(bad), None, "{bad}");
    }
    let many: String = (0..20).map(|i| format!("{i},1\n")).collect();
    assert_eq!(read(&many).unwrap()[0], (8, Some(1)));
}

#[test]
fn the_queue_starts_one_simulator_at_a_time_at_the_warning() {
    let on = |limits| Policy::with_limits(Some(r#"{"settleSeconds":0}"#), Some(limits), 12000);
    let p = on(r#"{"warningAnswers":"/a"}"#).unwrap();
    assert!(on(r#"{"warningAnswers":"a"}"#).is_err());
    let mut jobs: Vec<_> = (0..5).map(|i| job(i, 1)).collect();
    jobs[0].needs.sims = 2;
    jobs[1].needs.sims = 0;
    jobs[2].needs.alone = true;
    for j in &mut jobs {
        j.heartbeat_at = 1000;
    }
    let s = queue(jobs);
    let mut h = host();
    (h.pressure, h.warning) = (2, Some(warned()));
    let starts = |p: &Policy, h: &Host| {
        let d = decide(1000, p, Some(h), &s);
        let v = d.verdicts.iter().filter(|(_, v)| **v == Start);
        v.map(|(id, _)| id.clone()).collect::<Vec<_>>()
    };
    // Neither two simulators at once, nor a build, nor a job that runs alone.
    assert_eq!(starts(&p, &h), ["3"]);
    assert_eq!(starts(&on("{}").unwrap(), &h), [""; 0], "off by default");
    h.starting = true;
    assert_eq!(starts(&p, &h), [""; 0]);
    h.starting = false;
    h.pressure = 4;
    assert_eq!(starts(&p, &h), [""; 0]);
    // Normal again, but not for calmSeconds yet.
    h.pressure = 1;
    let mut s = queue(s.entries.clone());
    s.last_abnormal_pressure = Some(990);
    let d = decide(1000, &p, Some(&h), &s);
    assert_eq!(d.verdicts["3"], Wait(Memory));
    assert!(s.at_warning(1000, &h).is_err());
    (h.pressure, h.warning) = (2, None);
    assert_eq!(starts(&p, &h), [""; 0]);
    // The last one is still starting, whatever settleSeconds says.
    h.warning = Some(warned());
    for (at, verdict) in [(881, Wait(Memory)), (880, Start)] {
        s.last_sim_start = Some(at);
        assert_eq!(decide(1000, &p, Some(&h), &s).verdicts["3"], verdict);
    }
}

#[test]
fn a_small_job_without_simulators_may_start_at_the_warning() {
    let on = |limits| {
        Policy::with_limits(
            Some(r#"{"settleSeconds":0,"aloneHours":"23:30-00:30"}"#),
            Some(limits),
            12000,
        )
    };
    let p = on(r#"{"warningAnswers":"/a","warningJobMb":1000}"#).unwrap();
    assert!(on(r#"{"warningJobMb":0}"#).is_err());
    let mut h = host();
    (h.pressure, h.warning) = (2, Some(warned()));
    let small = |seq| {
        let mut e = job(seq, 0);
        e.heartbeat_at = 1000;
        e.needs.memory_mb = 1000;
        e.needs.max_time_seconds = Some(60);
        e
    };
    let verdict = |p: &Policy, h: &Host, e: &Entry| {
        let mut d = decide(1000, p, Some(h), &queue(vec![e.clone()]));
        d.verdicts.remove("0").unwrap()
    };
    let e = small(0);
    assert_eq!(verdict(&p, &h, &e), Start);
    for off in [
        "{}",
        r#"{"warningAnswers":"/a"}"#,
        r#"{"warningJobMb":1000}"#,
    ] {
        assert_eq!(verdict(&on(off).unwrap(), &h, &e), Wait(Memory), "{off}");
    }
    let no = |change: &dyn Fn(&mut Entry), why| {
        let mut e = small(0);
        change(&mut e);
        assert_eq!(verdict(&p, &h, &e), Wait(Memory), "{why}");
    };
    no(&|e| e.needs.memory_mb = 1001, "too big");
    no(&|e| e.needs.max_time_seconds = None, "no end");
    no(&|e| e.needs.alone = true, "timed");
    no(&|e| e.needs.sims = 2, "two simulators");
    // A lease that asks for more memory is no new job.
    let mut lease = small(0);
    grant(&mut lease, 0);
    let mut needs = lease.needs;
    needs.memory_mb = 100;
    let owner = Owner {
        pid: 1,
        start: (0, 0),
    };
    lease.grow = Some(Grow { owner, needs });
    assert_eq!(verdict(&p, &h, &lease), Wait(Memory));
    // The limits are the same as for a simulator.
    for level in [3, 4] {
        h.pressure = level;
        assert_eq!(verdict(&p, &h, &e), Wait(Memory), "level {level}");
    }
    h.pressure = 2;
    h.starting = true;
    assert_eq!(verdict(&p, &h, &e), Wait(Memory));
    h.starting = false;
    h.free_disk_mb = 0;
    assert_eq!(verdict(&p, &h, &e), Wait(Disk));
}

#[test]
fn a_small_job_is_the_one_start_at_a_time() {
    use std::time::Duration;
    let mut p = policy();
    (p.settle_seconds, p.warning_answers) = (0, Some("/a".into()));
    p.warning_job_mb = Some(1000);
    let mut h = host();
    (h.pressure, h.warning) = (2, Some(warned()));
    let small = |seq| {
        let mut e = job(seq, 0);
        e.heartbeat_at = 1000;
        e.needs.max_time_seconds = Some(60);
        e
    };
    let sim = |seq| {
        let mut e = job(seq, 1);
        e.heartbeat_at = 1000;
        e
    };
    let starts = |p: &Policy, s: &State| {
        let d = decide(1000, p, Some(&h), s);
        let v = d.verdicts.iter().filter(|(_, v)| **v == Start);
        v.map(|(id, _)| id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(starts(&p, &queue(vec![small(0), small(1), sim(2)])), ["0"]);
    assert_eq!(starts(&p, &queue(vec![sim(0), small(1)])), ["0"]);
    // It counts as starting for as long as a simulator, but not once it has ended.
    let mut s = queue(vec![small(0), small(1), sim(2), sim(3)]);
    grant(&mut s.entries[3], 0);
    let may = |p: &Policy, s: &State| s.may_start(Duration::from_secs(1000), p, &h, "3", 1);
    for (at, next) in [(881, vec![]), (880, vec!["1"])] {
        grant(&mut s.entries[0], at);
        assert_eq!(starts(&p, &s), next);
        assert_eq!(may(&p, &s), !next.is_empty());
        assert_eq!(s.at_warning(1000, &h).is_ok(), !next.is_empty());
    }
    grant(&mut s.entries[0], 990);
    // Another job's own place is no exception.
    s.last_sim_start = Some(0);
    assert!(!may(&p, &s));
    // It still counts after the setting was lowered or removed.
    for limit in [Some(100), None] {
        p.warning_job_mb = limit;
        assert_eq!(starts(&p, &s), [""; 0]);
        assert!(!may(&p, &s));
    }
    p.warning_job_mb = Some(1000);
    assert_eq!(starts(&p, &s), [""; 0]);
    s.entries.remove(0);
    assert_eq!(starts(&p, &s), ["1"]);
    assert!(may(&p, &s));
    // A lease that asks for one more simulator takes its turn like the others.
    let owner = Owner {
        pid: 1,
        start: (0, 0),
    };
    let needs = Needs {
        sims: 1,
        memory_mb: 500,
        ..Needs::default()
    };
    let mut lease = sim(0);
    grant(&mut lease, 0);
    lease.grow = Some(Grow { owner, needs });
    assert_eq!(starts(&p, &queue(vec![lease.clone(), small(1)])), ["0"]);
    lease.seq = 2;
    lease.id = "2".into();
    assert_eq!(starts(&p, &queue(vec![small(1), lease])), ["1"]);
}

#[test]
fn small_jobs_cannot_pass_a_simulator_for_ever() {
    let mut p = policy();
    (p.max_sims, p.settle_seconds, p.warning_answers) = (1, 0, Some("/a".into()));
    p.warning_job_mb = Some(1000);
    let mut h = host();
    h.pressure = 2;
    let mut s = queue(vec![job(0, 1), job(1, 1)]);
    grant(&mut s.entries[0], 0);
    let mut passed = 0;
    // A new small job comes every 10 seconds and ends after 20.
    for (seq, now) in (2..).zip((1000..2000).step_by(10)) {
        let w = Warning::default().next(look(now - 30, &FAST));
        h.warning = Some(w.next(look(now, &FAST)));
        s.entries.retain(|e| {
            e.needs.sims > 0 || !matches!(e.state, EntryState::Granted { at, .. } if now - at >= 20)
        });
        let mut e = job(seq, 0);
        e.needs.max_time_seconds = Some(60);
        s.entries.push(e);
        for e in &mut s.entries {
            e.heartbeat_at = now;
        }
        let d = tick(now, &p, Some(&h), &mut s);
        for e in &mut s.entries {
            if d.verdicts.get(&e.id) == Some(&Start) {
                assert!(now < 1000 + 60 * u64::from(p.overtake_minutes), "{now}");
                grant(e, now);
                passed += 1;
            }
        }
    }
    assert!(passed > 1);
}

#[test]
fn a_job_may_start_at_the_warning_only_in_a_place_of_its_own() {
    use std::time::Duration;
    let mut p = policy();
    (p.max_sims, p.settle_seconds, p.lend_minutes) = (2, 45, Some(2));
    let mut s = queue(vec![job(1, 2), job(2, 1)]);
    grant(&mut s.entries[0], 0);
    let mut h = host();
    (h.pressure, h.warning) = (2, Some(warned()));
    let may =
        |s: &State, h: &Host, id, sims| s.may_start(Duration::from_secs(1000), &p, h, id, sims);
    assert!(may(&s, &h, "1", 2) && may(&s, &h, "1", 1));
    assert!(!may(&s, &h, "1", 0), "for nothing");
    assert!(!may(&s, &h, "1", 3), "too small");
    assert!(!may(&s, &h, "2", 1), "still waiting");
    assert!(!may(&s, &h, "9", 1), "missing");
    // One of its places can be lent, but nobody uses it yet.
    h.empty_since.insert("1".into(), 0);
    assert!(may(&s, &h, "1", 2));
    grant(&mut s.entries[1], 900);
    assert!(!may(&s, &h, "1", 2) && may(&s, &h, "1", 1));
    // The same if only the memory for it is lent.
    let roomy = Policy {
        max_sims: 9,
        memory_budget_mb: s.entries.iter().map(|e| e.needs.memory_mb).sum::<u64>() - 1,
        ..p.clone()
    };
    let now = Duration::from_secs(1000);
    assert!(!s.may_start(now, &roomy, &h, "1", 2) && s.may_start(now, &roomy, &h, "1", 1));
    // Another job's simulator has just started.
    s.last_sim_start = Some(881);
    assert!(!may(&s, &h, "1", 1));
    s.last_sim_start = Some(880);
    assert!(may(&s, &h, "1", 1));
    // Its own place is as new.
    grant(&mut s.entries[1], 990);
    s.last_sim_start = Some(990);
    assert!(may(&s, &h, "2", 1) && !may(&s, &h, "1", 1));
    // Two in the same second: it isn't known whose simulator is starting.
    let before = s.entries[0].clone();
    grant(&mut s.entries[0], 990);
    assert!(!may(&s, &h, "2", 1) && !may(&s, &h, "1", 1));
    s.entries[0] = before;
    h.starting = true;
    assert!(!may(&s, &h, "2", 1));
}

#[test]
fn a_job_that_uses_far_more_than_it_asked_for_counts_at_what_it_uses() {
    let mut p = policy();
    (p.sim_memory_mb, p.memory_budget_mb) = (900, 7000);
    let mut e = job(0, 1);
    e.needs.memory_mb = 1000;
    grant(&mut e, 0);
    let mut small = job(1, 0);
    small.needs.memory_mb = 2000;
    small.heartbeat_at = 200;
    let mut s = queue(vec![e, small]);
    let mut h = host();
    let q = p.clone();
    let look = |h: &Host, s: &State| {
        let d = decide(200, &q, Some(h), s);
        (d.verdicts["1"].clone(), d.uses.get(&0).copied())
    };
    assert_eq!(look(&h, &s), (Start, None));
    h.overuse.insert("0".into(), 5000);
    assert_eq!(look(&h, &s), (Start, Some(5000)));
    h.overuse.insert("0".into(), 5001);
    assert_eq!(look(&h, &s), (Wait(Budget), Some(5001)));
    // Its simulator comes on top, whether it fits its share or not.
    for (memory, processes) in [(800, 4200), (1200, 3800)] {
        h.booted = vec![Booted {
            started: Some((1000, 0)),
            kind: Kind::Simulator,
            memory_mb: memory,
        }];
        h.overuse.insert("0".into(), processes);
        assert_eq!(look(&h, &s), (Start, Some(5000)));
        h.overuse.insert("0".into(), processes + 1);
        assert_eq!(look(&h, &s).0, Wait(Budget));
    }
    // One that has just started isn't measured yet. It counts with its usual share.
    h.booted[0].memory_mb = 0;
    for (processes, verdict) in [(4100, Start), (4101, Wait(Budget))] {
        h.overuse.insert("0".into(), processes);
        assert_eq!(look(&h, &s), (verdict, Some(processes + 900)));
    }
    // A place can be lent, but not memory that is in use.
    h.booted.clear();
    p.lend_minutes = Some(2);
    h.empty_since.insert("0".into(), 0);
    for (processes, verdict) in [(5000, Start), (5001, Wait(Budget))] {
        h.overuse.insert("0".into(), processes);
        let d = decide(200, &p, Some(&h), &s);
        assert_eq!((d.lent, &d.verdicts["1"]), (Some(0), &verdict));
    }
    // The end of that job would help, so the next in line keeps its turn.
    s.entries[1].next_since = Some(0);
    s.entries.push(job(2, 0));
    s.entries[2].heartbeat_at = 200;
    assert_eq!(
        decide(200, &p, Some(&h), &s).verdicts["2"],
        Wait(Order),
        "after overtakeMinutes"
    );
}

#[test]
fn overuse_counts_after_a_minute_until_the_job_is_back_within_its_request() {
    let mut o = Overuse::default();
    let mut at = |now, mb| {
        o = o.next(now, [("a".to_string(), (mb, 1000))].into());
        o.counted(now).get("a").copied()
    };
    // Not above 1.5 times, then above, but too short.
    assert_eq!(at(1000, 1500), None);
    assert_eq!(at(1010, 1501), None);
    assert_eq!(at(1040, 1500), None);
    assert_eq!(at(1050, 3000), None);
    assert_eq!(at(1080, 3000), None);
    assert_eq!(at(1109, 3000), None);
    assert_eq!(at(1110, 2000), Some(2000));
    // It stays until the request covers it.
    assert_eq!(at(1120, 1100), Some(1100));
    assert_eq!(at(1130, 1000), None);
    // Less than a minute, then not far enough above.
    assert_eq!(at(1140, 3000), None);
    assert_eq!(at(1165, 3000), None);
    assert_eq!(at(1190, 3000), None);
    assert_eq!(at(1200, 1100), None);
    // Nothing is known about a time without readings.
    for (now, counts) in [(1210, None), (1240, None), (1270, Some(3000))] {
        assert_eq!(at(now, 3000), counts);
    }
    assert_eq!(at(1301, 3000), None);
    // The time since the last reading doesn't count.
    at(1331, 3000);
    at(1351, 3000);
    assert_eq!(o.counted(1361).len(), 0);
    let mut at = |now, mb| o = o.next(now, [("a".to_string(), (mb, 1000))].into());
    at(1361, 3000);
    assert_eq!(o.counted(1391).len(), 1);
    assert_eq!(o.counted(1392).len(), 0);
}

#[test]
fn one_place_in_which_nothing_has_run_for_long_is_lent() {
    let mut p = policy();
    (p.max_sims, p.sim_memory_mb, p.memory_budget_mb) = (2, 900, 2000);
    p.lend_minutes = Some(2);
    let holder = |seq| {
        let mut e = job(seq, 1);
        e.needs.memory_mb = 1000;
        grant(&mut e, 0);
        e
    };
    let mut new = job(3, 1);
    (new.heartbeat_at, new.needs.memory_mb) = (200, 900);
    let mut s = queue(vec![holder(1), holder(2), new.clone()]);
    let mut h = host();
    let look = |h: &Host, s: &State, p: &Policy| {
        let d = decide(200, p, Some(h), s);
        (d.verdicts["3"].clone(), d.lent)
    };
    // Empty for too short a time, then long enough.
    h.empty_since.insert("1".into(), 81);
    assert_eq!(look(&h, &s, &p), (Wait(Full), None));
    h.empty_since.insert("1".into(), 80);
    assert_eq!(look(&h, &s, &p), (Start, Some(1)));
    // It gives at most simMemoryMb.
    s.entries[2].needs.memory_mb = 901;
    assert_eq!(look(&h, &s, &p).0, Wait(Budget));
    s.entries[2].needs.memory_mb = 900;
    p.lend_minutes = None;
    assert_eq!(look(&h, &s, &p), (Wait(Full), None));
    p.lend_minutes = Some(2);
    // Once lent, a second empty place isn't lent as well.
    h.empty_since.insert("2".into(), 0);
    grant(&mut s.entries[2], 190);
    let mut next = new;
    (next.id, next.seq) = ("4".into(), 4);
    s.entries.push(next);
    assert_eq!(decide(200, &p, Some(&h), &s).verdicts["4"], Wait(Full));
    // The holders boot after all: their places count again, whatever the last note says.
    s.entries.remove(2);
    for start in [100, 101] {
        h.booted.push(Booted {
            started: Some((start, 0)),
            kind: Kind::Simulator,
            memory_mb: 0,
        });
    }
    let d = decide(200, &p, Some(&h), &s);
    assert_eq!((&d.verdicts["4"], d.lent), (&Wait(Full), None));
}
