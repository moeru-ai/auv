# Scheduled input: input with deadlines (design)

Date: 2026-12-24. Classification: design only (owner-approved design task).
Status: **accepted by the owner on 2026-12-24**, with the decisions below. No
code has landed. The owner approved implementing the slices in §11 in order;
each slice still lands as its own reviewed PR.

Base: `origin/main` f6bf5ea8 (#509). File:line citations refer to that commit
unless they name an open PR branch.

Related:
- [Held-input contract](2026-09-18-held-input-design.md), [keyboard hold contract](2026-09-24-keyboard-hold-contract.md)
- [Mouse motion streaming design](2026-08-05-mouse-motion-streaming-design.md)
- [Pointer position reference](2026-10-09-pointer-position.md)
- [osu! apps folder](../apps/osu/INDEX.md)
- Open PR train this design builds on: #522 (`split/A1-capture-stream-contract`,
  `host_monotonic_ns` + `FrameTime`), #545 (`S2-wayland-keyboardless-seat`),
  #547 (`I1-linux-click-plan`), #548 (`I3-uinput-session-keymap`),
  #549 (`I2-linux-input-timing`), #551 (`I4-input-timing-evidence`),
  #553 (`I5-uinput-output-layout`).
- Status update (2026-12-29): that whole train is on main. #522 was split
  into the #558–#562 stack, and #559 landed `host_monotonic_ns` and
  `FrameTime` in `crates/auv-driver-common/src/capture_stream.rs`, so the
  "if #522 has not merged" branch in §3 no longer applies. #544, #545,
  #547, #548, #549, #551 and #553 have merged too. The file:line citations
  below were not re-pinned and still refer to f6bf5ea8 or the named branch.

## Decisions (2026-12-24)

Owner answers to §12:

| Question | Decision |
| --- | --- |
| Q1 roundtrip policy | **Flush-only inside schedules**, with a blocking confirmation only at start and end (§7.1). Rationale accepted: like many remote-desktop implementations, AUV tracks the low-latency position it commands and draws its own cursor from it. Owner left the details to the implementer: one-shot calls keep their roundtrip until the own-cursor drawing exists for them (separate slice). |
| Q3 lateness | **Configurable.** `edge_budget` and `on_exceeded` are per-schedule options. Defaults stay `4 ms` + `DeliverLate`. Replays may choose `Abort`. |
| Q5 MCP / invoke | **Yes.** Slice 10 (finite `input.runSchedule` over invoke and MCP) is in scope. |
| Q7 G4 off-output | **Option C:** `Clamp` by default in schedules, `Reject` stays for one-shot calls. |
| Q7 G6 holds | **Option A:** schedule-scoped concurrent holds. |
| Q10 realtime | Owner unsure. Implementer decision: **off by default.** A schedule can request `SCHED_FIFO` (via rtkit where present). Refusal is not an error: the schedule runs at normal priority, and the result records which priority applied. |
| Q11 names | **Accepted:** `InputReport`, `InputEdge`, `InputSchedule`, `ScheduleTiming`, `RunInputSchedule`, `auv.driver.input_schedule_log`. |

The owner was not asked Q2, Q4, Q6, Q8 or Q9. These implementer calls stay open to owner change:

- Q2: bare `i64` `*_ns` on the host monotonic clock, as in `FrameTime`.
- Q4: `host_now_ns` in `Accepted`. No separate clock RPC.
- Q6: uinput's quick-release holdback is reported as a backend limit, with no validation rejects.
- Q8: verify the unit in the macOS slice before setting `CGEventSetTimestamp`.
- Q9: injected-event tagging is deferred.

## 1. Problem

AUV input is a set of one-shot, blocking primitives: `move_to`, `mouse_down`,
`mouse_up`, `key_down`, `click_at`. A caller that needs input at exact times,
such as a rhythm game, a replay of a recorded run, or a model loop that plans
ahead, has to bring its own scheduler. On 2026-12-24, AUV main played
osu!lazer 12/12 SS through `InputBackend::WaylandVirtual`. It used a
client-side `clock_nanosleep` + spin scheduler that was copied from the October
C injector (`~/Dev/auv-split/notes/osu-auv-play.md`). Timing was good enough for
osu!. These AUV gaps came from that run:

