//! Lockstep JSON-line replay server for auditing `lbal_core` against Real Godot trajectories.
use lbal_core::{default_data_dir, GameData, Phase, RunState};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

fn snapshot(s: &mut RunState<'_>) -> Value {
    let (phase, offer) = match &s.phase {
        Phase::Ready => ("ready", Vec::new()),
        Phase::Done => ("done", Vec::new()),
        Phase::SpinReward { offer } | Phase::SymbolReward { offer } => (
            "symbol",
            offer
                .iter()
                .map(|&id| s.data.symbols[id].name.clone())
                .collect(),
        ),
        Phase::ItemReward { offer } => (
            "item",
            offer
                .iter()
                .map(|&id| s.data.items[id].name.clone())
                .collect(),
        ),
        Phase::EssenceReward { offer } => (
            "essence",
            offer
                .iter()
                .map(|&id| s.data.essences[id].name.clone())
                .collect(),
        ),
    };
    let deck: Vec<_> = s
        .deck
        .iter()
        .enumerate()
        .map(|(i, sym)| {
            json!({
                "name": s.data.symbols[sym.type_id as usize].name,
                "bonus": s.symbol_effective_permanent_bonus(i),
                "multiplier": s.symbol_effective_permanent_multiplier(i),
                "times_displayed": sym.times_displayed,
                "times_coins_given": sym.times_coins_given,
                "saved": sym.saved,
                "pending": s.is_deferred_symbol(i),
            })
        })
        .collect();
    let owned: Vec<_> = s
        .management_stacks()
        .into_iter()
        .map(|(essence, id, disabled, count)| {
            let def = if essence {
                &s.data.essences[id]
            } else {
                &s.data.items[id]
            };
            let obs = s.managed_item_observation(essence, id);
            json!({
                "name": def.name,
                "kind": if essence { "essence" } else { "item" },
                "count": count,
                "disabled": disabled,
                "saved": obs.saved_value,
                "counters": obs.consumed_count,
            })
        })
        .collect();
    let board: Vec<_> = if s.total_spins > 0 {
        s.board
            .slots
            .iter()
            .map(|slot| {
                slot.and_then(|idx| s.deck.get(idx))
                    .map(|sym| s.data.symbols[sym.type_id as usize].name.as_str())
                    .unwrap_or("empty")
            })
            .collect()
    } else {
        s.last_board
            .iter()
            .map(|&id| {
                if id < 0 {
                    "empty"
                } else {
                    s.data.symbols[id as usize].name.as_str()
                }
            })
            .collect()
    };
    json!({
        "phase": phase,
        "offer": offer,
        "coins": s.coins,
        "spins": s.total_spins,
        "rents": s.rents_paid,
        "rent_due": s.rent_due(),
        "spins_left": s.spins_left,
        "income": s.last_income,
        "boss": s.boss_fight_active(),
        "hp": s.boss_hp(),
        "won": s.won,
        "done": s.done(),
        "rent_pending": s.rent_pending,
        "rerolls": s.reroll_tokens,
        "removals": s.removal_tokens,
        "essence_tokens": s.essence_tokens,
        "board": board,
        "deck": deck,
        "items": owned,
        "fine_prints": s.fine_print_details(),
        "destroyed": s
            .destroyed_symbol_history()
            .iter()
            .map(|&id| s.data.symbols[id as usize].name.clone())
            .collect::<Vec<_>>(),
        "removed": s
            .removed_symbol_history()
            .iter()
            .map(|&id| s.data.symbols[id as usize].name.clone())
            .collect::<Vec<_>>(),
    })
}

