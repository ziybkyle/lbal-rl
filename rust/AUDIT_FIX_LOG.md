# Rust 模拟器 (`lbal_core`) 真机对拍修复日志

> 对拍基准：100 局 Floor 20（含 Boss 战）Real-Godot 94.2% AI 轨迹全量逐帧回放（`99` 局有效完整轨迹）。

## Round-0 基准（修复前）
- **整局完全一致（Exact Match）**：`2 / 99`
- **金币一致（Coin Match，首个非金币差异前）**：`43 / 99`
- **主要差异簇**：`deck_stats` (29)、`coins` (18)、`coins+board+deck+destroyed` (17)、`coins+board+deck` (12)

---

## Wave-1 修复明细（12 项已验证根因）

| ID | 影响问题 | 复现种子 / 回合 | 原版 GDScript 依据 | Rust 根因 | 修复内容 | 回归测试 |
|---|---|---|---|---|---|---|
| `W1-1` | `matryoshka_doll_2..5` 提前 1 轮销毁 & 变形后旧计数未重置 | `TDYD4VEHWT` s12 等 ~15 局 | `Slot Icon.0.gd:410-416` | 新生 `rarity == "none"` 符号也递增了 `times_displayed`；`change_type` 未清零 `times_displayed`/`times_coins_given`/`bonus`/`saved` | `catalog_effects.rs` 对 `rarity == "none"` 不计首轮展示；新增 `reset_transformed_symbol_stats` 用于 `quigley`/`egg`/`chick`/`seed`/`coal` 变形 | `matryoshka_doll_2_starts_with_zero_times_displayed` |
| `W1-2` | `wine`/`rabbit` `saved` 标记污染与成熟时机错误 | `1GFPFYQSEA` s13、`UJE4QEKBJH` s13 等 20 局 | `Slot Icon.0.gd:5591, 5673` | Rust 错误使用 `saved == 0 && times_coins_given + 1 >= threshold` 并写入 `saved = 1` | 改为 `times_displayed == values[1]`，不再写入 `saved = 1` | `wine_and_rabbit_mature_on_times_displayed_even_when_drained_and_keep_saved_zero` |
| `W1-3` | 对拍快照将 `board.deferred` 溢出符号计为已上场 | `4PXQYHYF7R` s37 等 ~10 局 | `Reel.0.gd:721` | `lockstep_audit.rs` 未标记 `pending` | 在 `RunState` 新增 `is_deferred_symbol`，快照导出 `"pending"` | — (对拍工具层) |
| `W1-4` | `purple_pepper` / `green_pepper` 未在生成/变型后重算连通团块 | `5MR3JQB2L2` s6 | `Item.0.gd:1171-1188` | 仅在初盘用“单个至少 2 相同邻居”近似，且未在 `birth_board`/spawn 后重检 | 改用 `rusty_gear_members(3)` 连通团块判定，并新增 `pay_later_board_peppers` 在 spawn 波次重检 | `purple_pepper_triggers_on_post_spawn_clump` |
| `W1-5` | `time_capsule` 漏掉本回合早先被摧毁的符号 | `NYY9XU2SBE` s7 | `Slot Icon.0.gd:5656` + `Main.1.gd:1061` | 在主循环 `record_destruction` 之前就抽样 | 将抽样移至 `record_destruction` 之后的销毁结算阶段 | `time_capsule_can_respawn_symbol_destroyed_on_same_spin` |
| `W1-6` | `hex_of_draining` 跳过同回合即将销毁的目标 | `G0FW5J2EYP` s10 | `Slot Icon.0.gd:5296` | `if !exits[target].is_gone()` 阻止了抽点 | 仅检查 `chance_allowed`，保留对同回合将销毁目标的吸干判定 | `hex_of_draining_still_drains_symbol_destroyed_same_spin` |
| `W1-7` | `quigley_the_wolf` 转化 `dog -> wolf` 丢失相邻 `doglikes` +2 | `0G961UHF97` s11 | `Item.0.gd:2833-2834` | `dog` 在 `doglikes` 阶段前已被改写为 `wolf` | 转化前检测邻格 `doglikes` 并保留 `+2` 到 `spin_bonus` | `quigley_the_wolf_preserves_doglikes_bonus_on_conversion` |
| `W1-8` | `egg -> chick -> chicken` 等回合内变形未获得新类型物品加成 | `1K8G5JKT4Z` s11 等 4 局 `birdhouse` | `Main.1.gd:1022-1027` | 物品加值只在盘初静态类型上结算一次 | 新增 `apply_post_transform_item_bonuses`，为变形后新增匹配的物品加值与倍率补差 | `egg_hatching_to_chick_receives_birdhouse_bonus` |
| `W1-9` | 存活箭头未加成射线路径上的回合内新生符号 | `C6Y7014U5W` s11、`WY7B5WQY96` s8 | `Slot Icon.0.gd:5480-5484` | `apply_spawned_effects` 只检查了符号自身邻格效果，漏掉存活箭头射线 | 记录存活箭头的坐标与方向，在 `apply_spawned_effects` 波次中补算射线增益 | `surviving_bronze_arrow_multiplies_newly_spawned_symbol_in_beam` |
| `W1-10` | `apply_spawned_effects` 新生死亡顺序按 deck 下标而非棋盘列优先 | `1UEKH9RXWJ` s10 | `Main.1.gd:1061` | `newly_dead.sort_unstable()` 与 Godot 列优先顺序不一致 | 改为按 `(col, row, idx)` 排序（注：待 Round-2 进一步核查 `1UEKH9RXWJ` reel 顺序） | `spawned_ore_destructions_resolve_in_column_major_order` |
| `W1-11` | `void_creature` 在早期自然生成填满最后空邻格时未自毁 | `2S98BZ0S0B` s16 | `Slot Icon.0.gd:5313` | `void_effects` 在 `plan_natural_births` 前就定案是否自毁 | 在 `birth_board` 生成后重检存活 void 符号的空邻格数，<=阈值则自毁并结算死亡收益 | `void_creature_self_destructs_when_early_spawn_fills_last_empty_neighbor` |
| `W1-12` | 效果 RNG 注册与结算顺序偏差（`egg`/`chick` 伪消耗、`hex_of_destruction` 在目标格结算、新获物品全盘重注册、`tried_to_give_rand_eff`） | `AQG7MA3EHW` s3、`F8KX22YT3X` s8、`0AW6B6LZHB` s14、`MJQSMSUYU1` s11、`JW0PU4YWJA` s15、`NY51HLR6AT` s15、`45MFCCAGGB` s16 | `Slot Icon.0.gd:4695, 5138, 5292`, `Items.0.gd:250` | 缺少 `prev_data` 多形态重注册、`hex_of_destruction` 在施法者格而非目标格结算、`chemical_seven`/`item_capsule`/`hustler` 首次获物未全盘重注册、`hex_of_destruction` 重复重摇 | 实现 `register_symbol_effect_rolls_with_prev`、`hex_destructions_by_target` 按目标格次序结算、`refresh_board_after_new_item`、`hex_of_destruction` 仅 `count_display` 时摇点 | `chick_to_chicken_refreshes_prev_data_and_board_rng_matches_aqg7ma3ehw_spin3`、`hex_of_destruction_evaluates_at_target_position_and_new_item_refreshes_board_rng` |

---

## Round-1 对拍结果（Wave-1 修复后）
- **整局完全一致（Exact Match）**：`2 / 99`（首个分歧回合已从 Spin 3..10 整体后移至 Spin 10..26+）
- **金币一致（Coin Match，首个非金币差异前）**：`36 / 99`
- **所有 Spin 3, 6, 7, 8, 11 早期已定位问题全部清零**：`AQG7MA3EHW` s3、`5MR3JQB2L2` s6、`NYY9XU2SBE` s7、`WY7B5WQY96` s8、`F8KX22YT3X` s8、`G0FW5J2EYP` s10、`0G961UHF97` s11、`MJQSMSUYU1` s11、`1K8G5JKT4Z` s11、`C6Y7014U5W` s11、`WEZEU6LP93` s11、`TDYD4VEHWT` s12、`UJE4QEKBJH` s13、`0AW6B6LZHB` s14、`JW0PU4YWJA` s15、`NY51HLR6AT` s15、`2S98BZ0S0B` s16、`45MFCCAGGB` s16 均已通过各自原分歧回合！
- **待处理 Wave-2 簇**：`coins` (43)、`offer` (10)、`coins+board+deck` (8)、`board` (7)、`deck_stats` (4)、`board+deck` (4)、`board+deck+destroyed` (4) 等。

---

## Wave-2 修复明细（10 组核心差异）

