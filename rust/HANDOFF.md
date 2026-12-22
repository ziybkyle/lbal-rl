# Rust 模拟器 (`lbal_core`) 真机对拍阶段性交接文档

> **交接时间**：2026-12-22  
> **当前状态**：已完成 **PR #1 合并 + Wave-1 ~ Wave-47（共 105 项追踪修复）**，全套单元测试 **389 passed / 0 failed / 1 ignored（0 警告）**；已移除旧版 RL 训练代码（归档于 `archive-rl-v0`——该归档版本**非常粗糙**，可能存在较多 bug 或结构性问题，**建议谨慎使用**）并将仓库聚焦为 `lbal-rust` 模拟器。  
> **对拍基准**：**100 局** Floor 20（含 Boss 战）Real-Godot 94.2% AI 完整轨迹逐回合锁步回放（已打包随仓库发布于 `alignment/trajectories_100.jsonl.gz`；原第 75 局 `G34SY54G86` 在原版 Godot 中稳定崩溃，已替换为第 101 个确定性种子 `RC8HLQ9EPV`）。

---

## 1. 阶段性成果总览

### 1.1 各轮对拍指标演进
| 轮次 | 整局完全一致 (Exact Match) | 金币一致 (Coin Match) | 早期零分歧区间 | 说明 |
|---|---:|---:|---|---|
| **Round-0**（修复前） | `2 / 99` | `43 / 99` | Spin 1–2 | 大量 Spin 3..10 分歧（`deck_stats` 29、`coins` 18 等） |
| **Round-1**（Wave-1 后） | `2 / 99` | `36 / 99` | **Spin 1–9 全清零** | 12 项早期根因修复，分歧整体推迟至 Spin 10–26+ |
| **Round-2**（Wave-2 后） | `2 / 99` | `39 / 99` | Spin 1–6, 11–18 清零 | `coins` 首分歧从 43 降至 28，`offer` 从 10 降至 8 |
| **Round-3**（Wave-3 后） | `2 / 99` (`2 / 88` 支持集) | `33 / 99` | Spin 1–9 清零 | `deck_stats` 清零、`offer` 降至 3、`NYY9XU2SBE` s7 修复；暴露 Spin 16 `brown_pepper` 回归 |
| **Round-4**（Wave-4 后） | `2 / 99`（`2 / 83` 支持集） | `37 / 99` | Spin 1–9, 11–18 全清零 | Spin 16 `brown_pepper`、`2S98BZ0S0B` s12、`L41GCLHBTN` s44、`essence_tokens+offer`、`remove` 棋盘等全部修复 |
| **Round-5**（合并 PR #1 + Wave-1~4） | `2 / 99`（`2 / 82` 支持集） | **`48 / 99`** | Spin 1–9, 11–18, 20–21 全清零 | 合并 `5ab-juruo` PR #1（保留 `rust-toolchain.toml`），`Coin Match` 跃升至 `48 / 99`；暴露 `fine_prints` (6) / `offer` (7) / `offer+fine_prints` (1) |
| **Round-6**（Wave-5 后） | `2 / 99`（`2 / 82` 支持集） | `42 / 99` | Spin 1–9, 11–18, 20–21 全清零 | **14 局 `fine_prints`/`offer` 独立分歧全清零 (`14 -> 0`)**，8 局目标种子全部推进 1–51 回合（其中 4 局推进至更后期 `coins` 差异） |
| **Round-7**（Wave-6 后） | `9 / 99`（`9 / 81` 支持集） | `49 / 99` | Spin 1–9, 11–18, 20–21 全清零 | **新增 7 局整局完全一致 (`2 -> 9`)**；Wave-6 5 项修复 **0 回归**，可测局平均第 **50.3** 轮才首次分歧 |
| **Round-8**（Wave-7 后） | `9 / 99`（`9 / 81` 支持集） | `49 / 99` | Spin 1–9, 11–18, 20–21 全清零 | `6UF5KR0X5M` s95->s101、`7TY05BMRDZ` s34->s37，`coins` 独立分歧 `20 -> 19`，平均首分歧推进至 **50.4** 轮，**0 回归** |
| **Round-9**（Wave-8 后） | **`9 / 99`**（`9 / 80` 支持集） | **`50 / 99`** | Spin 1–9, 11–18, 20–21 全清零 | `8GRCD24F36` **s28->s109**（+81 轮）、`RPTEJL4RCC` s80->s90（支持段全清），平均首分歧 **51.24** 轮，**0 回归** |
| **Round-10**（Wave-9 后） | `9 / 99`（`9 / 80` 支持集） | `47 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 5 局 `remove` 扫描顺序全修（`8HQTCKP10J` s43->s91、`D7TUN3EWHQ` s61->s97、`M3R206X653` s72->s106 等），**0 回归** |
| **Round-11**（Wave-10 后） | `9 / 99`（`9 / 80` 支持集） | `46 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 同回合被毁/移除 `tomb`/`oyster` 仍产出（`BNPSUJ6DKM` s54->s59、`R5V1AR8Z0G` s63->s64），**0 回归** |
| **Round-13**（Wave-11/12 后） | `9 / 99`（`9 / 80` 支持集） | `47 / 99` | Spin 1–9, 11–18, 20–21 全清零 | `rusty_gear_essence` 变形途中即时成团触发（`MLLBSK2Z3A` s49->s97 +48 轮），平均首分歧 `54.14` 轮，0 回归 |
| **Round-14**（Wave-13 后） | **`14 / 99`**（`14 / 80` 支持集） | `44 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 豁免 `add_tile_prompt` / FP 4,14 瞬态 `r.icon_types` 差异，**新增 5 局整局一致**，`BNPSUJ6DKM` +41 轮，0 回归 |
| **Round-15**（Wave-14 后） | `14 / 99`（`14 / 80` 支持集） | `44 / 99` | Spin 1–9, 11–18, 20–21 全清零 | `lefty_the_rabbit` 新生最左列翻倍 + `looting_glove_essence` 不重复加成新生宝箱，0 回归 |
| **Round-16**（Wave-15 后） | `14 / 99`（`14 / 78` 支持集） | `46 / 99` | Spin 1–9, 11–18, 20–21 全清零 | `manual_decisions` 禁自动 `oil_can`/`swapping_device`，`G7ZV65ADEZ`/`PFR9VKM8SB` 清除误加倍，0 回归 |
| **Round-17**（Wave-16 后） | `15 / 99`（`15 / 78` 支持集） | `46 / 99` | Spin 1–9, 11–18, 20–21 全清零 | `stale_icon_types` 跨步延续（`4D9ZDNAZH6` 整局一致）、新生诅咒被吞不生效、`tbd` 同批被毁吞噬者不吃非无条件倍率，真实分歧降至 `63` 局，平均 `54.48` 轮，0 回归 |
| **Round-18**（Wave-17 后） | `15 / 99`（`15 / 77` 支持集） | **`48 / 99`** | Spin 1–9, 11–18, 20–21 全清零 | `cultist` 3 张即加成 + `drained` 跨摧毁/新生持续生效（`5MR3JQB2L2` **+76 轮**、`83LR5TRT9Q` 支持段全清、`45MFCCAGGB` +18 轮、`RDJYP2FAKY` +11 轮），0 回归 |
| **Round-19**（Wave-18 后） | `15 / 99`（`15 / 77` 支持集） | `48 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 存活箭头对同波被吃可见新生符号生效（`MUR5AD71QJ` +14 轮、`NPWHYGE7UR` +3 轮），0 回归 |
| **Round-20**（Wave-19 后） | `15 / 99`（`15 / 77` 支持集） | `47 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 同回合被毁 `hex_of_destruction` 仍触发已登记摧毁（`BNPSUJ6DKM` s100 清掉 `board+deck+destroyed` 差异），0 回归 |
| **Round-21**（Wave-20 后） | `15 / 99`（`15 / 77` 支持集） | `46 / 99` | Spin 1–9, 11–18, 20–21 全清零 | `key`/`magic_key` 优先于 `lockpick` 开相邻宝箱（`6L2G68SW7R` +15 轮），真实分歧降至 `62` 局，平均首分歧 `56.90` 轮，0 回归 |
| **Round-22**（Wave-21 后） | **`16 / 99`**（`16 / 77` 支持集） | `47 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 同回合被毁 `diamond` 仍计入 `eachother`（**`BNPSUJ6DKM` 转整局一致**），0 回归 |
| **Round-23**（Wave-22 后） | **`17 / 99`**（`17 / 77` 支持集） | **`48 / 99`** | Spin 1–9, 11–18, 20–21 全清零 | 细则 37 禁用 `hustler`/`item_capsule`/`rarity_capsule`/`tedium_capsule`/`buffing_powder`（**`T0J2S6D78F` 转整局一致**），0 回归 |
| **Round-24**（Wave-23 后） | **`19 / 99`**（**`19 / 77` 支持集**） | `47 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 细则 8 `hex_of_destruction` 仅 `hex_pos < entry_pos` 翻倍（**`M3R206X653`、`XHS0WWMQGB` 转整局一致**，`5MR3JQB2L2` s104），0 回归 |
| **Round-25**（Wave-24 后） | `19 / 99`（`19 / 77` 支持集） | `47 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 无条件倍率同步乘以 `quigley` 变形 `dog` 旧收益（`MUR5AD71QJ` +14 轮），真实分歧降至 `58` 局，0 回归 |
| **Round-26**（Wave-25 后） | `21 / 99`（`21 / 77` 支持集） | `50 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 同回合被毁箭头仍发射射线乘算（`EG32DMZXK5`、`5MR3JQB2L2` 转整局一致），真实分歧降至 `56` 局，0 回归 |
| **Round-27**（Wave-26 后） | `22 / 99`（`22 / 77` 支持集） | `51 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 细则 16 / `tax_evasion` 提前至普通道具加值前判定（`6UF5KR0X5M` 转整局一致），真实分歧降至 `55` 局，0 回归 |
| **Round-28**（Wave-27 后） | `22 / 99`（`22 / 77` 支持集） | `52 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 新生 `void_*` 落位空格计费 + 细则 8 覆盖全部新生诅咒（`6VU4JPNX1P` s24->s26），**0 回归** |
| **Round-29**（Wave-28 后） | `23 / 99`（`23 / 76` 支持集） | `52 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 新生合槽 `times_coins_given` + `pick_group_rarity` FP23/FP15 + `mine` 刷新 + `tomb` 先掷 6%（`WY7B5WQY96` 转整局一致、`HQRZ4DKPNC` s88->s107），真实分歧降至 `53` 局，0 回归 |
| **Round-32**（Wave-29~31 后） | `27 / 99`（`27 / 76` 支持集） | **`54 / 99`** | Spin 1–9, 11–18, 20–21 全清零 | `skip_spin` 顺序 + `mine` 即时授镐 + `reroll_essence`/`reroll` 覆写与 `FP 16`/`29`/`35` + `ore`/`big_ore` Pass-1 入队（**`HQRZ4DKPNC`、`QY3TRXT2WC`、`D7TUN3EWHQ`、`U0GFCBN6F2` 转整局一致**），真实分歧降至 `49` 局，0 回归 |
| **Round-35**（Wave-32~34 后） | `30 / 99`（`30 / 80` 支持集） | `53 / 99` | Spin 1–9, 11–18, 20–21 全清零 | 接入 `rent_item`（4 局，`0ZM4M882NH` 转整局一致）+ `general_zaroff` 早段互毁 + `mine` 新授 `mining_pick` 隔离（`JULNJQ6UG3` 转整局一致）+ `activate_pending_fine_prints` 合并 `HP Sum` 结算（`C1UXZ737EL` 转整局一致），**0 回归** |
| **Round-41**（Wave-35~40 后） | **`36 / 99`**（**`36 / 99` 全集支持**） | `42 / 99` | **Spin 1–9, 11–18, 20–21 全清零** | 接入全部 `oil_can`/`oil_can_deny`/`swap`（**99/99 全支持**）+ `tax_evasion_essence` 覆盖多负值 + `crow` `-3` 顺序 + `oil_can` 5 充能 + `swapping_device_essence` 新生 `x2` + `midas_bomb` 已毁邻格 `x7` + `bag_of_holding` 细则时机（**`JW0PU4YWJA`、`MJQSMSUYU1`、`ZPTSEEPQPT`、`G7ZV65ADEZ`、`B12RQHRBBL`、`WEZEU6LP93` 转整局一致**），**0 回归** |
| **Round-47**（Wave-42~47 后，**当前最新**） | **`39 / 100`**（**`39 / 100` 全集支持**） | **`43 / 100`** | **Spin 1–9, 11–18, 20–21 全清零** | 补齐第 100 局 `RC8HLQ9EPV`（转整局一致）+ 销毁历史 `giver_destroyed_after_target` 延迟顺序 + 新生 `light_bulb` 回写 `saved` + 被毁慢速符号 `owl`/`sloth`/`robin_hood` 延时加值 + `pick_group_rarity` 移除局内 FP23 + 新生 `hex_of_draining` 抽邻格 + 被毁新生虚空符号结算出生空邻格（**`6VU4JPNX1P`、`ZEY4YQ3PZX`、`RC8HLQ9EPV` 转整局一致**），**0 回归** |

