# `leansim queue`: one place that decides what runs on a Mac

Status: implemented. Off until you use a queue command.

## Problem

On the test Mac, jobs took turns by appointment, and the shared simulator pool
refused a request at once when memory or disk was short. So the Mac was often
idle, although six simulators had run together without memory pressure.

The queue replaces both. A job states what it needs, waits, and starts by
itself. The queue creates no simulators. `leansim pool`, another pool or the job do.

## Commands

    leansim queue run     --project P [needs] [--max-time DUR] [--wait DUR] -- CMD [ARGS...]
    leansim queue submit  --project P [--json] [needs] [--max-time DUR] [--wait DUR] -- CMD [ARGS...]
    leansim queue acquire --project P [needs] --ttl DUR [--wait DUR]
    leansim queue renew   ID [--sims N]
    leansim queue grow    ID --sims M [--wait DUR]
    leansim queue release ID
    leansim queue status  [--json]
    leansim queue cancel  ID
    leansim queue first   ID

Needs: `--sims N` (default 1, 0 for heavy work without simulators),
`--memory MB` (default: `simMemoryMb` for each simulator; required with
`--sims 0`), `--disk GB` (default: `simDiskGb` for each simulator),
`--background`, and `--alone` (only `run` and `submit`, requires `--max-time`),
which may add `--hold`.

- A command that has to wait says why once, on stderr.
- `run` waits, runs the command and exits with its exit code, or 128 + the
  signal that ended it. The command gets the caller's environment, folder and
  output. It runs in its own process group, so it can't read from a terminal:
  its input is `/dev/null` if the caller's input is one. SIGINT, SIGTERM and
  SIGHUP are passed on to the group, which then has 10 seconds to end. Signals
  that the caller ignores, as with `nohup`, stay ignored.
- `submit` starts `run` in a new session, with output in `logs/ID.log`, and
  returns the ID and log path once the job is in the queue. A restart of the Mac
  ends the job. leansim installs no background service. `status` lists the exit
  codes of the last 50 jobs. It is for agents whose shell calls are limited to a
  few minutes. A tool that kills every descendant process kills this one too.
- `acquire` prints an ID once admitted. The grant ends `--ttl` after the last
  `renew`, at most `acquireMaxMinutes`. It is for work that no single process
  holds, so a crash of its user is noticed only when it expires. `renew
  --sims N` also gives simulators back, with their share of memory and disk; it
  never adds any. `renew` and `release` fail for a grant that has ended. Prefer `run`.
- `grow` waits for M **additional** simulators (M > 0) at the original
  sequence and priority, then prints the same ID once. Each new simulator
  uses the policy's memory and disk defaults. The queue adds all three
  amounts together under the lock. Only one grow can wait per grant.
  While it waits, `renew` cannot give back the last simulator.
  Keep renewing a retained grant during the wait. Growth leaves its expiry
  unchanged. Expiry or release during the wait ends growth with exit 1.
  Timeout, `cancel ID`, SIGINT or SIGTERM remove only the pending request.
  Use a bounded `--wait` when keeping places, since two holders can each
  need the other's places. Release unused grants when done.
- When `renew ID --sims 0` gives back the last simulator, the next `grow`
  replaces the empty grant with a regular waiter in one transaction. It holds
  nothing against an `--alone` job. The original TTL starts again on admission.
  Timeout or cancellation removes the entry.
  A grant acquired with `--sims 0` keeps its memory and disk during growth.
- During growth, `status` lists a retained grant and its wait under the same
  ID. The JSON waiting row has `grow: true` and describes only the extra request.
- `--max-time` stops the job like `cancel` does.
- The queue's own exit codes: 75 `--wait` ran out, 65 can never fit (the message
  names the limit), 124 `--max-time` reached, 130 cancelled, 126 or 127 the
  command can't be started.
- Inside a granted job (`LEANSIM_QUEUE_ID` is set and that grant is live),
  `run` starts its command at once if it asks for no more than the grant has.
  Commands that run at the same time share the grant, and the job must keep
  their sum within it. A larger `run`, `--alone`, `--max-time`, `submit`, `acquire` and `grow` are
  refused, because waiting there could wait for itself.