| ID | 影响问题 | 代表种子 / 回合 | 修复内容 |
|---|---|---|---|
| `W2-0` | `quigley` 变形未清 `times_displayed`、死代码与单测断言 | `AQG7MA3EHW` s3 等 | `quigley_conversion` 清零 `times_displayed`；删除未用 `refresh_transformed_symbol_rolls`；修正 `chick_to_chicken` 测试断言 |
| `W2-1` | `hustler` / `item_capsule` 获得重复物品未按增量次数结算 | `1K8G5JKT4Z`、`PFR9VKM8SB` 等 ~24 局 | 改用 `items_at_start_counts` 计数差值，按新增份数结算 `pool_ball` 等 |
| `W2-2` | `suits`、`billionaire`、`arrows` 跳过已破坏符号 | `RDJYP2FAKY`、`00CGQFCWRD`、`NY51HLR6AT` | 移除三者的 `!exits[].is_gone()` 跳过条件，仅保留 `target` 销毁保护 |
| `W2-3` | 变身后未触发早先邻格增益及重算全场计数符号 | `ZZJPZB5XSF`、`G7ZV65ADEZ`、`4D9ZDNAZH6` | `diamond`/`watermelon`/`cultist`/`ruby`/`emerald`/`strawberry` 移至变身后结算；新增 `apply_post_transform_adjacent_buffers`（含 `light_bulb`） |
| `W2-4` | 变身后 `birdhouse` 等物品固定加值漏算 | `1K8G5JKT4Z` s13、`6UF5KR0X5M` s20、`7TY05BMRDZ` s27 | `apply_post_transform_item_bonuses` 对 `flat` 加值不再要求 `!matches_type(old_type_id)` |
| `W2-5` | `hex_of_destruction` 少消耗 1 次随机数与变形格被毁；`time_capsule` 位置与同回合销毁候选 | `WEZEU6LP93` s14、`2S98BZ0S0B` s12 | `hex` 命中后补 1 次 `rng.unit()` 并跳过 `transformed_in_place`；`time_capsule` 移回主循环并包含同回合已毁符号 |
| `W2-6` | 稀有度/卡包/辣椒精华/近期毁物排除偏差 | `QY8UTQV631`、`B12RQHRBBL`、`D7TUN3EWHQ` | `hex_of_tedium` 改乘 `0.7`；`lucky_cat` 仅计盘面 `cat`；`roll_bonus_symbol_offer` 摇 3 个不同符号；`chili_powder_essence` 优先弹出全 12 辣椒；新增 `recently_destroyed_items` 3 次交租排除 |
| `W2-7` | 移除符号扫描顺序与真机不一致 | `ET01RJD3JB` 等 | 新增 `find_removable_symbol_by_name`（先非盘面，再按列优先盘面）并接入 `lockstep_audit` |
| `W2-8` | 快照 `bonus`/`multiplier` 未包含永久物品加成 | `0F491X8A1J` 等 | 新增 `symbol_effective_permanent_bonus`/`multiplier` 并接入 `lockstep_audit` |
| `W2-9` | `ancient_lizard_blade_essence` 自毁、`brown_pepper` 批量触发、`coffee_essence` 回合数 | `V43BSWX8HW`、`U0GFCBN6F2` | `ancient_lizard_blade_essence` 触发后调用 `try_destroy_essence`；`add_symbols` 批量仅触发 1 次 `note_symbol_added`；`coffee_essence` 递增 `total_spins` |

---

## Round-2 对拍结果（Wave-2 修复后）
- **整局完全一致（Exact Match）**：`2 / 99`
- **金币一致（Coin Match，首个非金币差异前）**：`39 / 99`（较 Round-1 提升 +3，`coins` 首分歧簇从 43 降至 28）
- **早期回合清零进展**：Spin 1–6 与 Spin 11–18 均为 **0 分歧**，主要分歧整体推迟至 Spin 19–33+
- **主要剩余分歧簇**：`coins` (28)、`offer` (8)、`board+deck` (8)、`deck_stats` (7)、`coins+board+deck` (7)、`spins+spins_left+coins+offer` (6，集中于 Spin 22) 等。

---

## Wave-3 修复明细（9 组核心差异）

| ID | 影响问题 | 代表种子 / 回合 | 修复内容 |
|---|---|---|---|
| `W3-1` | `time_capsule` 需在 `void_effects` 结算后、销毁/再生前抽样 | `NYY9XU2SBE` s7、`2S98BZ0S0B` s12 | `time_capsule` 从主循环移至 `void_effects` 之后与 `record_destruction` 之前 |
| `W3-2` | `chili_powder_essence` 固定弹出全 12 种辣椒（含已持有） | `0CXQR03R93`、`QB1E31F8XR`、`QY8UTQV631` | `roll_pepper_reward` 移除已持有/禁用/近期销毁过滤 |
| `W3-3` | 交租当回合新获 `essence_tokens` 应留待下次交租使用 | `L41GCLHBTN` s44 | `spin()` 记录 `pre_spin_essence_tokens` 传入 `pay_rent_with_charge` |
| `W3-4` | `eldritch_beast` 快照 bonus 与 `rusty_gear_essence` 仅作用于成团实例 | `XHS0WWMQGB`、`8GRCD24F36` 等 7 局 | `Symbol` 新增 `instance_mult` 用于 `rusty_gear_essence`；`symbol_effective_permanent_bonus` 对 `eldritch_beast` 仅返回实例 `bonus` |
| `W3-5` | `bartender` 应通过 `pick_group("booze")` 抽样酒类 | `M3R206X653` s21、`QY3TRXT2WC` s37 | `"bartender"` 改用 `self.pick_group("booze")` |
| `W3-6` | `booster_pack_essence` 应先弹出 Uncommon 再 VeryRare，且优先于常规奖励 | `ET01RJD3JB` s34、`J2D2B079PX` s34 | 反转入栈顺序并在 `spin()` 优先触发 `pending_bonus_symbols` |
| `W3-7` | `piggy_bank`/`ancient_lizard_blade`/`void_portal` 应计入 `white_pepper` 等 `total_value` | `JULNJQ6UG3` s31 | `apply_item_income_conditions` 拆为两段并在中段快照 `total_value` |
| `W3-8` | A20 交租 `dud` 与细则加牌不应触发 `symbol_bomb_*_essence` | `HQRZ4DKPNC` s61、`EG32DMZXK5` s70 | 新增 `add_symbols_silent` 用于 `add_dud_if_due` 与细则 13/14 |
| `W3-9` | `destroy` 瞬态快照与回合末 `swap`/`oil_can` 中断标注 | `0AW6B6LZHB`、`APZN3WYJAY` 等 | `run_lockstep_diff.py` 豁免 `destroy` 瞬态差异并统计 `supported_episodes` |

---

## Wave-4 修复明细（7 组核心差异）

| ID | 影响问题 | 代表种子 / 回合 | 修复内容 |
|---|---|---|---|
| `W4-1` | A20 周期性 `dud` 触发 `brown_pepper` 但不触发 `not spinning` 精华 | `RPZGGWPXD3` s16 等 13+ 局 | 新增 `add_symbols_spinning` 仅结算 `brown_pepper` |
| `W4-2` | `void_*` 0 空邻格在主循环自毁 + `time_capsule` 回到主循环 | `NYY9XU2SBE` s7、`2S98BZ0S0B` s12 | 主循环内 `void_*` 原格判定 0 空邻格自毁；`time_capsule` 回到主循环 |
| `W4-3` | 撤销 `W3-3` 并修复 `hex_of_draining` 吸干邻格代币胶囊 | `L41GCLHBTN` s29/s44、`QY8UTQV631` s29 | `essence_capsule`/`reroll_capsule`/`removal_capsule` 延后至主循环后按 `mult > 0` 结算 |
| `W4-4` | `blue_pepper_essence` 漏检 `survivor_empty_count >= 3` | `WEZEU6LP93` s28 | 补充 `survivor_empty_count >= 3` 条件 |
| `W4-5` | `remove` 优先移除 `deferred` 符号再按列扫描盘面 | `TEJD4BUBSC`、`RDJYP2FAKY`、`AVN5NVJ2L9` | `find_removable_symbol_by_name` 优先匹配 `is_deferred_symbol` |
| `W4-6` | `popsicle_essence` 同回合被销毁后仍保护同回合后续精华 | `EK0UDWSRW2` s71 | `essence_protection_limit` 检查 `spin_effect_essences` |
| `W4-7` | `dynamic_clause37` 开关支持英文原版细则 37 | `XHS0WWMQGB`、`D7TUN3EWHQ` 等 4 局 | `RunState::dynamic_clause37` 默认 `false`，`lockstep_audit` 默认开启 |

---

## Round-4 对拍结果（Wave-4 修复后）
- **整局完全一致（Exact Match）**：`2 / 99`（排除 16 局 `swap`/`oil_can`/`rent_item` 后支持集 `2 / 83`）
- **金币一致（Coin Match，首个非金币差异前）**：`37 / 99`
- **早期回合清零进展**：Spin 1–9、Spin 11–18 均为 **0 分歧**（`2S98BZ0S0B` s12、9 局 Spin 16 `brown_pepper`、`L41GCLHBTN` s44、`WEZEU6LP93` s28、`EK0UDWSRW2` s71、`essence_tokens+offer`、`remove` 棋盘差异等全部修复）
- **主要剩余分歧簇**：`coins` (35)、`unsupported_op` (16)、`coins+board+deck` (8)、`coins+board+deck+destroyed` (5)、`board` (5)、`offer` (4)、`board+deck+destroyed` (3) 等。

---

## Round-5（合并 PR #1 `5ab-juruo` + Wave-1~4）

