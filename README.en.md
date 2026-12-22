# lbal-rust · Luck be a Landlord Rust Simulator

[中文](README.md) · [English](README.en.md) · [Rust Workspace Guide](rust/README.en.md) · [Fidelity Notes](rust/FIDELITY.md)

> [!WARNING]
> **Status Notice (Alignment Still In Progress):** This repository includes community PR #1 plus Waves 1–34 alignment fixes (**375 passed / 0 failed / 1 ignored, 0 warnings**). On the 99-run Floor-20 real-Godot lockstep benchmark, it currently achieves **`30 / 99` exact full-run matches** (**`30 / 80`** supported, including `rent_item`) and **`53 / 99` coin matches**.
>
> Remaining complex rule chains and mid-spin interactive operations (`oil_can`, `swapping_device`) are still work in progress. **Do not yet treat this simulator as a 100% 1:1 equivalent of the original game.**

`lbal-rust` is a fast, deterministic Floor-20 simulator for *Luck be a Landlord* written in Rust, focused on engine accuracy and real-game lockstep verification.

Legacy Python/PPO reinforcement-learning training code and UI panels have been removed from `main` to keep the repository focused strictly on the simulator. The previous state is preserved under the Git tag **`archive-rl-v0`**.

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
| `alignment/` | Real-game alignment fixtures, seeds, and trace schema |
| `rust/AUDIT_FIX_LOG.md` | Detailed Waves 1–34 fix log with Godot reference lines |
| `rust/HANDOFF.md` | Benchmark progress history and roadmap |

## License & Copyright

Source code is licensed under the [MIT License](LICENSE). The original game, data files, text, and artwork belong to their respective owners and are not distributed in this repository.