Ask the queue first and lease simulators from a pool inside the job. A job that
holds a pool lease while it waits can block the job ahead of it.

## Admission

One pure function in `leansim-core` decides. It walks the waiting jobs in order
and reserves what it grants before it looks at the next, so every `Start` in one
answer can be carried out in any order:

    decide(now, policy, host, state) -> for each waiting job:
        Start | Wait(full | memory | budget | disk | alone | window | order | host | jobs | processor | guard) | TooBig

It has no clock, files or processes, so tests can state every rule directly.

1. Order: normal jobs before `--background`, then by arrival. Normal jobs can
   keep background jobs waiting without limit.
2. A booted simulator or emulator takes the oldest available place granted
   before it started. Added places count from the time growth succeeds.
   Shrinking returns the newest places first. Boots without a matching place
   count as *outside*. In use = simulators of grants + outside ones.
   The start times come from the process table. An emulator that is the job's own
   command belongs to that job, although its process is older than the place.
3. `full`: in use + requested > `maxSims`, or > `fillTo` for `--background`.
4. `memory`: the pressure level is not normal or was not normal in the last
   `calmSeconds`. `warningAnswers` has an exception for simulators.
   `budget`: grants + outside + this request exceed `memoryBudgetMb`. An outside
   simulator or emulator counts as its measured size, at least `simMemoryMb`.
   One that belongs to a grant adds what it uses beyond its share of the grant.
   A simulator is measured from its third minute on, so that starting it
   doesn't block others. The state stores `budget` as `memory`, because
   processes of an older build may still be reading it.
   With `lendMinutes`, a place in which nothing has run for that long doesn't count, nor
   does its memory, up to `simMemoryMb`. So another job may start. The grant keeps its
   place: when something boots in it, it counts again at once, even if that is one more
   than `maxSims`. Only one place is lent at a time. The times are in `empty/state.json`.
   With `countOveruse`, a job whose own processes have used more than 1.5 times its
   request for a minute counts at what it uses, with its simulators and emulators, until
   its processes are back within the request. Nothing is stopped. Leases have no process
   of their own, so this doesn't cover them. The readings are in `overuse/state.json`.
   Measuring takes too long for the queue's lock. One waiting process does it every
   5 seconds and stores the result in `measured/state.json` for the others.
5. `disk`: free disk - what grants stated - this request < `minFreeDiskGb`.
   What a grant has already written is counted twice until it ends. That errs
   on the safe side.
6. `order`: a job with simulators waits `settleSeconds` after the last start of
   one.
7. Overtaking: later jobs may pass a blocked job. Once a job has been next in
   line and blocked for `overtakeMinutes`, nothing passes it (`order`), and a
   background job never passes a blocked normal one. A job holds others back
   only while the end of current grants would let it start. If outside
   simulators, pressure or a full disk block it, holding others back frees
   nothing, so they may pass. For growth, the retained places count as
   in use. The queue checks the combined size for `TooBig` and for whether
   ending other grants would help. Only the extra places need to fit now.
8. `--alone` needs no other grant and no outside boot. Its `--max-time` must
   fit the time left in `aloneHours` (`window`), unless it is at most
   `aloneShortMinutes`. These short jobs can run even without `aloneHours`.
   With `--hold`, when only grants stand in the way, later jobs wait up to `drainMinutes`
   (`alone`). If the grants last longer, all drains pause for `drainMinutes`.
   Jobs keep their places.

   A grant that needs the short exception records `drainMinutes` at admission.
   For that long after removal, short jobs go last, after
   background work. They can start on a free Mac but reserve nothing and
   hold nobody back. A short job that fits the remaining window follows the
   ordinary `--alone --hold` rules throughout.

   Without `--hold`, an `--alone` job always goes last, reserves nothing and
   holds nobody back. The state stores it as `background`, so older builds
   read it. Holding back is opt-in, because one forgotten flag could stop
   every other job. It starts when nothing runs and no other job can start,
   so on a busy Mac it may wait without limit unless `aloneWaitMinutes` is set. It causes no pause for others
   after it ends.
9. `TooBig`, at once or after a policy change: more than `maxSims`, `fillTo`
   for `--background` without `--alone`, `memoryBudgetMb`, or
   `aloneMaxMinutes` for `--alone`.
   Longer than `aloneShortMinutes` also requires a long enough `aloneHours`.