在保留 `rust/rust-toolchain.toml`（Windows GNU 工具链固定）的前提下，将社区 PR #1（`5ab-juruo`，约 2,258 行中后期修复与 32 条 `simulator_bug_fixes_regression_suite` 单测）与本地 Wave-1~4 合并：
- 统一 `instance_mult` -> `perm_mult` / `effective_multiplier()`；合并 `quigley_conversion`、`wine`、`coal->diamond`、箭头乘区、辣椒检测、`apply_spawned_effects_with_mult`、`periodic_dud_income` 与 `apply_item_income_conditions`；保留 Wave-4 延迟代币胶囊与 `dynamic_clause37`；为 `lockstep_audit.rs` 补充只读 `diag` 指令。
- **验证指标**（`diff_report_round5_merged.json`）：
  - **Coin Match**：从 `37 / 99`（Round-4）和 `43 / 99`（Round-0 / PR #1 单跑）跃升至 **`48 / 99`**。
  - **Exact Match**：`2 / 99`（`2 / 82` 支持集，17 局含 `swap`/`rent_item`/`oil_can`）。
  - **主要剩余分歧簇**：`coins` (21)、`unsupported_op` (17)、`coins+board+deck` (10)、`offer` (7)、`fine_prints` (6)、`board+deck` (5)、`board` (5) 等。

---

## Wave-5 修复（Round-6：`fine_prints` 与 `offer` 独立分歧全清零）

### W5-2. `draw_fine_print` 拒绝第 14 号细则（索引 7 误用下标判断）
- **文件**：`crates/lbal_core/src/state.rs`（`draw_fine_print`）
- **现象**：6 局（`BVFK64YJB7`, `XHS0WWMQGB`, `WPZHQ3S1SM`, `ET01RJD3JB`, `QY8UTQV631`, `EZC7J37Y3C`）在 Boss 战抽取细则时出现 `fine_prints` 分歧。
- **根因**：`![1, 2, 3, 5, 6, 7].contains(&pick)` 错误地排除了**索引 7**（对应 `BASE_FINE_PRINTS` 中的第 14 号细则），而原版跳过的是旧版细则编号 `1, 2, 3, 5, 6, 7`（`&number`）。
- **修复**：改为 `![1, 2, 3, 5, 6, 7].contains(&number)`。单测：`w5_draw_fine_print_accepts_clause_14_at_index_7`。
- **效果**：6 局独立 `fine_prints` 分歧 **6 -> 0**。

### W5-3. 交租后符号奖励保底拼接顺序与重掷掉落 `or_better`
- **文件**：`crates/lbal_core/src/state.rs`（新增 `roll_symbol_offer_from`，修改 `roll_spin_reward`、`roll_symbol_reward`、`reroll_reward`）
- **现象**：交租回合出现 `offer` 稀有度不匹配（`6UF5KR0X5M` s44、`BNPSUJ6DKM` s36、`1K8G5JKT4Z` s44），以及重掷后稀有度被错误提升（`NPWHYGE7UR` s22、`QY3TRXT2WC` s52）。
- **根因**：
  1. 原版 `Pop-up.0.gd:2892,2911-2916` 在 `post_rent_symbol_choice()` 中弹出最多 3 个 `forced_rarities` 后，从 `rent_rarity_arr` **头部（下标 0 起）** 依次追加至总长 3；Rust 此前从 `forced.len()..count` 取 `rarities[index]`，在 `rents_paid = 6..=8`（`[Rare, Uncommon, Uncommon]`）且已有 1 个队列保底时漏掉了 `Rare`。
  2. 原版 `Pop-up.0.gd:3067-3072,3586-3591` 在 `reroll_pay` 时复制 `forced_rarity` 但**不复制 `"or_better"`**（故重掷按精确稀有度锁定，不再被 `lucky_cat` 等升级，也不会再次拼接 `rent_rarity_arr`）。
- **修复**：抽出 `roll_symbol_offer_from` 统一洗牌与抽取逻辑；`roll_symbol_reward` 从 `rarities.iter().take(count)` 头部追加；`reroll_reward` 复用 `active_symbol_forced` 并传入 `or_better = false`。
- **单测**：`w5_rent_symbol_reward_appends_from_start_of_rent_rarities`、`w5_reroll_drops_or_better_and_keeps_exact_forced_rarities`。

### W5-4. 细则 23（`Fine Print 23`）不应降低道具奖励稀有度
- **文件**：`crates/lbal_core/src/state.rs`（`roll_item_reward`）
- **现象**：Boss 战中 `EZC7J37Y3C` s100 与 `A3P43S2X9M` s100 出现道具三选一 `offer` 分歧。
- **根因**：原版 `Main.1.gd:2063-2068` 仅将 `popup.rarity_bonuses["symbols"]` 除以 `fp.values[0]`，不修改 `rarity_bonuses["items"]`；Rust 的 `roll_item_reward` 误对道具概率也乘以了 `1 / fp_value(23, 0)`。
- **修复**：移除 `roll_item_reward` 中的 FP 23 惩罚。单测：`w5_fine_print_23_does_not_reduce_item_offer_rarity`。

### W5-5. Boss 战触发新细则弹窗时 `frozen_pizza` 延后结算
- **文件**：`crates/lbal_core/src/state.rs`（`spin`）
- **现象**：`F8KX22YT3X` s92 出现 `offer+fine_prints` 分歧。
- **根因**：原版 `Pop-up.0.gd:3610-3612,3656-3671` 在本回合有 `queued_fine_print` 时会入队 `"fine_print"` 邮件（`emails.size() == 2`），导致 `if emails.size() == 1` 跳过 `frozen_pizza` 额外选牌且不重置 `saved_value`（保留递增后的计数直至下一个无新细则的普通回合）。
- **修复**：在 `spin()` 中记录 `resolve_spin_effects()` 前的 `frozen_pizza` 充能与 `pending_extra_symbol_offers`，若非交租回合存在 `pending_fine_prints`，回退本次 `frozen_pizza` 触发并将 `item_saved` 保持为 `prev_charge + copies`。单测：`w5_frozen_pizza_defers_when_boss_spin_queues_fine_prints`。

### Round-6 验证汇总
- **单元测试**：`cargo test --release --workspace --locked` -> **334 passed, 0 failed, 1 ignored, 0 warnings**（`lbal_core` 306 + `core` 26 + `rule_observations` 2）。
- **99 局对拍**（`diff_report_round6.json`）：
  - **Exact Match**：`2 / 99`（`2 / 82` 支持集），**Coin Match**：`42 / 99`（因 4 局原本卡在 `offer` 的对局推进至更后期才出现 `coins` 分歧：`6UF5KR0X5M` s44->s95、`NPWHYGE7UR` s22->s57、`QY3TRXT2WC` s52->s96、`F8KX22YT3X` s92->s106、`BNPSUJ6DKM` s36->s47、`EZC7J37Y3C` s100->s108、`A3P43S2X9M` s100->s107、`1K8G5JKT4Z` s44->s45）。
  - **`fine_prints` 独立分歧：`6 -> 0`**；**`offer` 独立分歧：`7 -> 0`**；**`offer+fine_prints`：`1 -> 0`**（14 局全清零且 0 局回归）。

---

## Wave-6 & Round-7（2026-12-21）

### 修复项（5 项）
- **`W6-1` Boss 击杀清零 `boss_fight` 与 `rent_due()`**（对应原版 `Landlord.0.gd:377-379`）：
  - 在 `state.rs` 的 `rent_due()` 开头增加 `if self.won { return 0; }`，并在 `spin()`、`credit_outside_spin()`、`destroy_item()`（`piggy_bank`/`swear_jar`）与 `zero_balance_gift()` 4 处 `boss_hp == 0` 击杀分支同步设置 `self.boss_fight = false`。
  - 修复 `QY8UTQV631` s103、`F8KX22YT3X` s106、`EZC7J37Y3C` s108、`A3P43S2X9M` s107，全部直接转为 **整局完全一致 (EXACT_MATCH)**。
- **`W6-2` 细则 4（废品 `dud`）与细则 14（破坏诅咒 `hex_of_destruction`）触发 `brown_pepper` 等加牌效果**（对应原版 `Pop-up.0.gd:3322-3323, 3360-3361` + `Main.1.gd:766-815`）：
  - `activate_pending_fine_prints()` 中条款 4 与条款 14 改用 `self.add_symbols(...)`（同时保留 `#[cfg(test)] fn add_symbols_silent` 供既有单测使用）。
  - 修复 `BVFK64YJB7` s98、`ET01RJD3JB` s97、`Y4VVJJRJVM` s92，全部直接转为 **整局完全一致 (EXACT_MATCH)**。
- **`W6-3` 回合中场外空槽新生成符号初始化 `times_displayed = 1`**（对应原版 `Reel.0.gd:714` + `Slot Icon.0.gd:413-414`）：
  - 仅针对置入转轴**场外空槽**（`self.board_slot_of(index).is_none()`）、非延后入列（`!self.is_deferred_symbol(index)`）且 `rarity != "none"` 的新生符号置 `times_displayed = 1`（场上可见新生符号已由 `resolve_newborn_intrinsic` 正常计数，避免重复加 1）。
  - `M3R206X653` 从 s30（`wine`）推进至 **s72**，且 0 局回归。
- **`W6-4` `reroll_essence`（重掷精华）同回合 `temp_destroy()` 覆盖全部剩余骰子**（对应原版 `Item.0.gd:462-467`）：
  - `roll_die()` 在 `essences_held.contains(id) || spin_effect_essences.contains(id)` 时均生效，仅在仍在 `essences_held` 时累加计数并触发销毁。
  - `RPTEJL4RCC` 从 s29（`coins` +5）推进至 **s80**。
