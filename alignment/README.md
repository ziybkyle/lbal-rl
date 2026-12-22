# 真机逐回合对齐基准与工作流（Floor 20 Lockstep Alignment）

本目录包含 `lbal-rust` 与原版 Godot（进阶 20 / Floor 20）进行逐回合锁步对拍（Lockstep Audit）所需的全部基准数据、回放脚本与当前差距报告，方便社区开发者直接复现并继续推进对齐工作。

## 1. 目录文件说明

| 文件 / 目录 | 说明 |
| --- | --- |
| `trajectories_100.jsonl.gz` | **100 局进阶 20 真机完整轨迹基准集**（压缩后约 2.9 MB，含每步动作与棋盘/金币/牌库/道具/细则/Boss HP 快照）。说明：按主种子 `20261217` 顺序生成的第 75 局 `G34SY54G86` 在原版 Godot 真机中会稳定触发崩溃，已替换为第 101 个确定性种子 `RC8HLQ9EPV` 凑齐 100 局有效轨迹。 |
| `run_lockstep_diff.py` | 逐回合对拍脚本：调用 `rust/target/release/examples/lockstep_audit` 回放 `trajectories_100.jsonl.gz`，定位并聚类每局的首个分歧点。 |
| `diff_report_latest.json` | 最新一轮（Wave-47 后）100 局对拍详细报告：**`39 / 100` 整局完全一致**，**`43 / 100` 金币一致**，100 局全流程支持（含 `rent_item`、`oil_can`、`swap`）。 |
| `manifest.json` / `trace_schema.md` | 早期固定夹具、种子集与轨迹字段规范说明。 |
| `fixtures/` / `seeds/` / `traces/` | 单元测试与早期回归夹具。 |

---

## 2. 一键复现对拍（Quick Start）

### 第一步：准备游戏原始 JSON 数据
从合法取得的游戏副本中提取以下 4 个 JSON 文件，放入仓库根目录的 `game/JSON/`（或设置环境变量 `LBAL_DATA_DIR` 指向其所在目录）：
- `Symbols - JSON.json`
- `Items - JSON.json`
- `Essences - JSON.json`
- `Fine Print - JSON.json`

### 第二步：运行单元测试与编译对拍驱动
Windows PowerShell：
```powershell
$env:LBAL_DATA_DIR = "D:\path\to\game\JSON"
cd rust
cargo test --release --workspace --locked
cargo build --release --example lockstep_audit --locked
```

Linux / macOS：
```bash
export LBAL_DATA_DIR=/path/to/game/JSON
cd rust
cargo test --release --workspace --locked
cargo build --release --example lockstep_audit --locked
```

### 第三步：运行 100 局逐回合对拍
回到仓库根目录运行：
```bash
python alignment/run_lockstep_diff.py --out alignment/diff_report_latest.json
```
脚本支持 `--traj`、`--exe`、`--data-dir`、`--out` 参数自定义路径，也可直接读取未解压的 `.jsonl` 文件。

---

## 3. 继续排查与修复的标准流程（How to Continue）

1. **选一个最接近通关一致或最早分歧的样本**：
   - 从 `alignment/diff_report_latest.json` 的 `first_divs` 中挑选目标种子（例如仅差金币、或只差最后几回合的局）。
2. **用 `lockstep_audit` 的 `diag` 指令打印逐格结算明细**：
   - 向 `lockstep_audit` 发送 `{"cmd": "reset", "seed": "..."}` 与轨迹前置操作后，在分歧回合发送 `{"cmd": "spin"}` 后紧接着发送 `{"cmd": "diag"}`，即可拿到每个槽位（`initial -> final_symbol`、每次付款 `sum * multiplier`、状态）以及 `extras` / `item_grants` 明细。
3. **对照原版 Godot 规则定位根因**：
   - 重点排查原版 `Main` / `Slot Icon` / `Item` / `Pop-up` 中的结算先后顺序、`prev_data` 多形态保留、条件效果重检时机与 RNG 消耗次数。
4. **修复并补单元测试**：
   - 在 `rust/crates/lbal_core/src/state.rs`（或对应模块）完成修复，并在同文件测试模块补充最小可复现单测。
5. **全量回归门禁**：
   - 每次修改后务必重新跑完 `cargo test --release --workspace --locked`、`cargo build --release --example lockstep_audit --locked` 与 `python alignment/run_lockstep_diff.py`，确认 **0 单测失败、0 编译警告、0 已有整局一致局回退**。

---

## 4. 当前剩余最接近整局一致的样本（Wave-47 后）

- **`8GRCD24F36`**（第 109 / 112 轮，仅差最后 3 轮）：`mine` 生成 `ore` 被 `miner` 销毁后产出宝石稀有度差异（`sapphire` vs `pearl`）。
- **`RPTEJL4RCC`**（第 99 / 104 轮，仅差最后 5 轮）：`swap` 后 `hex_of_destruction` 摧毁 `matryoshka_doll_5` 差异。
- **`6UXALN0KMK`**（第 91 / 100 轮，仅差最后 9 轮）：纯金币差 `-3`。
- **`J6FLWYL4MK`**（第 94 / 106 轮，仅差最后 12 轮）：纯金币差 `+2`（`chick -> chicken` / `copycat` / `birdhouse` 相关）。
- **`0AW6B6LZHB`**（第 48 / 61 轮）：纯金币差 `-1`。
- **`J2D2B079PX`**（第 92 / 106 轮）：`hex_of_draining` 抽中目标差异导致 `+20`。
