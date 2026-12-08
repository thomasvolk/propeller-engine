# Changelog

## [0.11.1] - 2026-12-08

### Changes

- Added `propeller midi export <filename>`, which writes one loop of the current (playing)
  project to a Standard MIDI File at 480 PPQN; a staged pending project is ignored.
- Exports SMF Type 1 by default — a tempo track from the project's BPM plus one track per
  project track with its name, program change, notes, and pitch bends — or a single merged
  Type 0 track with `--format 0`.
- Cut notes that ring past the loop end off at the loop boundary, and ordered note-offs
  before note-ons on the same tick so re-struck notes aren't swallowed.
- Made the command refuse to overwrite an existing file unless `--force` is given, and fail
  cleanly without writing anything when the daemon isn't running or has no current project.
- Added the `x` key to the interactive console: it prompts for a filename pre-filled with
  `propeller-<unix-time>.mid` and asks y/n before overwriting an existing file.
- Documented MIDI export in the README.

---

## [0.11.0] - 2026-09-20

### Changes

- Added a `clear-project` command to wipe both the active and pending project in one step,
  and stop the loop — takes effect immediately, even mid-performance while the loop is
  running, and doesn't wait for a bar boundary the way `modify-project` does.
- Exposed the new command as `propeller project clear` on the CLI and as the `c` key in the
  interactive console.
- Made it safe to call with nothing loaded: it always returns success rather than erroring
  when there's no active or pending project.
- Documented the new command in the README and the JSON socket interface reference.

---

## [0.10.0] - 2026-09-16

### Changes

- Added `propeller console`, an interactive terminal UI for the propeller daemon with the
  same look and feel as `propeller-clock`'s console. Launches the daemon in the background
  if it isn't already running, then shows live status (daemon state, mode, clock state,
  BPM, MIDI output port, sync port) refreshed automatically.
- The console lets you toggle the daemon on/off, cycle the MIDI output port, cycle the
  operating mode (`standalone` → `clock` → `sync`), and cycle the MIDI sync (input) port,
  all with single-key hotkeys.
- Changing the port or mode takes effect immediately by stopping and restarting the daemon
  with the new setting; switching to `sync` mode is blocked with an inline message until a
  sync port has been chosen. None of these choices are persisted between sessions.
- Documented the new command in the README's Usage and Features sections.

---

## [0.9.3] - 2026-09-02

### Changes

- Fixed a false clock-loss disconnect in sync mode: the clock-loss timeout window was
  derived from only the single most recent inter-pulse gap, so one anomalously short
  gap from ordinary USB-MIDI driver batching could shrink the window enough that the
  very next, perfectly on-time pulse was mistaken for the external clock stopping —
  observed after several minutes of continuous playback against real hardware (e.g. an
  Arturia BeatStep Pro at 129 BPM) even though the device never stopped sending clock.
  The timeout is now derived from an averaged recent interval instead, matching the
  smoothing already used for the tracked tempo.
- Added a regression test reproducing the anomalous-short-gap scenario without needing
  a real multi-minute session.

---

## [0.9.2] - 2026-09-02

### Changes

- Changed MIDI Stop (0xFC) in sync mode to reset Song Position to the start point (tick 0)
  and pause there, instead of retaining the position it was at. A following Continue (0xFB)
  now resumes from 0, behaving like a fresh Start.
- Kept clock-loss (the external clock disappearing without an explicit Stop byte) on the
  previous behavior: pause and retain Song Position, so a device that comes back can still
  resume where it left off.
- Added regression tests covering the reset-on-explicit-Stop behavior and confirming
  clock-loss timeouts remain unaffected.

---

## [0.9.1] - 2026-08-31

### Changes

- Fixed sync-mode timing drift: over a long session, propeller's loop would progressively
  fall later relative to the external clock's own beat, eventually reaching a 1/16-1/8 note
  of lateness. The tracked external tempo was floored to a whole-number BPM before driving
  playback, leaving a small but systematic rate bias that compounded over time; propeller now
  drives the loop scheduler from the continuous, unrounded tempo estimate instead.
