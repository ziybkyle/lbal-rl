# lbal-rust · Luck be a Landlord Rust Simulator

[中文](README.md) · [English](README.en.md) · [Rust Workspace Guide](rust/README.en.md) · [Fidelity Notes](rust/FIDELITY.md)

> [!WARNING]
> **Status Notice (Alignment Still In Progress):** This repository includes community PR #1 plus Waves 1–47 alignment fixes (**105 tracked fixes**, **389 passed / 0 failed / 1 ignored, 0 warnings**). On the **100-run** Floor-20 real-Godot lockstep benchmark, all **`100 / 100`** runs (including `rent_item`, `oil_can`, and `swap`) are supported end-to-end, achieving **`39 / 100` exact full-run matches** and **`43 / 100` coin matches**.
>
> Remaining late-game complex rule chains are still work in progress. **Do not yet treat this simulator as a 100% 1:1 equivalent of the original game.**

> [!IMPORTANT]
> **Maintenance status: the author has paused alignment work and does not plan to continue.** Due to limited AI quota, and because the effort far exceeded the original estimate, the remaining differences from the original game (currently `39 / 100` exact matches) will not be fixed by the author. Anyone interested is welcome to fork and take over; see the full handoff notes, fix methodology, and one-command lockstep tooling in [rust/HANDOFF.md](rust/HANDOFF.md) and [alignment/README.md](alignment/README.md).

`lbal-rust` is a fast, deterministic Floor-20 simulator for *Luck be a Landlord* written in Rust, focused on engine accuracy and real-game lockstep verification.

> [!CAUTION]
> **Legacy RL Archive (`archive-rl-v0`):** Legacy Python/PPO reinforcement-learning training code and UI panels have been removed from `main` and preserved only under Git tag **`archive-rl-v0`**. That archived RL code is **very rough/experimental** and likely contains bugs or structural issues; it is kept for historical reference only — **use with caution**.

## Quick Start

Place the four legally obtained game JSON files under `game/JSON/` (or point `LBAL_DATA_DIR` to their directory):

- `Symbols - JSON.json`
- `Items - JSON.json`
- `Essences - JSON.json`
- `Fine Print - JSON.json`

Build, test, and simulate:

```bash
cd rust
cargo test --release --workspace --locked
cargo run --release -p lbal_cli -- --games 10000 --seed 42 --threads 0 --hist
cargo run --release -p lbal_cli -- --games 1 --seed-text 1234567 --detail
cargo build --release --locked -p lbal_py
```

See [rust/README.en.md](rust/README.en.md) for toolchain notes, CLI options, and direct `lbal_py` Python binding usage.

## Repository Layout

| Path | Description |
| --- | --- |
| `rust/crates/lbal_core` | Floor-20 rules engine, seeded RNG, resolution, and built-in heuristic |
| `rust/crates/lbal_cli` | Multi-threaded batch simulation and trace replay CLI |
| `rust/crates/lbal_py` | Python bindings (`lbal_py.Env` / `lbal_py.BatchEnv`) |
| `rust/crates/lbal_core/examples/lockstep_audit.rs` | Step-by-step JSON-RPC lockstep audit harness |
| `alignment/` | 100-run real-Godot benchmark trajectories (`trajectories_100.jsonl.gz`), lockstep diff runner (`run_lockstep_diff.py`), latest report, and contributor guide ([alignment/README.md](alignment/README.md)) |
| `rust/AUDIT_FIX_LOG.md` | Detailed Waves 1–47 fix log with Godot reference lines |
| `rust/HANDOFF.md` | Benchmark progress history and roadmap |

## License & Copyright

Source code is licensed under the [MIT License](LICENSE). The original game, data files, text, and artwork belong to their respective owners and are not distributed in this repository.