Pressure, free disk and the process table are read under the same lock that
stores the grant, right before each start. Two jobs can't both take the last
place, and work outside the queue (container builds, renders) counts through
pressure. A process that boots a simulator just afterwards isn't seen until the
next decision. If the host can't be read, nothing starts (`host`).

## State and crashes

There is no daemon. Everything is in one directory,
`~/Library/Application Support/leansim/queue` (mode 700, files 600):
`state.json`, replaced atomically under the directory's lock; `events.jsonl`;
and `logs/ID.log`, removed on a later submit once inactive and over a week old. The lock is held for
the reading above and one small write, never while `simctl` or a job runs. It is
tried for 10 seconds and never broken. `status` needs no lock.

`run` starts the job's process before it joins the queue and holds it at a pipe.
The entry names both processes, by PID and start time, from the beginning. After
the grant is stored, the pipe opens and the held process becomes the command,
with the same PID. If leansim dies earlier, the pipe closes and the process
exits. So at no point does a job run without a grant, or a grant without an
owner. A grant ends when both processes have ended or its time is up; a waiting
entry when its leansim has ended. Every command that takes the lock checks this
first. A zombie or a reused PID counts as ended. If a process can't be
inspected, the entry stays.

Each waiting process checks every 5 seconds and starts only its own job. One
that has been silent for 60 seconds, for example because it is suspended, is
skipped until it checks again, and keeps its place in line.

`first` lets a waiting job trade places so that it precedes all others of its
kind (normal, background, alone without `--hold`). It stops nothing, and the
others keep their order. It adds no state field.

`cancel` removes a waiting entry and marks a running one. The leansim that owns
it stops its job: SIGTERM to the job's process group, SIGKILL after 10 seconds.
The group leader is reaped last, so the group's number can't be reused. No other
process is ever signalled: if that leansim is gone, `cancel` prints the job's
PID instead. Processes that a job leaves behind after it ends normally are
neither stopped nor counted.

Durations use the clock that stands still while the Mac sleeps, so sleep expires
nothing. Only `aloneHours` and the times in records use the wall clock.
`aloneHours` is in the Mac's time zone, whatever `TZ` says, may pass midnight,
and its remaining length is computed from real instants, also when daylight
saving time changes. Entries from before a restart (another boot session) are
dropped; counters stay. State that is damaged or from another version is never
treated as empty: the queue starts nothing and names the file to delete once no
job runs.

Simulators left by a crashed job stay counted while they are booted. Cleaning
them up remains the job of the pool that made them.

## Policy

`~/.config/leansim/queue.json`, every field optional, unknown fields ignored,
read before each decision. An unreadable file refuses admission instead of
falling back to defaults.

| Field | Default | 16 GB test Mac |
|---|---|---|
| `maxSims` | 4 | 6, the most measured there |
| `goalSims` | `maxSims` | 5; only published as `mac_sim_goal`, decides nothing |
| `fillTo` | `maxSims` - 1, at least 1 | 5 |
| `memoryBudgetMb` | a third of physical memory | 5700, for 6 simulators |
| `simMemoryMb` | 950 | 950 |
| `simDiskGb` | 2 | 2 |
| `minFreeDiskGb` | 20 | 40 |
| `calmSeconds`, `settleSeconds` | 15, 10 | same |
| `overtakeMinutes`, `drainMinutes` | 10, 30 | same |
| `aloneHours` | none, only short runs qualify | a daily window, `"HH:MM-HH:MM"` |
| `aloneShortMinutes` | 0 (off) | 15 |
| `aloneMaxMinutes` | 120 | 120 |
| `acquireMaxMinutes` | 30 | 30 |
| `metricsFile` | none | a `.prom` file in the node_exporter text folder |

### Limits that protect the rest of the Mac

`~/.config/leansim/limits.json`, next to it. Everything is off without the file.
Versions before these limits refuse unknown fields in `queue.json`, so the limits
have a file that those versions don't read.