| Gap | Current behavior | Where |
|---|---|---|
| G2 roundtrip per call | `move_to`, `button` and `key_transition` each end in a blocking `wl_display` roundtrip. Compositor frame work becomes caller latency: write lateness p99 0.37 ms and max 5.5 ms. The flush-only C injector has 0.03 / 2.5 ms. | `crates/auv-driver-linux/src/native/wayland_virtual.rs:217-220, 229, 260, 344` |
| G3 move + press not atomic | `mouse_down` calls `backend.move_to` and then `backend.button`. That is two frames and two roundtrips. Each `mouse_down` and `key_down` also spawns a timeout watcher thread. Each move allocates a new backend `Arc`. | `crates/auv-driver-common/src/mouse_input.rs:179, 196, 218-241`; `keyboard_input.rs:181-195`; `crates/auv-driver-linux/src/session.rs:549-555` |
| G4 off-output points rejected | Wayland virtual returns `no Wayland output contains point`. uinput rejects points outside its single output. | `wayland_virtual.rs:444-456` (error at `:452`); `native/uinput.rs:218-228` |
| G5 timestamps not monotonic | Wayland virtual `time` is milliseconds since the session opened. Fixed separately. This design depends on that fix. | `wayland_virtual.rs:105, 213-215` |
| G6 no concurrent holds | Only one button per logical mouse. A holding mouse blocks admission of all other mice. Linux `key_down` uses `controller.down` and not `down_independent`. | `mouse_input.rs:133, 172-175`; `crates/auv-driver-linux/src/keyboard.rs:96-98`; `keyboard_input.rs:132-143` |
| G7 no deadline / write-time API | The caller sleeps and stamps its own times. With G2, a stamp taken after the call includes the roundtrip. | No API. `input_cancellation::wait_until` (`input_cancellation.rs:43-65`) is a Condvar wait, so it has no sub-millisecond precision. |

The T-141 proposals S1/S3 (`InputReport` + `submit_at` / `run_schedule`) and
the DeskFleet input idea are the starting points (history §5). Pointer motion is
unordered and latest-wins. Clicks and keys are reliable. Button events carry
coordinates. Reports carry epoch, sequence and `release_all`.

## 2. Goals and non-goals

Goals:

1. One typed API that delivers an **input report**, an atomic set of pointer
   position plus button and key edges, **at a deadline** on one host monotonic
   clock. That clock is the same one that stamps capture stream `FrameTime`.
2. A **schedule**: an ordered, append-only stream of deadline reports, executed
   by a driver-owned thread with sleep + spin. Callers no longer need their own
   real-time loop.
3. **Evidence** per report: when the write started, when it returned, how late
   it was, and whether it was coalesced or clamped. Records stay bounded for
   high-rate streams.
4. A **defined missed-deadline policy**: motion can be coalesced, and edges are
   delivered late with a reason or the schedule aborts. Edges are never dropped
   silently.
5. **Safety**: everything a schedule pressed is released on finish, cancel,
   error, disconnect, drop or Runner shutdown, in reverse order.
6. The same execution path for library, Runner gRPC (SDK), invoke/CLI and MCP,
   following the Current Contract Seam in `AGENTS.md`.
7. Per-backend mapping for Linux (zwlr/zwp, uinput, EIS), Windows (`SendInput`)
   and macOS (`CGEvent`).
8. Acceptance bar: on the osu! probe, AUV through a schedule matches the
   October C injector. That means write lateness p99 ≤ 0.05 ms, jitter (c)
   ≤ 2 ms, and 0 late edges beyond the policy.

Non-goals (`TODO` markers go at the code sites when slices land):

- **No semantic verification.** A delivered report is not consumption
  evidence. `InputActionResult.verified` stays `false`
  (`crates/auv-driver-common/src/input.rs:625-629`).
- **No cross-host clock sync protocol.** Remote callers anchor schedules to
  host time that the Runner reports (§4.4). Running NTP or PTP is out of scope.