> 注：Wave-37 已接入旋转中暂停交互 `swap`、`oil_can`、`oil_can_deny`，99 局真实轨迹已 **100% 全流程支持（0 `unsupported_op`）**。

### 1.2 核心已修复内容摘要（Wave-1 ~ Wave-4 共 38 项）
详细逐条记录与原版 GDScript 行号依据见 [`AUDIT_FIX_LOG.md`](./AUDIT_FIX_LOG.md)：
- **Wave-1（12 项）**：`matryoshka_doll` 首轮展示计数与变形清零；`wine`/`rabbit` `saved` 判定；`pending` 延迟入列快照；`purple_pepper`/`green_pepper` 连通团块重检；`hex_of_draining` 同回合销毁目标抽点；`quigley_the_wolf` 保留 `doglikes`；`egg->chick` 物品加值；存活箭头射线对新生符号加成；`void_creature` 自然生成后自毁重检；`prev_data` 多形态 RNG 重注册、`hex_of_destruction` 目标格结算、新获物品全盘重注册。
- **Wave-2（10 项）**：`quigley_conversion` 清 `times_displayed`；`hustler`/`item_capsule` 重复获得物品按增量次数结算；`suits`/`billionaire`/`arrows` 对同回合已毁符号无条件乘算；`coal->diamond` 等变身后重算全场计数符号与早先邻格增益（含 `light_bulb`）；`birdhouse` 等变身后固定加值重算；`hex_of_destruction` 命中补 1 次 `rng.unit()` 并跳过原地变形格；`hex_of_tedium` (`0.7`) 与 `lucky_cat`（仅盘面猫）稀有度系数；`booster_pack` 3 选不同符号；`chili_powder_essence` 优先弹出；`recently_destroyed_items` 3 次交租排除；`remove` 扫描顺序与永久加成快照；`ancient_lizard_blade_essence` 自毁、`brown_pepper` 批量触发、`coffee_essence` 回合数。
- **Wave-3（9 项）**：`chili_powder_essence` 固定弹出全 12 种辣椒；`eldritch_beast` 快照与 `rusty_gear_essence` 实例倍率 `instance_mult`；`bartender` 改用 `pick_group("booze")`；`booster_pack_essence` 弹出优先级（Uncommon -> VeryRare -> SpinReward）；`piggy_bank`/`ancient_lizard_blade`/`void_portal` 计入 `white_pepper` 等 `total_value` 快照；细则 13/14 静默加牌；`destroy` 瞬态快照豁免与 `swap`/`oil_can` 统计分离。
- **Wave-4（7 项）**：A20 周期性 `dud` 触发 `brown_pepper` 但不触发 `not spinning` 精华；`void_*` 0 空邻格主循环自毁 + `time_capsule` 主循环结算；`hex_of_draining` 吸干邻格代币胶囊；`blue_pepper_essence` 补充 `survivor_empty_count >= 3`；`remove` 优先移除 `deferred` 符号；`popsicle_essence` 同回合延迟保护；新增 `RunState::dynamic_clause37` 支持英文版细则 37。
- **PR #1 合并 + Wave-5（4 项：`W5-2` ~ `W5-5`）**：合并 `5ab-juruo` PR #1 后修复 `draw_fine_print` 第 14 号细则编号/下标混用（`fine_prints`: `6 -> 0`）、交租选牌 `forced_rarity` 头部拼接与 `reroll_pay` 丢弃 `or_better`（`offer`: `7 -> 0`）、细则 23 不降低道具稀有度、Boss 战新细则弹窗延后 `frozen_pizza` 触发（`offer+fine_prints`: `1 -> 0`）。
- **Wave-6（5 项：`W6-1` ~ `W6-5`）**：Boss 击杀清零 `boss_fight` 与 `rent_due()`（4 局直接转整局一致）；细则 4/14 加牌触发 `brown_pepper`（3 局Boss战直接转整局一致）；场外空槽新生符号初始 `times_displayed = 1`（`M3R206X653` s30->s72）；`reroll_essence` 同回合 `temp_destroy()` 覆盖全部骰子（`RPTEJL4RCC` s29->s80）；同回合被毁 `d3`/`d5` 仍掷点计费（`V43BSWX8HW` s28->s31）。
- **Wave-7（2 项：`W7-1` ~ `W7-2`）**：`egg`/`chick` 原地变身旧形态收益冻结进 `prev_form_income`（`6UF5KR0X5M` s95->s101、`7TY05BMRDZ` s34->s37）；移除 `pay_later_board_peppers` 对细则 17 的重复扣款。
- **Wave-8（2 项：`W8-1` ~ `W8-2`）**：同回合被毁的 `hex_of_draining` 仍吸干已登记目标（`8GRCD24F36` s28->s109）；`bag_of_holding` 交租后改为多排一次 3 选 1 道具弹窗（`RPTEJL4RCC` s80->s90）。
- **Wave-9 ~ Wave-12（Round-10 ~ Round-13）**：`remove` 按原版 `deferred` + `board.reels`（含场外）顺序扫描（5 局推进 10–48 轮）；同回合被毁/移除 `tomb`/`oyster` 仍掷点产出（`BNPSUJ6DKM`、`R5V1AR8Z0G`）；`rusty_gear_essence` 在 `quigley_the_wolf` `dog -> wolf` 变形途中即时成团触发（`MLLBSK2Z3A` s49->s97）。
- **Wave-13 ~ Wave-16（Round-14 ~ Round-17）**：豁免 `add_tile_prompt`/FP 4,14 瞬态未刷新的 `r.icon_types` 差异及跨非旋转步延续（新增 **6 局整局一致**：`0CXQR03R93`、`0G961UHF97`、`8HQTCKP10J`、`MLLBSK2Z3A`、`WPZHQ3S1SM`、`4D9ZDNAZH6`）；`lefty_the_rabbit` 新生最左列翻倍；`looting_glove_essence` 仅生效一次；`manual_decisions` 禁用自动 `oil_can`/`swapping_device`；新生诅咒被存活 `eldritch_beast` 吞噬时不生效；同批被毁吞噬者的吞噬加值不再吃 `dwarven_anvil` 等非无条件倍率（`NYY9XU2SBE` s43->s57）。
- **Wave-17 ~ Wave-20（Round-18 ~ Round-21）**：`cultist` 3 张即触发加成；`drained` 跨摧毁/新生持续生效（`5MR3JQB2L2` +76 轮）；存活箭头对同波被吃的可见新生符号生效；同回合被毁 `hex_of_destruction` 仍触发已登记摧毁；`key`/`magic_key` 优先于 `lockpick` 开相邻宝箱（`6L2G68SW7R` +15 轮）。
- **Wave-21 ~ Wave-27（Round-22 ~ Round-28）**：同回合被毁 `diamond` 仍计入 `eachother`；细则 37 禁用全部 5 种胶囊；细则 8 `hex_of_destruction` 仅在诅咒先于目标结算时翻倍（并覆盖全部新生诅咒）；无条件倍率同步乘以 `quigley` `dog -> wolf` 旧形态收益；同回合被毁箭头在初始结算仍发射射线乘算；细则 16 / `tax_evasion` 提前至普通道具平加值前判定；新生 `void_*` 按落位瞬间空邻格计费。**新增 7 局整局一致**，金币一致 **`52 / 99`**，真实分歧降至 `55` 局。