| Field | Default | Meaning |
|---|---|---|
| `maxJobs` | none | jobs without simulators at a time, such as builds; a running one can still grow |
| `countOveruse` | false | a job that uses far more memory than it asked for counts at what it uses |
| `lendMinutes` | none | once a place has been empty for this long, it may be lent |
| `aloneWaitMinutes` | none | an `--alone` job without `--hold` that has waited this long may hold back new jobs for `drainMinutes` |
| `warningAnswers` | none | absolute path of a file with the answer times of a service; allows starts at the memory warning, see below |
| `warningJobMb` | none | with `warningAnswers`, jobs without simulators that ask for at most this much memory may start at the warning too |
| `maxBusyPercent`, `busySeconds` | none, 30 | nothing starts once the processors were at least this busy for so long |
| `guardUrl`, `guardMs`, `guardCalmSeconds`, `guardMaxSeconds` | none, 1000, 60, 300 | nothing starts while this service on the Mac answers badly |

Such a turn is always the first `drainMinutes` of a period of `aloneWaitMinutes`, and
only one job has it. So no more than one drain is lost in each period, however many
jobs wait. If it brought nothing, the job yields again for as long as it had waited.

The processors count by their real busy time between two readings about 5 seconds
apart, not by the load average, which falls for minutes after the work has ended.
The first reading below the limit lets jobs start again. After a time without
readings, one second decides, and a saturated Mac holds at once.

The service answers well if a status of 2xx or 3xx arrives within `guardMs`. Two
bad answers in a row hold back all starts until it has answered well for
`guardCalmSeconds`, but for `guardMaxSeconds` at most: a service that is down for
another reason must not close the queue. Status then says so, and the guard holds
again only after the service has recovered. The address must be on this Mac and use `http`. leansim makes
no other connection.

One waiting process takes the reading outside the queue's lock and stores it in
`guard/state.json`. The others use it. Running jobs are never touched. The wait
reasons are `jobs`, `processor` and `guard`, in the status and in
`mac_sim_jobs_waiting`. The queue's state and `mac_sim_wait_seconds_total` count
them as `full` or `memory`, because older versions can still be waiting and
refuse words they don't know.

#### Starts at the memory warning

macOS has three levels of memory pressure: normal (1), warning (2) and critical (4).
Without `warningAnswers`, nothing starts unless the level is normal. With it, one
simulator may also start at the warning, if all of this is true at that moment:

1. The level is the warning, not critical.
2. At least 25% of memory is available (`kern.memorystatus_level`).
3. Nothing was swapped out in the last 30 seconds.
4. The watched service answered within 500 ms on each of the last three checks. The
   last check is at most 90 seconds old, and so is each one before it when the next came.
5. No other simulator is starting. The queue can't see when a simulator has settled that
   it gave a place, so that one counts as starting for 2 minutes. The next start needs all
   of these checks again.
6. The last reading of memory is at most 10 seconds old, and the Mac hasn't slept since.

A reading that is missing, old or unreadable counts as a no.