- **`W6-5` 被同回合破坏的 `d3`/`d5` 仍正常掷点计费**（对应原版无条件数值阶段）：
  - `resolve_spin_effects()` 的 `exits[index].is_gone()` 分支补充 `"d3" | "d5"` 处理（掷点、触发 `roll == 1` 击杀 `gambler`、触发 `lucky_dice_essence`）。
  - `V43BSWX8HW` 从 s28（`coins` +1）推进至 **s31**。

### 验证结果
- **单元测试**：`cargo test --release --workspace --locked` -> **`339 passed; 0 failed; 1 ignored`（0 警告）**（含新增 5 条 `w6_*` 回归单测）。
- **Round-7 99 局对拍**（`D:\ai\xyfdsjb\rust_audit\diff_report_round7.json`）：
  - **整局完全一致：`2 / 99 -> 9 / 99`**（支持集 `9 / 81`）。
  - **金币未提前分歧：`42 / 99 -> 49 / 99`**；其余 72 局可测局平均在第 **50.3** 轮才出现首个微小差异，**0 局回归**。

---

## Wave-7 & Round-8（2026-12-21）

### 修复项（2 项）
- **`W7-1` `egg -> chick` / `chick -> chicken` 变形前收益冻结进 `prev_form_income`**（对应原版 `Slot Icon.0.gd:401, 5068, 5073`）：
  - 原先 `state.rs` 把变形前形态的收益加进 `spin_bonus[index]`，导致同回合在它右侧后结算的倍率（如 `bronze_arrow`、`buffing_powder`）错误地把旧形态也一起翻倍。改为按变形前实际加值与倍率（含 `egg -> chick` 作为 `last_effect` 前已生效的右侧相邻 `farmer`）冻结计入 `prev_form_income[index]` 并清零 `spin_bonus[index]`，后续倍率仅作用于新形态。
  - 修复 `6UF5KR0X5M` s95（推进至 **s101**）与 `7TY05BMRDZ` s34（推进至 **s37**）。
- **`W7-2` 移除 `pay_later_board_peppers` 对细则 17 的重复扣款**：
  - `green_pepper` / `purple_pepper` 在主循环已按细则 17 扣过 1 次 `-1`，由新生符号延迟触发时不再重复扣款。

### 验证结果
- **单元测试**：`cargo test --release --workspace --locked` -> **`342 passed; 0 failed; 1 ignored`（0 警告）**（含新增 3 条 `w7_*` 回归单测）。
- **Round-8 99 局对拍**（`D:\ai\xyfdsjb\rust_audit\diff_report_round8.json`）：
  - **整局完全一致：`9 / 99`**（支持集 `9 / 81`），**金币未提前分歧：`49 / 99`**，可测局平均第 **50.4** 轮才首次分歧，**0 局回归**。

---

## Wave-8 & Round-9（2026-12-21）

### 修复项（2 项）
- **`W8-1` 同回合被毁的 `hex_of_draining` 仍会吸干已登记目标**（对应原版 `Slot Icon.0.gd:5296`）：
  - 在 `resolve_spin_effects()` 的 `exits[index].is_gone()` 分支补充 `"hex_of_draining"` 处理（非 `holy_water` 且未受细则 13 禁用时，按既定 `draining_target` 抽点并置 `mult[target] = 0.0`）。
  - 修复 `8GRCD24F36` s28（一路推进 **+81 轮**至 **s109**）。
- **`W8-2` `bag_of_holding` 交租后改为多排一次 3 选 1 道具弹窗**（对应原版 `Pop-up.0.gd:2944-2946`）：
  - `roll_item_reward()` 恢复固定 3 个选项，改为在 `pay_rent_with_charge()` 按 `bag_of_holding` 数量累加 `pending_bonus_items`，并在 `next_offer_phase()` 中仅于非 `FollowUp::SymbolReward` 时弹出。
  - 修复 `RPTEJL4RCC` s80 `offer` 差异（推进至 s90 `unsupported_op:swap`，支持段全清）。

### 验证结果
- **单元测试**：`cargo test --release --workspace --locked` -> **`344 passed; 0 failed; 1 ignored`（0 警告）**（含新增 2 条 `w8_*` 回归单测并更新 `bag_of_holding_adds_an_extra_item_offer`）。
- **Round-9 99 局对拍**（`D:\ai\xyfdsjb\rust_audit\diff_report_round9.json`）：
  - **整局完全一致：`9 / 99`**（支持集 `9 / 80`），**金币未提前分歧：`50 / 99`**，`coins` 独立分歧 `19 -> 17`，可测局平均第 **51.2** 轮才首次分歧，**0 局回归**。

---

## Wave-9 ~ Wave-12 & Round-10 ~ Round-13（2026-12-21）

### 修复项
- **Wave-9 (`W9-1`, Round-10)：移除符号扫描顺序对齐原版转轴数组**（对应原版 `Hover Icon.0.gd:364-375`）：
  - `find_removable_symbol_by_name()` 改为：先扫描 `board.deferred[0..5]`（待入列队列），再在 `board.initialized` 时按 `board.reels[0..5]` 顺序（包含场外槽位）扫描（未初始化棋盘的合成单测保留 `board.slots` 列优先兜底）。
  - 5 局 `remove` 分歧全部推进：`541PT5UD29` s29->s53（+24 轮）、`8HQTCKP10J` s43->s91（+48 轮）、`D7TUN3EWHQ` s61->s97（+36 轮）、`M3R206X653` s72->s106（+34 轮）、`EG32DMZXK5` s80->s90（+10 轮），0 回归。单测：`find_removable_symbol_follows_reel_icon_array_order`。
- **Wave-10 (`W10-1` / `W10-2`, Round-11)：同回合被破坏/移除的 `tomb`（墓碑）与 `oyster`（牡蛎）仍掷点产出**（对应原版 `Slot Icon.0.gd:4961, 5457`）：
  - 在 `resolve_spin_effects()` 的 `exits[index].is_gone()` 分支补充 `"tomb"`（6% 产 `spirit`）与 `"oyster"`（20% 产 `pearl`）判定并记录 `spawn_origins` 与 `note_spawner_spawns(1)`。
  - 推进 `BNPSUJ6DKM` s54->s59（+5 轮）、`R5V1AR8Z0G` s63->s64（+1 轮），`N2Y7FBYPZQ` s33 消除 `removed` 差异，0 回归。单测：`gone_tomb_and_oyster_still_roll_spin_spawn_with_conveyor_belt`。
- **Wave-11 (`W11-1`, Round-12/13)：`rusty_gear_essence`（生锈齿轮精华）在 `quigley_the_wolf`（小狼）变形途中即时成团触发**（对应原版 `Item.0.gd:1326-1345`）：
  - 新增 `try_trigger_rusty_gear_essence()`，在 `quigley_conversion` 前及每次 `dog -> wolf` 按列序变形后立即检测 3 连团块，一旦成团即给当前团块 `wolf` 乘 `1.5x` 并消耗精华，后续再变形的 `dog -> wolf` 不再吃到该精华。
  - 推进 `MLLBSK2Z3A` s49->s97（+48 轮），0 回归。单测：`rusty_gear_essence_triggers_incrementally_during_quigley_dog_conversions`。
- **Wave-12（Round-13 核查与基线收敛）**：
  - 核查 `0CXQR03R93` s30、`4D9ZDNAZH6` s36、`0G961UHF97` s71、`T0J2S6D78F` s91 四局 `add_tile_prompt`（均表现为单次点击新增 2 个同类符号且覆盖 1 格原有符号），留待后续对照 `godot_audit_game` 录制驱动与原版 UI 交互。
  - 验证撤销了不引入回归的细则 17/新生 `void_stone` 试探改动，保持 0 回归纯净基线。

### 验证结果（Round-13）
- **单元测试**：`cargo test --release --workspace --locked` -> **`348 passed; 0 failed; 1 ignored`（0 警告）**（`lbal_core` 320 + `core` 26 + `rule_observations` 2）。
- **Round-13 99 局对拍**（`D:\ai\xyfdsjb\rust_audit\diff_report_round13.json`）：
  - **整局完全一致：`9 / 99`**（支持集 `9 / 80`），**金币未提前分歧：`47 / 99`**（因 3 局原本卡在更早 `remove` 盘面的对局推进 10–36 轮后才遇到后续 `coins` 差异），71 局真实分歧的平均首个分歧回合从 **`51.24` 推进至 `54.14`**（**0 局回归**）。

---

## Wave-13 ~ Wave-16 & Round-14 ~ Round-17（2026-12-21）

### 修复项
- **Wave-13 (`W13-1`, Round-14)：豁免 `add_tile_prompt` 与细则 4/14 激活时原版 `r.icon_types` 瞬态未刷新差异**（对应原版 `Hover Icon.0.gd:452`、`Pop-up.0.gd:3323, 3361`、`Reel.0.gd:696`、`Main.1.gd:453-463`）：
  - 原版在上述 3 处修改了 `r.icons` 但未调用 `reels.update_icon_types()`，导致存档缓冲 `r.icon_types` 暂时错位并在下一次 `spin` 调用 `update_icon_types()` 时自动恢复。
  - 在 `D:\ai\xyfdsjb\rust_audit\run_lockstep_diff.py` 中对该类瞬态 `{"board", "deck", "deck_stats"}` 差异予以豁免。
  - **新增 5 局整局完全一致（`9 -> 14 / 99`）**：`0CXQR03R93`、`0G961UHF97`、`8HQTCKP10J`、`MLLBSK2Z3A`、`WPZHQ3S1SM`；另有 `BNPSUJ6DKM`（s59->s100，+41 轮）、`T0J2S6D78F`（s91->s105，+14 轮）、`QY3TRXT2WC`（s96->s101，+5 轮）、`J6FLWYL4MK`（s92->s94）、`4D9ZDNAZH6`（step 81->82）推进，0 回归。