---

## 2. 文件改动清单

### 2.1 Rust 仓库内修改与新增（`D:\ai\xyfd\xyfdTUI\godot_kernel\rust\`）
- **修改**：
  - `.cargo/config.toml`（合入 PR #1 的 macOS `rustflags` 目标配置；**保留 `rust-toolchain.toml` 未删除**）
  - `crates/lbal_core/src/state.rs`（核心规则引擎与状态机修复）
  - `crates/lbal_core/src/catalog_effects.rs`（`rarity == "none"` 首轮展示等效果修复）
  - `crates/lbal_core/src/catalog_matrix_tests.rs`、`crates/lbal_core/src/policy.rs`、`crates/lbal_py/src/lib.rs`（同步 `effective_multiplier()`）
  - `crates/lbal_core/src/catalog_regression.rs`（合入 PR #1 32 条回归测试 + Wave-1 ~ Wave-5 全部回归单元测试）
  - `crates/lbal_core/src/data.rs`（消除 1 处未使用的 `mut` 警告）
- **新增**：
  - `crates/lbal_core/examples/lockstep_audit.rs`（JSON-RPC 逐回合对拍驱动）
  - `AUDIT_FIX_LOG.md`（Wave-1 ~ Wave-4 完整修复台账）
  - `HANDOFF.md`（本交接文档）