These starts stop by themselves for 10 minutes when something is swapped out, or when
two answers in a row took longer than 1 second or didn't come. The event `warning
paused` says so, in rare cases twice. The same goes for memory that was swapped out while nobody took a
reading. The first reading after the Mac started has nothing to compare with, so only the
30 quiet seconds follow it.

At the normal level only the ordinary rules count, with `calmSeconds`. The queue lets a
job start at the warning only if it asks for exactly one simulator and doesn't run alone. Jobs without simulators and larger jobs wait for the normal level.

`warningJobMb` makes an exception for small jobs without simulators: they may start under
the same conditions if they ask for at most that much memory, have a `--max-time` and don't
run alone. Such a job is the one start at a time, too. Nothing else starts at the warning
until it has ended or run for 2 minutes. The same goes for any other job without
simulators that has just started at the normal level. Bigger builds keep waiting at the
warning, because they push the
memory of idle programs into compression. A small job that uses much more than it asked for
counts at what it uses (`countOveruse`), but isn't stopped.

A job that already has its places asks `Queue::start_at_warning` before each simulator.
It must have a live grant with enough places, and a place that another job uses at the
moment (`lendMinutes`) isn't one of them. The caller keeps the `Start` it gets until its
simulator has settled or failed. The start also ends with the caller's process, and after
10 minutes in any case. Then memory is read again before the next one. Both ways ask the
same function, `Warning::allows`.

leansim doesn't ask the service. Another program does, once a minute, and keeps the last
answers in the file, oldest first: one line of `SECONDS,MILLISECONDS` for each check,
with the time in seconds since 1970, and nothing after the comma if no answer came. Any
other line makes the file unreadable.

The events `start` and `granted` have `atWarning` with the available memory, the pages
swapped out since the Mac started and the last three answers. The readings are in
`warning/state.json`, the start that is under way in `start/state.json`. Versions
without this rule read neither and start nothing at the warning.

### Changing settings

`aloneShortMinutes` cannot exceed `aloneMaxMinutes`. Older versions refuse
the new field. Install leansim first, then edit the policy. To go back,
let grants using the short exception finish, remove the field and run one
queued command with the new version to clear the rest timer from state
before installing the older version.

## Records

`events.jsonl` has one line per queued, granted, released, refused, cancelled,
expired and lost event, with time, ID, project, needs, exit code, and seconds
waited for each reason. A pending increase adds `grow` to the grant in state
with the waiting process and extra needs. Its queued and unsuccessful
events show the extra needs in `grow`. A successful grant event shows the
new total in `needs` and counts as one admission. The same owner and
heartbeat checks apply to the waiting process as for acquire. A dead
grower loses only its wait.
Before downgrading, let pending increases, grants with added places and
zero-sized grants leave the queue. The log is rotated at 5 MB, keeping one
old file. Neither it nor `state.json` contains the command, its arguments
or the environment. The log
of a submitted job contains whatever the job prints. The state decides; a crash
or a full disk can lose an event but not a grant.

When a job of `run` or `submit` ends, the queue notes what it leaves running: processes
that it started, and simulators in its places. Status lists them for as long as they run,
for the last 20 such jobs, and a `left` event records them. The queue stops none of them.
A process counts if it is in the command's process group, or if its parent still ran at one
of the looks, every 2 seconds. A daemon that leaves both at once is missed. A simulator
is matched by its place, so with several jobs it can be named for the wrong one.

With `metricsFile` set, the queue replaces that file whenever it stores its
state, at least every 30 seconds while a job waits. It
refuses to replace a file that it didn't write.

- `mac_sim_jobs_waiting{reason}` gauge: `memory` is macOS's memory pressure, `budget`
  is `memoryBudgetMb`; `mac_sim_oldest_wait_seconds` gauge
- `mac_sim_places_empty` gauge: simulator places in which nothing runs. Status shows
  them at each job.
- `mac_sim_leases{project}` gauge: places given out; `mac_sim_leased{project}`
  gauge: the simulators they hold. With no grants, both show `other` as 0.
- `mac_sim_goal` gauge: `goalSims`; `mac_sim_limit` gauge: `maxSims` at the moment
- `mac_sim_grants_total`, `mac_sim_wait_seconds_total{reason}`,
  `mac_sim_refusals_total{reason="timeout|too_big|cancelled|error"}` counters, kept
  across restarts. Waiting seconds are added up over all waiting jobs, each
  interval once.

Every reason is always written. Project names are 1 to 32 characters from
`a-z0-9-`. After 30 of them, further ones count as `other`. If the last leansim
is killed, the gauges stay as they were until the next queue command, so check
the file's age.

## Limits

- The queue is cooperative. A process that boots a simulator itself is counted
  but not stopped.
- One user account on one Mac. Accounts don't see each other's queues, and a home
  folder shared between Macs isn't supported.
- If someone boots a simulator while a new grant has not used its own yet, it is
  counted as that job's until the job boots its own.
- Waiting frees neither memory nor disk. If pressure is raised with no
  simulator running, jobs wait until it falls or `--wait` runs out.
- Stated memory is trusted. `status` shows it next to what the booted
  simulators use, so wrong values can be seen.
- `--alone` keeps other queued jobs away, not other programs.

## Tests

Pure tests for every numbered rule and for overtaking, draining and order; a
randomized test for resource limits and finite backlogs, a test that ordinary
work passes an older short waiter after release or owner loss, and process tests with a
temporary state directory and fake host readings for crashes at each step, 20
processes racing for one slot, suspended waiters, cancel, expiry, nested use,
exit codes and PID reuse. No test boots a simulator.
