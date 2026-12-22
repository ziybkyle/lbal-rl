# Rust 工作区使用说明

[项目首页](../README.md) | [English](README.en.md) | [规则保真度](FIDELITY.md) | [修复台账](AUDIT_FIX_LOG.md) | [交接文档](HANDOFF.md)

> [!WARNING]
> **重要提示：当前已合入社区 PR #1 与 Wave-1 ~ Wave-47 共 105 项对拍修复，在 100 局真机（Real-Godot）进阶 20 完整轨迹对拍中已全集支持（含 `rent_item`/`oil_can`/`swap`），达成 `39 / 100` 整局完全一致、`43 / 100` 金币一致，389 条单测全过 0 警告。** 复现方法与 100 局基准数据见 [alignment/README.md](../alignment/README.md)。
>
> 部分后期复杂结算链尚未全部对齐，**暂不建议将其当作与原版 100% 等价的真机模拟器**。

| 组件 | 用途 |
| --- | --- |
| `lbal_core` | 进阶 20 规则、种子、结算和内置手工策略 |
| `lbal_cli` | 多线程批量模拟、导出逐局结果、重放原版轨迹 |
| `lbal_py` | Python 单局及批量绑定（`Env` / `BatchEnv`），提供 JSON 和紧凑观测 |

## 准备数据和环境

在仓库根目录的 `game/JSON` 放入合法取得的四份游戏数据：

- `Symbols - JSON.json`
- `Items - JSON.json`
- `Essences - JSON.json`
- `Fine Print - JSON.json`

也可用 `LBAL_DATA_DIR` 指定目录，或在命令行加 `--data-dir DIR`。Python 构造函数接受 `data_dir`。

Windows 使用仓库指定的 Rust GNU 工具链（`rust-toolchain.toml`）及 MinGW-w64 链接器。Linux / macOS 可运行 `rustup override set stable` 选择本机工具链。使用 Python 绑定时，需要安装与扩展目标一致的 CPython；本版在 Windows、CPython 3.12 上验证。

## 批量模拟与复现

```bash
cd rust
cargo test --release --workspace --locked
cargo run --release -p lbal_cli -- --games 10000 --seed 42 --threads 0 --hist
cargo run --release -p lbal_cli -- --games 1 --seed-text 1234567 --detail
```

- `--seed N`：批量整数种子；`--seed-text TEXT`：按原样传入社区种子模组显示的文本。两者走不同的入口，即使看起来是相同数字也不可混用。
- `--threads N`：并行局数使用的线程数，`0` 使用可用逻辑线程。
- `--hist`：输出终局交租次数分布；`--results-json FILE`：导出逐局结果。
- `--replay-actions DIR`、`--replay-spins N`：按原版轨迹重放动作并限制对比范围。具体参数用 `--help` 查看。

字符串种子使用 FNV-1a 派生房东种子，并按用途与旋转次数分开使用 PCG32 随机流，方便对照 [BetterLandlord](https://github.com/Piraeus42/BetterLandlord) 的种子。

## Python 接入（`lbal_py`）

在 `rust` 目录运行：

```bash
cargo build --release --locked -p lbal_py
```

将构建产物放到你的 Python 模块搜索路径中：Windows 将 `target/release/lbal_py.dll` 命名为 `lbal_py.pyd`；Linux / macOS 将对应共享库命名为 `lbal_py.so`。若本机有多个 Python，构建前用 `PYO3_PYTHON` 指定目标解释器。

```python
import lbal_py

env = lbal_py.Env(seed=42, data_dir="../game/JSON")
obs = env.reset()
obs, reward, done, info = env.step(0)  # Ready 阶段传 0 执行旋转；候选阶段传 0-based 索引，负数跳过
```

`lbal_py.Env` 独立暴露旋转、候选选择、跳过、重掷、移除与物品管理接口；批量并行调用请使用 `lbal_py.BatchEnv`。

JSON 观测包含 `rules_version`、`managed_items`、`boss_context`、`symbol_history_counts` 和候选的 `pre_spin_effect`。默认观测不收集逐符号结算轨迹；核查局面时可通过 `set_diagnostics(True)` 开启，再调用 `diagnostics()` 查看上一次旋转明细和两个符号池。

> 旧版 Python/PPO 训练脚本、训练面板与 Gym 包装已归档至 Git 标签 `archive-rl-v0`。该归档版本非常粗糙，可能存在较多 bug 或结构性问题，仅作历史留档，**建议谨慎使用**。