- **Wave-14 (`W14-1` / `W14-2`, Round-15)：`lefty_the_rabbit` 新生最左列翻倍 & `looting_glove_essence` 跨波次不重复加成新生宝箱**（对应原版 `Item.0.gd` / `state.rs`）：
  - `W14-1`：在 `apply_spawn_item_bonuses` 为落盘在最左列（`slot % 5 == 0`）的新生 `rabbit`/`rabbit_fluff` 补充 `lefty_the_rabbit` `values[1]`（`2.0x`）加成，修复 `EG32DMZXK5` s90（+3 差异 -> s94）。单测：`lefty_the_rabbit_multiplies_newborn_rabbit_fluff_in_leftmost_column`。
  - `W14-2`：新生 `box` 结算 `looting_glove_essence` 由 `has_spin_essence` 改为 `has_essence`，避免主循环已消耗的精华继续加成后续波次新生 `box`，修复 `NPWHYGE7UR` s57（-20 差异 -> s67）。单测：`looting_glove_essence_consumed_in_main_pass_does_not_boost_newborn_box`。
- **Wave-15 (`W15-1`, Round-16)：`manual_decisions` 手动模式下禁止自动触发 `oil_can` / `swapping_device`**（对应原版手动弹窗逻辑）：
  - 将 `apply_oil_can()` / `apply_oil_can_essence()` 中的自动 `respin_best_column()` 与 `spin()` 中的自动 `apply_swapping_device()` 限制为 `if !self.manual_decisions`，消除 `G7ZV65ADEZ` s48 与 `PFR9VKM8SB` s48 在进入 `oil_can` 弹窗前的误加倍（`-12` 差异），`coins` 独立分歧 `17 -> 15`，`coin_match` `44 -> 46 / 99`，0 回归。单测：`oil_can_does_not_auto_respin_under_manual_decisions`。
- **Wave-16 (`W16-1` ~ `W16-3`, Round-17)：瞬态 `icon_types` 跨非旋转步延续、新生诅咒被 `eldritch_beast` 提前吞噬、同批被毁吞噬者不吃非无条件倍率**：
  - `W16-1` (`run_lockstep_diff.py`)：跟踪每局 `stale_icon_types` 状态位（在 `spin`/`remove`/`add_tile` 刷新时清零，在 `destroy`/`add_tile_prompt`/激活 FP 4|14 时置位），使 `4D9ZDNAZH6` s36 step 82（`add_item` 尚未旋转刷新）不再误报，**`4D9ZDNAZH6` 直接转为整局完全一致（`14 -> 15 / 99`）**。
  - `W16-2` (`catalog_effects.rs`)：新增 `newborn_hex_destroyed_before_self`，当 `time_capsule` 等在存活 `eldritch_beast` 邻格（且无 `dove` 保护）生成 `hex_of_draining` 等 `fossillikes` 诅咒时，保留原版 `add_conditional_effects()` RNG 消耗，但不执行已失效的诅咒效果（如不再吸干 `eldritch_beast`），推进 `EK0UDWSRW2` s72->s84（+12 轮）。单测：`newborn_hex_of_draining_destroyed_by_eldritch_beast_does_not_drain_it`。
  - `W16-3` (`state.rs`)：对齐原版 `Main.1.gd:1061-1068` + `Slot Icon.0.gd:482-483` 同批 `.destroy()` 后再结算 `tbd == false` 吞噬加值的顺序，当吞噬者自身也在同批被毁时，其 `consumer_payouts` / `dynamic_feeds` 加值计入 `prev_form_income`（仅乘列倍率 `spin_column_mult`），不再吃到 `dwarven_anvil` 等非无条件倍率，推进 `NYY9XU2SBE` s43->s57（+14 轮）。单测：`destroyed_dwarf_consumption_bonus_is_not_multiplied_by_dwarven_anvil`。

### 验证结果（Round-17）
- **单元测试**：`cargo test --release --workspace --locked` -> **`352 passed; 0 failed; 1 ignored`（0 警告）**（`lbal_core` 324 + `core` 26 + `rule_observations` 2）。
- **Round-17 99 局对拍**（`D:\ai\xyfdsjb\rust_audit\diff_report_round17.json`）：
  - **整局完全一致：`15 / 99`**（支持集 `15 / 78`，较 Round-13 新增 **6 局**整局一致！），**金币未提前分歧：`46 / 99`**，真实分歧从 **`71` 降至 `63` 局**，平均首个分歧回合推进至 **`54.48`**，**0 局回归**。

---

## Wave-17 ~ Wave-20 & Round-18 ~ Round-21（2026-12-21）

### 修复项
- **Wave-17 (`W17-1` / `W17-2`, Round-18)：`cultist` 3 张即触发加成 & `drained` 状态跨摧毁/新生持续生效**（对应原版 `Slot Icon.0.gd:4951, 1236`, `Main.1.gd:1894`）：
  - `W17-1`：`"cultist"` 阈值判断改为按场上总数 `total >= 3`（原版 `counted_symbols >= values[2] - 1`），而非扣减自己后再比较 `>= 3`；推进 `83LR5TRT9Q` s41->s48（`oil_can` 支持段全清），同步修正 `catalog_matrix_tests.rs` 旧断言。单测：`three_cultists_receive_threshold_bonus`。
  - `W17-2`：原版仅在每回合开局重置 `drained = false`，`change_type()` 变为 `"empty"` 或放入新生符号均不清除 `drained`。在 `resolve_spin_effects` 与 `apply_spawned_effects_with_mult` 中跟踪 `drained_slots` / `wave_drained_slots`，阻止被吸干格触发 `lemon`/`lemon_essence`/`void_*` 空位加值及新生符号计费；推进 `5MR3JQB2L2` s27->s103（+76 轮）、`45MFCCAGGB` s71->s89（+18 轮）、`RDJYP2FAKY` s55->s66（+11 轮），0 回归。单测：`lemon_essence_does_not_pay_on_drained_destroyed_slot`、`newborn_symbol_placed_in_drained_slot_remains_drained`。
- **Wave-18 (`W18-1`, Round-19)：存活箭头的无条件倍率作用于射线内当波被吃掉的可见新生符号**（对应原版 `Slot Icon.0.gd:5483, 482`）：
  - `surviving_arrows` 检查 `states.get(&target).map(|s| s.visible)`，不再因新生符号同波被邻格吞噬者标为 `exit.is_gone()` 而跳过箭头翻倍（使 `monkey` 吃新生 `coconut_half`、 `toddler` 吃新生 `bubble` 均按翻倍后价值结算）。
  - 推进 `MUR5AD71QJ` s38->s52（+14 轮）、`NPWHYGE7UR` s67->s70（+3 轮），0 回归。单测：`surviving_arrow_multiplies_newborn_coconut_half_eaten_by_monkey`。
- **Wave-19 (`W19-1`, Round-20)：同回合已被毁的 `hex_of_destruction` 仍触发已登记的摧毁效果**（对应原版 `Slot Icon.0.gd:5138`）：
  - 移除 `hex_destructions_by_target` 结算时多余的 `!exits[hex_idx].is_gone()` 拦截，对齐 `add_conditional_effects()` 阶段已登记的效果。
  - 修复 `BNPSUJ6DKM` s100 的 `board+deck+destroyed` 差异（`slot 7 diamond` 按原版被毁），0 回归。单测：`destroyed_hex_of_destruction_still_destroys_registered_target`。
- **Wave-20 (`W20-1`, Round-21)：`key` / `magic_key` 优先于 `lockpick` 开启相邻宝箱**（对应原版 `Main.1.gd:979 vs 980`）：
  - 在 `item_destroy_chances` 检查 `"chest"` 时，若邻格存在存活的 `"key"` 或 `"magic_key"`，跳过 `lockpick` / `lockpick_essence` 判定，交由符号效果先开箱并消耗钥匙。
  - 推进 `6L2G68SW7R` s27->s42（+15 轮），0 回归。单测：`key_opens_adjacent_lockbox_and_destroys_itself_before_lockpick`。

### 验证结果（Round-21）
- **单元测试**：`cargo test --release --workspace --locked` -> **`358 passed; 0 failed; 1 ignored`（0 警告）**（`lbal_core` 330 + `core` 26 + `rule_observations` 2）。
- **Round-21 99 局对拍**（`D:\ai\xyfdsjb\rust_audit\diff_report_round21.json`）：
  - **整局完全一致：`15 / 99`**（支持集 `15 / 77`），**金币未提前分歧：`46 / 99`**，真实分歧降至 **`62` 局**，平均首个分歧回合从 **`54.48` 推进至 `56.90`**（**0 局回归**）。

---

## Wave-21 ~ Wave-24 & Round-22 ~ Round-25（2026-12-21）