### 2.2 仓库内对齐数据与工具（`alignment/`，已随本仓库发布）
- `alignment/README.md`：完整复现与继续对齐工作流指南。
- `alignment/trajectories_100.jsonl.gz`：100 局完整 Floor 20 真机轨迹基准集（已将原版真机崩溃种子 `G34SY54G86` 替换为 `RC8HLQ9EPV`）。
- `alignment/run_lockstep_diff.py`：开箱即用的逐回合对拍脚本，调用 `lockstep_audit` 回放并聚类首个分歧。
- `alignment/diff_report_latest.json`：Wave-47 后 100 局对拍详细报告（`39 / 100` 整局完全一致，`43 / 100` 金币一致）。

---

## 3. 一键验证与复现命令（Windows PowerShell 5.1）

```powershell
# 1. 运行全套 Rust 单元测试（当前 389 passed, 0 failed, 1 ignored, 0 warnings）
$env:LBAL_DATA_DIR='D:\ai\xyfd\xyfdTUI\godot_kernel\game\JSON'
Set-Location D:\ai\xyfd\xyfdTUI\godot_kernel\rust
cargo test --release --workspace --locked

# 2. 编译逐回合对拍驱动
cargo build --release --example lockstep_audit --locked

# 3. 运行 100 局全量逐回合对拍
Set-Location D:\ai\xyfd\xyfdTUI\godot_kernel
python alignment/run_lockstep_diff.py --out alignment/diff_report_latest.json
```

