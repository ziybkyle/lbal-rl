# lbal-rust · 幸运房东 Rust 模拟器

[中文](README.md) · [English](README.en.md) · [Rust 使用说明](rust/README.md) · [规则保真度](rust/FIDELITY.md)

> [!WARNING]
> **当前进度说明（仍在持续对齐原版中）**：本仓库已合并社区 PR #1 并完成 Wave-1 ~ Wave-47 共 105 项对拍修复，全套单元测试 **389 passed / 0 failed / 1 ignored（0 警告）**。在 **100 局**进阶 20 真机（Real-Godot）完整轨迹逐回合锁步对拍中，目前已全部接入 `rent_item` 与 `oil_can`/`swap` 交互（**`100 / 100` 全集支持**），达成 **`39 / 100` 整局完全一致**、**`43 / 100` 金币未提前分歧**。
>
> 部分后期复杂规则链仍在对齐完善中，**暂不建议将其视为 100% 等价于原版的真机模拟器**。

> [!IMPORTANT]
> **维护状态：作者已暂停对齐工作，不再继续推进。** 由于 AI 额度有限，且对齐工作量远超最初预期，作者不会继续修复与原版的差异（目前 `39 / 100` 整局完全一致）。欢迎感兴趣的朋友 Fork 后接手继续；完整的交接文档、修复方法与一键对拍工具见 [rust/HANDOFF.md](rust/HANDOFF.md) 与 [alignment/README.md](alignment/README.md)。

`lbal-rust` 是《幸运房东》（Luck be a Landlord）进阶 20 的 Rust 规则模拟器，专注于高速、可复现的规则核心与真机对拍。

> [!CAUTION]
> **关于旧版强化学习归档（`archive-rl-v0`）**：仓库已移除旧版 Python/PPO 强化学习训练代码与训练面板，并将历史代码归档保留在 Git 标签 **`archive-rl-v0`**。该归档版本**非常粗糙**，可能存在较多 bug 或结构性问题，仅作历史留档参考，**建议谨慎使用**。

## 快速开始

在仓库根目录的 `game/JSON/` 放入合法取得的四份游戏数据文件（也可通过环境变量 `LBAL_DATA_DIR` 指定路径）：

- `Symbols - JSON.json`
- `Items - JSON.json`
- `Essences - JSON.json`
- `Fine Print - JSON.json`

构建、测试与批量模拟：

```bash
cd rust
cargo test --release --workspace --locked
cargo run --release -p lbal_cli -- --games 10000 --seed 42 --threads 0 --hist
cargo run --release -p lbal_cli -- --games 1 --seed-text 1234567 --detail
cargo build --release --locked -p lbal_py
```

详细参数、工具链说明与 Python 绑定（`lbal_py`）用法见 [rust/README.md](rust/README.md)。

## 项目结构

| 路径 | 说明 |
| --- | --- |
| `rust/crates/lbal_core` | 进阶 20 规则核心、种子、结算与内置基线策略 |
| `rust/crates/lbal_cli` | 多线程批量模拟与轨迹回放命令行工具 |
| `rust/crates/lbal_py` | Python 扩展绑定（`lbal_py.Env` / `lbal_py.BatchEnv`） |
| `rust/crates/lbal_core/examples/lockstep_audit.rs` | 逐回合 JSON-RPC 对拍服务 |
| `alignment/` | 真机 100 局对拍基准轨迹（`trajectories_100.jsonl.gz`）、一键复现脚本（`run_lockstep_diff.py`）与对齐指南（见 [alignment/README.md](alignment/README.md)） |
| `rust/AUDIT_FIX_LOG.md` | Wave-1 ~ Wave-47 逐条修复台账与原版依据 |
| `rust/HANDOFF.md` | 阶段性对拍指标演进、复现方法与后续路线图 |

## 许可证与版权

源代码采用 [MIT 许可证](LICENSE)。游戏本体、原始数据、文本与美术资源权利归原作者所有，本仓库不包含游戏原始数据，使用时请从自己的游戏副本准备。