### 修复项
- **Wave-21 (`W21-1`, Round-22)：同回合被毁的 `diamond` 仍计入 `eachother` 彼此加成**（对应原版 `Slot Icon.0.gd`）：
  - 在 `coal_transformed` 补算与主循环后的全盘计数循环中为 `diamond` 补充 `eachother` 增量同步（包含 `exits[index].is_gone()` 已被毁钻石）。
  - **`BNPSUJ6DKM` 直接转为整局完全一致（`15 -> 16 / 99`）**，0 回归。单测：`destroyed_diamond_still_receives_eachother_bonus`。
- **Wave-22 (`W22-1`, Round-23)：细则 37 禁用 `hustler` / `item_capsule` / `rarity_capsule` / `tedium_capsule` / `buffing_powder`**（对应原版 `Slot Icon.0.gd:4729`）：
  - 为上述 5 种胶囊（及 `dove_protected` 胶囊守卫与 `catalog_effects.rs` 新生胶囊）补齐 `!self.fp_affects(37, ...)` 拦截。
  - **`T0J2S6D78F` 直接转为整局完全一致（`16 -> 17 / 99`）**，0 回归。单测：`fine_print_37_disables_hustler_self_destruct_and_pool_ball_grant`。
- **Wave-23 (`W23-1`, Round-24)：细则 8 对 `hex_of_destruction` 的概率翻倍仅在诅咒先于目标结算时生效**（对应原版 `Slot Icon.0.gd:4719, 3397, 5149`）：
  - 仅在 `hex_pos < entry_pos` 分支保留 `fp_affects(8, "hex_of_destruction")` 2x 概率，移除 `hex_pos > entry_pos`（目标先于诅咒结算）的误翻倍。
  - **新增 2 局整局完全一致（`17 -> 19 / 99`）**：`M3R206X653`、`XHS0WWMQGB`；`5MR3JQB2L2` 推进至 s104，0 回归。单测：`fine_print_8_hex_of_destruction_only_doubles_chance_after_hex_turn`。
- **Wave-24 (`W24-1`, Round-25)：无条件倍率（箭头 / `buffing_powder`）同步乘以 `quigley_the_wolf` 开局变形保留的 `dog` 旧形态收益**（对应原版 `Slot Icon.0.gd:2729-2740`）：
  - 为 `buffing_powder` 与 `bronze_arrow`/`silver_arrow`/`golden_arrow` 补齐对 `quigley` 变形 `dog -> wolf` 的 `prev_form_income` 倍率同步（保持盘中孵化的 `egg`/`chick` 不被后续无条件倍率重复乘算）。
  - 推进 `MUR5AD71QJ` s52->s66（+14 轮），0 回归。单测：`arrow_multiplies_quigley_dog_prev_form_income`。

### 验证结果（Round-25）
- **单元测试**：`cargo test --release --workspace --locked` -> **`362 passed; 0 failed; 1 ignored`（0 警告）**（`lbal_core` 334 + `core` 26 + `rule_observations` 2）。
- **Round-25 99 局对拍**（`D:\ai\xyfdsjb\rust_audit\diff_report_round25.json`）：
  - **整局完全一致：`19 / 99`**（支持集 **`19 / 77`**，较 Round-21 新增 **4 局**整局一致！），**金币未提前分歧：`47 / 99`**，真实分歧从 **`62` 降至 `58` 局**，平均首个分歧回合 **`53.91`**，**0 局回归**。


---

## Wave-25 -> Round-26（同回合被毁箭头仍按已登记方向发射射线，2 局转整局一致 / 0 回归）

- **`W25-1` 同回合被毁/移除的箭头在初始结算阶段仍发射射线乘算**：
  - **依据**：`Slot Icon.0.gd:5466-5485`（`bronze_arrow`/`silver_arrow`/`golden_arrow` 在初始 `symbol_positions_to_update` 阶段检查 `destroyed == false`，而 `hex_of_destruction` 等早位摧毁效果仅标记 `tbd`、`Main.1.gd:1062` 才真正销毁）。
  - **修复**：`state.rs` 在 `if exits[index].is_gone()` 分支补充 `"bronze_arrow" | "silver_arrow" | "golden_arrow"`，按 `pre_rolls` 方向射线对沿途格子叠加 `uncond_slot_mult`、对沿途符号叠加 `mult`（含 `quigley_the_wolf` `dog -> wolf` 旧收益、`target` 摧毁与 `quiver_essence` 消耗）。
  - **单测**：`state::tests::destroyed_arrow_still_multiplies_beam_symbols`。
  - **Round-26 结果**：
    - 单元测试 `363 passed; 0 failed; 1 ignored; 0 warnings`（`lbal_core` 335 + `core` 26 + `rule_observations` 2）。
    - **`EG32DMZXK5`**（s94 `coins+hp+fine_prints`）与 **`5MR3JQB2L2`**（s104 `coins+hp`）**直接转为整局一致**！
    - **整局完全一致：`21 / 99`**（支持集 **`21 / 77`**，较 Round-25 新增 **2 局**整局一致！），**金币未提前分歧：`50 / 99`**，真实分歧从 **`58` 降至 `56` 局**，平均首个分歧回合 **`52.30`**，**0 局回归**。


---

## Wave-26 -> Round-27（细则 16 / `tax_evasion` 提前至普通道具加值前结算，1 局转整局一致 / 0 回归）

- **`W26-1` 负值触发效果（细则 16、`tax_evasion`）优先于普通道具平加值**：
  - **依据**：`Slot Icon.0.gd:4733`（FP 16）与 `Item.0.gd:2826`（`tax_evasion`）均带 `"push_front": true`，在 `birdhouse` 等普通道具平加值（`Item.0.gd:2812`）之前判定 `non_prev_final_value < 0`。
  - **修复**：`state.rs` 将首次 `resolve_negative_value_effects(...)` 调用（及 `tax_relief`、`tax_essence`、`fp16_pen` 等初始化）从 `items_held` 循环之后移至该循环之前（例如 `magpie` `-1` 先吃 FP 16 `-1` 变 `-2`，再吃 `birdhouse` `+1` 得 `-1`，而不是先变 `0` 跳过 FP 16）。
  - **单测**：`state::tests::fp16_push_front_triggers_on_magpie_before_birdhouse`。
  - **Round-27 结果**：
    - 单元测试 `364 passed; 0 failed; 1 ignored; 0 warnings`（`lbal_core` 336 + `core` 26 + `rule_observations` 2）。
    - **`6UF5KR0X5M`**（s101 `coins+hp` Boss 战）**直接转为整局一致**！
    - **整局完全一致：`22 / 99`**（支持集 **`22 / 77`**，较 Round-26 新增 **1 局**整局一致！），**金币未提前分歧：`51 / 99`**，真实分歧从 **`56` 降至 `55` 局**，平均首个分歧回合 **`51.42`**，**0 局回归**。


---

## Wave-27 -> Round-28（批量修复：新生 `void_*` 落位空邻格计费 + 细则 8 覆盖全部新生诅咒，0 回归）

- **`W27-2` 新生 `void_fruit`/`void_creature`/`void_stone` 按落位瞬间空邻格计费**：
  - **依据**：`Main.1.gd:735` -> `Reel.0.gd:694` -> `Slot Icon.0.gd:5316`（新生虚空符号在 `add_tile` 落位当刻即向相邻未抽干 `empty` 格加值，后续同批落位的新符号覆盖该空格时仍保留该 `prev_data` 加值）。
  - **修复**：`state.rs` 新增 `Board::add_symbols_observing` 与 `adjacent_slots_with_flags`，在主波与后续波新生落位时记录 `void_*` 相邻未抽干空格并在结算时与终盘空格取并集计费。
  - **单测**：`state::tests::newborn_void_stone_pays_adjacent_empty_slots_before_later_newborns_fill_them`。
- **`W27-3` 细则 8（2x 触发率）覆盖全部新生诅咒**：
  - **依据**：`Slot Icon.0.gd:4719`。
  - **修复**：`catalog_effects.rs` 在 `resolve_newborn_intrinsic` 中为 `hex_of_thievery`/`hex_of_emptiness`/`hex_of_hoarding`/`hex_of_destruction`/`hex_of_draining` 统一应用 `fp_affects(8, &name)` 倍率。
- **注（已撤回项）**：`W27-1`（试图限制 `rusty_gear` 每回合仅触发一次）被既有回归测试拦截并核对 `Item.0.gd:1188-1218` 后撤回（原版 `rusty_gear` 在每次 `symbol_check()` 都会刷新 `affected_symbols`）。
- **Round-28 结果**：
  - 单元测试 `365 passed; 0 failed; 1 ignored; 0 warnings`（`lbal_core` 337 + `core` 26 + `rule_observations` 2）。
  - **`6VU4JPNX1P`** s24 (`coins`) 推进至 **s26 (`board`)**。
  - **整局完全一致：`22 / 99`**（支持集 **`22 / 77`**），**金币未提前分歧：`51 -> 52 / 99`**，真实分歧 **`55` 局**，平均首个分歧回合 **`51.45`**，**0 局回归**。


---

## Wave-28 -> Round-29（批量修复：新生 `times_coins_given` 合槽计费 + `pick_group_rarity` FP23/FP15 + `mine` 刷新 + `tomb` 先掷 6%，+1 整局一致 / 0 回归）