### 环境变量说明
- `LBAL_ENGLISH_CLAUSE37`：`lockstep_audit.rs` 默认启用（`1`），使细则 37 按英文原版 `<dynamic_capsule>` 处理以对齐真机英文轨迹；`RunState::new` 默认 `false` 以保留原有中文版细则 37 单测兼容。
- 隐藏 Godot 单局定位（若后续需要拉取 `write_log`）：务必保持 `RL_HEADLESS=1`、`--no-window --audio-driver Dummy`、`CREATE_NO_WINDOW`、`SW_HIDE`（注意不要在模块顶层对 `buf` 使用 `nonlocal`，应把 RPC 逻辑封装进函数或使用全局列表）。

---

## 4. 后续继续修复路线图（Wave-7+ 待办）

如果群友或你后续想继续推进至 **~100% 一致**（当前已达成 `9 / 99` 整局完全一致，剩余集中在以下几簇）：

1. **20 局 `coins` 单独差异（最优先，占比最大）**
   - **`hex_of_draining` / 多轮 `add_conditional_effects` 簇**：`5MR3JQB2L2` s27 (+1)、`EK6C3HPL6X` s25 (-1)、`8GRCD24F36` s28 (-11)、`XRES4Z1MNW` s36 (-1)、`45MFCCAGGB` s71 (-1)、`JW0PU4YWJA` s40 (+1)、`6VU4JPNX1P` s24 (+2)。
   - **其他代表性样本**：`6UF5KR0X5M` s95 (-1，Boss 战末端)、`J2D2B079PX` s92 (-20，Boss 战)、`Y94L7W3VJP` s30 (-4)、`AVN5NVJ2L9` s30 (-9)。
