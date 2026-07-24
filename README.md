# attention-control-room-GSB-0723

An auditable, **deterministic** attention simulation & replay engine.

> **Health-education only.** This is a training/education toy about sustaining
> attention. It is **not a medical device** and provides **no medical
> diagnosis**.

## What it does

A client submits a `seed` to create a **7-minute** simulation session. The
server deterministically produces four classes of stimulus (`target`,
`distractor`, `decoy`, `rest`) and accepts logical-clock-ordered commands:
`classify`, `wait`, `close_decoy`, `pause`, `resume`.

Guarantees, all proven by tests:

- **Byte-exact determinism** — the same seed + command stream always yields the
  identical event schedule, `SHA-256` state hash and final score.
- **State-pollution safety** — duplicate, out-of-order (`seq`), time-travel
  (`at_ms` backwards), out-of-window (> 7 min) and unauthorized (wrong/expired
  stimulus) commands are rejected **without mutating state**.
- **Pause freezes simulated time**; no stimulus action is accepted while paused.
- The **infinite-scroll decoy** closes only after **≥ 2 s of continuous press**.
- **Scoring** combines accuracy, missed targets, decoy-chasing and remaining
  energy — all integer arithmetic for reproducibility.

## Architecture

| Module | Responsibility |
| --- | --- |
| `src/sim/rng.rs` | Dependency-free `SplitMix64` deterministic PRNG |
| `src/sim/event.rs` | Deterministic stimulus schedule generation |
| `src/sim/command.rs` | Command model, logical clock, rejection reasons |
| `src/sim/state.rs` | Integer-only state + canonical hashing + scoring |
| `src/sim/engine.rs` | Validate-then-apply choke point (never mutates on reject) |
| `src/audit/mod.rs` | Snapshots, replay-from-any-snapshot, verify + tamper localisation |
| `src/store.rs` | SQLite persistence & crash recovery (no external queue) |
| `src/api.rs` | Axum HTTP API |

## HTTP API

| Method & path | Purpose |
| --- | --- |
| `GET /health` | Liveness + disclaimer |
| `POST /sessions` `{seed}` | Create a session |
| `POST /sessions/:id/commands` `{commands:[…]}` | Submit ordered commands |
| `POST /sessions/:id/snapshot` | Capture a snapshot |
| `GET /sessions/:id/snapshots` | List snapshot seqs |
| `GET /sessions/:id/replay/:after_seq` | Replay from a snapshot & check consistency |
| `GET /sessions/:id/verify` | Full-session verification + tamper localisation |

## Run

```bash
cargo run                              # serves 127.0.0.1:8080, db attention.sqlite
ACR_ADDR=127.0.0.1:9000 ACR_DB=/tmp/a.sqlite cargo run
```

## Tests

```bash
cargo test
```

- `tests/property.rs` — property-based random command streams: determinism,
  rejection-never-mutates, gapless accepted `seq`, pause freezes time, snapshot
  before/after hash consistency, tamper localisation.
- `tests/concurrent_replay.rs` — many threads replaying the same session agree
  byte-for-byte; 2 s decoy-close behaviour; time-travel/out-of-window rejection.
- `tests/crash_recovery.rs` — reopen SQLite after a simulated crash and rebuild
  identical state from the durable command log.