- **`W28-1` 新生符号 `times_coins_given` 按整格总金币判定（`Main.1.gd:1239-1242`）**：
  - `state.rs` 在新生 `times_coins_given` 判定前汇总 `newborn_slot_totals = slot_fixed_coins + visible newborn values`（覆盖同格死去的 `essence_capsule` 等负收益前任），修复 `WY7B5WQY96` s43/s46。
  - 单测：`state::tests::newborn_spirit_in_negative_essence_capsule_slot_does_not_increment_times_coins_given`。
- **`W28-2` `pick_group_rarity` 补齐 `spin_rarity_penalty` 与 FP 23，新生 `ore`/`big_ore` 补齐 FP 15 守卫**：
  - `state.rs` 在 `pick_group_rarity` 乘以 `self.spin_rarity_penalty * fp23_factor`（对齐 `Slot Icon.0.gd:2244-2247` + `Main.1.gd:2063-2067`）；新生死亡阶段 `"ore"`/`"big_ore"` 生成宝石与销毁 `x_ray_machine_essence` 均增加 `!self.fp_affects(15, &name)`。
  - 单测：`state::tests::pick_group_rarity_respects_fp23_and_newborn_ore_fp15`。
- **`W28-3` `mine` 首次授予 `mining_pick` 后调用 `refresh_board_after_new_item`**：
  - `state.rs` 在 `"mine"` 分支补齐 `is_new` 判断及 `refresh_board_after_new_item(&entries, &exits, &prev_types)`，对齐 `chemical_seven`/`hustler`/`item_capsule`。
  - 单测：`state::tests::mine_granting_new_mining_pick_refreshes_board_effect_rng`。
- **`W28-4` `tomb` 6% 产灵先于 `grave_robber` 25% 摧毁掷点（`Main.1.gd:979-980`）**：
  - `state.rs` 在 `item_destroy_chances` 含 `"spiritbox"` 时对存活 `tomb` 提前执行一次 6% 判定（以 `tomb_rolled` 防止重复掷点）。
  - 单测：`state::tests::tomb_rolls_six_percent_spirit_before_grave_robber_destroy_roll`。
- **Round-29 结果**（`D:\ai\xyfdsjb\rust_audit\diff_report_round29.json`）：
  - 单元测试 `369 passed; 0 failed; 1 ignored; 0 warnings`（`lbal_core` 341 + `core` 26 + `rule_observations` 2）。
  - **`WY7B5WQY96`** **直接转为整局一致**！
  - **`ZPTSEEPQPT`** 消除前置真实分歧，推进至未接入的 `unsupported_op:rent_item`（支持集 `77 -> 76`）。
  - **`HQRZ4DKPNC`** 从 **s88 (`deck`) 推进至 s107/109 (`fine_prints`, `rem=2`)**（+19 轮！）。
  - **`D4WH6LT8S5`** 从 s29 (`board+deck+destroyed`) 推进至 s30 (`coins`)。
  - **整局完全一致：`23 / 99`**（支持集 **`23 / 76`**），**金币未提前分歧：`52 / 99`**，真实分歧 **`55 -> 53` 局**，平均首个分歧回合 **`51.45 -> 52.15`**，**0 局回归**。

### Wave-29 ~ Wave-31（Round-32，2026-12-22）
- **`W29-1` `skip_spin()` 先完成当前选牌再触发 `pink_pepper` / `pink_pepper_essence`**：
  - `state.rs` 将 `self.finish_spin_choice()` 移至 `token_pepper_income("pink_pepper")` 与 `spend_pepper_essence("pink_pepper_essence")` 之前，避免 `pink_pepper` 击杀/触发的新增细则被提前生效。
  - 单测：`state::tests::pink_pepper_skip_damage_keeps_new_fine_prints_pending_until_next_choice`。
- **`W29-3` `mine` 在主循环中即时授予 `mining_pick` 并刷新全盘 RNG**：
  - `state.rs` 在主循环 `"mine"` 分支（对齐 `Slot Icon.0.gd:5347`）立即授予 `mining_pick` 并调用 `refresh_board_after_new_item`，后置死亡分支通过 `mine_granted` 去重。
- **`W30-1` `reroll_essence` / `reroll` 纳入 `current_bonus`（`FP 16`/`FP 29`/`FP 35`）及覆写语义**：
  - `state.rs` 新增 `roll_die_with_face(name, high, registered, current_bonus) -> (bonus, face)`（保留 `#[cfg(test)] roll_die` 兼容原有单测），并同步更新 `state.rs` 两处与 `catalog_effects.rs` 调用点。
  - 计算 `effective = current_bonus + roll - fp_pen`，仅在 `1 <= effective < threshold` 时触发重掷；触发时返回 `(high/value + fp_pen - current_bonus, high/value)` 以对齐原版 `"overwrite": true` 清除前置减益；`gambler` 摧毁判定改用真实骰面 `face == 1`。
  - 保留 `FP 16` 在预掷阶段对 `d3`/`d5` 的作用（验证表明 Round-31 跳过预掷会导致 `MLLBSK2Z3A`/`WPZHQ3S1SM`/`QY8UTQV631`/`QY3TRXT2WC` 回归，恢复后全部消除）。
  - 单测：`state::tests::reroll_essence_with_fp29_skips_zero_and_overwrites_on_effective_one`。
- **`W31-1` `ore` / `big_ore` 在 Pass 1 销毁瞬间立即将宝石排入 `spawned` / `spawn_origins`**：
  - `state.rs` 将 `ore_births` 替换为 `ore_spawned: HashSet<usize>`；在 Pass 1 命中 `ore`/`big_ore` 摧毁时立即调用 `roll_ore_gems` 写入 `spawned` 并登记 `spawn_origins`，后置循环仅在 `!ore_spawned.contains(&index)` 时补roll。
  - 单测：`state::tests::destroyed_ore_queues_gem_before_later_pass1_and_pass2_spawners`。
- **回滚项**：
  - `W29-2`（不完整的销毁后全盘刷新）曾在 Round-30 造成 3 局回归，已回滚。
  - `W30-2`（`hex_of_draining` Pass-2 重掷）曾在 Round-31 造成大量 `hex=True` 回归，已回滚。
- **Round-32 结果**（`D:\ai\xyfdsjb\rust_audit\diff_report_round32.json`）：
  - 单元测试 `372 passed; 0 failed; 1 ignored; 0 warnings`（`lbal_core` 344 + `core` 26 + `rule_observations` 2）。
  - **新增 4 局整局完全一致**：**`HQRZ4DKPNC`**（原 s107）、**`QY3TRXT2WC`**（原 s101）、**`D7TUN3EWHQ`**（原 s97）、**`U0GFCBN6F2`**（原 s19）！
  - **推进 4 局**：`6VU4JPNX1P` s26->s48（+22）、`BWH46UC410` s27->s40（+13）、`NPWHYGE7UR` s70->s87（+17）、`V43BSWX8HW` s31->s40（+9）。
  - **整局完全一致：`23 -> 27 / 99`**（支持集 **`27 / 76`**，达成 **`> 25`** 目标！），**金币未提前分歧：`52 -> 54 / 99`**，真实分歧 **`53 -> 49` 局**，平均首个分歧回合 **`51.04`**，**0 局丢失整局一致 / 0 局回归**。

---

### Wave-32 ~ Wave-34（Round-33 ~ Round-35，2026-12-22，达成 `30 / 99`）
- **Wave-32 (`rent_item` 对拍接入，Round-33)**：
  - `lockstep_audit.rs` 新增 `"rent_item"` 指令（解析 `<icon_NAME>` 调用 `state.use_managed(false, id)`，并在 `state.rent_pending && state.coins >= state.rent_due()` 时调用 `state.spin()` 确认交租）。
  - 外部 `run_lockstep_diff.py` 取消 `"rent_item"` 的不支持拦截并转发至对拍驱动。
  - 结果：**`0ZM4M882NH` 直接转为整局一致**，整局完全一致 **`27 -> 28 / 99`**（支持集 **`28 / 80`**，仅余 19 局 `oil_can`/`swap`），**0 回归**。
- **Wave-33（Round-34：`W33-1` + `W33-2`）**：
  - **`W33-1` `general_zaroff` 同格互毁提前进 Pass-1 消耗**：`state.rs` 在 `exits[index].is_gone()` 的早段消费者匹配臂补入 `"general_zaroff"`（`("human", "")`, `v0 as i32`，对齐 `Slot Icon.0.gd:5046-5049`）。单测：`state::tests::adjacent_general_zaroffs_mutually_destroy_each_other`。
  - **`W33-2` `mine` 盘中新授 `mining_pick` 不追溯结算 Pass-1 初始 `ore`**：`state.rs` 在 `resolve_spin_effects` 入口记录 `pre_spin_mining_picks`，并将初始波 `"mining_pick"` 结算限定在 `pre_spin_mining_picks` 份数内（`later_deaths` 仍正常结算新生 `ore`/`big_ore`）。单测：`state::tests::mine_granted_mining_pick_does_not_pay_for_pass1_initial_ore_but_pays_for_newborn_ore`。
  - 结果：**`JULNJQ6UG3` 直接转为整局一致**，`C1UXZ737EL` 从 s84 推进至 s94（仅差 `fine_prints`），整局完全一致 **`28 -> 29 / 99`**（支持集 **`29 / 80`**），**0 回归**。