- Fixed an accompanying audible tempo wobble: the loop's timing anchor was rebased to the
  current time on every tracked tempo update, which on its own caused a forward-only phase
  jump each time. The anchor is no longer touched on a tempo update in sync mode — only the
  playback rate changes, keeping phase continuous.
- Reworked the loop scheduler to use floating-point tempo and tick-rate math internally, so
  scheduling stays exact relative to the tracked tempo across arbitrarily many ticks and
  loops instead of compounding rounding error.
- Added automated regression coverage for sync-mode timing: long-session tests (both with and
  without `--no-clock-forward`) drive a synthetic external clock over real virtual MIDI ports
  and assert the loop's note timing stays phase-locked with no drift growth and no discrete
  rate jumps.

---

## [0.9.0] - 2026-08-31

### Changes

- Added sync-mode clock forwarding: while following an external MIDI clock, propeller now
  relays it (Start, Stop, Continue, and 24-ppqn Timing Clock) straight back out to its own
  output port, so downstream devices chained off that port also stay in sync. Forwarding is
  written directly from the MIDI input callback thread for the lowest possible latency,
  independent of the player loop's own timing.
- If the external clock is lost, propeller now sends an explicit MIDI Stop out the output
  port so downstream devices pause too, instead of leaving them running with a stale clock.
- Added `--no-clock-forward` to `propeller start`: an opt-out flag that disables sync-mode
  clock forwarding (including the clock-loss Stop) while leaving propeller's own sync
  tracking and playback unaffected. Forwarding remains on by default whenever `--sync` is
  used; the flag has no effect without `--sync`.
- Documented the new behavior and flag in the README's sync-mode usage section and feature
  list.

---

## [0.8.2] - 2026-08-30

### Changes

- Fixed MIDI output being silently dropped by Ableton Live 12 (and other CoreMIDI hosts that
  rely on packet timestamps to schedule events): outgoing MIDI messages were sent with a zero
  timestamp, so Live would show input activity (Track In blinking, MIDI Map learning) but never
  actually schedule the notes onto a track. Enabled midir's `coremidi_send_timestamped` feature
  so every sent message now carries a real host timestamp.
- Added a regression test guarding against this feature being disabled again in the future.

---

## [0.8.1] - 2026-08-27

### Changes

- Added `midi_port_name` to the `status` response, reporting the name of the configured MIDI
  output port; the field is omitted when the daemon falls back to its default virtual port.
- Added `sync_port_name` to the `status` response, reporting the name of the MIDI input port
  used for clock sync; present whenever the engine is in sync mode with an active clock
  receiver, mirroring the existing `sync_clock_state` field's scope.
- Updated the README and JSON socket interface documentation with the new status fields, and
  fixed a stray `time_signature` field in a README example that didn't correspond to any real
  response data.

---

## [0.8.0] - 2026-08-20

### Changes

- **Breaking:** Removed the redundant `"type": "position"` discriminant from the `get-position`
  response; the response is now just `{"tick": ..., "loop_duration": ...}`. The CLI client no
  longer validates a response `type` tag before parsing `tick`/`loop_duration`.
- Added a loop counter to the engine, exposed as a new `loop_count` field on the `get-position`
  response. It starts at 0 and increments by one each time a loop completes; it is unaffected by
  pause/resume, and resets to 0 on `stop`/`clock-stop` or an incoming MIDI Start (0xFA) in sync
  mode, mirroring `tick`'s own reset points.

---

## [0.7.0] - 2026-08-20

### Changes

- **Breaking:** Unified the IPC wire format so every message, including the tick-position
  query, uses a `"command"` discriminant instead of mixing `"command"` and `"type"` tags;
  the `get_position` message is now sent as `get-position`.
- Removed the `IpcMessage` enum; `get-position` is now a variant of the single `Command` enum
  alongside every other request, and the daemon dispatch logic collapses to one parse path.