fn main() {
    let data = GameData::load(default_data_dir()).expect("load game data");
    let mut state = RunState::new_with_seed_text(&data, "0");
    let input = io::stdin();
    let mut output = io::stdout().lock();

    for line in input.lock().lines() {
        let line = line.expect("stdin line");
        if line.trim().is_empty() {
            continue;
        }
        let cmd: Value = serde_json::from_str(&line).expect("valid json");
        if cmd["cmd"].as_str() == Some("diag") {
            let diag = json!({
                "income": state.last_income,
                "diagnostics": state.last_spin_diagnostics,
            });
            writeln!(output, "{diag}").expect("stdout write");
            output.flush().expect("stdout flush");
            continue;
        }
        let result: Result<(), String> = (|| {
            match cmd["cmd"].as_str().unwrap_or("") {
                "reset" => {
                    let seed = cmd["seed"].as_str().ok_or("missing seed")?;
                    state = RunState::new_with_seed_text(&data, seed);
                    state.manual_decisions = true;
                    state.diagnostics_enabled = true;
                    state.dynamic_clause37 = std::env::var("LBAL_ENGLISH_CLAUSE37")
                        .map(|v| v != "0")
                        .unwrap_or(true);
                }
                "spin" => {
                    state.spin();
                }
                "take" => {
                    let name = cmd["name"].as_str().ok_or("missing name")?;
                    let offer = match &state.phase {
                        Phase::SpinReward { offer }
                        | Phase::SymbolReward { offer }
                        | Phase::ItemReward { offer }
                        | Phase::EssenceReward { offer } => offer,
                        _ => return Err(format!("not an offer phase: {:?}", state.phase)),
                    };
                    let index = match &state.phase {
                        Phase::ItemReward { .. } => offer.iter().position(|&id| data.items[id].name == name),
                        Phase::EssenceReward { .. } => offer.iter().position(|&id| data.essences[id].name == name),
                        _ => offer.iter().position(|&id| data.symbols[id].name == name),
                    }
                    .ok_or_else(|| format!("offer_missing: {name}"))?;
                    match state.phase {
                        Phase::SpinReward { .. } => state.choose_spin(index),
                        Phase::SymbolReward { .. } => state.choose_symbol(index),
                        Phase::ItemReward { .. } => state.choose_item(index),
                        Phase::EssenceReward { .. } => state.choose_essence(index),
                        _ => unreachable!(),
                    }
                }
                "skip" => match state.phase {
                    Phase::SpinReward { .. } => state.skip_spin(),
                    Phase::SymbolReward { .. } => state.skip_symbol(),
                    Phase::ItemReward { .. } => state.skip_item(),
                    Phase::EssenceReward { .. } => state.skip_essence(),
                    _ => return Err(format!("not a skippable phase: {:?}", state.phase)),
                },
                "reroll" => {
                    state.reroll_reward();
                }
                "remove" => {
                    let name = cmd["name"].as_str().ok_or("missing name")?;
                    let idx = state
                        .find_removable_symbol_by_name(name)
                        .ok_or_else(|| format!("cannot remove symbol: {name}"))?;
                    state.remove_symbol(idx);
                }
                "toggle" => {
                    let name = cmd["name"].as_str().ok_or("missing name")?;
                    let essence = name.ends_with("_essence");
                    let id = if essence {
                        data.essence_index.get(name)
                    } else {
                        data.item_index.get(name)
                    }
                    .copied()
                    .ok_or_else(|| format!("unknown managed item: {name}"))?;
                    if !state.toggle_managed(essence, id) {
                        return Err(format!("cannot toggle {name}"));
                    }
                }
                "destroy" => {
                    let name = cmd["name"].as_str().ok_or("missing name")?;
                    let essence = name.ends_with("_essence");
                    let id = if essence {
                        data.essence_index.get(name)
                    } else {
                        data.item_index.get(name)
                    }
                    .copied()
                    .ok_or_else(|| format!("unknown managed item: {name}"))?;
                    if !state.use_managed(essence, id) {
                        return Err(format!("cannot use/destroy {name}"));
                    }
                }
                "comfy_pillow" => {
                    let accept = cmd["accept"].as_bool().unwrap_or(false);
                    if accept {
                        let essence = cmd["essence"].as_bool().unwrap_or(false);
                        let name = if essence {
                            "comfy_pillow_essence"
                        } else {
                            "comfy_pillow"
                        };
                        let id = if essence {
                            data.essence_index.get(name)
                        } else {
                            data.item_index.get(name)
                        }
                        .copied()
                        .ok_or_else(|| format!("missing {name}"))?;
                        if !state.use_managed(essence, id) {
                            return Err(format!("cannot use {name}"));
                        }
                    }
                }
                "rent_item" => {
                    let reply = cmd["reply"].as_str().ok_or("missing reply")?;
                    let name = reply
                        .trim()
                        .strip_prefix("<icon_")
                        .and_then(|s| s.strip_suffix('>'))
                        .unwrap_or(reply.trim());
                    let id = data
                        .item_index
                        .get(name)
                        .copied()
                        .ok_or_else(|| format!("unknown rent item: {name}"))?;
                    if !state.use_managed(false, id) {
                        return Err(format!("cannot use rent item: {name}"));
                    }
                    if state.rent_pending && state.coins >= state.rent_due() {
                        state.spin();
                    }
                }
                "queue_mid_spin" => {
                    let ops = cmd["ops"].as_array().ok_or("missing ops array")?;
                    for op in ops {
                        let kind = op["op"].as_str().unwrap_or("");
                        let essence = op["essence"].as_bool().unwrap_or(false);
                        match kind {
                            "oil_can" => {
                                let col = op["col"].as_u64().ok_or("missing col")? as usize;
                                state.manual_oil_can.push((essence, Some(col)));
                            }
                            "oil_can_deny" => {
                                state.manual_oil_can.push((essence, None));
                            }
                            "swap" => {
                                let a = op["a"].as_u64().ok_or("missing a")? as usize;
                                let b = op["b"].as_u64().ok_or("missing b")? as usize;
                                let slot_a = (a % 4) * 5 + (a / 4);
                                let slot_b = (b % 4) * 5 + (b / 4);
                                state.manual_swaps.push((essence, slot_a, slot_b));
                            }
                            other => return Err(format!("unknown mid-spin op: {other}")),
                        }
                    }
                }
                "state" => {}
                other => return Err(format!("unknown cmd: {other}")),
            }
            Ok(())
        })();

        let value = match result {
            Ok(()) => snapshot(&mut state),
            Err(message) => json!({ "error": message, "state": snapshot(&mut state) }),
        };
        writeln!(output, "{value}").expect("stdout write");
        output.flush().expect("stdout flush");
    }
}