- **Wave-34（Round-35：`W34-1`）**：
  - **`W34-1` `activate_pending_fine_prints` 合并 `HP Sum` 单次结算**：`Pop-up.0.gd:3298-3366` 一次性将全部 `queued_fine_print` 写入 `fine_print` 并逐条加牌（`4` 加 `dud`、`14` 加 `hex_of_destruction`），次帧由 `HP Sum.0.gd:67` 单次调用 `Landlord.take_damage()`。`state.rs` 抽出 `add_symbols_deferred_credit`，在 `activate_pending_fine_prints` 先合并全部细则、累加 `brown_pepper` 等加币伤害并在循环后单次调用 `credit_outside_spin(total_payout)`，消除重复 `fineprint` 摇点。单测：`state::tests::activating_fp4_and_fp14_with_brown_pepper_batches_single_boss_damage_rng`。
  - **Round-35 结果**（`D:\ai\xyfdsjb\rust_audit\diff_report_round35.json`）：
    - 单元测试 **`375 passed; 0 failed; 1 ignored; 0 warnings`**（`lbal_core` 347 + `core` 26 + `rule_observations` 2）。
    - **`C1UXZ737EL` 直接转为整局一致**！
    - **整局完全一致：`29 -> 30 / 99`**（支持集 **`30 / 80`**，达成 **`>= 30`** 目标！），**金币未提前分歧：`53 / 99`**，**0 回归**。
- **Wave-35 ~ Wave-40（Round-36 ~ Round-41，全面接入 `oil_can`/`swap` 全部 99/99 局）**：
  - **`W35-1` `tax_evasion_essence` 单回合覆盖多个负值符号**：`state.rs` 的 `resolve_negative_value_effects` 改用 `tax_essence_applied: &mut HashSet<usize>` 按符号索引去重（对齐 `Item.0.gd:1661, 3054`），同一回合多个负值符号均享受 `+25` 抵消（并同步更新负值空格加值循环）。单测：`state::tests::tax_evasion_essence_covers_multiple_negative_symbols_in_same_spin`。
  - **`W36-1` `crow` `-3` 提前触发 `tax_evasion_essence`**：`state.rs` 在首次 `resolve_negative_value_effects`（`birdhouse` `+1` 之前）对 `times_displayed + 1 >= threshold` 的 `crow` 提前扣 `-3`，并在主循环 `"crow"` 分支重置 `times_displayed = 0`。单测：`state::tests::crow_minus_three_triggers_tax_evasion_essence_before_birdhouse`（`D4WH6LT8S5` 从 s30 推进至 s50）。
  - **`W37-1` 接入旋转中暂停交互 `oil_can` / `oil_can_deny` / `swap`**：`state.rs` 新增 `Board::respin_column`（对齐 `Pop-up.0.gd:3457-3511`）、`Board::swap_slots`（对齐 `Main.1.gd:465-492`）、`RunState::manual_oil_can` / `manual_swaps` / `manual_swap_essence_slots`；`lockstep_audit.rs` 新增 `queue_mid_spin` 指令。**99 / 99 局全流程支持（0 `unsupported_op`）**，`JW0PU4YWJA`、`MJQSMSUYU1`、`ZPTSEEPQPT` 3 局直接转整局一致（`30 -> 33 / 99`）。单测：`manual_oil_can_respins_chosen_column_and_multiplies_only_that_column`、`manual_swap_essence_swaps_board_slots_doubles_both_and_tracks_saved`。
  - **`W38-1` `apply_oil_can` 充能阈值差一修正**：`*saved < threshold.max(1)`（第 5 次而非第 4 次触发）。单测：`state::tests::oil_can_triggers_on_fifth_spin_not_fourth`。
  - **`W38-2` + `W39-1` + `W40-1` `bag_of_holding` / `bag_of_holding_essence` 连锁选物品延后激活 `fine_prints`**：`state.rs` 移除 `next_offer_phase` 内的过早激活，改为在 `choose_item` 与 `skip_item` 后执行 `activate_pending_fine_prints()`，使第二件物品弹窗前激活细则。单测：`state::tests::bag_of_holding_second_item_offer_activates_pending_fine_prints_after_first_item`。
  - **`W38-3` `swapping_device_essence` `x2` 延续至同格新生符号**：`state.rs` 通过 `swap_essence_slot_mult` 传入 `apply_spawned_effects_with_mult`，新生符号落入已交换槽位保持 `x2`（`G7ZV65ADEZ` 转整局一致，`33 -> 34 / 99`）。单测：`state::tests::swapping_device_essence_doubles_newborn_landing_in_swapped_slot`。
  - **`W39-2` `midas_bomb` 对相邻已摧毁符号也乘算 `x7`**：`state.rs` `"midas_bomb"` 分支对 `exits[*n] == SymbolExit::Destroyed` 的邻格仍乘算 `factor`（对齐 `Slot Icon.0.gd:4859`）。单测：`state::tests::midas_bomb_multiplies_already_destroyed_adjacent_symbols`（`B12RQHRBBL` 转整局一致，`34 -> 35 / 99`）。
  - **Round-41 结果**（`D:\ai\xyfdsjb\rust_audit\diff_report_round41.json`）：
    - 单元测试 **`383 passed; 0 failed; 1 ignored; 0 warnings`**（`lbal_core` 355 + `core` 26 + `rule_observations` 2）。
    - **`WEZEU6LP93` 直接转为整局一致**！
    - **整局完全一致：`36 / 99`**（支持集 **`36 / 99`，已覆盖全部 `oil_can`/`swap` 局，0 `unsupported_op`**），**金币未提前分歧：`42 / 99`**，**0 回归**。

---

### Wave-42 ~ Wave-47（Round-44 ~ Round-47，2026-12-22，100 局全集 `39 / 100`）
- **`W42-1` + `W43-1` 符号销毁历史顺序与 `destroy_giver_on_destroy` 延迟入列**：
  - `state.rs` 在保持原版 `(x, y)` `destroy_symbols` 顺序记录 `destroyed_history` 的同时，对带 `destroy_giver_on_destroy` 的给予者（`key`、`magic_key`、作用于 `thief` 的 `banana_peel`）延迟到其摧毁目标之后立即记录（`giver_destroyed_after_target` / `deferred_givers`，对齐 `Slot Icon.0.gd:686`）。
  - 单测：`state::tests::destroyed_history_records_lockbox_before_key_regardless_of_column_order`。
- **`W42-2` 当回合新生 `light_bulb` 充能写回牌库**：
  - `state.rs` 在 `apply_spawned_effects_with_mult` 中将新生 `light_bulb` 消耗后的 `state.saved` 写回 `self.deck[source].saved`。
  - 单测：`state::tests::newborn_light_bulb_persists_saved_charge_to_deck`（**`6VU4JPNX1P` 直接转为整局一致**）。
- **`W43-2` 当回合被销毁慢速符号仍结算 `apply_slow_bonus`**：
  - `state.rs` 将 `"owl" | "sloth" | "robin_hood"` 一并纳入被销毁慢速符号的 `apply_slow_bonus` 分支（对齐 `Slot Icon.0.gd:5584`）。
  - 单测：`state::tests::destroyed_robin_hood_still_pays_slow_bonus`（**`ZEY4YQ3PZX` 直接转为整局一致**）。
- **`W45-1` 细则 23（`FP 23`）不作用于局内 `pick_group_rarity`**：
  - `Main.1.gd:304` 每回合初重置 `rarity_bonuses` 为 `1.0`，`FP 23` 仅在回合末 `Main.1.gd:2063-2068` 弹出三选一时除法生效，不影响局内 `tiles_to_add` / `change_type`（`Slot Icon.0.gd:2245`）。移除 `pick_group_rarity` 中的 `fp23_factor`。
  - 单测：`state::tests::pick_group_rarity_ignores_fp23_and_newborn_ore_respects_fp15`。
- **`W46-1` 新生 `hex_of_draining` 在同波末段抽取邻格**：
  - `state.rs` 在 `apply_spawned_effects_with_mult` 同波邻格交互（如 `eldritch_beast` 吞食）之后，为存活的可见新生 `hex_of_draining` 执行随机邻格抽取（`rng.shuffle` + 30% 概率置 `0` 收益并标记 `wave_drained_slots`）。
  - 单测：`state::tests::newborn_hex_of_draining_drains_adjacent_symbol`。
- **`W47-1` 被毁的新生虚空符号（`void_fruit`/`void_creature`/`void_stone`）仍结算出生时/终局空邻格加值**：
  - `state.rs` `spawned_voids` 放开 `!state.exit.is_gone()` 限制并使用 `newborn_slots.get(&index)`（对齐 `Slot Icon.0.gd:5325` 出生时已向邻格登记的空位效果）。
  - 单测：`state::tests::destroyed_newborn_void_stone_still_pays_birth_empty_neighbor`。
- **100 局基准集补全与 Round-47 结果**（`alignment/diff_report_latest.json`）：
  - 原第 75 局 `G34SY54G86` 在原版 Godot 真机中稳定触发 `WinError 10054` 崩溃，已替换为第 101 个确定性种子 `RC8HLQ9EPV`（`won = True`，**直接整局完全一致**），形成完整 **100 局**基准集（`alignment/trajectories_100.jsonl.gz`）。
  - 单元测试：**`389 passed; 0 failed; 1 ignored; 0 warnings`**（`lbal_core` 361 + `core` 26 + `rule_observations` 2）。
  - 100 局对拍：**`39 / 100` 整局完全一致**、**`43 / 100` 金币未提前分歧**、**0 回归**（Wave-1 ~ Wave-47 共 **105** 项追踪修复）。