- Removed the now-unreachable `unknown_type` error code — a request still using the old
  `"type"` tag is now reported as `missing_command`.
- Updated the architecture guideline to mandate `"command"` (not `"type"`) as the required
  discriminant for all IPC messages.
- Updated the README and JSON socket interface documentation to describe the `get-position`
  command and remove references to the retired `"type"` tag.

---

## [0.6.0] - 2026-07-16

### Changes

- Added a `"project"` socket command that reports the current (active) and pending
  (staged-but-uncommitted) project as complete data, read-only and identical regardless of
  operating mode.
- Added a `propeller project get` CLI command that queries the daemon for project state and
  prints it as compact JSON, following the same connection and error-reporting conventions as
  the other CLI commands.
- Extended `ProjectStore` with a read-only `pending()` accessor mirroring the existing `active()`.
- Added Allium specs (EP-1, EP-2) describing the project-state query feature and its roadmap.
- Documented the new command in the README's runtime interface and JSON socket interface
  reference, including a worked example and field reference table.

---

## [0.5.0] - 2026-07-12

### Changes

- Fixed MIDI sync playback so a MIDI Stop (0xFC) now pauses and retains the current song
  position instead of hard-stopping, per the MIDI 1.0 spec.
- Fixed a following MIDI Continue (0xFB) to resume playback from the exact tick where it was
  paused, rather than restarting the loop from the beginning.
- MIDI Start (0xFA) continues to reset the song position to 0, distinguishing it from Stop/
  Continue behavior.
- Updated the internal loop-engine state machine so `SyncStop` transitions to `Paused` (reusing
  the existing pause/resume mechanism) instead of `Stopped`.
- Documented the known-issues, JSON socket interface, and internals docs to describe the
  corrected sync-mode pause/resume semantics and cross-link related documentation pages.
- Updated the README with contributing guidelines (`cargo fmt`/`cargo test`, no compiler
  warnings) and a link to the known issues document.

---

## [0.4.0] - 2026-07-06

### Changes

- Added pitch bend support: tracks can now declare a `pitch-bends` event list alongside notes,
  scheduled and sent as MIDI Pitch Bend messages during playback.
- Any channel with pitch bend events is automatically reset to center (8192) whenever the loop
  or clock stops or pauses, preventing a connected synth from being left permanently detuned.
- Added an example project (`examples/pitch_bend.json`) demonstrating the new feature.
- Extended the IPC wire format with a `pitch-bends` field on tracks, defaulting to empty when
  absent for backward compatibility with existing projects.
- Added Allium briefing, roadmap, and specs (EP-1, EP-2) describing the pitch bend feature.
- Documented the center-reset behavior as a known issue and updated the README, internals, and
  JSON socket interface docs to cover pitch bend.

---

## [0.3.0] - 2026-07-06

### Changes

- Added a `loop position` CLI command and matching daemon support to query the current tick
  position and loop duration of a running project, with a `--poll` mode for continuous
  monitoring at a configurable interval.
- Extended the IPC protocol with a `get_position`/`position` message pair, returning `null`
  loop duration when no project is active.
- Added Allium epics and specs (EP-1, EP-2, EP-3) describing the tick-position feature and its
  roadmap.
- Fixed spec paths referenced by the `implement-epic`, `refine-epic`, `refine-spec`, and
  `verify-epic` skill commands.
- Added a `roadmap` skill command and roadmap documentation for the tick-position feature.
- Updated the README and JSON socket interface documentation to cover the new position query.

---

## [0.2.0] - 2026-06-16

### Changes

- Redesigned the IPC protocol (epic 1-5): new command and response structure replaces the
  previous wire format, affecting all CLI-to-daemon communication.
- Updated all documentation and JSON socket interface examples to reflect the new protocol.
- Added chord support with a bundled chord example project.
- Removed and renamed internal identifiers that referred to "bar", aligning terminology
  across the codebase.
- Added release automation via a `/release` skill that bumps the version and writes the
  changelog in one step.
- Added Allium specification and project roadmap to support ongoing architecture planning.