- **No gesture timing policy in schedules.** Settle, hold and modifier waits
  (`InputTiming`, #549) belong to one-shot gestures. A schedule delivers exactly
  what it is given, at the times it is given.
- **No change to existing RPC semantics.** `MoveMouse` and `StreamMouseMotion`
  keep their contracts (`proto/auv/api/driver/v1/input.proto:167-190`).
- **No window-targeted (background) schedules in v1.** Only
  `InputTarget::Foreground`. Window routes such as macOS PID posting and Windows
  posted messages are a later slice.
- Wheel or axis edges, touch, pen and text (IME) in reports are deferred. §4.1
  lists the reserved slots.
- Real-time priority is never required. It is opt-in and best effort, and the
  evidence records whether it was granted.

## 3. The clock

**Decision (proposed):** one host monotonic clock for input and capture. It is
the function `host_monotonic_ns()` from #522
(`split/A1-capture-stream-contract:crates/auv-driver-common/src/capture_stream.rs:19-68`):

- Linux `CLOCK_MONOTONIC`. That is the domain of PipeWire `pts`, EIS frame
  timestamps (`native/eis.rs:587-601`), libinput and evdev event times.
- macOS `CLOCK_UPTIME_RAW` (the `mach_absolute_time` domain of SCK PTS).
- Windows QPC in ns (the WGC `SystemRelativeTime` domain).

`FrameTime { source_time_ns, source_kind, arrival_time_ns, source_sequence }`
(`capture_stream.rs:96-116`) is already in this domain. A report deadline
`at_ns` and a frame `arrival_time_ns` can therefore be compared directly. The
caller can then say "click 3 ms after the frame where the circle appeared" with
no clock conversion. This is the reason the schedule uses this clock.

Shape choices:

- **(Recommended) Reuse the `i64` ns convention of `FrameTime`.** Fields are
  named `*_ns`, and no newtype is added. AGENTS.md forbids a second primitive
  for the same concept. `FrameTime` already uses bare `i64` ns, so a `MonoTime`
  newtype for input alone would be a duplicate.
- Alternative: a `HostInstant(i64)` newtype (provisional) that both capture and
  input migrate to. It is safer against unit mix-ups, but it touches #522
  consumers. This is open question Q2.

Ownership: `host_monotonic_ns` lives in the capture stream module in #522.
Slice 1 moves it to a small `clock` module in `auv-driver-common` (`pub fn`,
re-exported by the `capture_stream` path). If #522 has not merged by then,
slice 1 lands the function and #522 rebases onto it. Either way there is one
definition.

Platform event timestamps (G5): every backend that sends an explicit event
time takes it from this clock at write time:

- Wayland virtual: `time` = `host_monotonic_ns() / 1_000_000` truncated to
  `u32`. That matches libinput devices on the same seat. This is the separate G5
  fix.
- EIS: already `CLOCK_MONOTONIC` µs.
- uinput: the kernel stamps events at injection.
- Windows: `MOUSEINPUT.time = 0` (`crates/auv-driver-windows/src/input.rs:768-782`)
  lets the system stamp. That stays.
- macOS: `CGEventSetTimestamp` with the write time. This needs a check that
  `CGEventTimestamp` is in `mach_absolute_time` units on Apple Silicon, where
  ticks are not ns (Q8).

## 4. Typed API

All names are provisional. Visibility is minimal. Types that frontends must
build are `pub` in `auv-driver-common`. Everything else is `pub(crate)`.

### 4.1 Input report

```rust
// auv-driver-common::input_schedule (provisional module name)

/// One atomic set of input changes. The driver applies the pointer position
/// first, then the edges in the given order, in one backend frame where the
/// backend has frames (§7).
#[derive(Clone, Debug, PartialEq)]
pub struct InputReport {
  /// Absolute target in logical screen coordinates. `None` keeps the
  /// position. Button edges in the same report happen at this position.
  pub pointer: Option<Point>,
  pub edges: Vec<InputEdge>,
  // TODO(input-report-axis): wheel/axis edges deferred. Add with the first
  // scheduled scroll consumer; uinput/zwlr/EIS all have axis frames.
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEdge {
  Button { button: MouseButton, down: bool },
  Key { key: Key, down: bool },   // `Key` from keyboard.rs:37, resolved at accept time
}
```

Validation runs when the report is accepted, not when it is written. Keys are
resolved against the session keymap, which #548 and #545 cache. A report that
presses and releases the same button or key is rejected. A press and its release
must be two reports with two deadlines, because clients and libinput need
separate event times. Pressing an already-held input or releasing one that is
not held is rejected. Edge order is the caller's choice. The usual order for a
modified click is keys down, then button down.

Reused primitives: `Point`, `MouseButton`, `Key`. No new geometry or key types.

### 4.2 Schedule

```rust
pub struct ScheduleOptions {
  pub target: InputTarget,               // v1: Foreground only
  pub anchor: ScheduleAnchor,
  pub lateness: LatenessPolicy,
  pub off_output: OffOutputPolicy,       // §8, G4
  pub max_queued: NonZeroUsize,          // backpressure bound, §6
  pub idle_release: Duration,            // release_all if nothing arrives while held
  pub evidence: ScheduleEvidence,        // §5
  pub realtime: RealtimeRequest,         // Off | BestEffort, §6
}

pub enum ScheduleAnchor {
  /// Report times are absolute host monotonic ns.
  HostTime,
  /// Report times are offsets from the moment the driver accepted the schedule.
  Accepted,
}

pub struct ScheduledReport { pub sequence: u64, pub at_ns: i64, pub report: InputReport }

pub struct LatenessPolicy {
  /// Motion-only reports due before an already-due later report are folded
  /// into it (latest wins). Edges are never folded.
  pub coalesce_motion: bool,             // default true
  /// An edge later than this budget follows `on_exceeded`.
  pub edge_budget: Duration,             // default: 4 ms (provisional, Q3)
  pub on_exceeded: LateEdge,
}
pub enum LateEdge { DeliverLate, Abort }  // default DeliverLate
```

Library surface on the platform session. Linux is shown here. Windows and macOS
get the same shape through their `InputApi`:

```rust
impl InputApi<'_> {
  /// Starts a schedule. The returned handle owns the desktop reservation
  /// and every input the schedule presses.
  pub fn schedule(&self, options: ScheduleOptions) -> DriverResult<InputSchedule>;
  /// One report at a deadline: a schedule of one. `at_ns <= now` means now.
  pub fn submit_at(&self, at_ns: i64, report: InputReport) -> DriverResult<ReportOutcome>;
}

pub struct InputSchedule { /* pub(crate) fields */ }
impl InputSchedule {
  pub fn push(&self, report: ScheduledReport) -> Result<(), ScheduleFull>; // non-blocking
  pub fn outcomes(&self) -> &Receiver<ReportOutcome>;   // bounded, see §5
  pub fn host_accepted_ns(&self) -> i64;
  pub fn finish(self) -> DriverResult<ScheduleResult>;  // waits for the queue to drain
  pub fn cancel(self) -> DriverResult<ScheduleResult>;  // release_all now
}
impl Drop for InputSchedule { /* cancel + release_all, reverse order */ }
```

`submit_at` with `at_ns = now` is the plain "atomic report, flush only" call.
It fixes G2/G3 for callers that keep their own loop. This shape also absorbs
T-141 S3 `run_schedule`: a finite schedule is `schedule` + N pushes + `finish`.

### 4.3 Outcomes and missed deadlines

```rust
pub struct ReportOutcome {
  pub epoch: u64, pub sequence: u64,
  pub at_ns: i64,
  /// Host ns just before the backend write, and when it returned. A write is
  /// a flush to the compositor, kernel, or OS queue. It is not delivery to
  /// the application.
  pub write_started_ns: i64,
  pub written_ns: i64,
  pub status: ReportStatus,
  /// Delivered pointer position after clamping, when the report moved it.
  pub pointer: Option<Point>,
  pub clamped: bool,
}
pub enum ReportStatus {
  OnTime,
  Late { by: Duration },
  /// Motion folded into `into` (latest wins). Never used for edges.
  Coalesced { into: u64 },
  Rejected { reason: String },   // validation at accept time; never written
  Failed { reason: String },     // backend write error; schedule aborts
}
```

Rules:

- **Motion** may be coalesced. When several motion-only reports are due, only
  the newest is written. October osu-inject did this, and so did the
  2026-12-24 probe (3-9 rows per play).
- **Edges are never dropped.** A late edge is written late with
  `Late { by }`. If it is later than `edge_budget`, `on_exceeded` applies:
  `DeliverLate` writes it and records it, and `Abort` stops the schedule and
  runs `release_all`. Dropping one edge alone could leave a button stuck or
  cause a ghost click. The only safe "drop" is ending the whole schedule.
- A report pushed with `at_ns` already in the past is treated as late at
  arrival. Its lateness counts from `at_ns`.

### 4.4 Epoch, sequence and remote clocks

- Every schedule gets an `epoch`, which increases per input session.
  `sequence` must increase by one per push, as in `StreamMouseMotionAppend`
  (`input.proto:809-813`). A gap or repeat is rejected. Outcomes carry
  `(epoch, sequence)`. After cancel or reconnect, a stale push for an old epoch
  is rejected and is never written.
- Remote callers cannot read the host clock. Every `Accepted` reply carries
  `host_now_ns`, so a client can estimate the offset from one round trip (half
  RTT) or use `ScheduleAnchor::Accepted`. A client that consumes capture streams
  can also anchor on `FrameTime.arrival_time_ns`, which is already host time.
  Q4 asks whether a separate `GetHostClock` RPC is wanted.

## 5. Evidence: `InputActionResult`, tracing, bounded records

Seam fit. `AGENTS.md` says: typed command -> driver capability ->
`InputActionResult` -> app-owned result + tracing. A schedule is **one input
action**:

- When a schedule finishes, the driver returns one `InputActionResult`
  (`input.rs:619-633`) with `selected_path` (for example
  `ForegroundSystemEvents`), `attempts`, disturbance levels and
  `verified: false`. No parallel action-result schema is added.
- Gap: `InputActionResult` has no timing fields, apart from `applied_timing`
  in #551, which holds per-gesture waits. The proposal adds one optional,
  bounded summary next to it, in the same way:

```rust
/// Timing summary of one scheduled input action. Bounded size.
pub struct ScheduleTiming {
  pub reports: u64, pub edges: u64, pub coalesced: u64, pub clamped: u64,
  pub late_edges: u64, pub rejected: u64,
  pub lateness_p50_ns: i64, pub lateness_p99_ns: i64, pub lateness_max_ns: i64,
  pub write_p99_ns: i64,                 // written_ns - write_started_ns
  pub realtime: RealtimeGranted,         // what the OS actually granted
  pub first_failure: Option<String>,
}
// InputActionResult gains: `schedule: Option<ScheduleTiming>` (serde default, proto field 8)
```

- Failures reuse `InputActionProgress` (`input.rs:666-675`). A schedule that
  aborts after its first write is `DeliveryUncertain` or `Submitted`, and the
  summary says how far it got. Before any write, it is `NotDelivered`.
- **Per-report log (opt-in).** `ScheduleEvidence::{Summary, Log { max_bytes }}`.
  `Summary` is the default. `Log` makes the Runner persist the outcome stream as
  a run artifact (purpose `auv.driver.input_schedule_log`, provisional, compact
  JSONL or a fixed binary row). It is capped by `max_bytes`, and the artifact
  records truncation. The Runner writes it from its own outcome stream, so
  evidence never round-trips through the client. This is the same rule as for
  image payloads in AGENTS.md.
- **Runner recording.** Today the Runner records the first request message and
  the first response message of a call
  (`crates/auv-cli/src/runner/recording.rs:1-17`). For a schedule stream that is
  only `Begin` and the first `Accepted`. The schedule RPC therefore also records
  the final `Completed` message (`InputActionResult` + `ScheduleTiming`) and
  attaches the log artifact when it was requested. Per-report events are never
  separate tracing events. At 1000 Hz they would flood the trace.
- Edge-only bounded list. Late edges and clamped edges are listed in the
  summary, capped at the first 32, so a reviewer can find the exact events
  without the full log.

## 6. Where scheduling runs; backpressure

- **In-process, driver-owned thread per active schedule.** The thread lives in
  `auv-driver-common` and is generic over a backend trait. It writes directly to
  the backend, with no extra thread hop per report, except EIS (§7).
- **Wait loop:** sleep to `at_ns - spin_margin`, then spin on
  `host_monotonic_ns()`. `spin_margin` defaults to 300 µs (a `NOTICE`, copied
  from osu-inject and measured there). It is configurable per schedule.
  Per-platform sleep:
  - Linux: `clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME)`.
  - Windows: `CreateWaitableTimerExW(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION)`.
    `timeBeginPeriod(1)` is the fallback before Windows 10 1803.
  - macOS: `mach_wait_until`.
  Prior art to fold in, not to copy: `auv-bench-osu` `TimePeriodGuard` /
  `PrecisionClock` (`crates/auv-bench-osu/src/injector.rs:15-115`). Its 2 ms
  sleep threshold and `f64` ms clock should become the shared ns loop.
- **Real-time priority, optional** (`RealtimeRequest::BestEffort`).
  - Linux: `SCHED_FIFO` via `sched_setscheduler` when `RLIMIT_RTPRIO` allows,
    else rtkit (`org.freedesktop.RealtimeKit1`). `mlockall` is only applied
    when requested.
  - Windows: `AvSetMmThreadCharacteristicsW("Games")`.
  - macOS: `THREAD_TIME_CONSTRAINT_POLICY`.
  - If priority is refused, the schedule still runs. The refusal is recorded in
    `ScheduleTiming.realtime`.
- **Backpressure:**
  - The queue is bounded by `max_queued`. `push` returns `ScheduleFull` and
    never blocks the caller's thread.
  - Over gRPC, the Runner stops reading the request stream while the queue is
    full, so HTTP/2 flow control pushes back. `Accepted` replies report
    `next_sequence` and the free queue slots as credit.
  - The outcome channel is bounded too. When the consumer is slow, outcomes are
    folded into the summary and a `dropped_outcomes` count rises. The schedule
    never waits on its observer.
- **Admission and holds:**
  - A schedule takes the desktop input reservation for its whole life, like a
    complete gesture (`mouse_input.rs:499-518`).
  - The reservation must be a `Send` admission owned by the schedule thread.
    `DesktopInputGuard` is deliberately not `Send` (`:502-505`).
  - Inside the schedule, the schedule owns its held set. That removes the
    per-edge timeout threads of G3. `idle_release` replaces the watchdog
    threads: if any input is held and no report is due within `idle_release`,
    the thread runs `release_all`.
  - The logical mouse position (`MouseCoordinator::position`, `:420-423`) is
    updated from every written report.

## 7. Per-backend mapping and the roundtrip policy

### 7.1 Roundtrip policy (owner decision to confirm)

**Owner direction:** AUV should track its own cursor position from the
positions it commands, and draw it. Input then does not wait on the compositor
for ordering against captures.

Proposed rule:

- **Inside a schedule, motion and edges are flush-only.** There is no
  per-report roundtrip.
- A **blocking confirmation** (Wayland `roundtrip`, EIS `sync`) runs only:
  - at schedule start, which validates objects and keymap;
  - after `release_all` at finish or cancel;
  - after the last report in `finish`.
- **Between reports, the thread reads pending compositor events without
  blocking** (`dispatch_pending` / prepare-read + non-blocking read). A protocol
  error therefore surfaces at the next report, not only at the end.

Why this is enough:

- Ordering against captures comes from AUV's own records. Each written report
  updates the logical mouse in the `Logical mouse` term of
  `docs/TERMS_AND_CONCEPTS.md` ("AUV's own position and held-button state").
  The overlay `Cursor` draws from those positions.
- A capture frame with `arrival_time_ns = t` is joined with the last report
  where `written_ns <= t` to get "what AUV had commanded when this frame
  arrived".
- AUV never needs the compositor to confirm a move before a capture is
  interpreted. That stays true on Wayland, where there is no compositor-neutral
  pointer read (`crates/auv-driver-linux/src/input.rs:226-231`).

What this does **not** claim:

- A flush is not delivery. "Input -> first changed frame" stays a separate
  verification. Freshness (`Freshness::After(t)`) is a separate capture slice.
- The logical position is the *commanded and delivered* position. It is not
  the OS pointer. Human input and other processes can move the real pointer.
  The terms doc keeps those apart, and this design does not merge them.
- Existing one-shot calls keep their roundtrip in this design. Changing them
  is ref-linux §4 item 4 and a separate slice.

Q1 asks the owner to confirm flush-only inside schedules and the
logical-cursor rationale.

### 7.2 Backend table

| Backend | Atomic report | Write / confirm | Event time | Notes |
|---|---|---|---|---|
| Linux Wayland virtual (zwlr_virtual_pointer_v1 + zwp_virtual_keyboard_v1) | `motion_absolute` + `button`s + one `frame` on the output's pointer. Key events go on the virtual keyboard object in the **same flush**. Pointer and keyboard are separate objects, so the report is ordered but not one frame. | `connection.flush()` per report. Today every call roundtrips (`wayland_virtual.rs:217-230, 260, 344`). | Host monotonic ms (G5). | First slice target. Needs #545 (G1 keyboardless seat). The `unsafe impl Send` (`:108-110`) is replaced by having the schedule thread own the session for its life, or by moving to a worker thread. Pick one in the slice. |
| Linux uinput | One `write` of `ABS_X/Y` + `EV_KEY`s + one `SYN_REPORT`, which is a real atomic evdev frame. Today every `emit` is its own SYN (`native/uinput.rs:87, 201-205`). | `write(2)`. No confirmation exists. | The kernel stamps it. | Needs #548 + #553 (cached keymap and layout; today `list_displays()` runs per move, `uinput.rs:79-88`). **libinput can hold back a quick release by about 25 ms** (history §3). Reports keep their times, but the delivered time can lag. Record it as a backend limit and do not hide it with sleeps (Q6). |
| Linux EIS (portal RemoteDesktop) | One ei `frame` per device per report, with one flush. Today every primitive is a blocking rendezvous (`native/eis.rs:153-161`). | Add a batched `Command::Report`. Option: the deadline wait runs **inside the EIS worker** (poll with timeout), so no hop is needed. | `CLOCK_MONOTONIC` µs (`eis.rs:587-601`). | Send `start_emulating` on Resumed and not on add (`eis.rs:316`). That is a ref-linux §4 item 5 prerequisite. |
| Windows `SendInput` | One `SendInput(&[INPUT])` with move (`MOVE|ABSOLUTE|VIRTUALDESK`) + button + key `INPUT`s. Microsoft documents that one `SendInput` array is not interleaved with other injected or user input. Today `click_at` calls `move_to` and then sends a separate batch (`crates/auv-driver-windows/src/input.rs:880-895`). | A short count is an error (`input.rs:755-766`). The cleanup rule of `click_cleanup` releases the injected prefix (`:896-902`). | `time = 0`: the system stamps it. | Mark injected events with `dwExtraInfo` (Q9). The UIPI and secure-desktop failures surface as `Failed`. |
| macOS `CGEvent` | No batch API. The report's events are posted back-to-back to `kCGHIDEventTap` on the schedule thread, so they are ordered but not atomic. Today the desktop click warps and sleeps 15 ms (`Pointer.swift:505-523`). Schedules must not sleep, because the caller owns timing. | `CGEventPost` returns void. There is no write error, only creation failure. | `CGEventSetTimestamp` from the write time (Q8). | macOS 27 needs `kCGMouseEventNumber` on synthetic down/drag/up (deskflow `OSXComputer.mm:64-68`). AUV sets none. Check this in the macOS slice. A schedule moves with `mouseMoved`/`*Dragged` events, not `CGWarpMouseCursorPosition`, so that apps see motion. |
| Linux X11 / XTest | n/a on main | — | — | Main has no X11 driver (history §4). Deferred. |

## 8. Explicit decisions with options

### G4 off-output points

- A. Reject the report (today). This is safe, but games park the cursor off
  the playfield (osu! autoplay uses y = 1251 px), so every caller clamps.
- B. Always clamp to the nearest output edge.
- **C (recommended).** `OffOutputPolicy { Reject, Clamp }` per schedule, with
  default `Clamp` for schedules. `ReportOutcome.clamped` and the delivered
  `pointer` record it, and the logical mouse stores the clamped point. One-shot
  calls keep `Reject`, so their behavior does not change.

  "Nearest output" means the output whose rect is closest to the point. Ties
  resolve to the output of the previous position, so a point does not jump
  across monitors.

### G6 concurrent holds

- **A (recommended for v1).** Schedule-scoped holds. Inside one schedule, any
  number of distinct buttons and keys can be down at once (osu! K1+K2 overlap,
  mania). The schedule owns them and releases them all. `MouseCoordinator`
  and `KeyboardHoldController` are not changed.
- B. Extend the cross-call controllers: multi-button per logical mouse
  (`mouse_input.rs:172-175` TODO) and Linux `down_independent` with a route
  identity (`keyboard.rs:96-98`). This is useful for one-shot RPC callers. It
  is a separate slice that needs owner approval.
- C. Both. A first, B later if a non-schedule consumer appears.

### Missed deadlines

The defaults are `coalesce_motion = true`, `edge_budget = 4 ms`,
`on_exceeded = DeliverLate`. The 4 ms value is provisional. It is one 250 Hz
frame, and October T-130 jitter was 4 ms. Q3 asks the owner for the default and
whether `Abort` should be the default for replays.

## 9. Safety

- `release_all` runs, in reverse press order, on: `finish` (after the last
  report), `cancel`, `Drop`, a backend write failure, an `Abort` on lateness,
  `idle_release`, client stream disconnect, request cancellation (the existing
  `InputCancellation`, `input_cancellation.rs:10-33`), and Runner shutdown (the
  existing `MouseCoordinator::shutdown` / `KeyboardHoldController::shutdown`
  paths).
- A failed release keeps the schedule's held set **uncertain**. Then the next
  admission is refused until explicit recovery, which is the existing rule
  (`mouse_input.rs:136-139`, `keyboard_input.rs:126-128`). The schedule result
  is `DeliveryUncertain`.
- Backends keep their own last-line release in `Drop`. For example, Wayland
  virtual releases held buttons and keys when the session drops
  (`wayland_virtual.rs:364-392`).
- An epoch bump on cancel stops stale pushes (§4.4). Backend choice stays
  explicit, and a schedule never switches backend on failure (`crates/auv-driver-linux/src/driver.rs:9-16`
  rule).

## 10. Runner, proto, SDK and MCP surfaces

Runner gRPC uses a new bidirectional RPC. `StreamMouseMotion` is not stretched,
because it buffers until `Finish` by contract
(`crates/auv-cli/src/runner/local_driver.rs:1465-1467`,
`TODO(mouse-motion-live-batches)`).

```proto
// provisional
rpc RunInputSchedule(stream RunInputScheduleRequest) returns (stream RunInputScheduleResponse);

message RunInputScheduleRequest {
  oneof event {
    InputScheduleBegin begin = 1;    // target, anchor, policies, evidence, realtime
    InputScheduleAppend append = 2;  // sequence (first), repeated ScheduledInputReport
    InputScheduleFinish finish = 3;
    InputScheduleCancel cancel = 4;
  }
}
message ScheduledInputReport {
  sint64 at_ns = 1;
  optional Point pointer = 2;              // reuse existing Point message
  repeated InputEdge edges = 3;            // oneof button{button, down} / key{key, down}
}
message RunInputScheduleResponse {
  oneof event {
    InputScheduleAccepted accepted = 1;    // epoch, next_sequence, free_slots, host_now_ns
    InputReportOutcomes outcomes = 2;      // batched, sampled (late/clamped/failed always sent)
    InputScheduleCompleted completed = 3;  // InputActionResult (+ ScheduleTiming), log artifact ref
    InputScheduleCancelled cancelled = 4;
  }
}
```

- Execution starts at `Begin`, according to its anchor, and not at `Finish`.
  This is the main difference from `StreamMouseMotion`.
- `Append` batches reports, so a client can send 1 ms motion in 20-report
  batches. One message per report is also valid.
- `outcomes` are batched per write tick or per N ms. On-time motion outcomes
  are sampled, while late, clamped and failed outcomes are always sent.
- Transport: callers keep a lead time larger than the transport p99. For
  example, the osu! client keeps a rolling window 100-200 ms ahead. TCP_NODELAY
  (#544) matters here.
- **SDK** (`@auv-js/sdk`): `input.runSchedule(options)` returns a duplex handle
  `{ push(reports), finish(), cancel(), outcomes: AsyncIterable }`. It is
  generated from the proto like `streamMouseMotion` (`js/packages/sdk/src/apis/auv/driver.ts:183, 708`).
  The SDK queue must be bounded, unlike the unbounded `async-queue.ts` noted in
  history §4.
- **Rust client** (`crates/auv/src/client/runner.rs`): the same shape.
- **invoke / CLI / MCP:** MCP tools are invoke commands that run as
  request/response (`crates/auv-cli/src/commands/mcp.rs`). A finite form,
  `input.runSchedule` with a bounded list (for example ≤ 10,000 reports and
  ≤ 60 s), runs the same driver schedule and returns `InputActionResult` +
  `ScheduleTiming`. There is no streaming MCP tool. Q5 asks whether MCP should
  expose this at all, because models rarely need sub-millisecond timing, but a
  timed key combination is plausible.

## 11. Slice plan

Each slice is a small PR with tests and evidence, in this order. None is
approved by this document.

1. **`feat(auv-driver-common)`: clock + report types.** Move or land
   `host_monotonic_ns` in a `clock` module, shared with #522. Add `InputReport`,
   `InputEdge`, `ScheduledReport`, `ReportOutcome`, the policies, and the
   validator. Add a pure scheduler core: the queue, the coalescing and lateness
   decisions, and the held set and `release_all` order. A fake clock is injected
   at the clock boundary only.
   - Tests: coalescing never folds edges; late-edge policy; reverse release
     order; sequence gap rejection; same-report press+release rejection; clamp
     math for nearest output and ties.
   - No backend and no behavior change.
2. **`feat(auv-driver-common)`: schedule runner thread + wait loop.** Add
   sleep + spin per platform, optional realtime, `idle_release`, the `Send`
   admission, and the `ScheduleTiming` summary. Add
   `InputActionResult.schedule` (serde default).
   - Tests: a fake backend records the write order and timestamps; the
     lateness summary math; cancel/drop releases everything.
   - Evidence: a loop microbenchmark with no backend (lateness p50/p99/max on
     the CI host).
3. **`feat(auv-driver-linux)`: Wayland virtual schedule backend.** One frame per
   pointer report, flush only, non-blocking dispatch, and confirmation at
   start and end. Depends on #545 and the G5 fix.
   - Tests: an in-process mock compositor or a headless sway smoke test asserts
     one `frame` per report and no roundtrip between reports.
   - Evidence: the osu! probe through `InputApi::schedule`. Compare with the
     2026-12-24 baseline (write lateness p99 0.366 ms, max 5.53 ms) and the C
     injector (0.027 / 2.50 ms).
4. **`feat(auv-api-proto)` + `feat(auv-cli)`: `RunInputSchedule` RPC and Runner
   handler.** Includes recording of `Completed` and the opt-in log artifact.
   - Tests: a sequence gap, a full queue, a disconnect leading to
     `release_all`, and the recorded artifact shape.
5. **`feat(@auv-js/sdk)`: `input.runSchedule`** with a bounded queue and a mock
   service test.
6. **`chore(docs)`: osu! probe evidence** with the schedule run through the SDK
   in the pod. This is an `apps/osu` evidence note: the same maps and offsets as
   2026-12-24, plus `TERMS_AND_CONCEPTS.md` entries for the accepted names.
7. **`feat(auv-driver-linux)`: uinput schedule backend** (atomic SYN frame;
   after #548 and #553), then **EIS** (batched report command; after the
   `start_emulating`-on-Resumed fix).
8. **`feat(auv-driver-windows)`: one `SendInput` per report**, with the
   high-resolution waitable timer. Evidence uses the existing Windows osu!
   setup (`auv-bench-osu`), and the spike clock folds into the shared loop.
9. **`feat(auv-driver-macos)`: CGEvent schedule backend**, with timestamp and
   event-number checks.
10. Optional: `feat(auv-cli-invoke)`: the finite `input.runSchedule` command
    for CLI and MCP, if Q5 is yes.

Candidate follow-ups that are outside this design: G6 option B (cross-call
multi-hold), flush-only one-shot calls (ref-linux §4 item 4), a capture
`Freshness::After(t)` option, and a `TODO(logical-mouse-state)` read RPC fed by
schedule positions.

## 12. Open questions (owner) — answered, see "Decisions (2026-12-24)" at the top

1. **Q1 Roundtrip policy.** Do you confirm that schedules are flush-only
   inside, with confirmation only at start and end? Do you confirm the rationale
   "AUV tracks and draws its own cursor from commanded or delivered positions,
   and joins captures by host time"? Should one-shot calls follow later?
2. **Q2 Clock type.** Should the clock be bare `i64` `*_ns` like `FrameTime`
   (recommended), or a `HostInstant` newtype that #522 also adopts?
3. **Q3 Lateness defaults.** Is `edge_budget = 4 ms` + `DeliverLate` right?
   Should replays default to `Abort`?
4. **Q4 Host clock for remote callers.** Is `host_now_ns` in `Accepted`
   enough, or is a separate `GetHostClock` RPC wanted?
5. **Q5 MCP.** Should the finite `input.runSchedule` be exposed through invoke
   and MCP, or only through SDK and library?
6. **Q6 Backend limits.** For uinput, should the about-25 ms libinput
   quick-release holdback be reported as a backend limit only, or should
   schedule validation reject shorter press-release gaps on uinput? Is uinput
   still worth keeping (ref-linux open question)?
7. **Q7 G4 / G6.** Do you accept option C for off-output (clamp by default in
   schedules, reject in one-shot calls)? Do you accept option A for holds
   (schedule-scoped)?
8. **Q8 macOS timestamps.** Should we set `CGEventSetTimestamp` at all? Its
   unit on Apple Silicon must be verified first.
9. **Q9 Injected-event tagging.** Should AUV tag injected events, for example
   with Windows `dwExtraInfo` or a macOS event source user data field, so that
   AUV's own hooks and evidence can tell them apart from user input?
10. **Q10 Realtime.** Is opt-in `SCHED_FIFO` via rtkit acceptable on user
    desktops, or should it be limited to pods and headless sessions?
11. **Q11 Names.** All of these are provisional: `InputReport`, `InputEdge`,
    `InputSchedule`, `ScheduleTiming`, `RunInputSchedule`, and
    `auv.driver.input_schedule_log`.