2. **早期盘面 / 死亡再生顺序（3 局代表样本）**
   - `1UEKH9RXWJ` s10（`golem` 碎裂后 `miner` 破坏 3 个 `ore` 的槽位 `pearl`/`shiny_pebble` 对调，唯一 Spin 19 前分歧）。
   - `U0GFCBN6F2` s19（`coins+board`，`big_urn`/`ore` 死亡再生 `spirit`/`shiny_pebble` 槽位顺序）。
   - `G16ATTXN3M` s19（`coins+board+deck`，`pinata`/`coconut` 死亡再生后 `toddler`/`monkey` 吞食差异）。
3. **补齐 18 局交互中断指令的对拍支持**
   - `lockstep_audit.rs` 补充 `swap` (9)、`rent_item` (4)、`oil_can` (4)、`oil_can_deny` (1) 的交互态，可将这 18 局也纳入完整对拍。
4. **最终盲测验证**
   - 待 99 局基准集支持局收敛后，用 `record_trajectories.py` 换一个全新的 `master` seed 录制 50–100 局盲测，确认无过拟合后再更新 `FIDELITY.md`。

---

## 5. 交接注意事项
- **Git 提交注意**：`D:\ai\xyfd\xyfdTUI\godot_kernel\` 下原本就有未追踪的 `python/`、`tests/` 等历史工作文件；提交本次修复时请**仅暂存 `rust/` 下对应文件**（`state.rs`、`catalog_effects.rs`、`catalog_regression.rs`、`data.rs`、`examples/lockstep_audit.rs`、`AUDIT_FIX_LOG.md`、`HANDOFF.md`），不要误提交无关历史文件。
- **未执行 `git push`**：所有改动均保留在本地工作区，由你或群友审阅后再行推送。
