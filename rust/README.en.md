# Rust workspace guide

[Project overview](../README.en.md) | [中文](README.md) | [Fidelity notes](FIDELITY.md) | [Fix log](AUDIT_FIX_LOG.md) | [Handoff](HANDOFF.md)

> [!WARNING]
> **Status Notice:** This workspace includes community PR #1 plus Waves 1–47 alignment fixes (all **`100 / 100`** runs supported including `rent_item`/`oil_can`/`swap`, **`39 / 100` exact full-run matches**, **`43 / 100`** coin matches on the Floor-20 real-Godot benchmark; 389 unit tests passing with 0 warnings). See [alignment/README.md](../alignment/README.md) to reproduce and continue alignment.
>
> Remaining late-game complex rule chains are still WIP. **Do not yet treat this simulator as a 100% 1:1 equivalent of the original game.**

| Component | Purpose |
| --- | --- |
| `lbal_core` | Floor 20 rules, seeded simulation, resolution, and built-in heuristic |
| `lbal_cli` | Parallel simulation, per-game export, and native trace replay |
| `lbal_py` | Single-game and batch Python bindings (`Env` / `BatchEnv`) with JSON and compact observations |

## Data and toolchain

Supply the following four files from a legally obtained game copy in the repository's `game/JSON` directory:

- `Symbols - JSON.json`
- `Items - JSON.json`
- `Essences - JSON.json`
- `Fine Print - JSON.json`

You can also use `LBAL_DATA_DIR`, the CLI's `--data-dir DIR`, or the Python constructor's `data_dir` argument.

On Windows, use the pinned GNU Rust toolchain (`rust-toolchain.toml`) and a MinGW-w64 linker. On Linux or macOS, select the native toolchain with `rustup override set stable`. The Python extension must match the target CPython installation; this version was verified on Windows with CPython 3.12.

## Batch simulation and replay

```bash
cd rust
cargo test --release --workspace --locked
cargo run --release -p lbal_cli -- --games 10000 --seed 42 --threads 0 --hist
cargo run --release -p lbal_cli -- --games 1 --seed-text 1234567 --detail
```

- `--seed N` selects integer batch seeds. `--seed-text TEXT` uses the literal seed shown by the community mod; a numeric string is distinct from an integer seed.
- `--threads N` sets the simulation threads; `0` uses the available logical threads.
- `--hist` prints the final rent histogram; `--results-json FILE` exports per-game results.
- `--replay-actions DIR` replays a native action trace; `--replay-spins N` limits comparison length. Run `--help` for complete options.

Text seeds use FNV-1a and separate PCG32 streams by purpose and spin, supporting comparison with [BetterLandlord](https://github.com/Piraeus42/BetterLandlord).

## Python bindings (`lbal_py`)

From `rust`:

```bash
cargo build --release --locked -p lbal_py
```

Place the built shared library on your Python module path (rename `target/release/lbal_py.dll` to `lbal_py.pyd` on Windows, or to `lbal_py.so` on Linux/macOS). Set `PYO3_PYTHON` before building if you have multiple Python installations.

```python
import lbal_py

env = lbal_py.Env(seed=42, data_dir="../game/JSON")
obs = env.reset()
obs, reward, done, info = env.step(0)  # 0 spins when ready; during offers, pass a 0-based index or negative to skip
```

`lbal_py.Env` exposes separate methods for spinning, selecting offers, skipping, rerolling, removing, and item management. Use `lbal_py.BatchEnv` for parallel games.

JSON observations include `rules_version`, `managed_items`, `boss_context`, `symbol_history_counts`, and each symbol offer's `pre_spin_effect`. Detailed spin accounting is opt-in: call `set_diagnostics(True)` and then read `diagnostics()` after a spin.

> Legacy Python/PPO training scripts, UI panel, and Gym wrapper are archived at Git tag `archive-rl-v0`. That archived RL code is very rough/experimental and likely contains bugs or structural issues; keep it for historical reference only and **use with caution**.
