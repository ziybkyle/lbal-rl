use crate::data::{GameData, RENT_SCHEDULE_FLOOR_20};
use crate::rng::{BetterLandlordRng, RngStreams};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const BOARD_COLS: usize = 5;
pub const BOARD_ROWS: usize = 4;
pub const BOARD_SLOTS: usize = BOARD_COLS * BOARD_ROWS;
pub const RULES_VERSION: &str = "2026-11-09-prespin-overflow-rent-offer-v15";
pub const ITEM_STATE_VERSION: &str = "item_state_v1";
#[path = "managed_observation.rs"]
mod managed_observation;
pub use managed_observation::{ManagedItemObservation, ManagedProgress};
#[path = "spin_diagnostics.rs"]
mod spin_diagnostics;
pub use spin_diagnostics::SpinDiagnostics;

/// Removal leaves no destroy event or on-destroy payout. Both kinds free a
/// board position, but only destruction can be prevented by a dove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SymbolExit {
    #[default]
    Present,
    Destroyed,
    Removed,
}

impl SymbolExit {
    fn is_gone(self) -> bool { self != Self::Present }
    fn is_destroyed(self) -> bool { self == Self::Destroyed }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rarity {
    Common,
    Uncommon,
    Rare,
    VeryRare,
}

impl Rarity {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "common" => Some(Self::Common),
            "uncommon" => Some(Self::Uncommon),
            "rare" => Some(Self::Rare),
            "very_rare" => Some(Self::VeryRare),
            _ => None,
        }
    }
}

/// Value of a symbol that was spawned during the current spin. Godot
/// re-checks newly added icons, so they can still receive adjacency bonuses,
/// be destroyed, or trigger their own effects before `check_values`.
#[derive(Debug, Clone, Copy)]
struct SpawnedValue {
    sum: i32,
    mult: f64,
    saved: i32,
    exit: SymbolExit,
    /// Off-screen icons never appear in `check_values`.
    visible: bool,
}

fn spawned_value(sum: i32, mult: f64) -> i32 {
    let product = sum as f64 * mult;
    if product < 0.0 {
        sum
    } else {
        product.round() as i32
    }
}

fn adjacent_slots_with_flags(
    x: usize,
    y: usize,
    all_adj: bool,
    corner_adj: bool,
    fp22: bool,
) -> Vec<usize> {
    let self_slot = y * BOARD_COLS + x;
    if all_adj
        || (corner_adj
            && (x == 0 || x == BOARD_COLS - 1)
            && (y == 0 || y == BOARD_ROWS - 1))
    {
        return (0..BOARD_SLOTS).filter(|&slot| slot != self_slot).collect();
    }
    let mut result = Vec::with_capacity(8);
    for dy in -1i32..=1 {
        for dx in -1i32..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            if dx == 0 && fp22 {
                continue;
            }
            let nx = x as i32 + dx;
            let ny = y as i32 + dy;
            if nx < 0 || ny < 0 || nx >= BOARD_COLS as i32 || ny >= BOARD_ROWS as i32 {
                continue;
            }
            let slot = ny as usize * BOARD_COLS + nx as usize;
            if !result.contains(&slot) {
                result.push(slot);
            }
        }
    }
    if corner_adj {
        for (cx, cy) in [
            (0usize, 0usize),
            (0, BOARD_ROWS - 1),
            (BOARD_COLS - 1, 0),
            (BOARD_COLS - 1, BOARD_ROWS - 1),
        ] {
            let slot = cy * BOARD_COLS + cx;
            if slot != self_slot && !result.contains(&slot) {
                result.push(slot);
            }
        }
    }
    result
}

#[derive(Debug, Clone, Copy)]
pub struct Symbol {
    pub type_id: u16,
    pub bonus: i32,
    pub multiplier: i32,
    /// Instance-level fractional multiplier (e.g. `rusty_gear_essence`).
    pub perm_mult: f64,
    pub times_displayed: u32,
    /// Number of spins where this instance gave at least one coin.
    pub times_coins_given: u32,
    /// Per-instance `saved_value` used by symbols such as the light bulb.
    pub saved: i32,
    /// Resurrection limits follow each lineage, separately for the two items.
    revivals: [u8;2],
}

impl Symbol {
    pub fn new(type_id: usize, _value: i32) -> Self {
        Self {
            type_id: type_id as u16,
            bonus: 0,
            multiplier: 1,
            perm_mult: 1.0,
            times_displayed: 0,
            times_coins_given: 0,
            saved: 0,
            revivals: [0;2],
        }
    }

    /// Rebuild a symbol whose displayed value already includes permanent gains.
    pub fn with_current_value(type_id: usize, value: i32, data: &GameData) -> Self {
        let base = data.symbols[type_id].base_value;
        Self {
            type_id: type_id as u16,
            bonus: value - base,
            multiplier: 1,
            perm_mult: 1.0,
            times_displayed: 0,
            times_coins_given: 0,
            saved: 0,
            revivals: [0;2],
        }
    }

    pub fn effective_multiplier(&self) -> f64 {
        self.multiplier as f64 * self.perm_mult
    }

    pub fn current_value(&self, data: &GameData) -> i32 {
        let base = data.symbols[self.type_id as usize].base_value;
        ((base + self.bonus) as f64 * self.effective_multiplier()).round() as i32
    }
}

/// Values that Godot decides while *registering* conditional effects,
/// before any effect is resolved.  The registration pass consumes the
/// shared `effect` stream, so keeping the same draws is required even when
/// the stored value is later overwritten by a check-time roll.
#[derive(Debug, Clone, Default)]
struct SpinPreRoll {
    /// d3/d5 value chosen during registration.
    dice: Option<i32>,
    /// Arrow directions chosen during registration.
    arrow_directions: Vec<usize>,
    /// Neighbour destroyed by hex_of_destruction (target is picked at registration).
    destruction_target: Option<usize>,
    /// Neighbour drained by hex_of_draining (shuffled and picked at registration).
    draining_target: Option<usize>,
}

pub const REEL_ICONS: usize = 5;

#[derive(Debug, Clone)]
pub struct Board {
    /// Deck indices, row-major: slot = y * 5 + x.
    pub slots: [Option<usize>; BOARD_SLOTS],
    /// Godot reels keep five icons each; one is off-screen.
    pub reels: [Vec<Option<usize>>; BOARD_COLS],
    /// Screen row for each icon: -1 means off-screen.
    pub positions: [Vec<i32>; BOARD_COLS],
    /// Full-reel additions are materialized at the next spin, as in
    /// `Reel.icon_types_to_be_added`; they must not affect intervening picks.
    pub deferred: [Vec<usize>; BOARD_COLS],
    initialized: bool,
}

impl Board {
    pub fn empty() -> Self {
        Self {
            slots: [None; BOARD_SLOTS],
            reels: Default::default(),
            positions: Default::default(),
            deferred: Default::default(),
            initialized: false,
        }
    }

    pub fn occupied(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }

    /// Import a directly supplied test/replay board without changing its cells.
    fn adopt_slots(&mut self) {
        if self.initialized { return; }
        for x in 0..BOARD_COLS { self.reels[x] = vec![None; REEL_ICONS]; }
        self.rebuild_positions();
        for slot in 0..BOARD_SLOTS {
            let x = slot % BOARD_COLS;
            let y = slot / BOARD_COLS;
            if let Some(at) = self.positions[x].iter().position(|row| *row == y as i32) {
                self.reels[x][at] = self.slots[slot];
            }
        }
        self.initialized = true;
    }

    fn base_layout(data: &GameData, deck: &[Symbol]) -> Option<[Vec<Option<usize>>; BOARD_COLS]> {
        let names: Vec<&str> = deck
            .iter()
            .map(|symbol| data.symbols[symbol.type_id as usize].name.as_str())
            .collect();
        if names.len() != 8
            || !names.starts_with(&["coin", "cherry", "pearl", "flower", "cat"])
            || names[5..] != ["dud", "dud", "dud"]
        {
            return None;
        }
        let mut used = [false; 8];
        let take = |name: &str, used: &mut [bool; 8]| -> Option<usize> {
            for (index, current) in names.iter().enumerate() {
                if !used[index] && current == &name {
                    used[index] = true;
                    return Some(index);
                }
            }
            None
        };
        let mut reels: [Vec<Option<usize>>; BOARD_COLS] = Default::default();
        let layout = [
            ["empty", "empty", "coin", "empty", "empty"],
            ["empty", "dud", "empty", "cherry", "empty"],
            ["empty", "empty", "pearl", "empty", "dud"],
            ["empty", "dud", "empty", "flower", "empty"],
            ["empty", "empty", "cat", "empty", "empty"],
        ];
        for (reel, icons) in layout.iter().enumerate() {
            reels[reel] = icons
                .iter()
                .map(|name| {
                    if *name == "empty" {
                        None
                    } else {
                        take(*name, &mut used)
                    }
                })
                .collect();
        }
        Some(reels)
    }

    fn rebuild_positions(&mut self) {
        self.rebuild_positions_with_offset(1);
    }

    fn rebuild_positions_with_offset(&mut self, offset: usize) {
        for reel in 0..BOARD_COLS {
            let count = self.reels[reel].len();
            self.positions[reel] = (0..count)
                .map(|index| {
                    if count == 0 {
                        -1
                    } else {
                        ((index + reel + offset) % count) as i32 - 1
                    }
                })
                .collect();
        }
    }

    fn sync_slots(&mut self) {
        self.slots = [None; BOARD_SLOTS];
        for reel in 0..BOARD_COLS {
            for (index, entry) in self.reels[reel].iter().enumerate() {
                let row = self.positions[reel].get(index).copied().unwrap_or(-1);
                if (0..BOARD_ROWS as i32).contains(&row) {
                    self.slots[row as usize * BOARD_COLS + reel] = *entry;
                }
            }
        }
    }

    fn respin_column(&mut self, col: usize, rng: &mut BetterLandlordRng) {
        if col >= BOARD_COLS {
            return;
        }
        let mut pool: Vec<Option<usize>> = std::mem::take(&mut self.reels[col]);
        for r in 0..BOARD_COLS {
            if r == col {
                continue;
            }
            let mut keep_reels = Vec::with_capacity(self.reels[r].len());
            let mut keep_pos = Vec::with_capacity(self.positions[r].len());
            for (i, &entry) in self.reels[r].iter().enumerate() {
                let pos = self.positions[r].get(i).copied().unwrap_or(-1);
                let is_offscreen_non_empty =
                    !(0..BOARD_ROWS as i32).contains(&pos) && pos != -1 && entry.is_some();
                if is_offscreen_non_empty {
                    pool.push(entry);
                } else {
                    keep_reels.push(entry);
                    keep_pos.push(pos);
                }
            }
            self.reels[r] = keep_reels;
            self.positions[r] = keep_pos;
        }
        rng.shuffle(&mut pool);
        let count = pool.len();
        self.reels[col] = pool;
        self.positions[col] = (0..count)
            .map(|index| {
                if count == 0 {
                    -1
                } else {
                    ((index + col + 16) % count) as i32 - 1
                }
            })
            .collect();
        let mut onscreen_empties = Vec::new();
        let mut offscreen_nons = Vec::new();
        for (i, &entry) in self.reels[col].iter().enumerate() {
            let pos = self.positions[col][i];
            if (0..BOARD_ROWS as i32).contains(&pos) && entry.is_none() {
                onscreen_empties.push(i);
            } else if !(0..BOARD_ROWS as i32).contains(&pos) && entry.is_some() {
                offscreen_nons.push(i);
            }
        }
        for (e_idx, n_idx) in onscreen_empties.into_iter().zip(offscreen_nons.into_iter()) {
            self.reels[col].swap(e_idx, n_idx);
        }
        self.sync_slots();
    }

    fn swap_slots(&mut self, slot_a: usize, slot_b: usize) {
        if slot_a >= BOARD_SLOTS || slot_b >= BOARD_SLOTS || slot_a == slot_b {
            return;
        }
        let (xa, ya) = (slot_a % BOARD_COLS, (slot_a / BOARD_COLS) as i32);
        let (xb, yb) = (slot_b % BOARD_COLS, (slot_b / BOARD_COLS) as i32);
        let ia = self.positions[xa].iter().position(|&p| p == ya);
        let ib = self.positions[xb].iter().position(|&p| p == yb);
        if let (Some(ia), Some(ib)) = (ia, ib) {
            let tmp = self.reels[xa][ia];
            self.reels[xa][ia] = self.reels[xb][ib];
            self.reels[xb][ib] = tmp;
            self.sync_slots();
        }
    }

    /// Exact Godot `shuffle_tiles()` for the base layout.
    pub fn deal(&mut self, deck: &[Symbol], rng: &mut BetterLandlordRng, data: &GameData) {
        self.flush_deferred();
        self.deal_current_reels(deck,rng,data);
    }

    /// Pre-spin effects may queue new symbols after the previous additions
    /// were flushed. Native keeps those new overflow additions pending until
    /// the next spin, so they must not be included in this shuffle.
    fn deal_current_reels(&mut self, deck: &[Symbol], rng: &mut BetterLandlordRng, data: &GameData) {
        if !self.initialized || self.reels.iter().all(|reel| reel.is_empty()) {
            if let Some(reels) = Self::base_layout(data, deck) {
                self.reels = reels;
                self.initialized = true;
                self.rebuild_positions();
            } else {
                self.reels = Default::default();
                for reel in 0..BOARD_COLS {
                    self.reels[reel] = vec![None; REEL_ICONS];
                }
                for (index, symbol) in deck.iter().enumerate() {
                    let reel = index % BOARD_COLS;
                    if let Some(slot) = self.reels[reel].iter().position(|entry| entry.is_none()) {
                        self.reels[reel][slot] = Some(index);
                    } else {
                        self.reels[reel].push(Some(index));
                    }
                    let _ = symbol;
                }
                self.initialized = true;
                self.rebuild_positions();
            }
        }
        let mut pool: Vec<Option<usize>> = self
            .reels
            .iter()
            .flat_map(|reel| reel.iter().copied())
            .collect();
        let mut total_empties = pool.iter().filter(|entry| entry.is_none()).count();
        // Godot keeps the pool at most 25 icons: when the deck grows past
        // 20 symbols it erases spare empties (first empty in reel order)
        // *before* shuffling.  Removing them also changes how many draws
        // `_rrr_shuffle` consumes, so this has to happen first.
        while pool.len() > 25 && total_empties > 0 {
            if let Some(position) = pool.iter().position(|entry| entry.is_none()) {
                pool.remove(position);
                total_empties -= 1;
            } else {
                break;
            }
        }
        let mut added_empties = 0usize;
        let mut passes = 0usize;
        rng.shuffle(&mut pool);
        let mut distributed: [Vec<Option<usize>>; BOARD_COLS] = Default::default();
        for (index, entry) in pool.iter().enumerate() {
            if entry.is_none()
                && pool.len().saturating_sub(total_empties) + added_empties >= 25
            {
                passes += 1;
            } else {
                if entry.is_none() {
                    added_empties += 1;
                }
                distributed[(index - passes) % BOARD_COLS].push(*entry);
            }
        }
        self.reels = distributed;
        self.rebuild_positions();

        let mut offscreen_non_empties: Vec<(usize, usize)> = Vec::new();
        let mut visible_empties: Vec<(usize, usize)> = Vec::new();
        for reel in 0..BOARD_COLS {
            for index in 0..self.reels[reel].len() {
                let row = self.positions[reel][index];
                let entry = self.reels[reel][index];
                if !(0..BOARD_ROWS as i32).contains(&row) && entry.is_some() {
                    offscreen_non_empties.push((reel, index));
                } else if (0..BOARD_ROWS as i32).contains(&row) && entry.is_none() {
                    visible_empties.push((reel, index));
                }
            }
        }
        rng.shuffle(&mut visible_empties);
        for (index, empty) in visible_empties.iter().enumerate() {
            if index >= offscreen_non_empties.len() {
                break;
            }
            let other = offscreen_non_empties[index];
            let value = self.reels[other.0][other.1];
            self.reels[empty.0][empty.1] = value;
            self.reels[other.0][other.1] = None;
        }
        // shuffle_tiles first uses the reel_num + 1 layout for its empty-cell
        // swaps. Reel.update then stops at 16 + reel_num icon widths. The
        // extra 15 is invisible with five icons, but rotates longer reels.
        self.rebuild_positions_with_offset(16);
        self.sync_slots();
    }

    pub fn add_symbol(&mut self, deck_index: usize, rng: &mut BetterLandlordRng) {
        self.add_symbols(&[deck_index],rng);
    }

    /// Mirror a single `Main.add_tile(batch)` call. Fill visible and hidden
    /// empties first. On overflow the reference draws a reel for the first
    /// deferred icon, then draws once more for the whole remaining batch.
    /// Those deferred additions do not change the candidate list mid-batch.
    pub fn add_symbols(&mut self, indices: &[usize], rng: &mut BetterLandlordRng) {
        self.add_symbols_observing(indices, rng, |_, _| {});
    }

    pub fn add_symbols_observing<F>(
        &mut self,
        indices: &[usize],
        rng: &mut BetterLandlordRng,
        mut on_place: F,
    ) where
        F: FnMut(&Self, usize),
    {
        self.adopt_slots();
        for (order,&index) in indices.iter().enumerate() {
            if self.add_symbol_to_empty(index,rng) {
                self.sync_slots();
                on_place(self, index);
                continue;
            }
            let mut candidates:Vec<usize> = Vec::new();
            // Preserve the reference's scan exactly, including its ties and
            // the trailing smaller reels after the most recent larger reel.
            for reel in 0..BOARD_COLS {
                if !candidates.is_empty() && self.reels[reel].len() > self.reels[candidates[0]].len() {
                    candidates.clear();candidates.push(reel);
                } else if !self.reels[reel].is_empty() { candidates.push(reel); }
            }
            let first=candidates[rng.randi_max(candidates.len())];
            self.deferred[first].push(index);
            if order+1 < indices.len() {
                let rest=candidates[rng.randi_max(candidates.len())];
                for &index in &indices[order+1..] {
                    self.deferred[rest].push(index);
                }
            }
            break;
        }
        self.sync_slots();
    }

    fn flush_deferred(&mut self) {
        for reel in 0..BOARD_COLS {
            for index in self.deferred[reel].drain(..) {
                self.reels[reel].push(Some(index));self.positions[reel].push(-1);
            }
        }
    }

    fn add_symbol_to_empty(&mut self, deck_index: usize, rng: &mut BetterLandlordRng) -> bool {
        self.adopt_slots();
        let mut visible_reels: Vec<usize> = Vec::new();
        let mut any_reels: Vec<usize> = Vec::new();
        for reel in 0..BOARD_COLS {
            for index in 0..self.reels[reel].len() {
                if self.reels[reel][index].is_none() {
                    any_reels.push(reel);
                    let row = self.positions[reel].get(index).copied().unwrap_or(-1);
                    if (0..BOARD_ROWS as i32).contains(&row) {
                        visible_reels.push(reel);
                        break;
                    }
                }
            }
        }
        let reel = if !visible_reels.is_empty() {
            visible_reels[rng.randi_max(visible_reels.len())]
        } else if !any_reels.is_empty() {
            any_reels[rng.randi_max(any_reels.len())]
        } else {
            return false;
        };
        let visible_empties: Vec<usize> = self.reels[reel]
            .iter()
            .enumerate()
            .filter(|(index, entry)| {
                entry.is_none()
                    && (0..BOARD_ROWS as i32)
                        .contains(&self.positions[reel].get(*index).copied().unwrap_or(-1))
            })
            .map(|(index, _)| index)
            .collect();
        let all_empties: Vec<usize> = self.reels[reel]
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.is_none())
            .map(|(index, _)| index)
            .collect();
        if !visible_empties.is_empty() {
            let slot = visible_empties[rng.randi_max(visible_empties.len())];
            self.reels[reel][slot] = Some(deck_index);
        } else if !all_empties.is_empty() {
            let slot = all_empties[rng.randi_max(all_empties.len())];
            self.reels[reel][slot] = Some(deck_index);
        } else {
            self.reels[reel].push(Some(deck_index));
            self.positions[reel].push(-1);
        }
        self.sync_slots();
        true
    }

    pub fn prune_invalid(&mut self, deck_len: usize) {
        if !self.initialized {
            return;
        }
        for reel in 0..BOARD_COLS {
            self.deferred[reel].retain(|&index|index < deck_len);
            for entry in self.reels[reel].iter_mut() {
                if entry.map(|index| index >= deck_len).unwrap_or(false) {
                    *entry = None;
                }
            }
        }
        self.sync_slots();
    }

    /// Remove deck symbols from the reels and shift later deck indices.
    pub fn remove_deck_indices(&mut self, removed: &[usize]) {
        for reel in 0..BOARD_COLS {
            self.deferred[reel].retain(|index|!removed.contains(index));
            for index in &mut self.deferred[reel] {
                *index-=removed.iter().filter(|value|**value < *index).count();
            }
            for entry in self.reels[reel].iter_mut() {
                if let Some(index) = *entry {
                    if removed.contains(&index) {
                        *entry = None;
                    } else {
                        let shift = removed.iter().filter(|value| **value < index).count();
                        *entry = Some(index - shift);
                    }
                }
            }
        }
        if self.initialized {
            self.sync_slots();
        }
    }
}

fn retain_deck(
    deck: &mut Vec<Symbol>,
    data: &GameData,
    removed_history: &mut Vec<u16>,
    keep: impl Fn(&crate::data::Def) -> bool,
) -> Vec<usize> {
    let mut removed = Vec::new();
    for (index, symbol) in deck.iter().enumerate() {
        if !keep(&data.symbols[symbol.type_id as usize]) {
            removed.push(index);
            removed_history.push(symbol.type_id);
        }
    }
    let removed_set = removed.clone();
    let mut kept = Vec::with_capacity(deck.len() - removed.len());
    for (index, symbol) in deck.iter().enumerate() {
        if !removed_set.contains(&index) {
            kept.push(*symbol);
        }
    }
    *deck = kept;
    removed
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Ready,
    SpinReward { offer: Vec<usize> },
    SymbolReward { offer: Vec<usize> },
    ItemReward { offer: Vec<usize> },
    EssenceReward { offer: Vec<usize> },
    Done,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SpinOutcome {
    pub income: i32,
    pub coins: i32,
    pub occupied: usize,
    pub spins_left: i32,
    pub rent_paid: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FollowUp {
    Ready,
    ItemReward,
    SymbolReward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BonusOffer {
    Any,
    Rarity(Rarity),
    Group(&'static str),
    Passed,
}

pub struct RunState<'a> {
    pub data: &'a GameData,
    pub rng: RngStreams,
    pub deck: Vec<Symbol>,
    pub board: Board,
    pub coins: i32,
    pub rents_paid: u32,
    pub spins_left: i32,
    pub total_spins: u32,
    pub reroll_tokens: i32,
    pub removal_tokens: i32,
    pub essence_tokens: i32,
    pub essences_held: Vec<usize>,
    essence_saved: HashMap<usize, i32>,
    pending_essence_offers: i32,
    pending_extra_symbol_offers: i32,
    pending_bonus_symbols: Vec<BonusOffer>,
    pending_bonus_items: i32,
    pending_pepper_items: i32,
    pending_offer_followup: Option<FollowUp>,
    /// Item effects resolved during a spin join the normal newborn queue.
    queued_spin_symbols: Vec<usize>,
    pre_spin_income: i32,
    periodic_dud_income: i32,
    spin_column_mult: [f64; BOARD_COLS],
    essence_pool: Vec<usize>,
    pub last_income: i32,
    /// Slot index (row-major) and coin value for each paid-out symbol.
    pub last_symbol_income: Vec<(usize, i32)>,
    /// Debug breakdown of item and essence income for the latest spin.
    pub last_item_gains: Vec<(String, i32)>,
    pub last_extra_income: i32,
    /// Optional human-play diagnostics; never enabled by training callers.
    pub diagnostics_enabled: bool,
    pub last_spin_diagnostics: Option<SpinDiagnostics>,
    /// Raw effect-stream randf values consumed by the latest spin, for
    /// comparing against Godot's `_bh_rng_effect` call sequence.
    pub last_effect_rng: Vec<f64>,
    /// Reel-shuffle stream values consumed this spin (layout diagnostics).
    pub last_reel_shuffle: Vec<f64>,
    /// Effect-shuffle stream values consumed this spin.
    pub last_effect_shuffle: Vec<f64>,
    pub last_board: [i16; BOARD_SLOTS],
    pub phase: Phase,
    pub won: bool,
    pub seed: u64,
    pub items_held: Vec<usize>,
    /// Disabled stacks stay owned but are excluded from active effect loops.
    pub disabled_items: Vec<usize>,
    pub disabled_essences: Vec<usize>,
    toggled_this_spin: HashSet<(bool, usize)>,
    /// Managed agents choose emergency items and pillow offers themselves.
    /// Legacy callers retain their automatic emergency policy.
    pub manual_decisions: bool,
    pub rent_pending: bool,
    passed_symbols: HashSet<usize>,
    taken_symbols: HashSet<usize>,
    pub failure_reason: Option<&'static str>,
    pub fine_prints: Vec<u32>,
    /// Real clauses name one dynamic icon per reliant clause; effects only hit
    /// that symbol/item type.
    fine_print_icons: HashMap<u32, String>,
    pending_fine_prints: Vec<(u32, Option<String>)>,
    fine_print_counter: i32,
    spin_rarity_penalty: f64,
    spin_rarity_factor: f64,
    stored_eggs: i32,
    stored_goldfish: i32,
    /// Godot computes the reroll item's replacement rolls eagerly while the
    /// item registers its conditional effects, before symbol registration.
    reroll_d3_roll: Option<i32>,
    reroll_d5_roll: Option<i32>,
    item_ages: HashMap<usize, i32>,
    item_saved: HashMap<usize, i32>,
    essence_destroy_counters: HashMap<usize, i32>,
    spin_essence_triggers: HashSet<usize>,
    spin_effect_essences: HashSet<usize>,
    spin_consumptions: HashSet<(u16,u16)>,
    spin_dove_blocks: HashSet<(usize,usize)>,
    lefty_saved: i32,
    telescope_saved: i32,
    protractor_saved: i32,
    credit_card_saved: i32,
    pending_extra_symbol_choices: usize,
    spin_all_adjacent: bool,
    spin_corner_adjacent: bool,
    destroyed_history: Vec<u16>,
    removed_history: Vec<u16>,
    recently_destroyed_items: Vec<(String, i32)>,
    pub dynamic_clause37: bool,
    compost_destroyed: u32,
    permanent_name_bonus: HashMap<String, i32>,
    permanent_group_bonus: HashMap<String, i32>,
    permanent_name_mult: HashMap<String, f64>,
    permanent_group_mult: HashMap<String, f64>,
    copycat_active: bool,
    holy_water_active: bool,
    quigley_active: bool,
    permanent_rarity_factor: f64,
    clear_sky_active: bool,
    grave_robber_mult: i32,
    shrine_active: bool,
    reroll_essence_rerolls: i32,
    spawner_spawns: i32,
    spawner_bonus_mult: f64,
    swapping_essence_swaps: i32,
    pub manual_oil_can: Vec<(bool, Option<usize>)>,
    pub manual_swaps: Vec<(bool, usize, usize)>,
    manual_swap_essence_slots: Option<(usize, usize)>,
    item_offer_floor: Option<(Rarity, usize)>,
    symbol_forced_queue: Vec<(Rarity, bool)>,
    active_symbol_forced: Vec<(Rarity,bool)>,
    active_symbol_extra: usize,
    active_bonus_offer: Option<BonusOffer>,
    active_item_peppers: bool,
    force_skip_reward: bool,
    force_take_symbol: bool,
    boss_fight: bool,
    boss_hp: i32,
    base_rarity_pools: [Vec<usize>; 4],
    chemical_seven_common: bool,
    rarity_pools: [Vec<usize>; 4],
    item_pools: [Vec<usize>; 4],
}

impl<'a> RunState<'a> {
    pub fn new(data: &'a GameData, seed: u64) -> Self {
        Self::build(data, seed, RngStreams::from_seed_u64(seed))
    }

    pub fn new_with_seed_text(data: &'a GameData, text: &str) -> Self {
        let rng = RngStreams::from_seed_text(text);
        let seed = rng.landlord_seed as u64;
        Self::build(data, seed, rng)
    }

    fn build(data: &'a GameData, seed: u64, rng: RngStreams) -> Self {
        let mut deck = Vec::with_capacity(20);
        for name in ["coin", "cherry", "pearl", "flower", "cat"] {
            if let Some(index) = data.symbol_id(name) {
                deck.push(Symbol::new(index, data.symbols[index].base_value));
            }
        }
        if let Some(dud) = data.symbol_id("dud") {
            for _ in 0..3 {
                deck.push(Symbol::new(dud, 0));
            }
        }
        let mut rarity_pools: [Vec<usize>; 4] = Default::default();
        for (index, def) in data.symbols.iter().enumerate() {
            if def.name == "dud" || def.name == "empty" {
                continue;
            }
            if let Some(rarity) = Rarity::parse(&def.rarity) {
                rarity_pools[rarity as usize].push(index);
            }
        }
        let mut item_pools: [Vec<usize>; 4] = Default::default();
        for (index, def) in data.items.iter().enumerate() {
            if let Some(rarity) = Rarity::parse(&def.rarity) {
                item_pools[rarity as usize].push(index);
            }
        }
        Self {
            data,
            rng,
            deck,
            board: Board::empty(),
            coins: 1,
            rents_paid: 0,
            spins_left: 5,
            total_spins: 0,
            reroll_tokens: 0,
            removal_tokens: 0,
            essence_tokens: 0,
            essences_held: Vec::new(),
            essence_saved: HashMap::new(),
            pending_essence_offers: 0,
            pending_extra_symbol_offers: 0,
            pending_bonus_symbols: Vec::new(),
            pending_bonus_items: 0,
            pending_pepper_items: 0,
            pending_offer_followup: None,
            queued_spin_symbols: Vec::new(),
            pre_spin_income: 0,
            periodic_dud_income: 0,
            spin_column_mult: [1.0; BOARD_COLS],
            essence_pool: (0..data.essences.len()).collect(),
            last_income: 0,
            last_symbol_income: Vec::new(),
            last_item_gains: Vec::new(),
            last_extra_income: 0,
            diagnostics_enabled: false,
            last_spin_diagnostics: None,
            last_effect_rng: Vec::new(),
            last_reel_shuffle: Vec::new(),
            last_effect_shuffle: Vec::new(),
            last_board: [-1; BOARD_SLOTS],
            phase: Phase::Ready,
            won: false,
            seed,
            items_held: Vec::new(),
            disabled_items: Vec::new(),
            disabled_essences: Vec::new(),
            toggled_this_spin: HashSet::new(),
            manual_decisions: false,
            rent_pending: false,
            passed_symbols: data.symbol_id("coin").into_iter().collect(),
            taken_symbols: HashSet::new(),
            failure_reason: None,
            fine_prints: Vec::new(),
            fine_print_icons: HashMap::new(),
            pending_fine_prints: Vec::new(),
            fine_print_counter: 0,
            spin_rarity_penalty: 1.0,
            spin_rarity_factor: 1.0,
            stored_eggs: 0,
            stored_goldfish: 0,
            reroll_d3_roll: None,
            reroll_d5_roll: None,
            item_ages: HashMap::new(),
            item_saved: HashMap::new(),
            essence_destroy_counters: HashMap::new(),
            spin_essence_triggers: HashSet::new(),
            spin_effect_essences: HashSet::new(),
            spin_consumptions: HashSet::new(),
            spin_dove_blocks: HashSet::new(),
            lefty_saved: 0,
            telescope_saved: 0,
            protractor_saved: 0,
            credit_card_saved: 0,
            pending_extra_symbol_choices: 0,
            spin_all_adjacent: false,
            spin_corner_adjacent: false,
            destroyed_history: Vec::new(),
            removed_history: Vec::new(),
            recently_destroyed_items: Vec::new(),
            dynamic_clause37: false,
            compost_destroyed: 0,
            permanent_name_bonus: HashMap::new(),
            permanent_group_bonus: HashMap::new(),
            permanent_name_mult: HashMap::new(),
            permanent_group_mult: HashMap::new(),
            copycat_active: false,
            holy_water_active: false,
            quigley_active: false,
            permanent_rarity_factor: 1.0,
            clear_sky_active: false,
            grave_robber_mult: 1,
            shrine_active: false,
            reroll_essence_rerolls: 0,
            spawner_spawns: 0,
            spawner_bonus_mult: 1.0,
            swapping_essence_swaps: 0,
            manual_oil_can: Vec::new(),
            manual_swaps: Vec::new(),
            manual_swap_essence_slots: None,
            item_offer_floor: None,
            symbol_forced_queue: Vec::new(),
            active_symbol_forced: Vec::new(),
            active_symbol_extra: 0,
            active_bonus_offer: None,
            active_item_peppers: false,
            force_skip_reward: false,
            force_take_symbol: false,
            boss_fight: false,
            boss_hp: 0,
            base_rarity_pools: rarity_pools.clone(),
            chemical_seven_common: false,
            rarity_pools,
            item_pools,
        }
    }

    /// Rebuilds the symbol offer pools the way the real game's
    /// `rarity_database` is derived: base JSON order, then the rarity moves
    /// contributed by currently held items, then the Highlander gate.
    fn refresh_symbol_pools(&mut self) {
        let mut pools = self.base_rarity_pools.clone();
        let move_symbol = |pools: &mut [Vec<usize>; 4], name: &str, from: Rarity, to: Rarity| {
            let Some(id) = self.data.symbol_id(name) else {
                return;
            };
            if let Some(position) = pools[from as usize].iter().position(|entry| *entry == id) {
                pools[from as usize].remove(position);
            }
            if !pools[to as usize].contains(&id) {
                pools[to as usize].push(id);
            }
        };
        for item_id in &self.items_held {
            let name = self.data.items[*item_id].name.as_str();
            match name {
                "rain_cloud" => move_symbol(&mut pools, "rain", Rarity::Uncommon, Rarity::Common),
                "dark_humor" => {
                    move_symbol(&mut pools, "comedian", Rarity::Rare, Rarity::Uncommon)
                }
                "void_party" => {
                    for symbol in ["void_creature", "void_stone", "void_fruit"] {
                        move_symbol(&mut pools, symbol, Rarity::Uncommon, Rarity::Common);
                    }
                }
                "flush" => {
                    for symbol in ["clubs", "diamonds", "hearts", "spades"] {
                        move_symbol(&mut pools, symbol, Rarity::Uncommon, Rarity::Common);
                    }
                }
                _ => {}
            }
        }
        if self.chemical_seven_common {
            move_symbol(&mut pools, "chemical_seven", Rarity::Uncommon, Rarity::Common);
        }
        let highlander = self.data.symbol_id("highlander");
        if let Some(highlander) = highlander {
            if self
                .deck
                .iter()
                .any(|symbol| symbol.type_id as usize == highlander)
            {
                pools[Rarity::VeryRare as usize].retain(|id| *id != highlander);
            }
        }
        self.rarity_pools = pools;
    }

    /// Rebuilds a board from trace names and returns the income the spin would
    /// produce plus each paid-out slot. Per-item saved state is not in the
    /// trace, so this is only meaningful for the early game.
    pub fn replay_income(
        data: &'a GameData,
        deck_entries: &[(String, i32, u32, u32)],
        item_names: &[String],
        board_names: &[String],
    ) -> Option<(i32, Vec<(usize, i32)>)> {
        let mut state = RunState::new(data, 0);
        state.deck.clear();
        state.items_held.clear();
        for (name, value, displayed, given) in deck_entries {
            let type_id = data.symbol_id(name)?;
            let mut symbol = Symbol::with_current_value(type_id, *value, data);
            symbol.times_displayed = *displayed;
            symbol.times_coins_given = *given;
            state.deck.push(symbol);
        }
        for name in item_names {
            state.items_held.push(*data.item_index.get(name)?);
        }
        let mut used = vec![false; state.deck.len()];
        let mut slots = [None; BOARD_SLOTS];
        for (slot, name) in board_names.iter().enumerate().take(BOARD_SLOTS) {
            if name == "empty" {
                continue;
            }
            let type_id = data.symbol_id(name)?;
            let position = state
                .deck
                .iter()
                .enumerate()
                .position(|(index, symbol)| {
                    !used[index] && symbol.type_id as usize == type_id
                })?;
            used[position] = true;
            slots[slot] = Some(position);
        }
        state.board.slots = slots;
        let income = state.resolve_spin_effects();
        Some((income, state.last_symbol_income.clone()))
    }

    pub fn rent_due(&self) -> i32 {
        if self.won {
            return 0;
        }
        if self.rents_paid >= 12 {
            1000 + (self.rents_paid as i32 - 12) * 500
        } else {
            RENT_SCHEDULE_FLOOR_20[self.rents_paid as usize]
        }
    }

    pub fn boss_fight_active(&self) -> bool {
        self.boss_fight
    }

    pub fn boss_hp(&self) -> i32 {
        self.boss_hp
    }

    pub fn done(&self) -> bool {
        self.phase == Phase::Done
    }

    pub fn is_full(&self) -> bool {
        self.deck.len() >= BOARD_SLOTS
    }

    /// Floor 20 adds a dud every 15 spins while the run is still alive.
    fn add_dud_if_due(&mut self) {
        if self.rents_paid < 12 && self.total_spins > 0 && self.total_spins % 15 == 0 {
            if let Some(type_id) = self.data.symbol_id("dud") {
                let value = self.data.symbols[type_id].base_value;
                self.deck.push(Symbol::new(type_id, value));
                if self.board.initialized {
                    self.board.add_symbol(self.deck.len() - 1, &mut self.rng.reel());
                }
                // In Godot, periodic duds are added after `spinning = true`,
                // so `brown_pepper` pays into this spin's Coin/HP sums while
                // out-of-spin essences (`not spinning`) do not advance.
                let brown_pepper_gain: i32 = self
                    .items_held
                    .iter()
                    .filter(|id| self.data.items[**id].name == "brown_pepper")
                    .map(|id| self.data.items[*id].values[0] as i32)
                    .sum();
                self.periodic_dud_income += brown_pepper_gain;
            }        }
    }

    #[cfg(test)]
    fn store_eggs_and_fish(&mut self) { self.consume_symbols_pre_spin(); }

    /// Coin-on-a-string, flush and the lint roller consume matching symbols
    /// before the reels are dealt, paying a fixed amount per symbol consumed.
    fn pre_spin_consumer_rules(&self) -> Vec<(&'static str, i32, Option<usize>, i32)> {
        // Determine all consumers before removing anything: an item and its
        // essence both pay for the same batch, without removing it twice.
        let mut rules: Vec<(&str, i32, Option<usize>, i32)> = Vec::new();
        for &id in &self.items_held {
            let def = &self.data.items[id];
            let v0 = def.values.first().copied().unwrap_or(0.0) as i32;
            let v1 = def.values.get(1).copied().unwrap_or(0.0) as i32;
            let rule = match def.name.as_str() {
                "coin_on_a_string" if !self.has_fine_print(20) => Some(("coin", v1)),
                "flush" => Some(("suit", v0)),
                "lint_roller" => Some(("rabbit_fluff", v0)),
                "egg_carton" if !self.has_fine_print(21) => Some(("egg", 0)),
                "fish_bowl" => Some(("goldfish", 0)),
                _ => None,
            };
            if let Some((target, payout)) = rule { rules.push((target, payout, None, 0)); }
        }
        let mut seen = HashSet::new();
        for &id in &self.essences_held {
            if !seen.insert(id) { continue; }
            let def = &self.data.essences[id];
            let target = match def.name.as_str() {
                "coin_on_a_string_essence" if !self.has_fine_print(20) => "coin",
                "egg_carton_essence" if !self.has_fine_print(21) => "egg",
                "flush_essence" => "suit",
                "lint_roller_essence" => "rabbit_fluff",
                "fish_bowl_essence" => "goldfish",
                "barrel_o_dwarves_essence" => "dwarf",
                _ => continue,
            };
            let payout = def.values.get(1).copied().unwrap_or(0.0) as i32
                * self.essence_count(&def.name);
            let threshold = def.values.first().copied().unwrap_or(1.0) as i32;
            rules.push((target, payout, Some(id), threshold.max(1)));
        }
        rules
    }

    /// Exact active consumers at the current decision point. This does not
    /// predict future toggles, additions, RNG, or essence expiry before a spin.
    pub fn pre_spin_symbol_observation(&self, type_id: usize) -> serde_json::Value {
        let rules = self.pre_spin_consumer_rules();
        self.pre_spin_symbol_observation_with_rules(type_id, &rules,
            self.has_item("egg_carton") && !self.has_fine_print(21), self.has_item("fish_bowl"))
    }

    /// All offers share the same active consumers. Construct this read-only
    /// context once, including for credit-card offers containing 20/30 icons.
    pub fn pre_spin_symbol_observations(&self, type_ids: &[usize]) -> Vec<serde_json::Value> {
        if type_ids.is_empty() { return Vec::new(); }
        let rules = self.pre_spin_consumer_rules();
        let stored_eggs = self.has_item("egg_carton") && !self.has_fine_print(21);
        let stored_goldfish = self.has_item("fish_bowl");
        type_ids.iter().map(|&type_id| self.pre_spin_symbol_observation_with_rules(
            type_id, &rules, stored_eggs, stored_goldfish)).collect()
    }

    fn pre_spin_symbol_observation_with_rules(&self, type_id: usize,
        rules: &[(&str, i32, Option<usize>, i32)], stored_eggs: bool, stored_goldfish: bool,
    ) -> serde_json::Value {
        let def = &self.data.symbols[type_id];
        let mut consumer_count = 0usize;
        let mut cash_per_symbol = 0;
        for &(target, payout, _, _) in rules {
            let matches = if target == "suit" { def.groups.iter().any(|group| group == "suit") }
                else { def.name == target };
            if matches { consumer_count += 1; cash_per_symbol += payout; }
        }
        serde_json::json!({"removed": consumer_count > 0,
            "cash_per_symbol": cash_per_symbol, "consumer_count": consumer_count,
            "stored_as_egg": def.name == "egg" && stored_eggs,
            "stored_as_goldfish": def.name == "goldfish" && stored_goldfish})
    }

    fn consume_symbols_pre_spin(&mut self) {
        let rules = self.pre_spin_consumer_rules();
        if rules.is_empty() { return; }
        let matches = |def: &crate::data::Def, target: &str| {
            if target == "suit" { def.groups.iter().any(|g| g == "suit") }
            else { def.name == target }
        };
        let mut counts = Vec::new();
        for &(target, payout, essence, threshold) in &rules {
            let count = self.deck.iter().filter(|s| matches(&self.data.symbols[s.type_id as usize],target)).count() as i32;
            counts.push((count, payout, essence, threshold));
        }
        let egg_count = self.deck.iter().filter(|s| self.data.symbols[s.type_id as usize].name == "egg").count() as i32;
        let fish_count = self.deck.iter().filter(|s| self.data.symbols[s.type_id as usize].name == "goldfish").count() as i32;
        if self.has_item("egg_carton") && !self.has_fine_print(21) {
            self.stored_eggs += egg_count;
        }
        if self.has_item("fish_bowl") { self.stored_goldfish += fish_count; }
        let removed = retain_deck(&mut self.deck, self.data, &mut self.removed_history,
            |def| !rules.iter().any(|(target,_,_,_)| matches(def,target)));
        self.board.remove_deck_indices(&removed);
        for (count, payout, essence, threshold) in counts {
            self.pre_spin_income += count * payout;
            if let Some(id) = essence.filter(|_| count > 0) {
                *self.essence_saved.entry(id).or_insert(0) += count;
                if self.essence_saved[&id] >= threshold { self.try_destroy_essence(id); }
            }
        }
    }

    /// Oil can: after a five-spin charge it re-deals the most valuable reel and
    /// doubles that column's value for the spin.
    fn apply_oil_can(&mut self) {
        let oil_cans: Vec<usize> = self
            .items_held
            .iter()
            .copied()
            .filter(|id| self.data.items[*id].name == "oil_can")
            .collect();
        if oil_cans.is_empty() {
            return;
        }
        let def = &self.data.items[oil_cans[0]];
        let threshold = def.values.first().copied().unwrap_or(5.0) as i32;
        let multiplier = def.values.get(1).copied().unwrap_or(2.0);
        let copies = oil_cans.len() as i32;
        let saved = self.item_saved.entry(oil_cans[0]).or_insert(0);
        *saved += copies;
        if *saved < threshold.max(1) {
            return;
        }
        *saved -= threshold;
        let saved_value = *saved;
        self.item_saved.insert(oil_cans[0], saved_value);
        if self.manual_decisions {
            if let Some(pos) = self.manual_oil_can.iter().position(|(ess, _)| !*ess) {
                if let (_, Some(col)) = self.manual_oil_can.remove(pos) {
                    if col < BOARD_COLS {
                        let mut oil_rng = self.rng.oil_can();
                        self.board.respin_column(col, &mut oil_rng);
                        self.spin_column_mult[col] *= multiplier;
                    }
                }
            }
        } else {
            self.respin_best_column(multiplier);
        }
    }

    fn respin_best_column(&mut self, multiplier: f64) {
        let mut best_column = 0usize;
        let mut best_value = i64::MIN;
        for x in 0..BOARD_COLS {
            let mut total = 0i64;
            for y in 0..BOARD_ROWS {
                if let Some(index) = self.board.slots[y * BOARD_COLS + x] {
                    if index < self.deck.len() {
                        total += self.deck[index].current_value(self.data) as i64;
                    }
                }
            }
            if total > best_value {
                best_value = total;
                best_column = x;
            }
        }
        let mut keep: Vec<usize> = Vec::new();
        for x in 0..BOARD_COLS {
            if x == best_column {
                continue;
            }
            for y in 0..BOARD_ROWS {
                if let Some(index) = self.board.slots[y * BOARD_COLS + x] {
                    keep.push(index);
                }
            }
        }
        let mut pool: Vec<usize> = (0..self.deck.len())
            .filter(|index| !keep.contains(index))
            .collect();
        self.rng.oil_can().shuffle(&mut pool);
        for y in 0..BOARD_ROWS {
            self.board.slots[y * BOARD_COLS + best_column] = pool.get(y).copied();
        }
        self.spin_column_mult[best_column] = multiplier;
    }

    fn apply_oil_can_essence(&mut self) {
        let Some(essence_id) = self
            .data
            .essence_index
            .get("oil_can_essence")
            .copied()
            .filter(|id| self.essences_held.contains(id))
        else {
            return;
        };
        let (need, multiplier) = {
            let def = &self.data.essences[essence_id];
            (
                def.values.first().copied().unwrap_or(7.0) as i32,
                def.values.get(1).copied().unwrap_or(2.0),
            )
        };
        if self.manual_decisions {
            if let Some(pos) = self.manual_oil_can.iter().position(|(ess, _)| *ess) {
                if let (_, Some(col)) = self.manual_oil_can.remove(pos) {
                    if col < BOARD_COLS {
                        let mut oil_rng = self.rng.oil_can();
                        self.board.respin_column(col, &mut oil_rng);
                        self.spin_column_mult[col] *= multiplier;
                    }
                    let saved = self.essence_saved.entry(essence_id).or_insert(0);
                    *saved += 1;
                    if *saved >= need.max(1) {
                        self.try_destroy_essence(essence_id);
                    }
                }
            }
        } else {
            self.respin_best_column(multiplier);
            let saved = self.essence_saved.entry(essence_id).or_insert(0);
            *saved += 1;
            if *saved >= need.max(1) {
                self.try_destroy_essence(essence_id);
            }
        }
    }

    /// Swapping device: greedy one swap per copy, moving a bonus receiver next
    /// to its dog/bee/omelette source when that raises the adjacency total.
    fn apply_swapping_device(&mut self) {
        let copies = self
            .items_held
            .iter()
            .filter(|id| self.data.items[**id].name == "swapping_device")
            .count();
        if copies == 0 {
            return;
        }
        let mut current = self.adjacency_source_score();
        for _ in 0..copies.min(3) {
            let occupied: Vec<usize> = (0..BOARD_SLOTS)
                .filter(|slot| self.board.slots[*slot].is_some())
                .collect();
            let mut best: Option<(i32, usize, usize)> = None;
            for i in 0..occupied.len() {
                for j in (i + 1)..occupied.len() {
                    let a = occupied[i];
                    let b = occupied[j];
                    self.board.slots.swap(a, b);
                    let score = self.adjacency_source_score();
                    self.board.slots.swap(a, b);
                    if score > current
                        && best.map_or(true, |(best_score, _, _)| score > best_score)
                    {
                        best = Some((score, a, b));
                    }
                }
            }
            match best {
                Some((score, a, b)) => {
                    self.board.slots.swap(a, b);
                    current = score;
                }
                None => break,
            }
        }
    }

    fn adjacency_source_score(&self) -> i32 {
        let dog_bonus = self
            .data
            .symbol_id("dog")
            .and_then(|id| self.data.symbols[id].values.first().copied())
            .unwrap_or(2.0) as i32;
        let bee_bonus = self
            .data
            .symbol_id("bee")
            .and_then(|id| self.data.symbols[id].values.get(1).copied())
            .unwrap_or(1.0) as i32;
        let omelette_bonus = self
            .data
            .symbol_id("omelette")
            .and_then(|id| self.data.symbols[id].values.first().copied())
            .unwrap_or(2.0) as i32;
        let sources = [
            (self.data.symbol_id("dog"), "doglikes", dog_bonus),
            (self.data.symbol_id("bee"), "beelikes", bee_bonus),
            (self.data.symbol_id("omelette"), "omelettestuff", omelette_bonus),
        ];
        let mut score = 0;
        for slot in 0..BOARD_SLOTS {
            let Some(index) = self.board.slots[slot] else {
                continue;
            };
            let def = &self.data.symbols[self.deck[index].type_id as usize];
            let x = (slot % BOARD_COLS) as i32;
            let y = (slot / BOARD_COLS) as i32;
            for (source, group, amount) in sources {
                let Some(source) = source else {
                    continue;
                };
                if !def.groups.iter().any(|held| held == group) {
                    continue;
                }
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = x + dx;
                        let ny = y + dy;
                        if nx < 0
                            || nx >= BOARD_COLS as i32
                            || ny < 0
                            || ny >= BOARD_ROWS as i32
                        {
                            continue;
                        }
                        if let Some(neighbor) =
                            self.board.slots[ny as usize * BOARD_COLS + nx as usize]
                        {
                            if self.deck[neighbor].type_id as usize == source {
                                score += amount;
                            }
                        }
                    }
                }
            }
        }
        score
    }

    /// Wildcards (the wildcard symbol, copycat cats and suits next to a card
    /// shark) replace their base value with the highest coin value among direct
    /// non-wildcarded neighbours on the displayed board before multipliers apply.
    fn adjacent_slots(&self, x: usize, y: usize) -> Vec<usize> {
        let self_slot = y * BOARD_COLS + x;
        if self.spin_all_adjacent
            || (self.spin_corner_adjacent
                && (x == 0 || x == BOARD_COLS - 1)
                && (y == 0 || y == BOARD_ROWS - 1))
        {
            return (0..BOARD_SLOTS).filter(|&slot| slot != self_slot).collect();
        }
        let mut result = Vec::with_capacity(8);
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                if dx == 0 && self.has_fine_print(22) {
                    continue;
                }
                let nx = x as i32 + dx;
                let ny = y as i32 + dy;
                if nx < 0
                    || ny < 0
                    || nx >= BOARD_COLS as i32
                    || ny >= BOARD_ROWS as i32
                {
                    continue;
                }
                let slot = ny as usize * BOARD_COLS + nx as usize;
                if !result.contains(&slot) {
                    result.push(slot);
                }
            }
        }
        if self.spin_corner_adjacent {
            for (cx, cy) in [
                (0usize, 0usize),
                (0, BOARD_ROWS - 1),
                (BOARD_COLS - 1, 0),
                (BOARD_COLS - 1, BOARD_ROWS - 1),
            ] {
                let slot = cy * BOARD_COLS + cx;
                if slot != self_slot && !result.contains(&slot) {
                    result.push(slot);
                }
            }
        }
        result
    }

    fn apply_wildcard_values(
        &self,
        entries: &[(usize, usize, usize)],
        exits: &[SymbolExit],
        mult: &[f64],
        spin_bonus: &mut [i32],
        prev_form_income: &[i32],
        empty_slot_bonus: &[i32; BOARD_SLOTS],
    ) -> ([Option<i32>; BOARD_SLOTS], [bool; BOARD_SLOTS]) {
        let mut wildcard_deltas = [None; BOARD_SLOTS];
        let mut shark_suit_slots = [false; BOARD_SLOTS];
        let mut wildcarded = vec![false; self.deck.len()];
        for (index, _, _) in entries.iter().copied() {
            if exits[index].is_gone() {
                continue;
            }
            let name = self.data.symbols[self.deck[index].type_id as usize]
                .name
                .as_str();
            wildcarded[index] = name == "wildcard"
                || (name == "cat" && (self.has_item("copycat") || self.copycat_active));
        }
        for (shark, x, y) in entries.iter().copied() {
            if self.data.symbols[self.deck[shark].type_id as usize].name != "card_shark" {
                continue;
            }
            for n in self.neighbor_indexes(x, y, shark) {
                if !exits[n].is_gone() && self.has_group(self.deck[n].type_id as usize, "suit") {
                    wildcarded[n] = true;
                    if let Some(nslot) = self.board_slot_of(n) {
                        shark_suit_slots[nslot] = true;
                    }
                }
            }
        }
        if !wildcarded.iter().any(|flag| *flag) {
            return (wildcard_deltas, shark_suit_slots);
        }
        let mut coin_values = vec![0i32; self.deck.len()];
        for (index, x, _) in entries.iter().copied() {
            let (sum, multiplier) = self.spin_coin_components(index, x, spin_bonus, mult);
            coin_values[index] = spawned_value(sum, multiplier)
                + prev_form_income.get(index).copied().unwrap_or(0);
        }
        for (index, x, y) in entries.iter().copied() {
            if !wildcarded[index] {
                continue;
            }
            let mut best = 0i32;
            for nslot in self.adjacent_slots(x, y) {
                let slot_val = match self.board.slots[nslot] {
                    Some(n) if wildcarded[n] => continue,
                    Some(n) => coin_values[n] + empty_slot_bonus[nslot],
                    None => empty_slot_bonus[nslot],
                };
                best = best.max(slot_val);
            }
            let base = self.data.symbols[self.deck[index].type_id as usize].base_value;
            let delta = best - base;
            spin_bonus[index] += delta;
            wildcard_deltas[y * BOARD_COLS + x] = Some(delta);
        }
        (wildcard_deltas, shark_suit_slots)
    }

    fn quigley_dog_prev_value(&self, index: usize, x: usize, y: usize) -> i32 {
        let dog_tid = self.deck[index].type_id as usize;
        let dog_def = &self.data.symbols[dog_tid];
        let dog_bonus_amt = dog_def.values.first().copied().unwrap_or(2.0) as i32;
        let beastmaster_factor = self
            .data
            .symbol_id("beastmaster")
            .and_then(|id| self.data.symbols[id].values.first().copied())
            .unwrap_or(2.0);
        let comedian_factor = self
            .data
            .symbol_id("comedian")
            .and_then(|id| self.data.symbols[id].values.first().copied())
            .unwrap_or(3.0);
        let dog_neighbors = self.neighbor_indexes(x, y, index);
        let has_doglikes = dog_neighbors
            .iter()
            .any(|&n| self.has_group(self.deck[n].type_id as usize, "doglikes"));
        let beastmasters = dog_neighbors
            .iter()
            .filter(|&n| self.data.symbols[self.deck[*n].type_id as usize].name == "beastmaster")
            .count() as i32;
        let comedians = dog_neighbors
            .iter()
            .filter(|&n| self.data.symbols[self.deck[*n].type_id as usize].name == "comedian")
            .count() as i32;
        let dog_base_perm =
            dog_def.base_value + self.deck[index].bonus + self.permanent_bonus_for(dog_def);
        let fp16_pen = if self.has_fine_print(16) && dog_base_perm < 0 {
            self.fp_value(16, 0) as i32
        } else {
            0
        };
        let dog_sum = dog_base_perm + if has_doglikes { dog_bonus_amt } else { 0 } - fp16_pen;
        let dog_mult = self.deck[index].effective_multiplier()
            * self.permanent_mult_for(dog_def)
            * self.spin_column_mult[x]
            * if beastmasters > 0 { beastmaster_factor.powi(beastmasters) } else { 1.0 }
            * if comedians > 0 { comedian_factor.powi(comedians) } else { 1.0 };
        spawned_value(dog_sum, dog_mult)
    }

    fn has_destroyed_cond_effect_on(&self, index: usize, x: usize, y: usize) -> bool {
        let type_id = self.deck[index].type_id as usize;
        let sym_name = self.data.symbols[type_id].name.as_str();
        if matches!(
            sym_name,
            "ore" | "big_ore" | "thief" | "lockbox" | "treasure_chest" | "safe" | "mega_chest"
                | "pinata" | "lucky_capsule" | "moon" | "tomb" | "urn" | "big_urn" | "hustler"
                | "buffing_powder" | "rarity_capsule" | "item_capsule" | "banana"
                | "void_creature" | "void_stone" | "void_fruit" | "golem" | "coconut"
                | "matryoshka_doll_1" | "matryoshka_doll_2" | "matryoshka_doll_3"
                | "matryoshka_doll_4" | "reroll_capsule" | "removal_capsule"
                | "tedium_capsule" | "target" | "billionaire" | "frozen_fossil" | "present"
                | "essence_capsule" | "comedian" | "time_capsule" | "peach" | "wine" | "beer"
                | "gambler"
        ) {
            return true;
        }
        if self.has_item("void_portal")
            || self.has_item("compost_heap")
            || (self.has_item("void_party") && self.has_group(type_id, "void"))
            || ((self.has_item("mobius_strip")
                || self.has_item("looting_glove")
                || self.has_spin_essence("looting_glove_essence"))
                && self.has_group(type_id, "box"))
            || (self.has_item("wanted_poster") && self.has_group(type_id, "thief"))
            || ((self.has_item("frying_pan") || self.has_spin_essence("frying_pan_essence"))
                && self.has_group(type_id, "egg"))
            || (self.has_item("mining_pick") && self.has_group(type_id, "minerlikes"))
            || (self.has_item("shrine") && self.has_group(type_id, "organism"))
        {
            return true;
        }
        self.neighbor_indexes(x, y, index).iter().any(|&n| {
            match self.data.symbols[self.deck[n].type_id as usize].name.as_str() {
                "archaeologist" | "bear" | "bounty_hunter" | "cat"
                | "dame" | "dwarf" | "general_zaroff" | "goldfish" | "hooligan" | "miner"
                | "monkey" | "mouse" | "mrs_fruit" | "pirate" | "robin_hood" | "toddler" => {
                    true
                }
                "magic_key" => self.has_group(type_id, "chest"),
                _ => false,
            }
        })
    }

    fn tick_items(&mut self) -> Vec<usize> {
        for item_id in self.items_held.clone() {
            let (name, threshold) = {
                let def = &self.data.items[item_id];
                (
                    def.name.clone(),
                    def.values.first().copied().unwrap_or(0.0) as i32,
                )
            };
            match name.as_str() {
                "sunglasses" => {
                    let need = self.data.items[item_id]
                        .values
                        .get(1)
                        .copied()
                        .unwrap_or(3.0) as i32;
                    if self.removal_tokens >= need {
                        self.removal_tokens += threshold;
                    }
                    continue;
                }
                "dishwasher" => {
                    let need = self.data.items[item_id]
                        .values
                        .get(1)
                        .copied()
                        .unwrap_or(12.0)
                        .max(1.0) as i32;
                    let charge = self.item_saved.entry(item_id).or_insert(0);
                    *charge += 1;
                    if *charge >= need {
                        *charge = 0;
                        self.essence_tokens += threshold.max(1);
                    }
                    continue;
                }
                "frozen_pizza" => {
                    let charge = self.item_saved.entry(item_id).or_insert(0);
                    *charge += 1;
                    if *charge >= threshold.max(1) {
                        *charge = 0;
                        self.pending_extra_symbol_offers += 1;
                    }
                    continue;
                }
                "recycling" => {
                    self.reroll_tokens += threshold.max(1);
                    continue;
                }
                _ => {}
            }
            match name.as_str() {
                "treasure_map" | "blue_suits" | "red_suits" => {
                    // These charge up, then remain available for manual use.
                    let age = self.item_ages.entry(item_id).or_insert(0);
                    *age = (*age + 1).min(threshold.max(1));
                    continue;
                }
                "cardboard_box" => {
                    let threshold = self.data.items[item_id]
                        .values
                        .get(1)
                        .copied()
                        .unwrap_or(10.0)
                        .max(1.0) as i32;
                    let age = self.item_ages.entry(item_id).or_insert(0);
                    *age += 1;
                    if *age >= threshold {
                        *age = 0;
                        let tokens = self.data.items[item_id]
                            .values
                            .first()
                            .copied()
                            .unwrap_or(1.0) as i32;
                        self.removal_tokens += tokens;
                    }
                    continue;
                }
                _ => continue,
            };
        }
        Vec::new()
    }

    pub fn spin(&mut self) -> SpinOutcome {
        if self.phase != Phase::Ready {
            return SpinOutcome::default();
        }
        if self.rent_pending {
            self.rent_pending = false;
            let paid = self.coins >= self.rent_due();
            if paid { self.pay_rent(); }
            else { self.phase = Phase::Done; self.failure_reason = Some("unpaid_rent"); }
            return SpinOutcome { coins: self.coins, spins_left: self.spins_left,
                occupied: self.board.occupied(), rent_paid: paid, ..SpinOutcome::default() };
        }
        if self.coins >= 1_000_000_000 && self.has_essence("guillotine_essence") {
            self.phase = Phase::Done;
            return SpinOutcome::default();
        }
        // A zero balance receives a coin; a negative balance ends the run.
        // Deduct the spin cost before any income or other spin effects.
        if self.coins < 0 {
            self.phase = Phase::Done;
            self.failure_reason = Some("out_of_money");
            return SpinOutcome { coins: self.coins, spins_left: self.spins_left, ..SpinOutcome::default() };
        }
        if self.coins == 0 { self.coins = 1; }
        self.toggled_this_spin.clear();
        if !self.manual_decisions && !self.boss_fight
            && self.spins_left == 2
            && self.has_essence("comfy_pillow_essence")
            && self.coins >= self.rent_due()
        {
            let occupied = self.board.occupied();
            if let Some(essence_id) = self
                .data
                .essence_index
                .get("comfy_pillow_essence")
                .copied()
            {
                self.try_destroy_essence(essence_id);
            }
            {
                self.spins_left = 0;
                self.item_offer_floor = Some((Rarity::VeryRare, 1));
                self.last_income = 0;
                self.pay_rent();
                return SpinOutcome {
                    income: 0,
                    coins: self.coins,
                    occupied,
                    spins_left: self.spins_left,
                    rent_paid: true,
                };
            }
        }
        if !self.manual_decisions && !self.boss_fight && self.spins_left == 1 && self.has_item("comfy_pillow") {
            let count = self
                .items_held
                .iter()
                .find(|id| self.data.items[**id].name == "comfy_pillow")
                .map(|id| {
                    self.data.items[*id]
                        .values
                        .get(1)
                        .copied()
                        .unwrap_or(1.0) as usize
                })
                .unwrap_or(1)
                .max(1);
            if self.coins >= self.rent_due() {
                let occupied = self.board.occupied();
                self.spins_left = 0;
                self.item_offer_floor = Some((Rarity::Rare, count));
                self.last_income = 0;
                self.pay_rent();
                return SpinOutcome {
                    income: 0,
                    coins: self.coins,
                    occupied,
                    spins_left: self.spins_left,
                    rent_paid: true,
                };
            }
        }
        self.coins -= 1;
        // The reference seeds this spin's streams before adding the periodic
        // floor-20 Dud. Its placement must advance this spin's reel stream,
        // including the draws used by subsequent newborn placement.
        self.rng.begin_spin(self.total_spins + 1);
        self.board.flush_deferred();
        self.add_dud_if_due();
        self.consume_symbols_pre_spin();
        self.spin_column_mult = [1.0; BOARD_COLS];
        self.board.prune_invalid(self.deck.len());
        self.rng.effect().begin_log();
        let mut reel_shuffle = self.rng.reel_shuffle();
        self.board.deal_current_reels(&self.deck, &mut reel_shuffle, self.data);
        self.apply_oil_can();
        self.apply_oil_can_essence();
        self.manual_swap_essence_slots = None;
        if self.manual_decisions {
            let swaps = std::mem::take(&mut self.manual_swaps);
            for (is_essence, slot_a, slot_b) in swaps {
                self.board.swap_slots(slot_a, slot_b);
                if is_essence {
                    self.manual_swap_essence_slots = Some((slot_a, slot_b));
                }
            }
            self.manual_oil_can.clear();
        } else {
            self.apply_swapping_device();
        }
        let frozen_pizza_before: Option<(usize, i32, i32)> = self
            .data
            .item_index
            .get("frozen_pizza")
            .copied()
            .and_then(|id| {
                let copies = self.items_held.iter().filter(|&&held| held == id).count() as i32;
                if copies > 0 {
                    Some((id, self.item_saved.get(&id).copied().unwrap_or(0), copies))
                } else {
                    None
                }
            });
        let extra_offers_before = self.pending_extra_symbol_offers;
        let occupied = self.board.occupied();
        let income = self.resolve_spin_effects();
        self.last_income = income;
        for (slot, index) in self.board.slots.iter().enumerate() {
            self.last_board[slot] = index
                .and_then(|index| self.deck.get(index))
                .map(|symbol| symbol.type_id as i16)
                .unwrap_or(-1);
        }
        self.coins += income;
        self.spins_left -= 1;
        self.total_spins += 1;

        if self.boss_fight {
            // Real boss damage is the spin's coin income; fine prints come
            // from that damage, not from rent payments.
            self.apply_boss_damage(income.min(self.boss_hp));
            self.boss_hp = (self.boss_hp - income).max(0);
            if self.boss_hp == 0 {
                self.boss_fight = false;
                self.phase = Phase::Done;
                self.won = true;
                return SpinOutcome {
                    income,
                    coins: self.coins,
                    occupied,
                    spins_left: self.spins_left,
                    rent_paid: false,
                };
            }
        }

        let mut rent_paid = false;
        if self.spins_left <= 0 && self.has_essence("coffee_essence") {
            let id = self.data.essence_index["coffee_essence"];
            self.spins_left += self.data.essences[id].values.first().copied().unwrap_or(2.0) as i32;
            self.total_spins += 1;
            self.try_destroy_essence(id);
        }
        if self.spins_left <= 0 {
            if self.coins < self.rent_due() {
                self.cash_out_savings();
            }
            if self.coins >= self.rent_due() {
                self.pay_rent();
                rent_paid = true;
            } else if self.manual_decisions && self.management_stacks().iter().any(|(essence,id,_,_)| {
                !essence && matches!(self.data.items[*id].name.as_str(), "piggy_bank" | "swear_jar" | "devils_deal" | "coffee")
            }) {
                // Pause before declaring bankruptcy. Action 0 now confirms
                // the rent check; item actions can first change its outcome.
                self.rent_pending = true;
                self.phase = Phase::Ready;
            } else if let Some(position) = self
                .items_held
                .iter()
                .position(|id| self.data.items[*id].name == "devils_deal")
            {
                let id = self.items_held.remove(position);
                let count = self.data.items[id].values.first().copied().unwrap_or(6.0) as i32;
                // Each Dud starts a fresh 33-displayed-spin countdown.
                self.add_symbols("dud", count);
                self.item_saved.retain(|id, _| self.items_held.contains(id) || self.disabled_items.contains(id));
                self.pay_rent_waived();
                rent_paid = true;
            } else if let Some(position) = self
                .items_held
                .iter()
                .position(|id| self.data.items[*id].name == "coffee")
            {
                // Coffee buys exactly one more spin before the next rent check.
                self.items_held.remove(position);
                self.item_saved.retain(|id, _| self.items_held.contains(id) || self.disabled_items.contains(id));
                self.spins_left += 1;
            } else {
                self.phase = Phase::Done;
                self.failure_reason = Some("unpaid_rent");
            }
        } else if self.force_skip_reward {
            self.force_skip_reward = false;
            self.phase = Phase::Ready;
        } else {
            // `Pop-up.0.gd:3610-3612, 3656-3671`: when boss fine prints are queued
            // (`emails.size() == 2`), `frozen_pizza` does not fire or reset its charge.
            if !self.pending_fine_prints.is_empty() {
                if let Some((pizza_id, prev_charge, copies)) = frozen_pizza_before {
                    let triggered = self.pending_extra_symbol_offers - extra_offers_before;
                    if triggered > 0 {
                        self.pending_extra_symbol_offers -= triggered;
                        self.item_saved.insert(pizza_id, prev_charge + copies);
                    }
                }
            }
            self.queue_extra_symbol_offers();
            if !self.pending_bonus_symbols.is_empty() {
                self.pending_bonus_symbols.insert(0, BonusOffer::Any);
                self.next_offer_phase(FollowUp::Ready);
            } else {
                let offer = self.roll_spin_reward();
                self.phase = Phase::SpinReward { offer };
            }
        }
        if self.phase == Phase::Ready && !self.rent_pending { self.activate_pending_fine_prints(); }
        SpinOutcome {
            income,
            coins: self.coins,
            occupied,
            spins_left: self.spins_left,
            rent_paid,
        }
    }

    /// Advances essence charge counters and resolves their one-shot payouts.
    /// Essences are free pickups offered at rent from payment four onward.
    fn tick_essences(&mut self, entries: &[(usize, usize, usize)], destroyed_count: i32, spin_bonus: &[i32]) -> i32 {
        let mut counts = Vec::<(usize,i32)>::new();
        for &id in &self.essences_held {
            if let Some((_,n)) = counts.iter_mut().find(|(held,_)| *held == id) { *n += 1; }
            else { counts.push((id,1)); }
        }
        let mut payout = 0;
        let mut spent = Vec::new();
        for (id,copies) in counts {
            let def = &self.data.essences[id];
            let name = def.name.clone();
            let v0 = def.values.first().copied().unwrap_or(0.0) as i32;
            let v1 = def.values.get(1).copied().unwrap_or(0.0) as i32;
            let v2 = def.values.get(2).copied().unwrap_or(0.0) as i32;
            let (increment,threshold) = match name.as_str() {
                "black_pepper_essence" => {
                    if destroyed_count > 0 { payout += v0 * destroyed_count * copies; spent.push(id); }
                    continue;
                }
                "recycling_essence" => { self.reroll_tokens += v1 * copies; spent.push(id); continue; }
                "piggy_bank_essence" => { payout -= v0 * copies; (copies,v1) }
                "checkered_flag_essence" => {
                    let n = entries.iter().filter(|(index,_,_)| {
                        let def = &self.data.symbols[self.deck[*index].type_id as usize];
                        (self.has_group(self.deck[*index].type_id as usize,"slow") || def.name == "robin_hood")
                            && self.deck[*index].current_value(self.data) + spin_bonus.get(*index).copied().unwrap_or(0) > 0
                    }).count() as i32;
                    (n,v0)
                }
                "lockpick_essence" | "happy_hour_essence" | "time_machine_essence" | "lucky_dice_essence" => (0,v0),
                "horseshoe_essence" | "pool_ball_essence" | "bowling_ball_essence" | "four_leaf_clover_essence" => {
                    payout += v1 * copies; (copies,v0)
                }
                "booster_pack_essence" | "golden_carrot_essence" | "lucky_carrot_essence" => (copies,v1),
                "cardboard_box_essence" | "dishwasher_essence" | "treasure_map_essence" |
                "lucky_seven_essence" | "telescope_essence" | "protractor_essence" => (copies,v0),
                // All remaining essences charge on a particular action or
                // event. They must never expire merely because spins pass.
                _ => continue,
            };
            *self.essence_saved.entry(id).or_insert(0) += increment;
            if self.essence_saved[&id] < threshold.max(1) { continue; }
            spent.push(id);
            match name.as_str() {
                "piggy_bank_essence" => payout += v2 * copies,
                "dishwasher_essence" => self.essence_tokens += v1 * copies,
                "cardboard_box_essence" => self.removal_tokens += v1 * copies,
                "booster_pack_essence" => {
                    for _ in 0..v2 * copies { self.pending_bonus_symbols.push(BonusOffer::Rarity(Rarity::VeryRare)); }
                    for _ in 0..v0 * copies { self.pending_bonus_symbols.push(BonusOffer::Rarity(Rarity::Uncommon)); }
                }
                "golden_carrot_essence" | "lucky_carrot_essence" => {
                    for _ in 0..v0 * copies { self.symbol_forced_queue.push((Rarity::VeryRare,true)); }
                }
                "treasure_map_essence" => {
                    for name in ["key","mega_chest"] {
                        if let Some(type_id) = self.data.symbol_id(name) {
                            self.queued_spin_symbols.push(type_id);
                        }
                    }
                }
                "lucky_seven_essence" => { self.chemical_seven_common = true; self.refresh_symbol_pools(); }
                "happy_hour_essence" => self.multiply_permanent_group("booze",def.values[1].powi(copies)),
                _ => {}
            }
        }
        for id in spent { self.try_destroy_essence(id); }
        payout
    }

    /// Essences that consume themselves once enough matching symbols are shown
    /// and permanently buff every symbol of that kind.
    fn tick_trigger_essences(&mut self, entries: &[(usize, usize, usize)]) {
        if self.essences_held.is_empty() {
            return;
        }
        let mut name_counts: HashMap<&str, i32> = HashMap::new();
        let mut group_counts: HashMap<&str, i32> = HashMap::new();
        for (index, _, _) in entries {
            let def = &self.data.symbols[self.deck[*index].type_id as usize];
            *name_counts.entry(def.name.as_str()).or_default() += 1;
            for group in &def.groups {
                *group_counts.entry(group.as_str()).or_default() += 1;
            }
        }
        let name_count = |name: &str| name_counts.get(name).copied().unwrap_or(0);
        let group_count = |group: &str| group_counts.get(group).copied().unwrap_or(0);
        // Preserve acquisition order: randomized HashMap iteration must not
        // change effect ordering or consume the seeded RNG in another order.
        let mut counts = Vec::<(usize, i32)>::new();
        for &id in &self.essences_held {
            if let Some((_, copies)) = counts.iter_mut().find(|(held, _)| *held == id) {
                *copies += 1;
            } else {
                counts.push((id, 1));
            }
        }
        let mut fired: Vec<(usize, String, i32, f64)> = Vec::new();
        for (essence_id, copies) in counts {
            if self.spin_essence_triggers.contains(&essence_id) { continue; }
            let def = &self.data.essences[essence_id];
            let name = def.name.clone();
            let v0 = def.values.first().copied().unwrap_or(0.0) as i32;
            let v1 = def.values.get(1).copied().unwrap_or(1.0);
            let reached = match name.as_str() {
                "nori_the_rabbit_essence" => {
                    name_count("rabbit") + name_count("rabbit_fluff") >= v0
                }
                "lucky_cat_essence" | "black_cat_essence" => name_count("cat") >= v0,
                "ritual_candle_essence" => group_count("fossillikes") >= v0,
                "holy_water_essence" => group_count("hex") >= v0,
                "anthropology_degree_essence" => group_count("human") >= v0,
                "blue_suits_essence" => name_count("clubs") + name_count("spades") >= v0,
                "red_suits_essence" => name_count("hearts") + name_count("diamonds") >= v0,
                "triple_coins_essence" => name_count("coin") >= v0,
                "birdhouse_essence" => self.has_matching_clump(entries, &[], Some("bird"), v0 as usize),
                "undertaker_essence" => name_count("spirit") >= v0,
                "kyle_the_kernite_essence" => group_count("kyle") >= v0,
                "ricky_the_banana_essence" => {
                    name_count("banana") + name_count("banana_peel") >= v0
                }
                "quigley_the_wolf_essence" => self.has_matching_clump(entries, &["dog","wolf"], None, v0 as usize),
                "cleaning_rag_essence" => group_count("gem") >= v0,
                "fruit_basket_essence" => group_count("fruit") >= v0,
                "goldilocks_essence" => name_count("bear") >= v0,
                _ => false,
            };
            if reached {
                fired.push((essence_id, name, copies, v1));
            }
        }
        for (essence_id, name, copies, v1) in fired {
            if name == "lucky_cat_essence" {
                self.permanent_rarity_factor *= v1.powi(copies);
                self.try_destroy_essence(essence_id);
                continue;
            }
            let (names, groups): (&[&str], &[&str]) = match name.as_str() {
                "nori_the_rabbit_essence" => (&["rabbit", "rabbit_fluff"], &[]),
                "black_cat_essence" => (&["cat"], &[]),
                "ritual_candle_essence" => (&[], &["fossillikes"]),
                "holy_water_essence" => (&[], &["hex"]),
                "anthropology_degree_essence" => (&[], &["human"]),
                "blue_suits_essence" => (&["clubs", "spades"], &[]),
                "red_suits_essence" => (&["hearts", "diamonds"], &[]),
                "triple_coins_essence" => (&["coin"], &[]),
                "birdhouse_essence" => (&[], &["bird"]),
                "undertaker_essence" => (&["spirit"], &[]),
                "kyle_the_kernite_essence" => (&[], &["kyle"]),
                "ricky_the_banana_essence" => (&["banana", "banana_peel"], &[]),
                "quigley_the_wolf_essence" => (&["wolf"], &[]),
                "cleaning_rag_essence" => (&[], &["gem"]),
                "fruit_basket_essence" => (&[], &["fruit"]),
                "goldilocks_essence" => (&["bear"], &[]),
                _ => (&[], &[]),
            };
            if names.is_empty() && groups.is_empty() {
                continue;
            }
            let multiplier = matches!(
                name.as_str(),
                "nori_the_rabbit_essence"
                    | "black_cat_essence"
                    | "ritual_candle_essence"
                    | "holy_water_essence"
                    | "anthropology_degree_essence"
                    | "cleaning_rag_essence"
                    | "fruit_basket_essence"
            );
            for &name in names {
                if multiplier {
                    self.multiply_permanent_name(name, v1.powi(copies));
                } else {
                    self.add_permanent_name_bonus(name, v1 as i32 * copies);
                }
            }
            for &group in groups {
                if multiplier { self.multiply_permanent_group(group, v1.powi(copies)); }
                else { self.add_permanent_group_bonus(group, v1 as i32 * copies); }
            }
            if name == "holy_water_essence" { self.holy_water_active = true; }
            if name == "quigley_the_wolf_essence" { self.quigley_active = true; }
            self.try_destroy_essence(essence_id);
        }
        self.essence_saved
            .retain(|id, _| self.essences_held.contains(id) || self.disabled_essences.contains(id));
    }

    fn tick_permanent_essences(
        &mut self,
        entries: &[(usize, usize, usize)],
        destroyed: &[bool],
        destroyed_count: i32,
    ) -> i32 {
        if self.essences_held.is_empty() {
            return 0;
        }
        // Preserve acquisition order: randomized HashMap iteration must not
        // change effect ordering or consume the seeded RNG in another order.
        let mut counts = Vec::<(usize, i32)>::new();
        for &id in &self.essences_held {
            if let Some((_, copies)) = counts.iter_mut().find(|(held, _)| *held == id) {
                *copies += 1;
            } else {
                counts.push((id, 1));
            }
        }
        let mut fired: Vec<(usize, String, i32)> = Vec::new();
        for (essence_id, copies) in counts {
            if self.spin_essence_triggers.contains(&essence_id) { continue; }
            let def = &self.data.essences[essence_id];
            let name = def.name.clone();
            let v0 = def.values.first().copied().unwrap_or(0.0) as i32;
            let trigger = match name.as_str() {
                "turtle_and_rabbit_essence" => {
                    self.has_adjacent_pair(entries, "rabbit", "turtle")
                }
                "ninja_and_mouse_essence" => {
                    self.has_adjacent_pair(entries, "ninja", "mouse")
                }
                "rain_cloud_essence" => self.has_adjacent_pair(entries, "rain", "flower"),
                "cursed_katana_essence" => {
                    entries
                        .iter()
                        .filter(|(index, _, _)| {
                            self.data.symbols[self.deck[*index].type_id as usize].name == "ninja"
                        })
                        .count() as i32
                        >= v0
                }
                "fifth_ace_essence" => {
                    entries
                        .iter()
                        .filter(|(index, _, _)| {
                            self.has_group(self.deck[*index].type_id as usize, "suit")
                        })
                        .count() as i32
                        >= v0
                }
                "copycat_essence" => self.has_clump_of(entries, "cat", v0.max(1) as usize),
                "clear_sky_essence" => self.has_adjacent_pair(entries, "sun", "moon"),
                "mining_pick_essence" => self.essence_saved.get(&essence_id).copied().unwrap_or(0) >= v0,
                "mobius_strip_essence" => self.essence_saved.get(&essence_id).copied().unwrap_or(0) >= v0,
                "void_party_essence" => self.essence_saved.get(&essence_id).copied().unwrap_or(0) >= v0,
                "void_portal_essence" => destroyed_count > 0,
                "dark_humor_essence" => self.destroyed_matching(entries, destroyed, Some("comedian"), None),
                "dwarven_anvil_essence" => {
                    self.consumed_by(&["dwarf"],None,Some("anvillikes"))
                }
                "jackolantern_essence" => {
                    self.consumed_by(&["toddler"],Some("candy"),None)
                }
                "maxwell_the_bear_essence" => {
                    self.consumed_by(&["bear"],Some("honey"),None)
                }
                "oswald_the_monkey_essence" => {
                    self.consumed_by(&["monkey"],None,Some("monkeylikes"))
                }
                "wanted_poster_essence" => {
                    self.consumed_by(&["bounty_hunter"],Some("thief"),None)
                }
                "zaroffs_contract_essence" => {
                    self.consumed_by(&["bounty_hunter","general_zaroff"],None,Some("human"))
                }
                "pizza_the_cat_essence" => self.consumed_by(&["cat"],Some("milk"),None),
                "grave_robber_essence" => {
                    self.destroyed_matching(entries, destroyed, None, Some("spiritbox"))
                }
                "shrine_essence" => self.essence_saved.get(&essence_id).copied().unwrap_or(0) >= v0,
                "rusty_gear_essence" => {
                    let mut names: Vec<String> = entries
                        .iter()
                        .map(|(index, _, _)| {
                            self.data.symbols[self.deck[*index].type_id as usize]
                                .name
                                .clone()
                        })
                        .collect();
                    names.sort();
                    names.dedup();
                    names.iter().any(|name| {
                        self.has_clump_of(entries, name.as_str(), v0.max(1) as usize)
                    })
                }
                _ => false,
            };
            if trigger {
                fired.push((essence_id, name, copies));
            }
        }
        let mut payout = 0;
        for (essence_id, name, copies) in fired {
            let values = &self.data.essences[essence_id].values;
            let v0 = values.first().copied().unwrap_or(0.0);
            let v1 = values.get(1).copied().unwrap_or(1.0);
            match name.as_str() {
                "turtle_and_rabbit_essence" => {
                    self.add_permanent_name_bonus("rabbit", v0 as i32 * copies);
                    self.add_permanent_name_bonus("turtle", v0 as i32 * copies);
                }
                "ninja_and_mouse_essence" => {
                    self.add_permanent_name_bonus("ninja", v0 as i32 * copies);
                    self.add_permanent_name_bonus("mouse", v0 as i32 * copies);
                }
                "rain_cloud_essence" => {
                    self.add_permanent_name_bonus("rain", v0 as i32 * copies);
                    self.add_permanent_name_bonus("flower", v0 as i32 * copies);
                }
                "cursed_katana_essence" => {
                    self.add_permanent_name_bonus("ninja", v1 as i32 * copies);
                }
                "fifth_ace_essence" => {
                    self.add_permanent_group_bonus("suit", v1 as i32 * copies);
                }
                "copycat_essence" => {
                    self.copycat_active = true;
                    self.multiply_permanent_name("cat", v1.powi(copies));
                }
                "clear_sky_essence" => {
                    self.clear_sky_active = true;
                    self.multiply_permanent_name("sun", v0.powi(copies));
                    self.multiply_permanent_name("moon", v0.powi(copies));
                }
                "mining_pick_essence" => {
                    payout += v1 as i32 * copies;
                }
                "mobius_strip_essence" => {
                    self.multiply_permanent_group("box", v1.powi(copies));
                }
                "void_party_essence" => {
                    self.multiply_permanent_group("void", v1.powi(copies));
                }
                "void_portal_essence" => {
                    let step = v1.max(1.0) as i32;
                    payout += (self.destroyed_history.len() as i32 / step) * v0 as i32 * copies;
                }
                "dark_humor_essence" => {
                    self.add_permanent_group_bonus("funny", v0 as i32 * copies);
                }
                "dwarven_anvil_essence" => {
                    self.multiply_permanent_name("dwarf", v0.powi(copies));
                }
                "jackolantern_essence" => {
                    self.multiply_permanent_group("halloween", v0.powi(copies));
                }
                "maxwell_the_bear_essence" => {
                    self.multiply_permanent_name("bear", v0.powi(copies));
                }
                "oswald_the_monkey_essence" => {
                    self.multiply_permanent_name("monkey", v0.powi(copies));
                }
                "wanted_poster_essence" => {
                    self.multiply_permanent_name("bounty_hunter", v0.powi(copies));
                }
                "pizza_the_cat_essence" => self.multiply_permanent_name("cat",v0.powi(copies)),
                "zaroffs_contract_essence" => {
                    payout += v0 as i32 * copies;
                }
                "grave_robber_essence" => {
                    self.grave_robber_mult = self
                        .grave_robber_mult
                        .saturating_mul((v0 as i32).pow(copies as u32));
                }
                "shrine_essence" => {
                    self.shrine_active = true;
                }
                "rusty_gear_essence" => {
                    let threshold = v0.max(1.0) as usize;
                    let factor = v1.powi(copies);
                    for index in self.clumped_members_of(entries, threshold, None) {
                        self.deck[index].perm_mult *= factor;
                    }
                }
                _ => {}
            }
            self.try_destroy_essence(essence_id);
        }
        payout
    }

    pub fn has_fine_print(&self, number: u32) -> bool {
        self.fine_prints.contains(&number)
    }

    /// The original interface groups copies of a type into one item stack.
    pub fn management_stacks(&self) -> Vec<(bool, usize, bool, usize)> {
        let mut stacks = BTreeMap::<(bool, usize), (bool, usize)>::new();
        for (essence, disabled, inventory) in [
            (false, false, &self.items_held), (false, true, &self.disabled_items),
            (true, false, &self.essences_held), (true, true, &self.disabled_essences),
        ] {
            for &id in inventory {
                let entry = stacks.entry((essence, id)).or_insert((disabled, 0));
                entry.1 += 1;
            }
        }
        stacks.into_iter().map(|((essence, id), (disabled, count))| (essence, id, disabled, count)).collect()
    }

    pub fn can_toggle_managed(&self, essence: bool, id: usize) -> bool {
        if self.phase != Phase::Ready || self.has_fine_print(31) || self.toggled_this_spin.contains(&(essence, id)) {
            return false;
        }
        let (defs, active, inactive) = if essence {
            (&self.data.essences, &self.essences_held, &self.disabled_essences)
        } else {
            (&self.data.items, &self.items_held, &self.disabled_items)
        };
        let Some(def) = defs.get(id) else { return false; };
        if matches!(def.name.as_str(), "popsicle" | "popsicle_essence" | "frozen_pizza_essence") {
            return false;
        }
        active.contains(&id) || inactive.contains(&id)
    }

    pub fn toggle_managed(&mut self, essence: bool, id: usize) -> bool {
        if !self.can_toggle_managed(essence, id) { return false; }
        let (active, inactive) = if essence {
            (&mut self.essences_held, &mut self.disabled_essences)
        } else {
            (&mut self.items_held, &mut self.disabled_items)
        };
        let (source, target) = if active.contains(&id) { (active, inactive) } else { (inactive, active) };
        let count = source.iter().filter(|held| **held == id).count();
        source.retain(|held| *held != id);
        target.extend(std::iter::repeat(id).take(count));
        self.toggled_this_spin.insert((essence, id));
        self.refresh_symbol_pools();
        true
    }

    pub fn can_use_managed_item(&self, item_id: usize) -> bool {
        if self.phase != Phase::Ready || !self.items_held.contains(&item_id) { return false; }
        let Some(def) = self.data.items.get(item_id) else { return false; };
        match def.name.as_str() {
            "coffee" | "devils_deal" => self.rent_pending,
            "comfy_pillow" => !self.boss_fight && !self.rent_pending && self.spins_left == 1 && self.coins >= self.rent_due(),
            "symbol_bomb_small" | "symbol_bomb_big" | "symbol_bomb_very_big" | "symbol_bomb_quantum" |
            "booster_pack" | "piggy_bank" | "swear_jar" | "barrel_o_dwarves" |
            "lunchbox" | "adoption_papers" | "goldilocks" => true,
            "treasure_map" | "blue_suits" | "red_suits" => {
                self.item_ages.get(&item_id).copied().unwrap_or(0) >= def.values.first().copied().unwrap_or(0.0) as i32
            }
            _ => false,
        }
    }

    pub fn managed_item_saved(&self, item_id: usize) -> i32 {
        self.item_saved.get(&item_id).copied().unwrap_or(0)
    }

    pub fn can_use_managed(&self, essence: bool, id: usize) -> bool {
        if !essence { return self.can_use_managed_item(id); }
        self.phase == Phase::Ready && !self.rent_pending && !self.boss_fight
            && self.spins_left == 2 && self.coins >= self.rent_due()
            && self.essences_held.contains(&id)
            && self.data.essences.get(id).map(|def| def.name == "comfy_pillow_essence").unwrap_or(false)
    }

    fn use_comfy_pillow(&mut self, essence: bool) {
        let id = if essence { self.data.essence_index["comfy_pillow_essence"] }
            else { self.data.item_index["comfy_pillow"] };
        let (rarity, count) = if essence {
            self.try_destroy_essence(id);
            (Rarity::VeryRare, 1)
        } else {
            (Rarity::Rare, self.data.items[id].values.get(1).copied().unwrap_or(1.0).max(1.0) as usize)
        };
        self.spins_left = 0;
        self.item_offer_floor = Some((rarity, count));
        self.last_income = 0;
        self.pay_rent();
    }

    pub fn use_managed(&mut self, essence: bool, id: usize) -> bool {
        if !self.can_use_managed(essence, id) { return false; }
        if essence { self.use_comfy_pillow(true); true }
        else { self.use_item(id) }
    }

    pub fn has_item(&self, name: &str) -> bool {
        self.items_held
            .iter()
            .any(|id| self.data.items[*id].name == name)
    }

    pub fn has_essence(&self, name: &str) -> bool {
        self.essences_held
            .iter()
            .any(|id| self.data.essences[*id].name == name)
    }

    fn has_spin_essence(&self, name: &str) -> bool {
        self.has_essence(name) || self.data.essence_index.get(name)
            .map(|id| self.spin_effect_essences.contains(id)).unwrap_or(false)
    }

    fn essence_protection_limit(&self) -> Option<i32> {
        let item_limit = self
            .items_held
            .iter()
            .find(|id| self.data.items[**id].name == "popsicle")
            .map(|id| {
                self.data.items[*id]
                    .values
                    .first()
                    .copied()
                    .unwrap_or(2.0) as i32
            });
        let essence_limit = self
            .data
            .essence_index
            .get("popsicle_essence")
            .copied()
            .filter(|id| self.essences_held.contains(id) || self.spin_effect_essences.contains(id))
            .map(|id| {
                self.data.essences[id]
                    .values
                    .first()
                    .copied()
                    .unwrap_or(2.0) as i32
            });
        item_limit.or(essence_limit)
    }

    fn note_item_destroyed_by_name(&mut self, name: &str) {
        if name != "lucky_seven" && !self.recently_destroyed_items.iter().any(|(n, _)| n == name) {
            self.recently_destroyed_items.push((name.to_string(), 3));
        }
    }

    fn is_recently_destroyed(&self, name: &str) -> bool {
        self.recently_destroyed_items.iter().any(|(n, _)| n == name)
    }

    fn try_destroy_essence(&mut self, essence_id: usize) {
        self.spin_essence_triggers.insert(essence_id);
        if let Some(limit) = self.essence_protection_limit() {
            let counter = self
                .essence_destroy_counters
                .entry(essence_id)
                .or_insert(0);
            *counter += 1;
            if *counter < limit.max(1) {
                self.essence_saved.insert(essence_id, 0);
                match self.data.essences[essence_id].name.as_str() {
                    "conveyor_belt_essence" => self.spawner_spawns = 0,
                    "swapping_device_essence" => self.swapping_essence_swaps = 0,
                    "reroll_essence" => self.reroll_essence_rerolls = 0,
                    _ => {}
                }
                return;
            }
        }
        let destroyed_name = self.data.essences[essence_id].name.clone();
        self.essences_held.retain(|held| *held != essence_id);
        self.note_item_destroyed_by_name(&destroyed_name);
        self.essence_destroy_counters.remove(&essence_id);
        self.essence_saved
            .retain(|held, _| self.essences_held.contains(held) || self.disabled_essences.contains(held));
        if let Some(popsicle) = self.data.essence_index.get("popsicle_essence").copied() {
            if popsicle != essence_id && self.essences_held.contains(&popsicle) {
                let pop_name = self.data.essences[popsicle].name.clone();
                self.essences_held.retain(|held| *held != popsicle);
                self.note_item_destroyed_by_name(&pop_name);
                self.essence_saved
                    .retain(|held, _| self.essences_held.contains(held) || self.disabled_essences.contains(held));
            }
        }
    }

    fn spawn_multiplier(&self) -> f64 {
        let item_product = self
            .items_held
            .iter()
            .filter(|id| self.data.items[**id].name == "conveyor_belt")
            .map(|id| self.data.items[*id].values.first().copied().unwrap_or(2.0))
            .product::<f64>()
            .max(1.0);
        item_product * self.spawner_bonus_mult
    }

    fn note_spawner_spawns(&mut self, count: usize) {
        if count == 0 || !self.has_essence("conveyor_belt_essence") {
            return;
        }
        self.spawner_spawns += count as i32;
        let need = self
            .data
            .essence_index
            .get("conveyor_belt_essence")
            .map(|id| {
                self.data.essences[*id]
                    .values
                    .first()
                    .copied()
                    .unwrap_or(5.0) as i32
            })
            .unwrap_or(5)
            .max(1);
        if self.spawner_spawns >= need {
            let factor = self
                .data
                .essence_index
                .get("conveyor_belt_essence")
                .map(|id| {
                    self.data.essences[*id]
                        .values
                        .get(1)
                        .copied()
                        .unwrap_or(2.0)
                })
                .unwrap_or(2.0);
            if let Some(essence_id) = self
                .data
                .essence_index
                .get("conveyor_belt_essence")
                .copied()
            {
                self.try_destroy_essence(essence_id);
                self.spawner_bonus_mult *= factor;
            }
        }
    }

    fn item_multiplier(&self, name: &str, index: usize) -> f64 {
        self.items_held
            .iter()
            .filter(|id| self.data.items[**id].name == name)
            .map(|id| {
                self.data.items[*id]
                    .values
                    .get(index)
                    .copied()
                    .unwrap_or(1.0)
            })
            .product::<f64>()
            .max(1.0)
    }

    fn permanent_bonus_for(&self, def: &crate::data::Def) -> i32 {
        let mut bonus = self
            .permanent_name_bonus
            .get(&def.name)
            .copied()
            .unwrap_or(0);
        for group in &def.groups {
            bonus += self.permanent_group_bonus.get(group).copied().unwrap_or(0);
        }
        if def.name == "eldritch_beast" {
            bonus += self.fossil_progress() * def.values.first().copied().unwrap_or(1.0) as i32;
        }
        bonus
    }

    fn fossil_progress(&self) -> i32 {
        self.destroyed_history.iter().chain(self.removed_history.iter())
            .filter(|id| self.has_group(**id as usize, "fossillikes"))
            .count() as i32
    }

    /// Actual rarity after active item effects; disabling an item restores it.
    pub fn effective_symbol_rarity(&self, type_id: usize) -> &str {
        let def = &self.data.symbols[type_id];
        match def.name.as_str() {
            "comedian" if self.has_item("dark_humor") => "uncommon",
            "rain" if self.has_item("rain_cloud") => "common",
            "clubs" | "diamonds" | "hearts" | "spades" if self.has_item("flush") => "common",
            "void_fruit" | "void_creature" | "void_stone" if self.has_item("void_party") => "common",
            "chemical_seven" if self.chemical_seven_common => "common",
            _ => &def.rarity,
        }
    }

    pub fn destroyed_symbol_count(&self) -> usize { self.destroyed_history.len() }
    pub fn removed_symbol_count(&self) -> usize { self.removed_history.len() }
    pub fn destroyed_symbol_history(&self) -> &[u16] { &self.destroyed_history }
    pub fn removed_symbol_history(&self) -> &[u16] { &self.removed_history }
    pub fn symbol_rule_bonus(&self, type_id: usize) -> i32 {
        self.permanent_bonus_for(&self.data.symbols[type_id])
    }
    pub fn symbol_rule_multiplier(&self, type_id: usize) -> f64 {
        self.permanent_mult_for(&self.data.symbols[type_id])
    }
    pub fn is_deferred_symbol(&self, deck_index: usize) -> bool {
        self.board.deferred.iter().any(|queue| queue.contains(&deck_index))
    }

    fn reset_transformed_symbol_stats(&mut self, index: usize, new_type_id: usize) {
        self.deck[index].type_id = new_type_id as u16;
        self.deck[index].times_displayed = u32::from(self.data.symbols[new_type_id].rarity != "none");
        self.deck[index].times_coins_given = 0;
        self.deck[index].bonus = 0;
        self.deck[index].multiplier = 1;
        self.deck[index].saved = 0;
        self.deck[index].perm_mult = 1.0;
    }

    fn apply_post_transform_item_bonuses(
        &self,
        index: usize,
        old_type_id: usize,
        new_type_id: usize,
        spin_bonus: &mut [i32],
        mult: &mut [f64],
    ) {
        let matches_type = |type_id: usize, is_group: bool, tags: &[&str]| -> bool {
            tags.iter().any(|tag| {
                if is_group {
                    self.has_group(type_id, tag)
                } else {
                    self.data.symbols[type_id].name == *tag
                }
            })
        };
        for &item_id in &self.items_held {
            let item = &self.data.items[item_id];
            let name = item.name.as_str();
            let v0 = item.values.first().copied().unwrap_or(0.0);
            let v1 = item.values.get(1).copied().unwrap_or(0.0);
            let v2 = item.values.get(2).copied().unwrap_or(0.0);
            let flat: Option<(bool, &[&str], f64)> = match name {
                "fruit_basket" => Some((true, &["fruit"][..], v0)),
                "cleaning_rag" => Some((true, &["gem"][..], v0)),
                "birdhouse" => Some((true, &["bird"][..], v0)),
                "happy_hour" => Some((true, &["booze"][..], v0)),
                "kyle_the_kernite" => Some((true, &["kyle"][..], v0)),
                "anthropology_degree" => Some((true, &["human"][..], v0)),
                "ritual_candle" => Some((true, &["fossillikes"][..], v0)),
                "holy_water" => Some((true, &["hex"][..], v0)),
                "chicken_coop" => Some((true, &["chickenstuff"][..], v2)),
                "nori_the_rabbit" => Some((false, &["rabbit", "rabbit_fluff"][..], v0)),
                "pizza_the_cat" => Some((false, &["cat"][..], v0)),
                "quigley_the_wolf" => Some((false, &["wolf"][..], v0)),
                "ricky_the_banana" => Some((false, &["banana", "banana_peel"][..], v0)),
                "rain_cloud" => Some((false, &["rain"][..], v0)),
                "watering_can" => Some((false, &["seed"][..], v1)),
                _ => None,
            };
            if let Some((is_group, tags, amount)) = flat {
                if matches_type(new_type_id, is_group, tags) {
                    spin_bonus[index] += amount as i32;
                }
            }
            let mult_tag: Option<(bool, &str, f64)> = match name {
                "wanted_poster" => Some((false, "thief", v0)),
                "jackolantern" => Some((true, "halloween", v0)),
                "maxwell_the_bear" => Some((false, "bear", v0)),
                "dwarven_anvil" => Some((false, "dwarf", v0)),
                "oswald_the_monkey" => Some((false, "monkey", v0)),
                "black_cat" => Some((false, "cat", v2)),
                "lucky_carrot" | "golden_carrot" => Some((false, "rabbit", v1)),
                "triple_coins" => Some((false, "coin", v0)),
                _ => None,
            };
            if let Some((is_group, tag, factor)) = mult_tag {
                let tags = [tag];
                if matches_type(new_type_id, is_group, &tags) && !matches_type(old_type_id, is_group, &tags) {
                    mult[index] *= factor;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_post_transform_adjacent_buffers(
        &mut self,
        index: usize,
        x: usize,
        y: usize,
        old_type_id: usize,
        new_type_id: usize,
        entries: &[(usize, usize, usize)],
        exits: &mut [SymbolExit],
        spin_bonus: &mut [i32],
        mult: &mut [f64],
        cannot_destroy: &[bool],
    ) {
        let old_name = self.data.symbols[old_type_id].name.as_str();
        let new_name = self.data.symbols[new_type_id].name.as_str();
        for &(n_idx, nx, ny) in entries {
            if nx > x || (nx == x && ny >= y) {
                break;
            }
            if nx.abs_diff(x) > 1 || ny.abs_diff(y) > 1 || exits[n_idx].is_gone() {
                continue;
            }
            let n_type = self.deck[n_idx].type_id as usize;
            let n_name = self.data.symbols[n_type].name.as_str();
            let v0 = self.data.symbols[n_type].values.first().copied().unwrap_or(2.0);
            match n_name {
                "light_bulb" => {
                    if self.has_group(new_type_id, "gem") && !self.has_group(old_type_id, "gem") {
                        self.grow_when_buffed(index);
                        mult[index] *= v0;
                        self.deck[n_idx].saved += 1;
                        let threshold = self.data.symbols[n_type]
                            .values
                            .get(1)
                            .copied()
                            .unwrap_or(5.0) as i32;
                        if self.deck[n_idx].saved >= threshold && !cannot_destroy[n_idx] {
                            exits[n_idx] = SymbolExit::Destroyed;
                        }
                    }
                }
                "dame" => {
                    if self.has_group(new_type_id, "gem") && !self.has_group(old_type_id, "gem") {
                        self.grow_when_buffed(index);
                        mult[index] *= v0;
                    }
                }
                "beastmaster" => {
                    if self.has_group(new_type_id, "animal") && !self.has_group(old_type_id, "animal") {
                        self.grow_when_buffed(index);
                        mult[index] *= v0;
                    }
                }
                "farmer" => {
                    if self.has_group(new_type_id, "farmerlikes") && !self.has_group(old_type_id, "farmerlikes") {
                        self.grow_when_buffed(index);
                        mult[index] *= v0;
                    }
                }
                "sun" => {
                    if self.has_group(new_type_id, "flower") && !self.has_group(old_type_id, "flower") {
                        self.grow_when_buffed(index);
                        mult[index] *= self.data.symbols[n_type].values.first().copied().unwrap_or(5.0);
                    }
                }
                "rain" | "bee" => {
                    if self.has_group(new_type_id, "flower") && !self.has_group(old_type_id, "flower") {
                        self.grow_when_buffed(index);
                        mult[index] *= v0;
                    }
                }
                "witch" => {
                    if self.has_group(new_type_id, "witchlikes") && !self.has_group(old_type_id, "witchlikes") {
                        self.grow_when_buffed(index);
                        mult[index] *= v0;
                    }
                }
                "moon" => {
                    let new_hit = self.has_group(new_type_id, "night") || matches!(new_name, "owl" | "rabbit" | "wolf");
                    let old_hit = self.has_group(old_type_id, "night") || matches!(old_name, "owl" | "rabbit" | "wolf");
                    if new_hit && !old_hit {
                        self.grow_when_buffed(index);
                        mult[index] *= self.data.symbols[n_type].values.first().copied().unwrap_or(3.0);
                    }
                }
                "joker" => {
                    if self.has_group(new_type_id, "suit") && !self.has_group(old_type_id, "suit") {
                        self.grow_when_buffed(index);
                        mult[index] *= v0;
                    }
                }
                "billionaire" => {
                    if self.has_group(new_type_id, "richlikes") && !self.has_group(old_type_id, "richlikes") {
                        self.grow_when_buffed(index);
                        mult[index] *= v0;
                    }
                }
                "comedian" => {
                    if self.has_group(new_type_id, "funny") && !self.has_group(old_type_id, "funny") {
                        self.grow_when_buffed(index);
                        mult[index] *= self.data.symbols[n_type].values.first().copied().unwrap_or(3.0);
                    }
                }
                "king_midas" => {
                    if new_name == "coin" && old_name != "coin" {
                        self.grow_when_buffed(index);
                        mult[index] *= self.data.symbols[n_type].values.first().copied().unwrap_or(3.0);
                    }
                }
                "clubs" | "spades" => {
                    if matches!(new_name, "clubs" | "spades") && !matches!(old_name, "clubs" | "spades") {
                        spin_bonus[index] += self.data.symbols[n_type].values.first().copied().unwrap_or(1.0) as i32;
                    }
                }
                "diamonds" | "hearts" => {
                    if matches!(new_name, "diamonds" | "hearts") && !matches!(old_name, "diamonds" | "hearts") {
                        spin_bonus[index] += self.data.symbols[n_type].values.first().copied().unwrap_or(1.0) as i32;
                    }
                }
                _ => {}
            }
        }
    }

    fn timed_destroy_threshold(&self, name: &str, base: i32) -> i32 {
        if self.has_spin_essence("time_machine_essence") { return 0; }
        let at = if name == "coal" { 0 }
            else if matches!(name,"golem"|"matryoshka_doll_1"|"matryoshka_doll_2"|"matryoshka_doll_3"|"matryoshka_doll_4") { 1 }
            else { 2 };
        base - self.items_held.iter().filter(|id| self.data.items[**id].name == "time_machine")
            .map(|id| self.data.items[*id].values.get(at).copied().unwrap_or(0.0) as i32).sum::<i32>()
    }

    fn grow_when_buffed(&mut self, index: usize) -> i32 {
        self.grow_when_buffed_by(index, false)
    }

    fn grow_when_buffed_by(&mut self, index: usize, from_buffing_powder: bool) -> i32 {
        let def = &self.data.symbols[self.deck[index].type_id as usize];
        if !matches!(def.name.as_str(), "amethyst" | "pear") {
            return 0;
        }
        let mut gain = def.values.first().copied().unwrap_or(1.0) as i32;
        if from_buffing_powder {
            if let Some(&cm) = self.data.item_index.get("capsule_machine") {
                if self.items_held.contains(&cm) {
                    gain *= self.data.items[cm].values.first().copied().unwrap_or(2.0) as i32;
                }
            }
            if self.has_spin_essence("capsule_machine_essence") {
                if let Some(&cme) = self.data.essence_index.get("capsule_machine_essence") {
                    gain *= self.data.essences[cme].values.first().copied().unwrap_or(3.0) as i32;
                }
            }
        }
        self.deck[index].bonus += gain;
        gain
    }

    fn roll_die_with_face(
        &mut self,
        name: &str,
        high: i32,
        registered: Option<i32>,
        current_bonus: i32,
    ) -> (i32, i32) {
        if self.has_item("lucky_dice") || self.has_spin_essence("lucky_dice_essence") {
            return (high, high);
        }
        let roll = registered.unwrap_or_else(|| self.rng.range(1, high.max(2) as usize + 1) as i32);
        let axis = if name == "d3" { 0 } else { 1 };
        let fp_pen = if name == "d3" && self.has_fine_print(29) {
            self.fp_value(29, 0) as i32
        } else if name == "d5" && self.has_fine_print(35) {
            self.fp_value(35, 0) as i32
        } else {
            0
        };
        let effective = current_bonus + roll - fp_pen;
        if let Some(id) = self.data.essence_index.get("reroll_essence").copied().filter(|id| self.essences_held.contains(id) || self.spin_effect_essences.contains(id)) {
            let values = self.data.essences[id].values.clone();
            if effective >= 1 && effective < values[axis] as i32 {
                if self.essences_held.contains(&id) {
                    self.reroll_essence_rerolls += 1;
                    if self.reroll_essence_rerolls >= values[2] as i32 && !self.spin_essence_triggers.contains(&id) {
                        self.try_destroy_essence(id);
                    }
                }
                return (high + fp_pen - current_bonus, high);
            }
        } else if let Some(id) = self.items_held.iter().copied().find(|id| self.data.items[*id].name == "reroll") {
            if effective >= 1 && effective < self.data.items[id].values[axis] as i32 {
                if let Some(value) = if axis == 0 { self.reroll_d3_roll } else { self.reroll_d5_roll } {
                    return (value + fp_pen - current_bonus, value);
                }
            }
        }
        (roll, roll)
    }

    #[cfg(test)]
    fn roll_die(&mut self, name: &str, high: i32, registered: Option<i32>) -> i32 {
        self.roll_die_with_face(name, high, registered, 0).0
    }

    fn removal_payout(&mut self, type_id: usize) -> i32 {
        let def = &self.data.symbols[type_id];
        let gain = def.values.first().copied().unwrap_or(0.0) as i32;
        match def.name.as_str() {
            "pufferfish" => self.reroll_tokens += gain,
            "jellyfish" => self.removal_tokens += gain,
            "sand_dollar" => return gain,
            _ => {}
        }
        0
    }

    fn record_destruction(&mut self, type_id: u16) {
        self.destroyed_history.push(type_id);
        if self.has_group(type_id as usize,"capsule") {
            if let Some(id) = self.data.essence_index.get("capsule_machine_essence").copied()
                .filter(|id| self.essences_held.contains(id) && !self.spin_essence_triggers.contains(id)) {
                self.try_destroy_essence(id);
            }
        }
        for name in ["mining_pick_essence", "mobius_strip_essence", "void_party_essence", "shrine_essence",
            "lockpick_essence", "happy_hour_essence", "time_machine_essence"] {
            let Some(&id) = self.data.essence_index.get(name) else { continue; };
            if !self.essences_held.contains(&id) { continue; }
            let matches = match name {
                "mining_pick_essence" => self.has_group(type_id as usize, "minerlikes"),
                "mobius_strip_essence" => self.has_group(type_id as usize, "box"),
                "void_party_essence" => self.has_group(type_id as usize, "void"),
                "lockpick_essence" => self.has_group(type_id as usize,"chest"),
                "happy_hour_essence" => self.has_group(type_id as usize,"booze"),
                "time_machine_essence" => matches!(self.data.symbols[type_id as usize].name.as_str(),
                    "coal"|"frozen_fossil"|"golem"|"present"|"matryoshka_doll_1"|"matryoshka_doll_2"|"matryoshka_doll_3"|"matryoshka_doll_4"),
                _ => self.data.symbols[type_id as usize].name == "spirit",
            };
            if matches { *self.essence_saved.entry(id).or_insert(0) += 1; }
        }
    }

    fn note_consumption(&mut self, source: usize, target: usize) {
        self.spin_consumptions.insert((self.deck[source].type_id,self.deck[target].type_id));
    }

    fn consumed_by(&self, sources: &[&str], target_name: Option<&str>, target_group: Option<&str>) -> bool {
        self.spin_consumptions.iter().any(|&(source,target)| {
            sources.contains(&self.data.symbols[source as usize].name.as_str())
                && target_name.map(|n| self.data.symbols[target as usize].name == n).unwrap_or(true)
                && target_group.map(|g| self.has_group(target as usize,g)).unwrap_or(true)
        })
    }

    fn permanent_mult_for(&self, def: &crate::data::Def) -> f64 {
        let mut multiplier = self
            .permanent_name_mult
            .get(&def.name)
            .copied()
            .unwrap_or(1.0);
        for group in &def.groups {
            multiplier *= self.permanent_group_mult.get(group).copied().unwrap_or(1.0);
        }
        multiplier
    }

    fn add_permanent_name_bonus(&mut self, name: &str, amount: i32) {
        if amount == 0 {
            return;
        }
        *self
            .permanent_name_bonus
            .entry(name.to_string())
            .or_insert(0) += amount;
    }

    fn add_permanent_group_bonus(&mut self, group: &str, amount: i32) {
        if amount == 0 {
            return;
        }
        *self
            .permanent_group_bonus
            .entry(group.to_string())
            .or_insert(0) += amount;
    }

    fn multiply_permanent_name(&mut self, name: &str, factor: f64) {
        *self
            .permanent_name_mult
            .entry(name.to_string())
            .or_insert(1.0) *= factor;
    }

    fn multiply_permanent_group(&mut self, group: &str, factor: f64) {
        *self
            .permanent_group_mult
            .entry(group.to_string())
            .or_insert(1.0) *= factor;
    }

    fn destroyed_matching(
        &self,
        entries: &[(usize, usize, usize)],
        destroyed: &[bool],
        name: Option<&str>,
        group: Option<&str>,
    ) -> bool {
        entries.iter().any(|(index, _, _)| {
            if !destroyed[*index] {
                return false;
            }
            let def = &self.data.symbols[self.deck[*index].type_id as usize];
            name.map_or(true, |wanted| def.name == wanted)
                && group.map_or(true, |wanted| {
                    def.groups.iter().any(|tag| tag == wanted)
                })
        })
    }

    fn has_matching_clump(&self, entries: &[(usize,usize,usize)], names: &[&str], group: Option<&str>, need: usize) -> bool {
        let mut remaining: HashSet<usize> = entries.iter().filter_map(|(index,_,_)| {
            let def = &self.data.symbols[self.deck[*index].type_id as usize];
            (names.contains(&def.name.as_str()) || group.map_or(false,|g| def.groups.iter().any(|x| x == g))).then_some(*index)
        }).collect();
        for &(start,_,_) in entries {
            if !remaining.remove(&start) { continue; }
            let mut queue = vec![start];
            let mut at = 0;
            while at < queue.len() {
                let index = queue[at]; at += 1;
                if queue.len() >= need { return true; }
                let Some(slot) = self.board_slot_of(index) else { continue; };
                for neighbor in self.clump_neighbor_indexes(slot % BOARD_COLS,slot / BOARD_COLS,index) {
                    if remaining.remove(&neighbor) { queue.push(neighbor); }
                }
            }
        }
        false
    }

    fn has_adjacent_pair(
        &self,
        entries: &[(usize, usize, usize)],
        first: &str,
        second: &str,
    ) -> bool {
        for (index, x, y) in entries {
            if self.data.symbols[self.deck[*index].type_id as usize].name != first {
                continue;
            }
            for neighbor in self.neighbor_indexes(*x, *y, *index) {
                if self.data.symbols[self.deck[neighbor].type_id as usize].name == second {
                    return true;
                }
            }
        }
        false
    }

    fn try_trigger_rusty_gear_essence(&mut self, entries: &[(usize, usize, usize)]) {
        let Some(essence_id) = self.data.essence_index.get("rusty_gear_essence").copied() else {
            return;
        };
        let copies = self
            .essences_held
            .iter()
            .filter(|id| **id == essence_id)
            .count() as i32;
        if copies <= 0 {
            return;
        }
        let values = &self.data.essences[essence_id].values;
        let threshold = values.first().copied().unwrap_or(3.0).max(1.0) as usize;
        let factor = values.get(1).copied().unwrap_or(1.5).powi(copies);
        let members = self.clumped_members_of(entries, threshold, None);
        if !members.is_empty() {
            for index in members {
                self.deck[index].perm_mult *= factor;
            }
            self.try_destroy_essence(essence_id);
        }
    }

    fn clumped_members_of(
        &self,
        entries: &[(usize, usize, usize)],
        threshold: usize,
        type_filter: Option<u16>,
    ) -> Vec<usize> {
        let mut pos: HashMap<usize, (usize, usize)> = HashMap::new();
        for (index, x, y) in entries.iter().copied() {
            pos.insert(index, (x, y));
        }
        let mut visited: HashSet<usize> = HashSet::new();
        let mut clump_members: HashMap<u16, Vec<usize>> = HashMap::new();
        for (index, _, _) in entries.iter().copied() {
            let tid = self.deck[index].type_id;
            if type_filter.map_or(false, |wanted| tid != wanted) || !visited.insert(index) {
                continue;
            }
            let mut clump = vec![index];
            let mut cursor = 0;
            while cursor < clump.len() {
                let cur = clump[cursor];
                cursor += 1;
                let (cx, cy) = pos[&cur];
                for other in self.clump_neighbor_indexes(cx, cy, cur) {
                    if pos.contains_key(&other) && self.deck[other].type_id == tid && visited.insert(other) {
                        clump.push(other);
                    }
                }
            }
            if clump.len() >= threshold {
                clump_members.entry(tid).or_default().extend(clump);
            }
        }
        let mut result = Vec::new();
        for (tid, members) in clump_members {
            if members.len() >= threshold {
                let _ = tid;
                result.extend(members);
            }
        }
        result
    }

    fn has_clump_of(
        &self,
        entries: &[(usize, usize, usize)],
        name: &str,
        want: usize,
    ) -> bool {
        self.has_matching_clump(entries, &[name], None, want)
    }

    fn essence_count(&self, name: &str) -> i32 {
        self.essences_held
            .iter()
            .filter(|id| self.data.essences[**id].name == name)
            .count() as i32
    }

    pub fn must_take_symbol(&self) -> bool {
        self.force_take_symbol
    }

    fn capsule_multiplier(&self) -> i32 {
        let mut multiplier = 1i32;
        for item_id in &self.items_held {
            let def = &self.data.items[*item_id];
            if def.name == "capsule_machine" {
                multiplier *= def.values.first().copied().unwrap_or(1.0) as i32;
            }
        }
        if self.has_spin_essence("capsule_machine_essence") {
            let id = self.data.essence_index["capsule_machine_essence"];
            let copies = self.essence_count("capsule_machine_essence").max(1);
            multiplier *= (self.data.essences[id].values[0] as i32).pow(copies as u32);
        }
        multiplier.max(1)
    }

    /// Piggy bank and swear jar can be smashed during the rent popup; each
    /// pays out saved coins times its second value.
    fn cash_out_savings(&mut self) {
        let due = self.rent_due();
        let gap = due - self.coins;
        if gap <= 0 {
            return;
        }
        // A protected essence fires once at this rent check, then must wait
        // for another failure check; do not spend its second life immediately.
        if let Some(id) = self.data.essence_index.get("devils_deal_essence").copied()
            .filter(|id| self.essences_held.contains(id)) {
            let payout = self.data.essences[id].values.first().copied().unwrap_or(33.0) as i32
                * self.essence_count("devils_deal_essence");
            self.coins += payout;
            self.try_destroy_essence(id);
            if self.coins >= due { return; }
        }
        if self.manual_decisions { return; }
        let mut options: Vec<(usize, usize, i32)> = Vec::new();
        for (position, item_id) in self.items_held.iter().copied().enumerate() {
            let def = &self.data.items[item_id];
            if def.name != "piggy_bank" && def.name != "swear_jar" {
                continue;
            }
            let saved = self.item_saved.get(&item_id).copied().unwrap_or(0);
            let multiplier = def.values.get(1).copied().unwrap_or(0.0);
            let payout = (saved as f64 * multiplier).round() as i32;
            if payout > 0 {
                options.push((position, item_id, payout));
            }
        }
        if options.is_empty() {
            return;
        }
        let smallest_sufficient = options
            .iter()
            .copied()
            .filter(|(_, _, payout)| *payout >= gap)
            .min_by_key(|(_, _, payout)| *payout);
        let chosen: Vec<(usize, usize, i32)> = match smallest_sufficient {
            Some(pick) => vec![pick],
            None => {
                let mut all = options;
                all.sort_unstable_by(|a, b| b.2.cmp(&a.2));
                all
            }
        };
        let mut removal_order = chosen;
        removal_order.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        for (position, item_id, payout) in removal_order {
            if position < self.items_held.len() && self.items_held[position] == item_id {
                self.items_held.remove(position);
                self.item_saved.remove(&item_id);
                self.coins += payout;
            }
        }
    }

    fn fp_value(&self, number: u32, index: usize) -> f64 {
        if !self.has_fine_print(number) {
            return 0.0;
        }
        self.data
            .fine_prints
            .get(&number)
            .and_then(|def| def.values.get(index).copied())
            .unwrap_or(0.0)
    }

    pub(crate) fn fp_affects(&self, number: u32, name: &str) -> bool {
        self.has_fine_print(number)
            && self
                .fine_print_icons
                .get(&number)
                // In the native effect code a missing dynamic icon is not
                // a wildcard. Only the explicitly static clauses fall back.
                .map_or(!matches!(number,8|9|10|11|12|13|15|17|19|27|33|36|37), |icon| icon == name)
    }

    /// Candidate order and zero-count entries follow the reference databases.
    /// Native get_fine_print retries after drawing an inapplicable clause;
    /// filtering the pool beforehand changes both the result and RNG cursor.
    fn fine_print_target_counts(&self, number: u32, symbols_available: bool) -> Vec<(String, usize)> {
        let Some(def) = self.data.fine_prints.get(&number) else { return Vec::new(); };
        let mut result = Vec::new();
        for name in &def.reliant_types {
            let count = if let Some(item) = name.strip_prefix("item_") {
                self.items_held.iter().chain(&self.disabled_items)
                    .filter(|&&id| self.data.items[id].name == item).count()
            } else if symbols_available {
                self.deck.iter().filter(|symbol| self.data.symbols[symbol.type_id as usize].name == *name).count()
            } else { 0 };
            result.push((name.strip_prefix("item_").unwrap_or(name).to_string(), count));
        }
        for group in &def.reliant_groups {
            if let Some(item_group) = group.strip_prefix("item_") {
                for &id in self.items_held.iter().chain(&self.disabled_items) {
                    let item = &self.data.items[id];
                    if item.groups.iter().any(|g| g == item_group)
                        && !result.iter().any(|(name,_)| *name == item.name) {
                        let count = self.items_held.iter().chain(&self.disabled_items).filter(|&&held| held == id).count();
                        result.push((item.name.clone(), count));
                    }
                }
            } else {
                for symbol in &self.data.symbols {
                    if symbol.groups.iter().any(|g| g == group) {
                        let count = if symbols_available {
                            self.deck.iter().filter(|s| self.data.symbols[s.type_id as usize].name == symbol.name).count()
                        } else { 0 };
                        result.push((symbol.name.clone(), count));
                    }
                }
            }
        }
        result
    }

    fn draw_fine_print(&mut self, mut pool: Vec<u32>) -> Option<(u32, Option<String>)> {
        // Native get_fine_print tests the LOCALIZED description, not just
        // the English text. In the Chinese reference used by this project,
        // clause 37 has a fixed <icon_guillotine> rather than <dynamic_capsule>.
        // It is accepted without drawing a target (even with no capsules),
        // and its null target does not suppress any capsule's actual effects.
        const DYNAMIC: &[u32] = &[1,2,3,5,6,7,8,9,10,11,12,13,15,17,19,27,33,36];
        let mut first = None;
        let mut symbols_available = true;
        while !pool.is_empty() {
            let pick = self.rng.fineprint().randi_max(pool.len());
            let number = pool[pick];
            let counts = self.fine_print_target_counts(number, symbols_available);
            let highest = counts.iter().map(|(_,count)| *count).max().unwrap_or(0);
            let names: Vec<_> = counts.iter().filter(|(_,count)| *count == highest)
                .map(|(name,_)| name.clone()).collect();
            let dynamic = DYNAMIC.contains(&number) || (self.dynamic_clause37 && number == 37);
            let mut target = None;
            let mut valid = highest > 0;
            if dynamic && !names.is_empty() {
                // A single eligible icon still consumes a random draw.
                target = Some(names[self.rng.fineprint().randi_max(names.len())].clone());
            } else if !dynamic && ![1, 2, 3, 5, 6, 7].contains(&number) {
                // Static clauses can be selected regardless of their index in the pool.
                valid = true;
            }
            if !valid {
                let def = &self.data.fine_prints[&number];
                if let Some(name) = def.reliant_types.first() {
                    target = Some(name.strip_prefix("item_").unwrap_or(name).to_string());
                } else if !names.is_empty() {
                    target = Some(names[self.rng.fineprint().randi_max(names.len())].clone());
                }
            }
            let selected = (number, target);
            if first.is_none() { first = Some(selected.clone()); }
            if valid { return Some(selected); }
            pool.remove(pick);
            // Native clears its symbol_types array between failed attempts.
            symbols_available = false;
        }
        first
    }

    /// A20 boss: three fine prints for every 150 damage the landlord takes.
    fn apply_boss_damage(&mut self, damage: i32) {
        if damage <= 0 { return; }
        self.fine_print_counter += damage;
        if damage >= self.boss_hp { return; }
        // The seeded mod uses the fineprint stream for hit sounds and the
        // 15-frame shake (two draws per frame), even in a silent simulation.
        if self.rng.fineprint().randf() >= 0.33 { self.rng.fineprint().randf(); }
        while self.fine_print_counter >= 150 && self.fine_prints.len() + self.pending_fine_prints.len() < 31 {
            self.fine_print_counter -= 150;
            for _ in 0..3 {
                if self.fine_prints.len() + self.pending_fine_prints.len() >= 31 {
                    break;
                }
                // Base game pool is 4 plus 8-37; the 1/2/3/5/6/7 theft
                // clauses are legacy entries the game never selects.
                const BASE_FINE_PRINTS: [u32; 31] = [
                    4, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26,
                    27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37,
                ];
                let candidates: Vec<u32> = BASE_FINE_PRINTS
                    .iter()
                    .copied()
                    .filter(|number| {
                        !self.fine_prints.contains(number)
                            && !self.pending_fine_prints.iter().any(|(n,_)| n == number)
                    })
                    .collect();
                if candidates.is_empty() {
                    break;
                }
                if let Some(selected) = self.draw_fine_print(candidates) { self.pending_fine_prints.push(selected); }
            }
        }
        for _ in 0..30 { self.rng.fineprint().randf(); }
    }

    /// Fine-print mail follows the completed candidate choices. In particular,
    /// its Dud/Hex is added after the chosen symbol using that spin's stream.
    fn activate_pending_fine_prints(&mut self) {
        let pending = std::mem::take(&mut self.pending_fine_prints);
        for &(number, ref icon) in &pending {
            self.fine_prints.push(number);
            if let Some(icon) = icon {
                self.fine_print_icons.insert(number, icon.clone());
            }
        }
        let mut total_payout = 0;
        for (number, _) in pending {
            match number {
                1 => self.steal_item_of_rarity("common"),
                2 => self.steal_item_of_rarity("uncommon"),
                3 => self.steal_item_of_rarity("rare"),
                5 => self.steal_symbol_of_rarity("common"),
                6 => self.steal_symbol_of_rarity("uncommon"),
                7 => self.steal_symbol_of_rarity("rare"),
                4 => total_payout += self.add_symbols_deferred_credit("dud", 1),
                14 => total_payout += self.add_symbols_deferred_credit("hex_of_destruction", 1),
                _ => {}
            }
        }
        self.credit_outside_spin(total_payout);
    }

    /// Read-only manual UI data; does not alter PPO observation layouts or RNG.
    pub fn fine_print_details(&self) -> serde_json::Value {
        let clause = |number: u32, target: Option<&String>, pending: bool| {
            let def = &self.data.fine_prints[&number];
            serde_json::json!({"number":number,"target":target,"values":def.values,"pending":pending})
        };
        let clauses: Vec<_> = self.fine_prints.iter().map(|&n| clause(n,self.fine_print_icons.get(&n),false))
            .chain(self.pending_fine_prints.iter().map(|(n,t)| clause(*n,t.as_ref(),true))).collect();
        serde_json::json!({"boss_fight":self.boss_fight,"hp":self.boss_hp,"max_hp":1500,
            "damage_to_next":150 - self.fine_print_counter % 150,"clauses":clauses})
    }

    /// Clauses 1-3: the landlord takes one copy of the most-held item of a rarity.
    fn steal_item_of_rarity(&mut self, rarity: &str) {
        let mut counts: HashMap<usize, usize> = HashMap::new();
        for item_id in &self.items_held {
            if self.data.items[*item_id].rarity == rarity {
                *counts.entry(*item_id).or_default() += 1;
            }
        }
        let Some(highest) = counts.values().copied().max() else {
            return;
        };
        let mut choices: Vec<usize> = counts
            .into_iter()
            .filter(|(_, count)| *count == highest)
            .map(|(item_id, _)| item_id)
            .collect();
        choices.sort_unstable();
        let pick = choices[self.rng.range(0, choices.len())];
        if let Some(position) = self.items_held.iter().position(|item| *item == pick) {
            self.items_held.remove(position);
            self.item_saved.remove(&pick);
        }
    }

    /// Clauses 5-7: the landlord empties one copy of the most-held symbol of a rarity.
    fn steal_symbol_of_rarity(&mut self, rarity: &str) {
        let mut counts: HashMap<usize, usize> = HashMap::new();
        for symbol in &self.deck {
            let def = &self.data.symbols[symbol.type_id as usize];
            if def.rarity == rarity {
                *counts.entry(symbol.type_id as usize).or_default() += 1;
            }
        }
        let Some(highest) = counts.values().copied().max() else {
            return;
        };
        let mut choices: Vec<usize> = counts
            .into_iter()
            .filter(|(_, count)| *count == highest)
            .map(|(type_id, _)| type_id)
            .collect();
        choices.sort_unstable();
        let pick = choices[self.rng.range(0, choices.len())] as u16;
        if let Some(position) = self.deck.iter().position(|symbol| symbol.type_id == pick) {
            self.board.remove_deck_indices(&[position]);
            self.deck.remove(position);
        }
    }

    fn has_group(&self, type_id: usize, group: &str) -> bool {
        self.data.symbols[type_id].groups.iter().any(|item| item == group)
    }

    fn neighbor_indexes(&self, x: usize, y: usize, exclude: usize) -> Vec<usize> {
        self.neighbor_indexes_with_fp22(x, y, exclude, true)
    }

    /// Godot `make_clumps()` checks 3x3 / telescope / protractor adjacency directly
    /// without applying Fine Print 22 vertical exclusion.
    fn clump_neighbor_indexes(&self, x: usize, y: usize, exclude: usize) -> Vec<usize> {
        self.neighbor_indexes_with_fp22(x, y, exclude, false)
    }

    fn neighbor_indexes_with_fp22(
        &self,
        x: usize,
        y: usize,
        exclude: usize,
        respect_fp22: bool,
    ) -> Vec<usize> {
        if self.spin_all_adjacent {
            let mut all = Vec::with_capacity(BOARD_SLOTS);
            for entry in self.board.slots.iter() {
                if let Some(index) = *entry {
                    if index != exclude {
                        all.push(index);
                    }
                }
            }
            return all;
        }
        let mut result = Vec::with_capacity(8);
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                // Fine print 22: symbols directly above or below are not adjacent.
                if respect_fp22 && dx == 0 && self.has_fine_print(22) {
                    continue;
                }
                let nx = x as i32 + dx;
                let ny = y as i32 + dy;
                if nx < 0
                    || nx >= BOARD_COLS as i32
                    || ny < 0
                    || ny >= BOARD_ROWS as i32
                {
                    continue;
                }
                if let Some(index) = self.board.slots[ny as usize * BOARD_COLS + nx as usize] {
                    if index != exclude && !result.contains(&index) {
                        result.push(index);
                    }
                }
            }
        }
        if self.spin_corner_adjacent {
            let corner = (x == 0 || x == BOARD_COLS - 1) && (y == 0 || y == BOARD_ROWS - 1);
            if corner {
                return self
                    .board
                    .slots
                    .iter()
                    .filter_map(|entry| *entry)
                    .filter(|index| *index != exclude)
                    .collect();
            }
            for (cx, cy) in [
                (0usize, 0usize),
                (0, BOARD_ROWS - 1),
                (BOARD_COLS - 1, 0),
                (BOARD_COLS - 1, BOARD_ROWS - 1),
            ] {
                if let Some(index) = self.board.slots[cy * BOARD_COLS + cx] {
                    if index != exclude && !result.contains(&index) {
                        result.push(index);
                    }
                }
            }
        }
        result
    }

    fn empty_neighbor_count_on(&self, board: &Board, x: usize, y: usize) -> i32 {
        let mut count = 0;
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                if nx < 0 || ny < 0 || nx >= BOARD_COLS as i32 || ny >= BOARD_ROWS as i32 {
                    continue;
                }
                if board.slots[ny as usize * BOARD_COLS + nx as usize].is_none() {
                    count += 1;
                }
            }
        }
        count
    }

    fn empty_neighbor_slots(&self, x: usize, y: usize) -> Vec<usize> {
        if self.spin_all_adjacent {
            return (0..BOARD_SLOTS)
                .filter(|&slot| self.board.slots[slot].is_none())
                .collect();
        }
        let mut result = Vec::with_capacity(8);        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                if dx == 0 && self.has_fine_print(22) {
                    continue;
                }
                let nx = x as i32 + dx;
                let ny = y as i32 + dy;
                if nx < 0
                    || nx >= BOARD_COLS as i32
                    || ny < 0
                    || ny >= BOARD_ROWS as i32
                {
                    continue;
                }
                let slot = ny as usize * BOARD_COLS + nx as usize;
                if self.board.slots[slot].is_none() && !result.contains(&slot) {
                    result.push(slot);
                }
            }
        }
        if self.spin_corner_adjacent {
            let corner = (x == 0 || x == BOARD_COLS - 1) && (y == 0 || y == BOARD_ROWS - 1);
            if corner {
                return (0..BOARD_SLOTS)
                    .filter(|&slot| self.board.slots[slot].is_none())
                    .collect();
            }
            for (cx, cy) in [
                (0usize, 0usize),
                (0, BOARD_ROWS - 1),
                (BOARD_COLS - 1, 0),
                (BOARD_COLS - 1, BOARD_ROWS - 1),
            ] {
                let slot = cy * BOARD_COLS + cx;
                if self.board.slots[slot].is_none() && !result.contains(&slot) {
                    result.push(slot);
                }
            }
        }
        result
    }

    fn empty_neighbor_count(&self, x: usize, y: usize) -> i32 {
        self.empty_neighbor_slots(x, y).len() as i32
    }

    fn pick_group(&mut self, group: &str) -> Option<usize> {
        self.pick_group_rarity(group, None)
    }

    fn pick_group_min(&mut self, group: &str, min: Rarity) -> Option<usize> {
        // `Rarity::Common` is the callers' "no minimum" marker.
        let min = if min == Rarity::Common {
            None
        } else {
            Some(min)
        };
        self.pick_group_rarity(group, min)
    }

    fn roll_ore_gems(&mut self, type_id: usize) -> Vec<usize> {
        let floor = if self.has_spin_essence("x_ray_machine_essence") {
            Rarity::VeryRare
        } else if self.has_item("x_ray_machine") {
            Rarity::Rare
        } else {
            Rarity::Common
        };
        let count = if self.data.symbols[type_id].name == "big_ore" {
            self.data.symbols[type_id].values.first().copied().unwrap_or(2.0) as usize
        } else { 1 };
        (0..count).filter_map(|_| self.pick_group_min("gem", floor)).collect()
    }

    /// Godot's `tiles_to_add` with a `group`: first roll a rarity with the
    /// per-rent symbol chances (effect stream), then pick a member of that
    /// rarity with another effect-stream draw.  Falls back to the other
    /// rarities in common/uncommon/rare/very_rare order.
    fn pick_group_rarity(&mut self, group: &str, min: Option<Rarity>) -> Option<usize> {
        let (uncommon, rare, very_rare) = self.spin_rarity_chances();
        // `Main.1.gd:2063-2068`: Fine Print 23 only divides `rarity_bonuses["symbols"]`
        // at end-of-spin right before post-spin symbol offers, never during in-spin
        // `tiles_to_add` / `change_type` group spawns (`Slot Icon.0.gd:2245`).
        let lucky = self.rarity_lucky_factor() * self.spin_rarity_penalty;
        let uncommon = uncommon * lucky;
        let rare = rare * lucky;
        let very_rare = very_rare * lucky;
        let roll = self.rng.unit();
        let mut pools: [Vec<usize>; 4] = Default::default();
        for (index, def) in self.data.symbols.iter().enumerate() {
            if !def.groups.iter().any(|item| item == group) {
                continue;
            }
            if let Some(rarity) = Rarity::parse(self.effective_symbol_rarity(index)) {
                pools[rarity as usize].push(index);
            }
        }
        let mut rarity = min.unwrap_or(Rarity::Common);
        // Godot starts from `min_rarity` (or common) and still lets the roll
        // upgrade the tier; only the upgrade chain is applied.
        if roll < very_rare && !pools[Rarity::VeryRare as usize].is_empty() {
            rarity = Rarity::VeryRare;
        } else if roll < very_rare + rare
            && rarity != Rarity::VeryRare
            && !pools[Rarity::Rare as usize].is_empty()
        {
            rarity = Rarity::Rare;
        } else if roll < very_rare + rare + uncommon
            && rarity != Rarity::Rare
            && rarity != Rarity::VeryRare
            && !pools[Rarity::Uncommon as usize].is_empty()
        {
            rarity = Rarity::Uncommon;
        }
        let mut order = vec![rarity];
        if min.is_none() {
            for candidate in [Rarity::Common, Rarity::Uncommon, Rarity::Rare, Rarity::VeryRare]
            {
                if candidate != rarity {
                    order.push(candidate);
                }
            }
        }
        for candidate in order {
            let pool = &pools[candidate as usize];
            if !pool.is_empty() {
                let pick = self.rng.range(0, pool.len());
                return Some(pool[pick]);
            }
        }
        None
    }

    fn rarity_lucky_factor(&self) -> f64 {
        self.spin_rarity_factor
    }

    /// Godot resets `rarity_bonuses` at the start of every spin and only the
    /// rarity-modifying icons that are actually displayed on that board
    /// multiply the chances.  Items (lucky/golden carrots, lucky cat) apply
    /// unconditionally.
    fn compute_rarity_factor(&self, entries: &[(usize, usize, usize)]) -> f64 {
        let cat_count = entries
            .iter()
            .filter(|(idx, _, _)| self.data.symbols[self.deck[*idx].type_id as usize].name == "cat")
            .count() as i32;
        let lucky_cats = self
            .items_held
            .iter()
            .filter(|id| self.data.items[**id].name == "lucky_cat")
            .count() as f64;
        let mut lucky = 1.0f64;
        if lucky_cats > 0.0 {
            let multiplier = self
                .data
                .item_index
                .get("lucky_cat")
                .map(|id| self.data.items[*id].values.first().copied().unwrap_or(1.0))
                .unwrap_or(1.0);
            lucky *= (multiplier * lucky_cats).powi(cat_count);
        }
        for item_id in &self.items_held {
            let item = &self.data.items[*item_id];
            if matches!(item.name.as_str(), "lucky_carrot" | "golden_carrot") {
                lucky *= item.values.first().copied().unwrap_or(1.0);
            }
        }
        lucky *= self.permanent_rarity_factor;
        let holy_water = self.has_item("holy_water");
        for (index, _, _) in entries.iter().copied() {
            let def = &self.data.symbols[self.deck[index].type_id as usize];
            if matches!(def.name.as_str(), "shiny_pebble" | "rabbit_fluff") {
                lucky *= def.values.first().copied().unwrap_or(1.0);
            } else if def.name == "hex_of_tedium" && !holy_water {
                let penalty = def.values.first().copied().unwrap_or(1.3);
                lucky *= (2.0 - penalty).max(0.0);
            }
        }
        lucky
    }

    /// Mirrors Godot's `_rl_add_effects` registration phase for symbols.
    ///
    /// Every random comparison in `add_conditional_effects` evaluates its
    /// `_sir_rand_range(...)` arguments eagerly, so these draws happen in
    /// column order before any icon is resolved.  The values are mostly
    /// discarded (a second roll decides the outcome at check time); arrows,
    /// dice and hex targets are decided here and reused later.
    /// Godot evaluates the reroll item's two random replacement rolls while
    /// registering item effects, before any symbol effects are registered.
    /// Those rolls are later used when a die comes up below the threshold.
    fn register_item_effects_pre_spin(&mut self) {
        self.reroll_d3_roll = None;
        self.reroll_d5_roll = None;
        for item_id in self.items_held.clone() {
            let item = &self.data.items[item_id];
            if item.name != "reroll" {
                continue;
            }
            // `floor(_itr_rand_range(values[0], values[1] + 1))`: d3 rolls
            // 1..3, d5 rolls 1..5.
            let d3 = (1.0 + self.rng.unit() * 3.0) as i32;
            let d5 = (1.0 + self.rng.unit() * 5.0) as i32;
            if self.reroll_d3_roll.is_none() {
                self.reroll_d3_roll = Some(d3);
            }
            if self.reroll_d5_roll.is_none() {
                self.reroll_d5_roll = Some(d5);
            }
        }
    }

    fn preregister_symbol_effects(
        &mut self,
        entries: &[(usize, usize, usize)],
    ) -> HashMap<usize, SpinPreRoll> {
        self.register_symbol_effect_rolls(entries,true)
    }

    fn register_symbol_effect_rolls(
        &mut self,
        entries: &[(usize,usize,usize)],
        count_display: bool,
    ) -> HashMap<usize,SpinPreRoll> {
        self.register_symbol_effect_rolls_with_prev(entries, count_display, &HashMap::new())
    }

    fn register_symbol_effect_rolls_with_prev(
        &mut self,
        entries: &[(usize,usize,usize)],
        count_display: bool,
        prev_types: &HashMap<usize, Vec<usize>>,
    ) -> HashMap<usize,SpinPreRoll> {
        let holy_water = self.has_item("holy_water") || self.holy_water_active;
        let mut result: HashMap<usize, SpinPreRoll> = HashMap::with_capacity(entries.len());
        for (index, x, y) in entries.iter().copied() {
            if count_display {self.deck[index].times_displayed += 1;}
            let current_type_id = self.deck[index].type_id as usize;
            let mut type_seq = prev_types.get(&index).cloned().unwrap_or_default();
            type_seq.push(current_type_id);
            let mut pre = SpinPreRoll::default();
            for type_id in type_seq {
                let name = self.data.symbols[type_id].name.clone();
                let values = self.data.symbols[type_id].values.clone();
                match name.as_str() {
                    "d3" | "d5" => {
                        let lucky = self.has_essence("lucky_dice_essence") || self.has_item("lucky_dice");
                        if !lucky {
                            let high = if name == "d3" {
                                values.get(1).copied().unwrap_or(3.0) as usize
                            } else {
                                values.get(1).copied().unwrap_or(5.0) as usize
                            };
                            pre.dice = Some(self.rng.range(1, high.max(2) + 1) as i32);
                        }
                    }
                    "seed" => {
                        if !self.has_fine_print(34) {
                            let _ = self.rng.unit();
                        }
                    }
                    "beehive" | "tomb" | "oyster" | "cow" | "goose" | "bartender" => {
                        let _ = self.rng.unit();
                    }
                    "chicken" => {
                        let _ = self.rng.unit();
                        let _ = self.rng.unit();
                    }
                    "chick" | "egg" => {
                        let _ = self.rng.unit();
                    }
                    "hex_of_thievery" | "hex_of_midas" => {
                        if !holy_water {
                            let _ = self.rng.unit();
                        }
                    }
                    "hex_of_emptiness" | "hex_of_hoarding" => {
                        if !holy_water && self.spins_left != 1 {
                            let _ = self.rng.unit();
                        }
                    }
                    "hex_of_destruction" => {
                        if count_display && !holy_water {
                            let possible: Vec<usize> = self
                                .neighbor_indexes(x, y, index)
                                .into_iter()
                                .filter(|neighbor| {
                                    self.data.symbols[self.deck[*neighbor].type_id as usize].name
                                        != "empty"
                                })
                                .collect();
                            if !possible.is_empty() {
                                let pick = possible[self.rng.range(0, possible.len())];
                                pre.destruction_target = Some(pick);
                                let _ = self.rng.unit();
                            }
                        }
                    }
                    "hex_of_draining" => {
                        if !holy_water {
                            let mut possible: Vec<usize> = self
                                .neighbor_indexes(x, y, index)
                                .into_iter()
                                .filter(|neighbor| {
                                    self.data.symbols[self.deck[*neighbor].type_id as usize].name
                                        != "empty"
                                })
                                .collect();
                            if !possible.is_empty() {
                                self.rng.shuffle(&mut possible);
                                if count_display {
                                    pre.draining_target = Some(possible[0]);
                                }
                                let _ = self.rng.unit();
                            }
                        }
                    }
                    "bronze_arrow" | "silver_arrow" | "golden_arrow" => {
                        let first = 1 + self.rng.range(0, 8);
                        let mut directions = vec![first];
                        if self.has_item("quiver") || self.has_spin_essence("quiver_essence") {
                            let mut remaining: Vec<usize> =
                                (1..=8).filter(|direction| *direction != first).collect();
                            let pick = self.rng.range(0, remaining.len());
                            directions.push(remaining.remove(pick));
                        }
                        pre.arrow_directions = directions;
                    }
                    _ => {}
                }
            }
            result.insert(index, pre);
        }
        result
    }

    /// `change_type(..., true)` re-registers the new form and its neighbours;
    /// the Reels transformation flag then re-registers the whole board. Random
    /// arguments are still evaluated, while already registered results (e.g.
    /// a die's first value) are retained. Neither pass counts another display.

    fn refresh_transformed_symbol_rolls_with_prev(
        &mut self,
        index: usize,
        entries: &[(usize, usize, usize)],
        exits: &[SymbolExit],
        prev_types: &HashMap<usize, Vec<usize>>,
    ) {
        let Some(&source)=entries.iter().find(|entry|entry.0==index) else {return;};
        let mut local=vec![source];
        for neighbor in self.neighbor_indexes(source.1,source.2,index) {
            if !exits.get(neighbor).map(|e| e.is_gone()).unwrap_or(false) {
                if let Some(&entry)=entries.iter().find(|entry|entry.0==neighbor) {local.push(entry);}
            }
        }
        let active:Vec<_>=entries.iter().copied().filter(|entry|!exits.get(entry.0).map(|e| e.is_gone()).unwrap_or(false)).collect();
        self.register_symbol_effect_rolls_with_prev(&local,false,prev_types);
        self.register_symbol_effect_rolls_with_prev(&active,false,prev_types);
    }

    fn refresh_board_after_new_item(
        &mut self,
        entries: &[(usize, usize, usize)],
        exits: &[SymbolExit],
        prev_types: &HashMap<usize, Vec<usize>>,
    ) {
        let active: Vec<_> = entries.iter().copied().filter(|e| !exits[e.0].is_gone()).collect();
        self.register_symbol_effect_rolls_with_prev(&active, false, prev_types);
    }

    /// The current form's coin value, before any prior forms in the same cell.
    /// Feeding and ordinary payouts must see the same temporary bonuses.
    fn spin_coin_components(&self, index: usize, x: usize, bonus: &[i32], mult: &[f64]) -> (i32,f64) {
        let type_id=self.deck[index].type_id as usize;
        let def=&self.data.symbols[type_id];
        let mut flat=bonus[index];
        if def.name != "eldritch_beast"
            && self.has_fine_print(26)
            && self.effective_symbol_rarity(type_id) == "very_rare"
        {
            flat -= self.fp_value(26, 0) as i32;
        }
        for (fp,group) in [(27,"eachother"),(33,"suit")] {
            if self.fp_affects(fp,&def.name) && def.groups.iter().any(|g|g==group) {flat-=self.fp_value(fp,0) as i32;}
        }
        for (name,fp) in [("d3",29),("d5",35)] {
            if def.name==name && self.has_fine_print(fp) {flat-=self.fp_value(fp,0) as i32;}
        }
        let mut multiplier = mult[index]
            * self.deck[index].effective_multiplier()
            * self.permanent_mult_for(def)
            * self.spin_column_mult[x];        if (def.name=="dwarf" && self.has_fine_print(28)) || (def.name=="monkey" && self.has_fine_print(32)) {
            multiplier*=0.5;
        }
        if def.groups.iter().any(|g|g=="scaler") && self.fp_affects(19,&def.name) {multiplier*=0.5;}
        (def.base_value+self.deck[index].bonus+self.permanent_bonus_for(def)+flat,multiplier)
    }

    fn apply_slow_bonus(
        &mut self,
        index: usize,
        name: &str,
        values: &[f64],
        spin_bonus: &mut [i32],
    ) {
        let flag_reduction = self
            .items_held
            .iter()
            .filter(|item_id| self.data.items[**item_id].name == "checkered_flag")
            .map(|item_id| {
                self.data.items[*item_id].values.first().copied().unwrap_or(0.0) as u32
            })
            .sum::<u32>()
            * u32::from(name != "crow");
        let fp12 = if self.fp_affects(12, name) {
            self.fp_value(12, 0) as u32
        } else {
            0
        };
        let threshold = (values.get(1).copied().unwrap_or(3.0) as u32)
            .saturating_sub(flag_reduction)
            + fp12;
        let instant = name != "crow" && self.has_spin_essence("checkered_flag_essence");
        if instant || self.deck[index].times_displayed >= threshold.max(1) {
            spin_bonus[index] += values.first().copied().unwrap_or(0.0) as i32;
            self.deck[index].times_displayed = 0;
        }
    }

    fn resolve_negative_value_effects(
        &self,
        entries: &[(usize, usize, usize)],
        mult: &[f64],
        spin_bonus: &mut [i32],
        prev_form_income: &[i32],
        tax_relief: i32,
        tax_essence_bonus: Option<i32>,
        fp16_pen: i32,
        tax_item_applied: &mut HashSet<usize>,
        tax_essence_applied: &mut HashSet<usize>,
        tax_essence_used: &mut bool,
        fp16_applied: &mut HashSet<usize>,
    ) {
        if tax_relief <= 0 && tax_essence_bonus.is_none() && fp16_pen <= 0 {
            return;
        }
        for (index, x, _) in entries.iter().copied() {
            let (sum, multiplier) = self.spin_coin_components(index, x, spin_bonus, mult);
            let mut base_value = spawned_value(sum, multiplier) + prev_form_income[index];
            if base_value < 0 && tax_relief > 0 && tax_item_applied.insert(index) {
                spin_bonus[index] += tax_relief;
                let (s2, m2) = self.spin_coin_components(index, x, spin_bonus, mult);
                base_value = spawned_value(s2, m2) + prev_form_income[index];
            }
            if base_value < 0 && tax_essence_applied.insert(index) {
                if let Some(bonus) = tax_essence_bonus {
                    spin_bonus[index] += bonus;
                    *tax_essence_used = true;
                    let (s2, m2) = self.spin_coin_components(index, x, spin_bonus, mult);
                    base_value = spawned_value(s2, m2) + prev_form_income[index];
                }
            }
            if base_value < 0 && fp16_pen > 0 && fp16_applied.insert(index) {
                spin_bonus[index] -= fp16_pen;
            }
        }
    }

    fn resolve_spin_effects(&mut self) -> i32 {
        self.spin_rarity_penalty = 1.0;
        self.spin_essence_triggers.clear();
        self.spin_effect_essences = self.essences_held.iter().copied().collect();
        self.spin_consumptions.clear();
        self.spin_dove_blocks.clear();
        self.board.adopt_slots();
        self.board.prune_invalid(self.deck.len());
        self.start_spin_diagnostics();
        let deck_len = self.deck.len();
        let mut spin_bonus = vec![0i32; deck_len];
        let mut prev_form_income = vec![0i32; deck_len];
        let mut dynamic_feeds: Vec<(usize,usize,f64)> = Vec::new();
        let mut consumer_payouts: Vec<(usize, usize, i32, bool)> = Vec::new();
        let mut mult = vec![1.0f64; deck_len];
        let mut uncond_slot_mult = [1.0f64; BOARD_SLOTS];
        let mut swap_essence_slot_mult = [1.0f64; BOARD_SLOTS];
        let mut exits = vec![SymbolExit::Present; deck_len];
        let mut giver_destroyed_after_target: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut deferred_givers: HashSet<usize> = HashSet::new();
        let mut transformed_in_place = vec![false; deck_len];
        let mut spawned: Vec<usize> = Vec::new();
        // Natural additions flush in effect order while no destruction is
        // pending. Once a victim is pending, queued additions wait for that
        // destruction batch. Death-triggered additions belong to the latter.
        let mut spawn_origins = std::collections::BTreeMap::new();
        let mut spawned_revivals: HashMap<usize,[u8;2]> = HashMap::new();
        // (deck index, x, y, coin per empty neighbour, destroy threshold,
        //  fine-print 36 keeps the symbol alive regardless of empty count)
        let mut void_effects: Vec<(usize, usize, usize, i32, i32, bool)> = Vec::new();
        let mut extra_income = 0i32;
        let mut item_gains_sink: Vec<(String, i32)> = Vec::new();
        let mut start_item_counts: HashMap<usize, usize> = HashMap::new();
        for &id in &self.items_held {
            *start_item_counts.entry(id).or_default() += 1;
        }
        let mut pre_spin_mining_picks = self
            .items_held
            .iter()
            .filter(|id| self.data.items[**id].name == "mining_pick")
            .count();
        let capsule_factor = self.capsule_multiplier();
        let looting_essence = self.data.essence_index.get("looting_glove_essence").copied()
            .filter(|id| self.essences_held.contains(id));
        let black_essence_rate = self.data.essence_index.get("black_pepper_essence")
            .filter(|id| self.essences_held.contains(id))
            .map(|id| self.data.essences[*id].values[0] as i32 * self.essence_count("black_pepper_essence")).unwrap_or(0);
        let void_essence_rate = self.data.essence_index.get("void_portal_essence")
            .filter(|id| self.essences_held.contains(id))
            .map(|id| self.data.essences[*id].values[0] as i32 * self.essence_count("void_portal_essence")).unwrap_or(0);

        // Godot resolves effects column by column (`for x` then `for y`), and
        // random effects consume the effect stream in that same order.
        let mut entries: Vec<(usize, usize, usize)> = Vec::new();
        for x in 0..BOARD_COLS {
            for y in 0..BOARD_ROWS {
                if let Some(index) = self.board.slots[y * BOARD_COLS + x] {
                    entries.push((index, x, y));
                }
            }
        }
        let mut dealt_type_counts: HashMap<u16, i32> = HashMap::new();
        for &(index, _, _) in &entries {
            *dealt_type_counts.entry(self.deck[index].type_id).or_default() += 1;
        }
        let dealt_max_same = dealt_type_counts.values().copied().max().unwrap_or(0);
        let dealt_all_different = dealt_type_counts.len() == entries.len();
        let dealt_triple_adjacent = !self.clumped_members_of(&entries, 3, None).is_empty();


        if let Some(essence_id) = self
            .data
            .essence_index
            .get("swapping_device_essence")
            .copied()
            .filter(|id| self.essences_held.contains(id))
        {
            let (need, factor) = {
                let def = &self.data.essences[essence_id];
                (
                    def.values.first().copied().unwrap_or(7.0) as i32,
                    def.values.get(2).copied().unwrap_or(2.0),
                )
            };
            if self.manual_decisions {
                if let Some((sa, sb)) = self.manual_swap_essence_slots.take() {
                    for slot in [sa, sb] {
                        if slot < BOARD_SLOTS {
                            if let Some(index) = self.board.slots[slot] {
                                mult[index] *= factor;
                            }
                            uncond_slot_mult[slot] *= factor;
                            swap_essence_slot_mult[slot] *= factor;
                        }
                    }
                    self.swapping_essence_swaps += 1;
                    *self.essence_saved.entry(essence_id).or_insert(0) += 1;
                    if self.swapping_essence_swaps >= need.max(1) {
                        self.try_destroy_essence(essence_id);
                    }
                }
            } else {
                let mut ranked: Vec<(i32, usize)> = entries
                    .iter()
                    .map(|(index, _, _)| (self.deck[*index].current_value(self.data), *index))
                    .collect();
                ranked.sort_unstable_by(|a, b| b.0.cmp(&a.0));
                for (_, index) in ranked.into_iter().take(2) {
                    mult[index] *= factor;
                    if let Some(slot) = self.board_slot_of(index) {
                        uncond_slot_mult[slot] *= factor;
                        swap_essence_slot_mult[slot] *= factor;
                    }
                }
                self.swapping_essence_swaps += 1;
                if self.swapping_essence_swaps >= need.max(1) {
                    self.try_destroy_essence(essence_id);
                }
            }
        }

        let mut destroy_turtle_item = false;
        let mut egg_became_chicken = false;

        self.spin_all_adjacent = self.has_essence("telescope_essence");
        self.spin_corner_adjacent = self.has_essence("protractor_essence");
        let telescope_copies = self
            .items_held
            .iter()
            .filter(|id| self.data.items[**id].name == "telescope")
            .count() as i32;
        if telescope_copies > 0 {
            let threshold = self
                .data
                .item_index
                .get("telescope")
                .map(|id| {
                    self.data.items[*id]
                        .values
                        .first()
                        .copied()
                        .unwrap_or(3.0)
                })
                .unwrap_or(3.0) as i32;
            self.telescope_saved += telescope_copies;
            while self.telescope_saved >= threshold.max(1) {
                self.telescope_saved -= threshold.max(1);
                self.spin_all_adjacent = true;
            }
        }
        let protractor_copies = self
            .items_held
            .iter()
            .filter(|id| self.data.items[**id].name == "protractor")
            .count() as i32;
        if protractor_copies > 0 {
            let threshold = self
                .data
                .item_index
                .get("protractor")
                .map(|id| {
                    self.data.items[*id]
                        .values
                        .first()
                        .copied()
                        .unwrap_or(3.0)
                })
                .unwrap_or(3.0) as i32;
            self.protractor_saved += protractor_copies;
            while self.protractor_saved >= threshold.max(1) {
                self.protractor_saved -= threshold.max(1);
                self.spin_corner_adjacent = true;
            }
        }
        let credit_card_copies = self
            .items_held
            .iter()
            .filter(|id| self.data.items[**id].name == "credit_card")
            .count() as i32;
        if credit_card_copies > 0 {
            let (threshold, extra) = self
                .data
                .item_index
                .get("credit_card")
                .map(|id| {
                    let values = &self.data.items[*id].values;
                    (
                        values.first().copied().unwrap_or(7.0) as i32,
                        values.get(1).copied().unwrap_or(17.0) as usize,
                    )
                })
                .unwrap_or((7, 17));
            self.credit_card_saved += credit_card_copies;
            while self.credit_card_saved >= threshold.max(1) {
                self.credit_card_saved -= threshold.max(1);
                self.pending_extra_symbol_choices += extra * credit_card_copies as usize;
            }
        }
        if let Some(essence_id) = self
            .data
            .essence_index
            .get("credit_card_essence")
            .copied()
            .filter(|id| self.essences_held.contains(id))
        {
            let extra = self.data.essences[essence_id]
                .values
                .first()
                .copied()
                .unwrap_or(27.0) as usize;
            self.pending_extra_symbol_choices += extra;
            self.try_destroy_essence(essence_id);
        }

        // Conversion effects register before this spin consumes an essence.
        let quigley_conversion = self.has_item("quigley_the_wolf") || self.quigley_active;
        self.tick_trigger_essences(&entries);
        self.spin_rarity_factor = self.compute_rarity_factor(&entries);
        // Quigley the Wolf turns every displayed dog into a wolf when the
        // item is held (`change_type` preserves the dog's `prev_data` payout,
        // including its doglikes +2 bonus and modifiers, outside wolf multipliers).
        let mut prev_types: HashMap<usize, Vec<usize>> = HashMap::new();
        if quigley_conversion {
            if let Some(wolf) = self.data.symbol_id("wolf") {
                self.try_trigger_rusty_gear_essence(&entries);
                for (index, x, y) in entries.iter().copied() {
                    let dog_tid = self.deck[index].type_id as usize;
                    if self.data.symbols[dog_tid].name == "dog" {
                        prev_form_income[index] += self.quigley_dog_prev_value(index, x, y);
                        prev_types.entry(index).or_default().push(dog_tid);
                        self.reset_transformed_symbol_stats(index, wolf);
                        self.deck[index].times_displayed = 0;
                        transformed_in_place[index] = true;
                        self.try_trigger_rusty_gear_essence(&entries);
                    }
                }
            }
        }

        let mut dove_protected = vec![false; deck_len];
        for (index,x,y) in entries.iter().copied() {
            if self.data.symbols[self.deck[index].type_id as usize].name == "dove" {
                for neighbor in self.neighbor_indexes(x,y,index) { dove_protected[neighbor] = true; }
            }
        }
        let mut dove_attempts = HashSet::new();
        let dove_destroyed: Vec<std::cell::Cell<bool>> = (0..deck_len)
            .map(|_| std::cell::Cell::new(false))
            .collect();
        let cannot_destroy: Vec<bool> = self.deck.iter().map(|symbol| {
            let def = &self.data.symbols[symbol.type_id as usize];
            (def.name == "spirit" && self.has_item("undertaker"))
                || (def.name == "coin" && self.has_fine_print(20))
                || (def.name == "egg" && self.has_fine_print(21))
                || (def.groups.iter().any(|g| g == "chest") && self.fp_affects(10,&def.name))
                || (def.groups.iter().any(|g| g == "void") && self.fp_affects(36,&def.name))
        }).collect();
        let mut can_destroy = |target: usize| {
            if cannot_destroy[target] {
                false
            } else if dove_protected[target] {
                dove_attempts.insert(target);
                dove_destroyed[target].set(true);
                false
            } else {
                true
            }
        };
        let mut deferred_dove_attempts: Vec<usize> = Vec::new();
        let mut dove_giver_blocks: HashSet<usize> = HashSet::new();

        // Reverse adjacency effects: symbols carrying these groups gain a
        // bonus for every adjacent source symbol (dog/bee/omelette).
        let dog_bonus = self
            .data
            .symbol_id("dog")
            .and_then(|id| self.data.symbols[id].values.first().copied())
            .unwrap_or(2.0) as i32;
        let bee_bonus = self
            .data
            .symbol_id("bee")
            .and_then(|id| self.data.symbols[id].values.get(1).copied())
            .unwrap_or(1.0) as i32;
        let omelette_bonus = self
            .data
            .symbol_id("omelette")
            .and_then(|id| self.data.symbols[id].values.first().copied())
            .unwrap_or(2.0) as i32;

        let mut ninja_mouse_targets = HashSet::new();
        let mut rusty_gear_targets = HashSet::new();
        let mut rusty_gear_done = false;
        // `tax_evasion` (`Item.0.gd:2826`) and Fine Print 16 (`Slot Icon.0.gd:4733`)
        // are registered with `"push_front": true`, so they evaluate before normal
        // item flat bonuses such as `birdhouse` (`Item.0.gd:2812`).
        let tax_relief: i32 = self
            .items_held
            .iter()
            .filter(|id| self.data.items[**id].name == "tax_evasion")
            .map(|id| {
                self.data.items[*id]
                    .values
                    .first()
                    .copied()
                    .unwrap_or(1.0) as i32
            })
            .sum();
        let tax_essence = self
            .data
            .essence_index
            .get("tax_evasion_essence")
            .copied();
        let tax_essence_bonus = tax_essence
            .filter(|id| self.essences_held.contains(id))
            .map(|id| {
                self.data.essences[id]
                    .values
                    .first()
                    .copied()
                    .unwrap_or(25.0) as i32
            });
        let fp16_pen = if self.has_fine_print(16) {
            self.fp_value(16, 0) as i32
        } else {
            0
        };
        let mut tax_item_applied = HashSet::new();
        let mut tax_essence_applied = HashSet::new();
        let mut tax_essence_used = false;
        let mut fp16_applied = HashSet::new();
        let mut crow_penalized = HashSet::new();
        for &(index, _, _) in &entries {
            let def = &self.data.symbols[self.deck[index].type_id as usize];
            if def.name == "crow" {
                let fp12 = if self.fp_affects(12, "crow") {
                    self.fp_value(12, 0) as u32
                } else {
                    0
                };
                let threshold = (def.values.get(1).copied().unwrap_or(4.0) as u32 + fp12).max(1);
                if self.deck[index].times_displayed + 1 >= threshold {
                    spin_bonus[index] += def.values.first().copied().unwrap_or(-3.0) as i32;
                    crow_penalized.insert(index);
                }
            }
        }
        self.resolve_negative_value_effects(
            &entries,
            &mult,
            &mut spin_bonus,
            &prev_form_income,
            tax_relief,
            tax_essence_bonus,
            fp16_pen,
            &mut tax_item_applied,
            &mut tax_essence_applied,
            &mut tax_essence_used,
            &mut fp16_applied,
        );
        for item_id in self.items_held.clone() {
            let item = &self.data.items[item_id];
            let name = item.name.clone();
            let v0 = item.values.first().copied().unwrap_or(0.0);
            let v1 = item.values.get(1).copied().unwrap_or(0.0);
            let v2 = item.values.get(2).copied().unwrap_or(0.0);
            let flat: Option<(bool, &[&str], f64)> = match name.as_str() {
                "fruit_basket" => Some((true, &["fruit"][..], v0)),
                "cleaning_rag" => Some((true, &["gem"][..], v0)),
                "birdhouse" => Some((true, &["bird"][..], v0)),
                "happy_hour" => Some((true, &["booze"][..], v0)),
                "kyle_the_kernite" => Some((true, &["kyle"][..], v0)),
                "anthropology_degree" => Some((true, &["human"][..], v0)),
                "ritual_candle" => Some((true, &["fossillikes"][..], v0)),
                "holy_water" => Some((true, &["hex"][..], v0)),
                "chicken_coop" => Some((true, &["chickenstuff"][..], v2)),
                "nori_the_rabbit" => Some((false, &["rabbit", "rabbit_fluff"][..], v0)),
                "pizza_the_cat" => Some((false, &["cat"][..], v0)),
                "quigley_the_wolf" => Some((false, &["wolf"][..], v0)),
                "ricky_the_banana" => Some((false, &["banana", "banana_peel"][..], v0)),
                "rain_cloud" => Some((false, &["rain"][..], v0)),
                "watering_can" => Some((false, &["seed"][..], v1)),
                _ => None,
            };
            if let Some((is_group, tags, amount)) = flat {
                for (index, _, _) in entries.iter().copied() {
                    let type_id = self.deck[index].type_id as usize;
                    let hit = tags.iter().any(|tag| {
                        if is_group {
                            self.has_group(type_id, tag)
                        } else {
                            self.data.symbols[type_id].name == *tag
                        }
                    });
                    if hit {
                        spin_bonus[index] += amount as i32;
                    }
                }
            }
            let mult_tag: Option<(bool, &str, f64)> = match name.as_str() {
                "wanted_poster" => Some((false, "thief", v0)),
                "jackolantern" => Some((true, "halloween", v0)),
                "maxwell_the_bear" => Some((false, "bear", v0)),
                "dwarven_anvil" => Some((false, "dwarf", v0)),
                "oswald_the_monkey" => Some((false, "monkey", v0)),
                "black_cat" => Some((false, "cat", v2)),
                "lucky_carrot" | "golden_carrot" => Some((false, "rabbit", v1)),
                "triple_coins" => Some((false, "coin", v0)),
                _ => None,
            };
            if let Some((is_group, tag, amount)) = mult_tag {
                for (index, _, _) in entries.iter().copied() {
                    let type_id = self.deck[index].type_id as usize;
                    let hit = if is_group {
                        self.has_group(type_id, tag)
                    } else {
                        self.data.symbols[type_id].name == tag
                    };
                    if hit {
                        mult[index] *= amount;
                    }
                }
            }
            if name == "rusty_gear" && !rusty_gear_done {
                rusty_gear_done = true;
                let threshold = v0.max(1.0) as usize;
                let factor = if v1 > 1.0 { v1 } else { 2.0 };
                for index in self.clumped_members_of(&entries, threshold, None) {
                    if !exits[index].is_gone() && rusty_gear_targets.insert(index) {
                        mult[index] *= factor;
                    }
                }
            }
            if name == "lefty_the_rabbit" {
                let need = v0.max(1.0) as i32;
                self.lefty_saved += 1;
                if let Some(fluff) = self.data.symbol_id("rabbit_fluff") {
                    while self.lefty_saved >= need {
                        spawn_origins.insert(spawned.len(),usize::MAX); // item stage
                        spawned.push(fluff);
                        self.lefty_saved -= need;
                    }
                }
                let factor = if v1 > 1.0 { v1 } else { 2.0 };
                for (index, x, _) in entries.iter().copied() {
                    if x != 0 || exits[index].is_gone() {
                        continue;
                    }
                    let symbol_name = self.data.symbols[self.deck[index].type_id as usize]
                        .name
                        .as_str();
                    if symbol_name == "rabbit" || symbol_name == "rabbit_fluff" {
                        mult[index] *= factor;
                    }
                }
            }
            let flat_income = match name.as_str() {
                "pool_ball" | "horseshoe" | "bowling_ball" | "four_leaf_clover"
                | "coin_on_a_string" => v0 as i32,
                // Pink pepper pays when a reward is skipped, not every spin.
                "egg_carton" => self.stored_eggs.min(v1 as i32) * v0 as i32,
                "fish_bowl" => self.stored_goldfish * v0 as i32,
                _ => 0,
            };
            extra_income += flat_income;
            match name.as_str() {
                "dwarven_anvil" => {} // Enables ore targets in the dwarf's own effect.
                "ninja_and_mouse" => {
                    for (index,x,y) in entries.iter().copied() {
                        let name = self.data.symbols[self.deck[index].type_id as usize].name.as_str();
                        let wanted = match name { "ninja" => "mouse", "mouse" => "ninja", _ => continue };
                        if self.neighbor_indexes(x,y,index).iter().any(|&n| self.data.symbols[self.deck[n].type_id as usize].name == wanted) {
                            mult[index] *= v0;
                            ninja_mouse_targets.insert(index);
                        }
                    }
                }
                "fifth_ace" => {
                    for (index, x, y) in entries.iter().copied() {
                        let name = self.data.symbols[self.deck[index].type_id as usize].name.clone();
                        let (wanted, amount) = match name.as_str() {
                            "clubs" | "spades" => (["diamonds", "hearts"], v0),
                            "diamonds" | "hearts" => (["clubs", "spades"], v1),
                            _ => continue,
                        };
                        for neighbor in self.neighbor_indexes(x, y, index) {
                            let other =
                                self.data.symbols[self.deck[neighbor].type_id as usize].name.clone();
                            if wanted.contains(&other.as_str()) {
                                spin_bonus[index] += amount as i32;
                            }
                        }
                    }
                }
                "turtle_and_rabbit" => {
                    let rabbit_left = entries.iter().any(|(index, x, _)| {
                        *x == 0
                            && self.data.symbols[self.deck[*index].type_id as usize].name == "rabbit"
                    });
                    let turtle_right = entries.iter().any(|(index, x, _)| {
                        *x == BOARD_COLS - 1
                            && self.data.symbols[self.deck[*index].type_id as usize].name == "turtle"
                    });
                    if rabbit_left && turtle_right {
                        extra_income += v0 as i32;
                        destroy_turtle_item = true;
                    }
                }
                "lockpick" | "grave_robber" => {
                    // Godot evaluates item conditional effects in
                    // `check_effects`, after every symbol effect has been
                    // registered, so the roll must not happen in this
                    // pre-registration pass.  Handled below.
                }
                "guillotine" => {
                    if !self.has_fine_print(18) {
                        for (index, _, _) in entries.iter().copied() {
                            if self.data.symbols[self.deck[index].type_id as usize].name
                                == "billionaire"
                            {
                                if can_destroy(index) { exits[index] = SymbolExit::Destroyed; }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        // Registration phase: consume the effect stream in column order
        // exactly like Godot's `_rl_add_effects`.
        self.register_item_effects_pre_spin();
        let pre_rolls = self.preregister_symbol_effects(&entries);
        // Godot 把锁匠/盗墓者的“概率摧毁”效果挂在图标自身上，等这个图标
        // 被检查时才掷点。所以摇号必须发生在该图标的回合，而不是所有符号
        // 之前；否则整条 effect 流会提前错位一格。
        let mut item_destroy_chances: Vec<(&'static str, f64)> = Vec::new();
        if self.has_spin_essence("lockpick_essence") {
            let id = self.data.essence_index["lockpick_essence"];
            item_destroy_chances.push(("chest",self.data.essences[id].values[1]));
        }
        {
            let mut seen: Vec<String> = Vec::new();
            for item_id in self.items_held.clone() {
                let item = &self.data.items[item_id];
                let name = item.name.clone();
                let group = match name.as_str() {
                    "lockpick" => "chest",
                    "grave_robber" => "spiritbox",
                    _ => continue,
                };
                if seen.contains(&name) {
                    continue;
                }
                seen.push(name.clone());
                let copies = self
                    .items_held
                    .iter()
                    .filter(|id| self.data.items[**id].name == name)
                    .count();
                let chance = item.values.first().copied().unwrap_or(0.0) * copies as f64;
                item_destroy_chances.push((group, chance));
            }
        }
        if let Some(lefty_essence) = self
            .data
            .essence_index
            .get("lefty_the_rabbit_essence")
            .copied()
            .filter(|id| self.essences_held.contains(id))
        {
            let def = &self.data.essences[lefty_essence];
            let need = def.values.first().copied().unwrap_or(6.0) as i32;
            let factor = def.values.get(1).copied().unwrap_or(3.0);
            let mut shown = 0;
            for (index, x, _) in entries.iter().copied() {
                if exits[index].is_gone() {
                    continue;
                }
                let symbol_name =
                    self.data.symbols[self.deck[index].type_id as usize].name.as_str();
                if symbol_name == "rabbit" || symbol_name == "rabbit_fluff" {
                    shown += 1;
                    if x == 0 {
                        mult[index] *= factor;
                    }
                }
            }
            if shown >= need.max(1) {
                self.try_destroy_essence(lefty_essence);
            }
        }
        if destroy_turtle_item {
            self.items_held
                .retain(|item_id| self.data.items[*item_id].name != "turtle_and_rabbit");
        }

        let mut dog_targets: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
        let mut omelette_targets: std::collections::BTreeSet<usize> =
            std::collections::BTreeSet::new();

        // Godot registers reverse adjacency effects for every displayed icon
        // before any effect resolves, so destruction order does not matter.
        // A dog/omelette gains its flat bonus only once per spin
        // (`one_time` effects are deduplicated per target), while a bee gains
        // its bonus for every adjacent beelikes symbol.
        for (index, x, y) in entries.iter().copied() {
            let type_id = self.deck[index].type_id as usize;
            let neighbors = self.neighbor_indexes(x, y, index);
            if self.has_group(type_id, "doglikes") {
                for n in &neighbors {
                    if self.data.symbols[self.deck[*n].type_id as usize].name == "dog" {
                        dog_targets.insert(*n);
                    }
                }
            }
            if self.has_group(type_id, "omelettestuff") {
                for n in &neighbors {
                    if self.data.symbols[self.deck[*n].type_id as usize].name == "omelette" {
                        omelette_targets.insert(*n);
                    }
                }
            }
            if self.has_group(type_id, "beelikes") {
                for n in &neighbors {
                    if self.data.symbols[self.deck[*n].type_id as usize].name == "bee" {
                        spin_bonus[*n] += bee_bonus;
                    }
                }
            }
        }
        for &n in &dog_targets {
            spin_bonus[n] += dog_bonus;
        }
        for &n in &omelette_targets {
            spin_bonus[n] += omelette_bonus;
        }

        // Every displayed void symbol registers its empty-cell effect at the
        // start of the spin, even one destroyed before its own turn arrives.
        for (index, x, y) in entries.iter().copied() {
            let def = &self.data.symbols[self.deck[index].type_id as usize];
            if matches!(def.name.as_str(), "void_fruit" | "void_creature" | "void_stone") {
                void_effects.push((
                    index,
                    x,
                    y,
                    def.values.first().copied().unwrap_or(1.0) as i32,
                    def.values.get(1).copied().unwrap_or(0.0) as i32,
                    self.fp_affects(36, &def.name),
                ));
            }
        }

        // Removal has priority over destruction, but every registered
        // geologist/pirate consumer can still grow from the removed victim.
        // This is independent of the columns in which the consumers appear.
        for (index,x,y) in entries.iter().copied() {
            if self.data.symbols[self.deck[index].type_id as usize].name != "diver" { continue; }
            let gain = self.data.symbols[self.deck[index].type_id as usize].values[0] as i32;
            for n in self.neighbor_indexes(x,y,index) {
                if self.has_group(self.deck[n].type_id as usize,"poslikes") && self.can_remove_symbol(n) {
                    exits[n] = SymbolExit::Removed;
                    self.deck[index].bonus += gain;
                    consumer_payouts.push((index, n, gain, true));
                }
            }
        }

        // Consumer effects are registered on the victim before checking any
        // icon. Roll an ore's death additions at that victim's column-order
        // turn, even if its miner/dwarf/geologist is visited later by this
        // implementation. Deferring these draws until the final death pass
        // incorrectly lets later grave-robber or generator rolls go first.
        // Only preselect identities here: removal, protection, payouts and
        // the actual newborn placement retain their existing phases.
        let mut ore_targets = HashSet::new();
        for (source,x,y) in entries.iter().copied() {
            let source_name = self.data.symbols[self.deck[source].type_id as usize].name.as_str();
            let group = match source_name {
                "miner" => "minerlikes",
                "archaeologist" => "archlikes",
                "dwarf" if self.has_item("dwarven_anvil") => "minerlikes",
                _ => continue,
            };
            for target in self.neighbor_indexes(x,y,source) {
                let def = &self.data.symbols[self.deck[target].type_id as usize];
                if matches!(def.name.as_str(),"ore"|"big_ore") && self.has_group(self.deck[target].type_id as usize,group) {
                    ore_targets.insert(target);
                }
            }
        }
        let mut hex_destructions_by_target: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
        for (entry_pos, &(hex_index, _, _)) in entries.iter().enumerate() {
            if let Some(target) = pre_rolls.get(&hex_index).and_then(|pre| pre.destruction_target) {
                hex_destructions_by_target
                    .entry(target)
                    .or_default()
                    .push((entry_pos, hex_index));
            }
        }
        let mut surviving_arrows: Vec<(usize, usize, usize, f64, Vec<usize>)> = Vec::new();
        let mut hustler_granted: HashSet<usize> = HashSet::new();
        let mut mine_granted: HashSet<usize> = HashSet::new();
        let mut ore_spawned = HashSet::new();
        let mut diamond_eachother_applied: HashMap<usize, i32> = HashMap::new();
        let mut coal_transformed: Vec<(usize, usize, usize, usize)> = Vec::new();
        // Wine matures at `times_displayed == threshold` even if an eater
        // destroys it earlier in the pass (`dwarf` then sees the +1 bonus).
        for &(index, _, _) in &entries {
            let type_id = self.deck[index].type_id as usize;
            let def = &self.data.symbols[type_id];
            if def.name == "wine" && !self.fp_affects(15, "wine") {
                let need = def.values.get(1).copied().unwrap_or(8.0) as u32;
                if self.deck[index].times_displayed == need {
                    self.deck[index].bonus += def.values.first().copied().unwrap_or(1.0) as i32;
                }
            }
        }        for (entry_pos, (index, x, y)) in entries.iter().copied().enumerate() {
            let mut tomb_rolled = false;
            if !exits[index].is_gone()
                && self.data.symbols[self.deck[index].type_id as usize].name == "tomb"
                && item_destroy_chances.iter().any(|(group, _)| *group == "spiritbox")
            {
                let type_id = self.deck[index].type_id as usize;
                let chance = self.data.symbols[type_id].values.first().copied().unwrap_or(6.0);
                if !self.fp_affects(13, "tomb")
                    && self.rng.unit() * 100.0 < chance * self.spawn_multiplier()
                {
                    if let Some(spirit) = self.data.symbol_id("spirit") {
                        let order = spawned.len();
                        spawned.push(spirit);
                        spawn_origins.insert(order, index);
                        self.note_spawner_spawns(1);
                    }
                }
                tomb_rolled = true;
            }
            if !exits[index].is_gone() && !item_destroy_chances.is_empty() {
                let type_id = self.deck[index].type_id as usize;
                for (group, chance) in item_destroy_chances.iter().copied() {
                    if group == "chest"
                        && self.has_group(type_id, "chest")
                        && self.neighbor_indexes(x, y, index).into_iter().any(|n| {
                            !exits[n].is_gone()
                                && matches!(
                                    self.data.symbols[self.deck[n].type_id as usize].name.as_str(),
                                    "key" | "magic_key"
                                )
                        })
                    {
                        continue;
                    }
                    if self.has_group(type_id, group) && self.rng.unit() * 100.0 < chance {
                        if can_destroy(index) { exits[index] = SymbolExit::Destroyed; }
                        break;
                    }
                }
            }
            if let Some(hexes) = hex_destructions_by_target.get(&index).cloned() {
                let hex_chance_allowed = !self.fp_affects(13, "hex_of_destruction");
                for (hex_pos, hex_idx) in hexes {
                    if hex_pos < entry_pos && !exits[index].is_gone() {
                        let hex_type = self.deck[hex_idx].type_id as usize;
                        let mut chance = self.data.symbols[hex_type].values.first().copied().unwrap_or(30.0);
                        if self.fp_affects(8, "hex_of_destruction") {
                            chance *= self.fp_value(8, 0).max(1.0);
                        }
                        if hex_chance_allowed && self.rng.unit() * 100.0 < chance {
                            let def = &self.data.symbols[self.deck[index].type_id as usize];
                            let blocked = def.name == "empty"
                                || (def.name == "egg" && self.fp_affects(21, "egg"))
                                || (def.groups.iter().any(|group| group == "chest")
                                    && self.fp_affects(10, &def.name))
                                || (def.groups.iter().any(|group| group == "void")
                                    && self.fp_affects(36, &def.name));
                            if !blocked && can_destroy(index) {
                                let _ = self.rng.unit();
                                self.note_consumption(hex_idx, index);
                                exits[index] = SymbolExit::Destroyed;
                            }
                        }
                    }
                }
            }
            let type_id = self.deck[index].type_id as usize;
            let name = self.data.symbols[type_id].name.clone();
            let values = self.data.symbols[type_id].values.clone();
            let neighbors = self.neighbor_indexes(x, y, index);
            if matches!(name.as_str(),"ore"|"big_ore")
                && exits[index] != SymbolExit::Removed
                && (exits[index].is_destroyed() || ore_targets.contains(&index))
                && !cannot_destroy[index] && !dove_protected[index]
                && !self.fp_affects(15,&name)
            {
                let gems = self.roll_ore_gems(type_id);
                let before = spawned.len();
                spawned.extend(gems);
                for order in before..spawned.len() {
                    spawn_origins.insert(order, index);
                }
                ore_spawned.insert(index);
            }
            if exits[index].is_gone() {
                // Godot registers every icon's conditional effects before any
                // of them resolves, so an icon destroyed or removed earlier in the
                // pass still applies the deterministic outgoing and positional
                // effects it already registered.
                let v0 = values.first().copied().unwrap_or(0.0);
                match name.as_str() {
                    "bee" | "light_bulb" | "dame" | "dwarven_anvil" | "chef" => {
                        let tag = match name.as_str() {
                            "bee" => "beelikes",
                            "light_bulb" | "dame" => "gem",
                            "chef" => "food",
                            _ => "dwarflikes",
                        };
                        for n in &neighbors {
                            if self.has_group(self.deck[*n].type_id as usize, tag) {
                                self.grow_when_buffed(*n);
                                mult[*n] *= v0.max(1.0);
                            }
                        }
                    }
                    "beastmaster" | "witch" | "farmer" | "sun" | "moon"
                    | "king_midas" => {
                        let tag = match name.as_str() {
                            "beastmaster" => "animal",
                            "witch" => "witchlikes",
                            "farmer" => "farmerlikes",
                            "moon" => "night",
                            _ => "",
                        };
                        for n in &neighbors {
                            let target = self.deck[*n].type_id as usize;
                            let hit = if tag.is_empty() {
                                self.data.symbols[target].name
                                    == if name == "sun" { "flower" } else { "coin" }
                            } else {
                                self.has_group(target, tag)
                            };
                            if hit {
                                self.grow_when_buffed(*n);
                                mult[*n] *= if name == "sun" { 5.0 } else if name == "moon" { 3.0 } else if name == "king_midas" { 3.0 } else { v0.max(1.0) };
                            }
                        }
                    }
                    "cat" | "mouse" | "bear" | "miner" | "toddler" | "goldfish"
                    | "hooligan" | "mrs_fruit" | "monkey" | "dwarf" | "general_zaroff" => {
                        let (tag, target_name) = match name.as_str() {
                            "cat" => ("", "milk"),
                            "mouse" => ("", "cheese"),
                            "bear" => ("", "honey"),
                            "goldfish" => ("", "bubble"),
                            "miner" => ("minerlikes", ""),
                            "toddler" => ("toddlerlikes", ""),
                            "hooligan" => ("spiritbox", ""),
                            "mrs_fruit" => ("fruitlikes", ""),
                            "monkey" => ("monkeylikes", ""),
                            "general_zaroff" => ("human", ""),
                            _ => ("dwarflikes", ""),
                        };
                        let gain = match name.as_str() {
                            "cat" | "miner" | "toddler" | "goldfish" | "hooligan"
                            | "general_zaroff" => v0 as i32,
                            "mouse" | "bear" => v0 as i32,
                            _ => 0,
                        };
                        for n in &neighbors {
                            let target = self.deck[*n].type_id as usize;
                            let hit = if tag.is_empty() {
                                self.data.symbols[target].name == target_name
                            } else {
                                self.has_group(target, tag)
                            };
                            if !hit {
                                continue;
                            }
                            if !can_destroy(*n) { continue; }
                            if !exits[*n].is_gone() { exits[*n] = SymbolExit::Destroyed; } self.note_consumption(index, *n);
                            if name == "cat" {
                                spin_bonus[index] += gain;
                                consumer_payouts.push((index, *n, gain, false));
                            } else if name == "mrs_fruit" {
                                let fruit_gain = v0 as i32;
                                self.deck[index].bonus += fruit_gain;
                                consumer_payouts.push((index, *n, fruit_gain, true));
                            } else if name == "monkey" || name == "dwarf" {
                                dynamic_feeds.push((index,*n,v0));
                                consumer_payouts.push((index, *n, 0, false));
                            } else {
                                spin_bonus[index] += gain;
                                consumer_payouts.push((index, *n, gain, false));
                            }
                        }
                    }
                    "anchor" => {
                        if (x == 0 || x == BOARD_COLS - 1) && (y == 0 || y == BOARD_ROWS - 1) {
                            spin_bonus[index] += v0 as i32;
                        }
                    }
                    "crab" => {
                        for (other, _, other_y) in entries.iter().copied() {
                            if other != index
                                && other_y == y
                                && self.data.symbols[self.deck[other].type_id as usize].name == "crab"
                            {
                                spin_bonus[other] += v0 as i32;
                            }
                        }
                    }
                    "snail" | "turtle" | "owl" | "sloth" | "robin_hood" => {
                        self.apply_slow_bonus(index, &name, &values, &mut spin_bonus);
                    }
                    "d3" | "d5" => {
                        let high = values.get(1).copied().unwrap_or(if name == "d3" { 3.0 } else { 5.0 }) as i32;
                        let (bonus, face) = self.roll_die_with_face(&name, high, pre_rolls.get(&index).and_then(|pre| pre.dice), spin_bonus[index]);
                        spin_bonus[index] += bonus;
                        if face == 1 {
                            for (other, _, _) in entries.iter().copied() {
                                if self.data.symbols[self.deck[other].type_id as usize].name == "gambler"
                                    && !exits[other].is_gone() && can_destroy(other) {
                                    self.note_consumption(index, other);
                                    exits[other] = SymbolExit::Destroyed;
                                }
                            }
                        }
                        if self.has_spin_essence("lucky_dice_essence") {
                            let id = self.data.essence_index["lucky_dice_essence"];
                            spin_bonus[index] += self.data.essences[id].values[1] as i32;
                            *self.essence_saved.entry(id).or_default() += 1;
                        }
                    }
                    "hex_of_draining" if !self.has_item("holy_water") && !self.holy_water_active => {
                        let mut chance = values.first().copied().unwrap_or(30.0);
                        if self.fp_affects(8, "hex_of_draining") {
                            chance *= self.fp_value(8, 0).max(1.0);
                        }
                        if let Some(target) = pre_rolls
                            .get(&index)
                            .and_then(|pre| pre.draining_target)
                        {
                            if !self.fp_affects(13, "hex_of_draining") && self.rng.unit() * 100.0 < chance {
                                mult[target] = 0.0;
                            }
                        }
                    }
                    "buffing_powder" if !self.fp_affects(37, "buffing_powder") => {
                        let copies = self.capsule_multiplier();
                        let multiplier = v0.max(1.0).powi(copies);
                        for n in &neighbors {
                            self.grow_when_buffed_by(*n, true);
                            mult[*n] *= multiplier;
                            if prev_form_income[*n] > 0
                                && prev_types.get(n).is_some_and(|v| {
                                    v.first()
                                        .is_some_and(|&tid| self.data.symbols[tid].name == "dog")
                                })
                            {
                                prev_form_income[*n] =
                                    (prev_form_income[*n] as f64 * multiplier).round() as i32;
                            }
                        }
                        for nslot in self.adjacent_slots(x, y) {
                            uncond_slot_mult[nslot] *= multiplier;
                        }
                    }
                    "bronze_arrow" | "silver_arrow" | "golden_arrow" => {
                        let offsets = [
                            (-1i32, -1i32),
                            (0, -1),
                            (1, -1),
                            (1, 0),
                            (1, 1),
                            (0, 1),
                            (-1, 1),
                            (-1, 0),
                        ];
                        let chosen = pre_rolls
                            .get(&index)
                            .map(|pre| pre.arrow_directions.clone())
                            .filter(|directions| !directions.is_empty())
                            .unwrap_or_else(|| {
                                let first = 1 + self.rng.range(0, 8);
                                let mut directions = vec![first];
                                if self.has_item("quiver") || self.has_spin_essence("quiver_essence") {
                                    let mut remaining: Vec<usize> =
                                        (1..=8).filter(|direction| *direction != first).collect();
                                    let pick = self.rng.range(0, remaining.len());
                                    directions.push(remaining.remove(pick));
                                }
                                directions
                            });
                        let multiplier = values.first().copied().unwrap_or(2.0);
                        let mut hit: Vec<usize> = Vec::new();
                        let mut hit_slots: Vec<usize> = Vec::new();
                        for direction in chosen {
                            let (dx, dy) = offsets[direction - 1];
                            let mut cx = x as i32 + dx;
                            let mut cy = y as i32 + dy;
                            while cx >= 0
                                && cx < BOARD_COLS as i32
                                && cy >= 0
                                && cy < BOARD_ROWS as i32
                            {
                                let slot = cy as usize * BOARD_COLS + cx as usize;
                                if !hit_slots.contains(&slot) {
                                    hit_slots.push(slot);
                                    uncond_slot_mult[slot] *= multiplier;
                                }
                                if let Some(other) = self.board.slots[slot] {
                                    if !hit.contains(&other) {
                                        hit.push(other);
                                        self.grow_when_buffed(other);
                                        mult[other] *= multiplier;
                                        if prev_form_income[other] > 0
                                            && prev_types.get(&other).is_some_and(|v| {
                                                v.first()
                                                    .is_some_and(|&tid| self.data.symbols[tid].name == "dog")
                                            })
                                        {
                                            prev_form_income[other] =
                                                (prev_form_income[other] as f64 * multiplier).round() as i32;
                                        }
                                        if self.data.symbols[self.deck[other].type_id as usize].name
                                            == "target"
                                            && !exits[other].is_gone()
                                        {
                                            if !can_destroy(other) {
                                                continue;
                                            }
                                            self.note_consumption(index, other);
                                            exits[other] = SymbolExit::Destroyed;
                                        }
                                    }
                                }
                                cx += dx;
                                cy += dy;
                            }
                        }
                        if hit.is_empty() {
                            if let Some(id) = self
                                .data
                                .essence_index
                                .get("quiver_essence")
                                .copied()
                                .filter(|id| {
                                    self.essences_held.contains(id)
                                        && !self.spin_essence_triggers.contains(id)
                                })
                            {
                                self.try_destroy_essence(id);
                            }
                        }
                    }
                    "tomb" => {
                        if !tomb_rolled
                            && !self.fp_affects(13, "tomb")
                            && self.rng.unit() * 100.0
                                < values.first().copied().unwrap_or(6.0) * self.spawn_multiplier()
                        {
                            if let Some(spirit) = self.data.symbol_id("spirit") {
                                let order = spawned.len();
                                spawned.push(spirit);
                                spawn_origins.insert(order, index);
                                self.note_spawner_spawns(1);
                            }
                        }
                    }
                    "oyster" => {
                        if !self.fp_affects(13, "oyster")
                            && self.rng.unit() * 100.0
                                < values.first().copied().unwrap_or(20.0) * self.spawn_multiplier()
                        {
                            if let Some(pearl) = self.data.symbol_id("pearl") {
                                let order = spawned.len();
                                spawned.push(pearl);
                                spawn_origins.insert(order, index);
                                self.note_spawner_spawns(1);
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if dove_protected[index]
                && !self.fp_affects(37, &name)
                && matches!(name.as_str(),
                "chemical_seven"|"lucky_capsule"|"rarity_capsule"|"hustler"|"time_capsule"|
                "tedium_capsule"|"item_capsule"|"removal_capsule"|"reroll_capsule"|"essence_capsule"|"midas_bomb") {
                dove_destroyed[index].set(true);
                if !matches!(name.as_str(), "chemical_seven" | "midas_bomb") || self.has_destroyed_cond_effect_on(index, x, y) {
                    can_destroy(index);
                }
                continue;
            }
            if self.has_group(type_id,"hex") && (self.has_item("holy_water") || self.holy_water_active) { continue; }
            let mut destroy_self = false;
            let additions_before = spawned.len();
            let chance_allowed = !self.fp_affects(13, &name);
            match name.as_str() {
                "dud" => {
                    if self.deck[index].times_displayed >= values.first().copied().unwrap_or(33.0) as u32 {
                        destroy_self = true;
                    }
                }
                "bee" => {
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "beelikes") {
                            self.grow_when_buffed(n);
                            mult[n] *= values.first().copied().unwrap_or(2.0);
                        }
                    }
                }
                "light_bulb" => {
                    let mut gems = 0;
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "gem") {
                            self.grow_when_buffed(n);
                            mult[n] *= values.first().copied().unwrap_or(2.0);
                            gems += 1;
                        }
                    }
                    // Godot accumulates each adjacent gem in `saved_value`
                    // and destroys the bulb at the threshold.
                    self.deck[index].saved += gems;
                    if self.deck[index].saved >= values.get(1).copied().unwrap_or(5.0) as i32 {
                        destroy_self = true;
                    }
                }
                "beastmaster" => {
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "animal") {
                            self.grow_when_buffed(n);
                            mult[n] *= values.first().copied().unwrap_or(2.0);
                        }
                    }
                }
                "witch" => {
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "witchlikes") {
                            self.grow_when_buffed(n);
                            mult[n] *= values.first().copied().unwrap_or(2.0);
                        }
                    }
                }
                "dame" => {
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "gem") {
                            self.grow_when_buffed(n);
                            mult[n] *= values.first().copied().unwrap_or(2.0);
                        } else if self.data.symbols[self.deck[n].type_id as usize].name == "martini"
                        {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            let gain = values.get(1).copied().unwrap_or(40.0) as i32;
                            spin_bonus[index] += gain;
                            consumer_payouts.push((index, n, gain, false));
                        }
                    }
                }
                "farmer" => {
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "farmerlikes") {
                            self.grow_when_buffed(n);
                            mult[n] *= values.first().copied().unwrap_or(2.0);
                        }
                    }
                }
                "sun" => {
                    let targets: Vec<usize> = if self.has_item("clear_sky") || self.clear_sky_active {
                        entries.iter().map(|(index, _, _)| *index).collect()
                    } else {
                        neighbors.clone()
                    };
                    for n in targets {
                        if self.data.symbols[self.deck[n].type_id as usize].name == "flower" {
                            self.grow_when_buffed(n);
                            mult[n] *= values.first().copied().unwrap_or(5.0);
                        }
                    }
                }
                "moon" => {
                    let targets: Vec<usize> = if self.has_item("clear_sky") || self.clear_sky_active {
                        entries.iter().map(|(index, _, _)| *index).collect()
                    } else {
                        neighbors.clone()
                    };
                    for n in targets {
                        if self.has_group(self.deck[n].type_id as usize, "night") {
                            self.grow_when_buffed(n);
                            mult[n] *= values.first().copied().unwrap_or(3.0);
                        }
                    }
                }
                "king_midas" => {
                    for n in neighbors {
                        if self.data.symbols[self.deck[n].type_id as usize].name == "coin" {
                            self.grow_when_buffed(n);
                            mult[n] *= values.first().copied().unwrap_or(3.0);
                        }
                    }
                    if let Some(coin) = self.data.symbol_id("coin") {
                        spawned.push(coin);
                    }
                }
                "cat" => {
                    for n in &neighbors {
                        if self.data.symbols[self.deck[*n].type_id as usize].name == "milk" {
                            if !can_destroy(*n) { continue; }
                            if !exits[*n].is_gone() { exits[*n] = SymbolExit::Destroyed; } self.note_consumption(index, *n);
                            let gain = values.first().copied().unwrap_or(9.0) as i32;
                            spin_bonus[index] += gain;
                            consumer_payouts.push((index, *n, gain, false));
                        }
                    }
                }
                "mouse" => {
                    for n in neighbors {
                        if self.data.symbols[self.deck[n].type_id as usize].name == "cheese" {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            let gain = values.first().copied().unwrap_or(20.0) as i32;
                            spin_bonus[index] += gain;
                            consumer_payouts.push((index, n, gain, false));
                        }
                    }
                }
                "bear" => {
                    for n in neighbors {
                        if self.data.symbols[self.deck[n].type_id as usize].name == "honey" {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            let gain = values.first().copied().unwrap_or(40.0) as i32;
                            spin_bonus[index] += gain;
                            consumer_payouts.push((index, n, gain, false));
                        }
                    }
                }
                "miner" => {
                    let gain = values.first().copied().unwrap_or(20.0) as i32;
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "minerlikes") {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            spin_bonus[index] += gain;
                            consumer_payouts.push((index, n, gain, false));
                        }
                    }
                }
                "toddler" => {
                    let gain = values.first().copied().unwrap_or(6.0) as i32;
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "toddlerlikes") {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            spin_bonus[index] += gain;
                            consumer_payouts.push((index, n, gain, false));
                        }
                    }
                }
                "hooligan" => {
                    let gain = values.first().copied().unwrap_or(6.0) as i32;
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "spiritbox") {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            spin_bonus[index] += gain;
                            consumer_payouts.push((index, n, gain, false));
                        }
                    }
                }
                "chemical_seven" => {
                    if let Some(seven) = self.data.item_index.get("lucky_seven").copied() {
                        let is_new = !self.items_held.contains(&seven) && !self.disabled_items.contains(&seven);
                        self.grant_item(seven);
                        self.trace_item_grant("chemical_seven", seven);
                        if is_new {
                            self.refresh_board_after_new_item(&entries, &exits, &prev_types);
                        }
                    }
                    destroy_self = true;
                }
                // Void effects are registered for every displayed icon in the
                // pre-pass above and settled after all destructions.
                "void_fruit" | "void_creature" | "void_stone" => {
                    let threshold = values.get(1).copied().unwrap_or(0.0) as i32;
                    let mut empty_neighbors = 0i32;
                    for dx in -1..=1 {
                        for dy in -1..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let nx = x as i32 + dx;
                            let ny = y as i32 + dy;
                            if nx < 0
                                || nx >= BOARD_COLS as i32
                                || ny < 0
                                || ny >= BOARD_ROWS as i32
                            {
                                continue;
                            }
                            match self.board.slots[ny as usize * BOARD_COLS + nx as usize] {
                                None => empty_neighbors += 1,
                                Some(other) if exits[other].is_gone() => empty_neighbors += 1,
                                _ => {}
                            }
                        }
                    }
                    if empty_neighbors <= threshold && !self.fp_affects(36, &name) {
                        destroy_self = true;
                    }
                }
                "hex_of_tedium" => {}
                "midas_bomb" => {
                    let factor = values.first().copied().unwrap_or(7.0) as i32;
                    for n in &neighbors {
                        if exits[*n] == SymbolExit::Destroyed {
                            mult[*n] *= factor as f64;
                            continue;
                        }
                        if exits[*n].is_gone() || cannot_destroy[*n] {
                            continue;
                        }
                        if dove_protected[*n] {
                            dove_destroyed[*n].set(true);
                            if let Some(nslot) = self.board_slot_of(*n) {
                                if self.has_destroyed_cond_effect_on(*n, nslot % BOARD_COLS, nslot / BOARD_COLS) {
                                    can_destroy(*n);
                                }
                            }
                            continue;
                        }
                        self.note_consumption(index, *n); exits[*n] = SymbolExit::Destroyed;
                        self.grow_when_buffed(*n);
                        mult[*n] *= factor as f64;
                    }
                    destroy_self = true;
                }
                "hex_of_destruction" => {}
                "hex_of_draining" => {
                    let mut chance = values.first().copied().unwrap_or(30.0);
                    if self.fp_affects(8, "hex_of_draining") {
                        chance *= self.fp_value(8, 0).max(1.0);
                    }
                    if let Some(target) = pre_rolls
                        .get(&index)
                        .and_then(|pre| pre.draining_target)
                    {
                        if chance_allowed && self.rng.unit() * 100.0 < chance {
                            mult[target] = 0.0;
                        }
                    }
                }
                "magic_key" => {
                    let factor = values.first().copied().unwrap_or(3.0);
                    let mut opened = false;
                    for n in neighbors {
                        let neighbor_name =
                            self.data.symbols[self.deck[n].type_id as usize].name.clone();
                        if matches!(
                            neighbor_name.as_str(),
                            "lockbox" | "safe" | "treasure_chest" | "mega_chest"
                        ) && !exits[n].is_gone()
                            && !self.fp_affects(10, &neighbor_name)
                        {
                            if cannot_destroy[n] { continue; }
                            if dove_destroyed[index].get() || dove_destroyed[n].get() {
                                dove_destroyed[index].set(true);
                                dove_destroyed[n].set(true);
                                continue;
                            }
                            let target_ok = can_destroy(n);
                            let giver_ok = can_destroy(index);
                            if !target_ok || !giver_ok {
                                dove_destroyed[index].set(true);
                                dove_destroyed[n].set(true);
                                if dove_protected[index] && self.has_destroyed_cond_effect_on(index, x, y) {
                                    dove_giver_blocks.insert(index);
                                }
                                continue;
                            }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            if deferred_givers.insert(index) {
                                giver_destroyed_after_target.entry(n).or_default().push(index);
                            }
                            opened = true;
                            self.grow_when_buffed(n);
                            mult[n] *= factor;
                        }
                    }
                    destroy_self = opened;
                }
                "archaeologist" => {
                    let gain = values.first().copied().unwrap_or(1.0) as i32;
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "archlikes")
                        {
                            if exits[n] != SymbolExit::Removed && !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            self.deck[index].bonus += gain;
                            consumer_payouts.push((index, n, gain, true));
                        }
                    }
                }
                "diver" => {} // Resolved in the shared removal pre-pass.
                "pirate" => {
                    let gain = values.first().copied().unwrap_or(1.0) as i32;
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "piratelikes")
                        {
                            if exits[n] != SymbolExit::Removed && !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            self.deck[index].bonus += gain;
                            consumer_payouts.push((index, n, gain, true));
                        }
                    }
                }
                "mrs_fruit" => {
                    let gain = values.first().copied().unwrap_or(1.0) as i32;
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "fruitlikes")
                        {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            self.deck[index].bonus += gain;
                            consumer_payouts.push((index, n, gain, true));
                        }
                    }
                }
                "dwarf" => {
                    let gain = values.first().copied().unwrap_or(10.0);
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "dwarflikes")
                            || (self.has_item("dwarven_anvil") && self.has_group(self.deck[n].type_id as usize,"minerlikes"))
                        {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            dynamic_feeds.push((index,n,gain));
                            consumer_payouts.push((index, n, 0, false));
                        }
                    }
                }
                "key" => {
                    let mut opened = false;
                    for n in neighbors {
                        let chest_name =
                            self.data.symbols[self.deck[n].type_id as usize].name.clone();
                        if self.has_group(self.deck[n].type_id as usize, "chest")
                            && !exits[n].is_gone()
                            && !self.fp_affects(10, &chest_name)
                        {
                            if cannot_destroy[n] { continue; }
                            if dove_destroyed[index].get() || dove_destroyed[n].get() {
                                dove_destroyed[index].set(true);
                                dove_destroyed[n].set(true);
                                continue;
                            }
                            let target_ok = can_destroy(n);
                            let giver_ok = can_destroy(index);
                            if !target_ok || !giver_ok {
                                dove_destroyed[index].set(true);
                                dove_destroyed[n].set(true);
                                if dove_protected[index] && self.has_destroyed_cond_effect_on(index, x, y) {
                                    dove_giver_blocks.insert(index);
                                }
                                continue;
                            }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            if deferred_givers.insert(index) {
                                giver_destroyed_after_target.entry(n).or_default().push(index);
                            }
                            opened = true;
                        }
                    }
                    if opened {
                        destroy_self = true;
                    }
                }
                "mine" => {
                    if let Some(ore) = self.data.symbol_id("ore") {
                        spawned.push(ore);
                    }
                    let threshold =
                        (values.first().copied().unwrap_or(5.0) as u32).saturating_sub(1);
                    if self.deck[index].times_coins_given >= threshold {
                        destroy_self = true;
                        if !cannot_destroy[index] && !dove_protected[index] {
                            if let Some(&id) = self.data.item_index.get("mining_pick") {
                                let is_new = !self.has_item("mining_pick");
                                self.grant_item(id);
                                self.trace_item_grant("mine", id);
                                mine_granted.insert(index);
                                if is_new {
                                    self.refresh_board_after_new_item(&entries, &exits, &prev_types);
                                }
                            }
                        }
                    }
                }
                "golem" | "matryoshka_doll_1" | "matryoshka_doll_2" | "matryoshka_doll_3" | "matryoshka_doll_4" => {
                    destroy_self = self.deck[index].times_displayed as i32 >= self.timed_destroy_threshold(&name,values[0] as i32);
                }
                "chef" => {
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "food") {
                            self.grow_when_buffed(n);
                            mult[n] *= values.first().copied().unwrap_or(2.0);
                        }
                    }
                }
                "ninja" => {
                    let katanas: i32 = self
                        .items_held
                        .iter()
                        .filter(|item_id| self.data.items[**item_id].name == "cursed_katana")
                        .map(|item_id| {
                            self.data.items[*item_id]
                                .values
                                .first()
                                .copied()
                                .unwrap_or(2.0) as i32
                        })
                        .sum();
                    let ninjas = entries
                        .iter()
                        .filter(|(other, _, _)| {
                            self.data.symbols[self.deck[*other].type_id as usize].name == "ninja"
                        })
                        .count() as i32
                        - 1;
                    // Godot: (-values[0] + cursed_katana_diff) * counted ninjas,
                    // and `counted_symbols` excludes the ninja itself.
                    spin_bonus[index] += (katanas - 1) * ninjas.max(0);
                }
                "general_zaroff" => {
                    let gain = values.first().copied().unwrap_or(25.0) as i32;
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "human")
                            && !exits[n].is_gone()
                        {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            spin_bonus[index] += gain;
                            consumer_payouts.push((index, n, gain, false));
                        }
                    }
                }
                "bounty_hunter" => {
                    let gain = values.first().copied().unwrap_or(20.0) as i32;
                    let contract_bonus = self
                        .items_held
                        .iter()
                        .filter(|item_id| self.data.items[**item_id].name == "zaroffs_contract")
                        .count() as i32
                        * 25;
                    for n in neighbors {
                        let target_is_thief =
                            self.data.symbols[self.deck[n].type_id as usize].name == "thief";
                        let target_is_human =
                            self.has_group(self.deck[n].type_id as usize, "human");
                        if target_is_thief {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            let payout = gain + contract_bonus;
                            spin_bonus[index] += payout;
                            consumer_payouts.push((index, n, payout, false));
                        } else if contract_bonus > 0 && target_is_human {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            spin_bonus[index] += contract_bonus;
                            consumer_payouts.push((index, n, contract_bonus, false));
                        }
                    }
                }
                "bartender" => {
                    if chance_allowed
                        && self.rng.unit() * 100.0
                            < values.first().copied().unwrap_or(10.0) * self.spawn_multiplier()
                    {
                        if let Some(pick) = self.pick_group("booze") {
                            spawned.push(pick);
                            self.note_spawner_spawns(1);
                        }
                    }
                }
                "diamond" => {
                    // Symbols in the `eachother` group are counted without
                    // themselves: Godot's `count_symbols` skips the first
                    // occurrence (`first_bools[c] = false`).
                    let count = entries
                        .iter()
                        .filter(|(other, _, _)| {
                            self.data.symbols[self.deck[*other].type_id as usize].name
                                == "diamond"
                        })
                        .count() as i32
                        - 1;
                    let applied = count.max(0);
                    spin_bonus[index] += applied;
                    diamond_eachother_applied.insert(index, applied);
                }
                "watermelon" | "cultist" => {}                "crab" => {
                    for (other, _, other_y) in entries.iter().copied() {
                        if other != index
                            && other_y == y
                            && self.data.symbols[self.deck[other].type_id as usize].name == "crab"
                        {
                            spin_bonus[other] += values.first().copied().unwrap_or(3.0) as i32;
                        }
                    }
                }
                "d3" | "d5" => {
                    let high = if name == "d3" {
                        values.get(1).copied().unwrap_or(3.0) as i32
                    } else {
                        values.get(1).copied().unwrap_or(5.0) as i32
                    };
                    let (bonus, face) = self.roll_die_with_face(&name, high, pre_rolls.get(&index).and_then(|pre| pre.dice), spin_bonus[index]);
                    spin_bonus[index] += bonus;
                    if face == 1 {
                        for (other,_,_) in entries.iter().copied() {
                            if self.data.symbols[self.deck[other].type_id as usize].name == "gambler"
                                && !exits[other].is_gone() && can_destroy(other) {
                                self.note_consumption(index, other); exits[other] = SymbolExit::Destroyed;
                            }
                        }
                    }
                    if self.has_spin_essence("lucky_dice_essence") {
                        let id = self.data.essence_index["lucky_dice_essence"];
                        spin_bonus[index] += self.data.essences[id].values[1] as i32;
                        *self.essence_saved.entry(id).or_default() += 1;
                    }
                }
                "coal" => {
                    let mut threshold = self.data.symbols[type_id]
                        .values
                        .first()
                        .copied()
                        .unwrap_or(20.0) as u32;
                    if self.has_spin_essence("time_machine_essence") {
                        threshold = 0;
                    }
                    let machines = self
                        .items_held
                        .iter()
                        .filter(|id| self.data.items[**id].name == "time_machine")
                        .count() as u32;
                    if machines > 0 {
                        let step = self
                            .data
                            .item_index
                            .get("time_machine")
                            .map(|id| {
                                self.data.items[*id]
                                    .values
                                    .first()
                                    .copied()
                                    .unwrap_or(5.0) as u32
                            })
                            .unwrap_or(5);
                        threshold = threshold.saturating_sub(machines * step);
                    }
                    if self.deck[index].times_displayed >= threshold {
                        if let Some(diamond) = self.data.symbol_id("diamond") {
                            prev_types.entry(index).or_default().push(type_id);
                            self.reset_transformed_symbol_stats(index, diamond);
                            self.refresh_transformed_symbol_rolls_with_prev(index, &entries, &exits, &prev_types);
                            transformed_in_place[index] = true;
                            coal_transformed.push((entry_pos, index, x, y));                            if let Some(id) = self.data.essence_index.get("time_machine_essence").copied().filter(|id| self.essences_held.contains(id)) {
                                *self.essence_saved.entry(id).or_default() += 1;
                            }
                        }
                    }
                }
                "present" => {
                    if self.deck[index].times_displayed as i32
                        >= self.timed_destroy_threshold(&name, values.first().copied().unwrap_or(12.0) as i32)
                    {
                        destroy_self = true;
                    }
                }
                "bubble" => {
                    let threshold =
                        (values.first().copied().unwrap_or(3.0) as u32).saturating_sub(1);
                    if self.deck[index].times_coins_given >= threshold {
                        destroy_self = true;
                    }
                }
                "spirit" => {
                    let threshold =
                        (values.first().copied().unwrap_or(4.0) as u32).saturating_sub(1);
                    if self.deck[index].times_coins_given >= threshold {
                        destroy_self = true;
                    }
                }
                "bar_of_soap" => {
                    let threshold =
                        (values.first().copied().unwrap_or(3.0) as u32).saturating_sub(1);
                    if self.deck[index].times_coins_given >= threshold {
                        destroy_self = true;
                    }
                    if let Some(bubble) = self.data.symbol_id("bubble") {
                        spawned.push(bubble);
                    }
                }
                "seed" => {
                    if self.has_essence("watering_can_essence") {
                        let bonus = self
                            .data
                            .essence_index
                            .get("watering_can_essence")
                            .map(|id| {
                                self.data.essences[*id]
                                    .values
                                    .first()
                                    .copied()
                                    .unwrap_or(20.0) as i32
                            })
                            .unwrap_or(20);
                        spin_bonus[index] += bonus;
                    }
                    let fertilizer_essence = self.has_spin_essence("fertilizer_essence");
                    let fertilizer_copies = self
                        .items_held
                        .iter()
                        .filter(|item_id| self.data.items[**item_id].name == "fertilizer")
                        .map(|item_id| {
                            self.data.items[*item_id]
                                .values
                                .first()
                                .copied()
                                .unwrap_or(50.0)
                                / 100.0
                        })
                        .sum::<f64>();
                    if !self.has_fine_print(34)
                        && chance_allowed
                        && self.rng.unit() * 100.0
                            < self.seed_growth_chance(index,x,y)
                    {
                        let plant = if fertilizer_essence {
                            self.pick_group_min("plant", Rarity::VeryRare)
                        } else if fertilizer_copies > 0.0 {
                            self.pick_group_min("plant", Rarity::Rare)
                        } else if self.has_item("compost_heap") {
                            self.pick_group_min("plant",Rarity::Uncommon)
                        } else {
                            self.pick_group("plant")
                        };
                        if let Some(plant) = plant {
                            spin_bonus[index] += self.deck[index].current_value(self.data);
                            prev_types.entry(index).or_default().push(type_id);
                            self.reset_transformed_symbol_stats(index, plant);
                            self.apply_post_transform_item_bonuses(index, type_id, plant, &mut spin_bonus, &mut mult);
                            self.apply_post_transform_adjacent_buffers(index, x, y, type_id, plant, &entries, &mut exits, &mut spin_bonus, &mut mult, &cannot_destroy);
                            self.refresh_transformed_symbol_rolls_with_prev(index, &entries, &exits, &prev_types);
                            transformed_in_place[index] = true;
                            if fertilizer_essence {
                                if let Some(id) =
                                    self.data.essence_index.get("fertilizer_essence").copied()
                                {
                                    self.try_destroy_essence(id);
                                }
                            }
                            if let Some(id) =
                                self.data.essence_index.get("watering_can_essence").copied()
                            {
                                self.try_destroy_essence(id);
                            }
                        }
                    }
                }
                "snail" | "sloth" | "turtle" | "owl" | "magpie" => {
                    self.apply_slow_bonus(index, &name, &values, &mut spin_bonus);
                }
                "crow" => {
                    if crow_penalized.contains(&index) {
                        self.deck[index].times_displayed = 0;
                    }
                }
                "robin_hood" => {
                    let flag_reduction = self
                        .items_held
                        .iter()
                        .filter(|item_id| self.data.items[**item_id].name == "checkered_flag")
                        .map(|item_id| {
                            self.data.items[*item_id].values.first().copied().unwrap_or(0.0) as u32
                        })
                        .sum::<u32>();
                    let fp12 = if self.fp_affects(12, &name) {
                        self.fp_value(12, 0) as u32
                    } else {
                        0
                    };
                    let threshold = (values.get(1).copied().unwrap_or(4.0) as u32)
                        .saturating_sub(flag_reduction)
                        + fp12;
                    let instant = self.has_essence("checkered_flag_essence");
                    if instant || self.deck[index].times_displayed >= threshold.max(1) {
                        spin_bonus[index] += values.first().copied().unwrap_or(25.0) as i32;
                        self.deck[index].times_displayed = 0;
                    }
                    let steal = values.get(3).copied().unwrap_or(15.0) as i32;
                    for n in neighbors {
                        let other = self.deck[n].type_id as usize;
                        if self.has_group(other, "robinlikes") {
                            spin_bonus[n] += values.get(2).copied().unwrap_or(3.0) as i32;
                        } else if self.has_group(other, "robinhates") {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            spin_bonus[index] += steal;
                            consumer_payouts.push((index, n, steal, false));
                        }
                    }
                }
                "wine" => {}                "tomb" => {
                    if !tomb_rolled
                        && chance_allowed
                        && self.rng.unit() * 100.0
                            < values.first().copied().unwrap_or(6.0) * self.spawn_multiplier()
                    {
                        if let Some(spirit) = self.data.symbol_id("spirit") {
                            spawned.push(spirit);
                            self.note_spawner_spawns(1);
                        }
                    }
                }
                "goldfish" => {
                    let gain = values.first().copied().unwrap_or(15.0) as i32;
                    for n in neighbors {
                        if self.data.symbols[self.deck[n].type_id as usize].name == "bubble" {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            spin_bonus[index] += gain;
                            consumer_payouts.push((index, n, gain, false));
                        }
                    }
                }
                "ruby" | "emerald" | "strawberry" => {}
                "joker" => {
                    let amount = values.first().copied().unwrap_or(2.0);
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "suit") {
                            self.grow_when_buffed(n);
                            mult[n] *= amount;
                        }
                    }
                }
                "clubs" | "spades" | "diamonds" | "hearts" => {
                    let suit_count = entries
                        .iter()
                        .filter(|(other, _, _)| {
                            self.has_group(self.deck[*other].type_id as usize, "suit")
                        })
                        .count() as i32;
                    if suit_count >= values.get(2).copied().unwrap_or(3.0) as i32 {
                        spin_bonus[index] += values.get(1).copied().unwrap_or(1.0) as i32;
                    }
                    let blue = matches!(name.as_str(), "clubs" | "spades");
                    for n in neighbors {
                        let other = self.data.symbols[self.deck[n].type_id as usize]
                            .name
                            .as_str();
                        let same_color = if blue {
                            matches!(other, "clubs" | "spades")
                        } else {
                            matches!(other, "diamonds" | "hearts")
                        };
                        if same_color {
                            spin_bonus[n] += values.first().copied().unwrap_or(1.0) as i32;
                        }
                    }
                }
                "comedian" => {
                    let amount = values.first().copied().unwrap_or(3.0);
                    let dark_humor = self.data.item_index.get("dark_humor").copied();
                    let dark_factor = dark_humor
                        .map(|id| {
                            let copies = self
                                .items_held
                                .iter()
                                .filter(|held| self.data.items[**held].name == "dark_humor")
                                .count() as i32;
                            self.data.items[id]
                                .values
                                .get(1)
                                .copied()
                                .unwrap_or(3.0)
                                .powi(copies)
                        })
                        .unwrap_or(1.0);
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "funny") {
                            self.grow_when_buffed(n);
                            mult[n] *= amount;
                        }
                        if dark_humor.is_some()
                            && self.has_group(self.deck[n].type_id as usize, "darkhumor")
                        {
                            self.grow_when_buffed(n);
                            mult[n] *= dark_factor;
                        }
                    }
                }
                "beehive" => {
                    if chance_allowed
                        && self.rng.unit() * 100.0
                            < values.first().copied().unwrap_or(10.0) * self.spawn_multiplier()
                    {
                        if let Some(honey) = self.data.symbol_id("honey") {
                            spawned.push(honey);
                            self.note_spawner_spawns(1);
                        }
                    }
                }
                "cow" => {
                    if chance_allowed
                        && self.rng.unit() * 100.0
                            < values.first().copied().unwrap_or(15.0) * self.spawn_multiplier()
                    {
                        if let Some(milk) = self.data.symbol_id("milk") {
                            spawned.push(milk);
                            self.note_spawner_spawns(1);
                        }
                    }
                }
                "frozen_fossil" => {
                    let time_machine = if self.has_spin_essence("time_machine_essence") { 1_000_000 }
                        else { self.items_held.iter().filter(|id| self.data.items[**id].name == "time_machine")
                            .map(|id| self.data.items[*id].values.get(2).copied().unwrap_or(0.0) as i32).sum() };
                    let progress = self.fossil_progress() + entries.iter().filter(|(n,_,_)|
                        exits[*n].is_gone() && self.has_group(self.deck[*n].type_id as usize,"fossillikes")).count() as i32;
                    if self.deck[index].times_displayed as i32
                        >= values.first().copied().unwrap_or(20.0) as i32 - time_machine
                            - progress * values.get(1).copied().unwrap_or(0.0) as i32
                    {
                        destroy_self = true;
                    }
                }
                "eldritch_beast" => {
                    for n in neighbors {
                        if !exits[n].is_gone() && self.has_group(self.deck[n].type_id as usize, "fossillikes") {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                        }
                    }
                }
                "rabbit" => {
                    if self.deck[index].times_displayed == values.get(1).copied().unwrap_or(10.0) as u32 {
                        self.deck[index].bonus += values.first().copied().unwrap_or(2.0) as i32;
                    }
                    let shedding: f64 = self
                        .items_held
                        .iter()
                        .filter(|id| self.data.items[**id].name == "shedding_season")
                        .map(|id| {
                            self.data.items[*id]
                                .values
                                .first()
                                .copied()
                                .unwrap_or(15.0)
                        })
                        .sum();
                    if shedding > 0.0
                        && chance_allowed
                        && self.rng.unit() * 100.0 < shedding * self.spawn_multiplier()
                    {
                        if let Some(fluff) = self.data.symbol_id("rabbit_fluff") {
                            spawned.push(fluff);
                        }
                    }
                }
                "billionaire" => {
                    let multiplier = values.first().copied().unwrap_or(2.0);
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "richlikes") {
                            self.grow_when_buffed(n);
                            mult[n] *= multiplier;
                        }
                    }
                }
                "bronze_arrow" | "silver_arrow" | "golden_arrow" => {
                    // Godot numbers directions 1..8 clockwise from NW and
                    // picks them with `floor(_sir_rand_range(1, 9))`.
                    let offsets = [
                        (-1i32, -1i32), // 1 NW
                        (0, -1),        // 2 N
                        (1, -1),        // 3 NE
                        (1, 0),         // 4 E
                        (1, 1),         // 5 SE
                        (0, 1),         // 6 S
                        (-1, 1),        // 7 SW
                        (-1, 0),        // 8 W
                    ];
                    let chosen = pre_rolls
                        .get(&index)
                        .map(|pre| pre.arrow_directions.clone())
                        .filter(|directions| !directions.is_empty())
                        .unwrap_or_else(|| {
                            let first = 1 + self.rng.range(0, 8);
                            let mut directions = vec![first];
                            if self.has_item("quiver") || self.has_spin_essence("quiver_essence") {
                                let mut remaining: Vec<usize> =
                                    (1..=8).filter(|direction| *direction != first).collect();
                                let pick = self.rng.range(0, remaining.len());
                                directions.push(remaining.remove(pick));
                            }
                            directions
                        });
                    let chosen_for_record = chosen.clone();
                    let multiplier = values.first().copied().unwrap_or(2.0);
                    let mut hit: Vec<usize> = Vec::new();
                    let mut hit_slots: Vec<usize> = Vec::new();
                    for direction in chosen {
                        let (dx, dy) = offsets[direction - 1];
                        let mut cx = x as i32 + dx;
                        let mut cy = y as i32 + dy;
                        while cx >= 0
                            && cx < BOARD_COLS as i32
                            && cy >= 0
                            && cy < BOARD_ROWS as i32
                        {
                            let slot = cy as usize * BOARD_COLS + cx as usize;
                            if !hit_slots.contains(&slot) {
                                hit_slots.push(slot);
                                uncond_slot_mult[slot] *= multiplier;
                            }
                            if let Some(other) = self.board.slots[slot] {
                                if !hit.contains(&other) {                                    hit.push(other);
                                    self.grow_when_buffed(other);
                                    mult[other] *= multiplier;
                                    if prev_form_income[other] > 0
                                        && prev_types.get(&other).is_some_and(|v| {
                                            v.first()
                                                .is_some_and(|&tid| self.data.symbols[tid].name == "dog")
                                        })
                                    {
                                        prev_form_income[other] =
                                            (prev_form_income[other] as f64 * multiplier).round() as i32;
                                    }
                                    if self.data.symbols[self.deck[other].type_id as usize].name
                                        == "target"
                                        && !exits[other].is_gone()
                                    {
                                        if !can_destroy(other) { continue; }
                                        self.note_consumption(index, other); exits[other] = SymbolExit::Destroyed;
                                    }
                                }
                            }
                            cx += dx;
                            cy += dy;
                        }
                    }
                    if hit.is_empty() {
                        if let Some(id) = self.data.essence_index.get("quiver_essence").copied()
                            .filter(|id| self.essences_held.contains(id) && !self.spin_essence_triggers.contains(id)) {
                            self.try_destroy_essence(id);
                        }
                    }
                    surviving_arrows.push((index, x, y, multiplier, chosen_for_record));
                }
                "buffing_powder" if !self.fp_affects(37, "buffing_powder") => {
                    let copies = self.capsule_multiplier();
                    let multiplier = values.first().copied().unwrap_or(2.0).powi(copies);
                    for n in neighbors {
                        self.grow_when_buffed_by(n, true);
                        mult[n] *= multiplier;
                        if prev_form_income[n] > 0
                            && prev_types.get(&n).is_some_and(|v| {
                                v.first()
                                    .is_some_and(|&tid| self.data.symbols[tid].name == "dog")
                            })
                        {
                            prev_form_income[n] =
                                (prev_form_income[n] as f64 * multiplier).round() as i32;
                        }
                    }
                    for nslot in self.adjacent_slots(x, y) {
                        uncond_slot_mult[nslot] *= multiplier;
                    }
                    destroy_self = true;
                }
                "rain" => {
                    for n in neighbors {
                        if self.data.symbols[self.deck[n].type_id as usize].name == "flower" {
                            self.grow_when_buffed(n);
                            mult[n] *= values.first().copied().unwrap_or(2.0);
                        }
                    }
                }
                "hex_of_thievery" => {
                    let mut chance = values.first().copied().unwrap_or(30.0);
                    if self.fp_affects(8, "hex_of_thievery") {
                        chance *= self.fp_value(8, 0).max(1.0);
                    }
                    if chance_allowed && self.rng.unit() * 100.0 < chance {
                        extra_income -= values.get(1).copied().unwrap_or(6.0) as i32;
                    }
                }
                "hex_of_midas" => {
                    let mut chance =
                        values.first().copied().unwrap_or(30.0) * self.spawn_multiplier();
                    if self.fp_affects(8, "hex_of_midas") {
                        chance *= self.fp_value(8, 0).max(1.0);
                    }
                    if chance_allowed && self.rng.unit() * 100.0 < chance {
                        if let Some(coin) = self.data.symbol_id("coin") {
                            spawned.push(coin);
                            self.note_spawner_spawns(1);
                        }
                    }
                }
                "hex_of_emptiness" => {
                    let mut chance = values.first().copied().unwrap_or(30.0);
                    if self.fp_affects(8, "hex_of_emptiness") {
                        chance *= self.fp_value(8, 0).max(1.0);
                    }
                    if chance_allowed
                        && self.spins_left != 1
                        && !self.has_item("holy_water")
                        && !self.force_take_symbol
                        && self.rng.unit() * 100.0 < chance
                    {
                        self.force_skip_reward = true;
                    }
                }
                "hex_of_hoarding" => {
                    let mut chance = values.first().copied().unwrap_or(30.0);
                    if self.fp_affects(8, "hex_of_hoarding") {
                        chance *= self.fp_value(8, 0).max(1.0);
                    }
                    if chance_allowed
                        && self.spins_left != 1
                        && !self.has_item("holy_water")
                        && !self.force_skip_reward
                        && self.rng.unit() * 100.0 < chance
                    {
                        self.force_take_symbol = true;
                    }
                }
                "essence_capsule" => {
                    if !self.fp_affects(37, "essence_capsule") {
                        destroy_self = true;
                    }
                }
                "time_capsule" => {
                    if !self.fp_affects(37, "time_capsule") && can_destroy(index) {
                        let mut candidates: Vec<u16> = self
                            .destroyed_history
                            .iter()
                            .copied()
                            .filter(|tid| {
                                let def = &self.data.symbols[*tid as usize];
                                def.name != "time_capsule"
                                    && def.rarity != "none"
                                    && !def
                                        .groups
                                        .iter()
                                        .any(|group| group == "time_capsule_effects")
                            })
                            .collect();
                        for (other, _, _) in entries.iter().copied() {
                            if other != index && exits[other].is_destroyed() {
                                let tid = self.deck[other].type_id;
                                let def = &self.data.symbols[tid as usize];
                                if def.name != "time_capsule"
                                    && def.rarity != "none"
                                    && !def
                                        .groups
                                        .iter()
                                        .any(|group| group == "time_capsule_effects")
                                {
                                    candidates.push(tid);
                                }
                            }
                        }
                        if !candidates.is_empty() {
                            let copies = (values.first().copied().unwrap_or(1.0) as i32
                                * self.capsule_multiplier())
                            .max(1) as usize;
                            for _ in 0..copies {
                                let pick = candidates[self.rng.range(0, candidates.len())];
                                spawned.push(pick as usize);
                            }
                        }
                        destroy_self = true;
                    }
                }
                "rarity_capsule" if !self.fp_affects(37, "rarity_capsule") => {
                    let count = (values.first().copied().unwrap_or(1.0) as i32
                        * self.capsule_multiplier())
                    .max(1) as usize;
                    for _ in 0..count {
                        self.symbol_forced_queue.push((Rarity::Rare, true));
                    }
                    destroy_self = true;
                }
                "hustler" if !self.fp_affects(37, "hustler") => {
                    if let Some(pool_ball) = self.data.item_index.get("pool_ball").copied() {
                        let count = (values.first().copied().unwrap_or(1.0) as i32
                            * self.capsule_multiplier())
                        .max(1);
                        let is_new = !self.items_held.contains(&pool_ball) && !self.disabled_items.contains(&pool_ball);
                        for _ in 0..count {
                            self.grant_item(pool_ball);
                            self.trace_item_grant("hustler", pool_ball);
                        }
                        hustler_granted.insert(index);
                        if is_new {
                            self.refresh_board_after_new_item(&entries, &exits, &prev_types);
                        }
                    }
                    destroy_self = true;
                }
                "item_capsule" if !self.fp_affects(37, "item_capsule") => {
                    let count = (values.first().copied().unwrap_or(1.0) as i32
                        * self.capsule_multiplier())
                    .max(1);
                    for _ in 0..count {
                        let mut pool = self.item_pools[0].clone();
                        pool.retain(|item| !self.items_held.contains(item) && !self.disabled_items.contains(item));
                        if pool.is_empty() {
                            break;
                        }
                        let pick = pool[self.rng.range(0, pool.len())];
                        let is_new = !self.items_held.contains(&pick) && !self.disabled_items.contains(&pick);
                        self.grant_item(pick);
                        self.trace_item_grant("item_capsule", pick);
                        if is_new {
                            self.refresh_board_after_new_item(&entries, &exits, &prev_types);
                        }
                    }
                    destroy_self = true;
                }
                "tedium_capsule" if !self.fp_affects(37, "tedium_capsule") => {
                    let count = values.get(1).copied().unwrap_or(1.0).max(1.0) as usize * self.capsule_multiplier() as usize;
                    for _ in 0..count {
                        self.symbol_forced_queue.push((Rarity::Common, false));
                    }
                    destroy_self = true;
                }
                "anchor" => {
                    if (x == 0 || x == BOARD_COLS - 1) && (y == 0 || y == BOARD_ROWS - 1) {
                        spin_bonus[index] += values.first().copied().unwrap_or(4.0) as i32;
                    }
                }
                "monkey" => {
                    let gain = values.first().copied().unwrap_or(6.0);
                    for n in neighbors {
                        if self.has_group(self.deck[n].type_id as usize, "monkeylikes") {
                            if !can_destroy(n) { continue; }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            dynamic_feeds.push((index,n,gain));
                            consumer_payouts.push((index, n, 0, false));
                        }
                    }
                }
                "goose" => {
                    if chance_allowed
                        && self.rng.unit() * 100.0
                            < values.first().copied().unwrap_or(1.0) * self.spawn_multiplier()
                    {
                        if let Some(golden) = self.data.symbol_id("golden_egg") {
                            spawned.push(golden);
                            self.note_spawner_spawns(1);
                        }
                    }
                }
                "banana_peel" => {
                    let mut eaten = false;
                    for n in neighbors {
                        if (self.data.symbols[self.deck[n].type_id as usize].name == "thief"
                            || (self.has_spin_essence("dark_humor_essence") && self.data.symbols[self.deck[n].type_id as usize].name == "comedian"))
                            && !exits[n].is_gone()
                        {
                            if cannot_destroy[n] { continue; }
                            if dove_destroyed[index].get() || dove_destroyed[n].get() {
                                dove_destroyed[index].set(true);
                                dove_destroyed[n].set(true);
                                continue;
                            }
                            let target_ok = can_destroy(n);
                            let giver_ok = can_destroy(index);
                            if !target_ok || !giver_ok {
                                dove_destroyed[index].set(true);
                                dove_destroyed[n].set(true);
                                if dove_protected[index] && self.has_destroyed_cond_effect_on(index, x, y) {
                                    dove_giver_blocks.insert(index);
                                }
                                continue;
                            }
                            if !exits[n].is_gone() { exits[n] = SymbolExit::Destroyed; } self.note_consumption(index, n);
                            if self.data.symbols[self.deck[n].type_id as usize].name == "thief"
                                && deferred_givers.insert(index)
                            {
                                giver_destroyed_after_target.entry(n).or_default().push(index);
                            }
                            eaten = true;
                        }
                    }
                    if eaten {
                        destroy_self = true;
                    }
                }
                "oyster" => {
                    if chance_allowed
                        && self.rng.unit() * 100.0
                            < values.first().copied().unwrap_or(20.0) * self.spawn_multiplier()
                    {
                        if let Some(pearl) = self.data.symbol_id("pearl") {
                            spawned.push(pearl);
                            self.note_spawner_spawns(1);
                        }
                    }
                }
                "egg" | "chick" | "chicken" => {
                    let (_bonus, born, egg_grew, chick_grew, transitions) =
                        self.grow_chicken_and_lay(index, &entries, &exits, &mut prev_types);
                    for (old_id, new_id, old_sym_bonus, old_sym_eff_mult) in transitions {
                        let old_def = &self.data.symbols[old_id];
                        let sum_old = old_def.base_value
                            + old_sym_bonus
                            + self.permanent_bonus_for(old_def)
                            + spin_bonus[index];
                        let mut mult_old = mult[index]
                            * old_sym_eff_mult
                            * self.permanent_mult_for(old_def)
                            * self.spin_column_mult[x];
                        // `egg -> chick` is a `last_effect` (`Slot Icon.0.gd:5073`), whereas `farmer`
                        // runs in the normal pass (`Slot Icon.0.gd:5183`), so any surviving adjacent
                        // `farmer` later in `(x, y)` order has already multiplied `egg` before it hatches.
                        if old_def.name == "egg" {
                            for &(n_idx, nx, ny) in &entries {
                                if (nx > x || (nx == x && ny > y))
                                    && nx.abs_diff(x) <= 1
                                    && ny.abs_diff(y) <= 1
                                    && !exits[n_idx].is_gone()
                                {
                                    let n_def = &self.data.symbols[self.deck[n_idx].type_id as usize];
                                    if n_def.name == "farmer" {
                                        mult_old *= n_def.values.first().copied().unwrap_or(2.0);
                                    }
                                }
                            }
                        }
                        prev_form_income[index] += spawned_value(sum_old, mult_old);
                        spin_bonus[index] = 0;
                        self.apply_post_transform_item_bonuses(index, old_id, new_id, &mut spin_bonus, &mut mult);
                        self.apply_post_transform_adjacent_buffers(index, x, y, old_id, new_id, &entries, &mut exits, &mut spin_bonus, &mut mult, &cannot_destroy);
                        transformed_in_place[index] = true;
                    }
                    spawned.extend(born);
                    egg_became_chicken |= egg_grew && chick_grew;
                }
                "lucky_capsule" => {
                    if !self.fp_affects(37, "lucky_capsule") {
                        destroy_self = true;
                    }
                }
                "reroll_capsule" => {
                    if !self.fp_affects(37, "reroll_capsule") {
                        destroy_self = true;
                    }
                }
                "removal_capsule" => {
                    if !self.fp_affects(37, "removal_capsule") {
                        destroy_self = true;
                    }
                }
                _ => {}
            }
            if let Some(hexes) = hex_destructions_by_target.get(&index).cloned() {
                let hex_chance_allowed = !self.fp_affects(13, "hex_of_destruction");
                for (hex_pos, hex_idx) in hexes {
                    if hex_pos > entry_pos
                        && !transformed_in_place[index]
                        && !exits[index].is_gone()
                    {
                        let hex_type = self.deck[hex_idx].type_id as usize;
                        let chance = self.data.symbols[hex_type].values.first().copied().unwrap_or(30.0);
                        if hex_chance_allowed && self.rng.unit() * 100.0 < chance {
                            let def = &self.data.symbols[self.deck[index].type_id as usize];
                            let blocked = def.name == "empty"
                                || (def.name == "egg" && self.fp_affects(21, "egg"))
                                || (def.groups.iter().any(|group| group == "chest")
                                    && self.fp_affects(10, &def.name))
                                || (def.groups.iter().any(|group| group == "void")
                                    && self.fp_affects(36, &def.name));
                            if !blocked && can_destroy(index) {
                                let _ = self.rng.unit();
                                self.note_consumption(hex_idx, index);
                                exits[index] = SymbolExit::Destroyed;
                            }
                        }
                    }
                }
            }
            for order in additions_before..spawned.len() { spawn_origins.insert(order,index); }
            if destroy_self {
                let is_non_death_self_destroy = matches!(
                    self.data.symbols[self.deck[index].type_id as usize].name.as_str(),
                    "spirit" | "bubble" | "light_bulb" | "dud" | "bar_of_soap" | "mine"
                );
                if cannot_destroy[index] {
                    // Immune symbols cannot be destroyed.
                } else if dove_protected[index] {
                    if !is_non_death_self_destroy || self.has_destroyed_cond_effect_on(index, x, y) {
                        deferred_dove_attempts.push(index);
                        dove_destroyed[index].set(true);
                    }
                } else {
                    exits[index] = SymbolExit::Destroyed;
                }
            }
        }

        // Reconcile effects for `coal -> diamond` transformations that happened
        // mid-spin: updated `diamond` eachother counts, `cleaning_rag`,
        // earlier adjacent `dame`/`light_bulb`, and `rusty_gear` if it had not
        // already triggered at spin start.
        if !coal_transformed.is_empty() {
            if let Some(diamond_id) = self.data.symbol_id("diamond") {
                let total_diamonds = entries
                    .iter()
                    .filter(|(idx, _, _)| self.deck[*idx].type_id as usize == diamond_id)
                    .count() as i32;
                let desired_eachother = (total_diamonds - 1).max(0);
                for (idx, _, _) in entries.iter().copied() {
                    if self.deck[idx].type_id as usize == diamond_id {
                        let prev = diamond_eachother_applied.get(&idx).copied().unwrap_or(0);
                        spin_bonus[idx] += desired_eachother - prev;
                        diamond_eachother_applied.insert(idx, desired_eachother);
                    }
                }
                let cleaning_rag_bonus: i32 = self
                    .items_held
                    .iter()
                    .filter(|id| self.data.items[**id].name == "cleaning_rag")
                    .map(|id| self.data.items[*id].values.first().copied().unwrap_or(0.0) as i32)
                    .sum();
                let entry_pos_of: HashMap<usize, usize> = entries
                    .iter()
                    .enumerate()
                    .map(|(pos, (idx, _, _))| (*idx, pos))
                    .collect();
                for &(coal_pos, idx, cx, cy) in &coal_transformed {
                    spin_bonus[idx] += cleaning_rag_bonus;
                    if exits[idx].is_gone() {
                        continue;
                    }
                    for n in self.neighbor_indexes(cx, cy, idx) {
                        let Some(&n_pos) = entry_pos_of.get(&n) else { continue; };
                        if n_pos >= coal_pos || exits[n] == SymbolExit::Removed {
                            continue;
                        }
                        let n_tid = self.deck[n].type_id as usize;
                        let n_name = self.data.symbols[n_tid].name.as_str();
                        if n_name == "dame" {
                            let factor = self.data.symbols[n_tid].values.first().copied().unwrap_or(2.0);
                            self.grow_when_buffed(idx);
                            mult[idx] *= factor;
                        } else if n_name == "light_bulb" {
                            let bulb_vals = &self.data.symbols[n_tid].values;
                            let factor = bulb_vals.first().copied().unwrap_or(2.0);
                            let threshold = bulb_vals.get(1).copied().unwrap_or(5.0) as i32;
                            self.grow_when_buffed(idx);
                            mult[idx] *= factor;
                            if !exits[n].is_gone() {
                                self.deck[n].saved += 1;
                                if self.deck[n].saved >= threshold {
                                    if cannot_destroy[n] {
                                        // immune
                                    } else if dove_protected[n] {
                                        if let Some(nslot) = self.board_slot_of(n) {
                                            if self.has_destroyed_cond_effect_on(n, nslot % BOARD_COLS, nslot / BOARD_COLS) {
                                                deferred_dove_attempts.push(n);
                                            }
                                        }
                                    } else {
                                        exits[n] = SymbolExit::Destroyed;
                                    }
                                }
                            }
                        }
                    }
                }
                if rusty_gear_done && rusty_gear_targets.is_empty() {
                    if let Some(&rg_id) = self.data.item_index.get("rusty_gear") {
                        let rg = &self.data.items[rg_id];
                        let threshold = rg.values.first().copied().unwrap_or(3.0).max(1.0) as usize;
                        let factor = rg.values.get(1).copied().filter(|v| *v > 1.0).unwrap_or(2.0);
                        for idx in self.clumped_members_of(&entries, threshold, None) {
                            if !exits[idx].is_gone() && rusty_gear_targets.insert(idx) {
                                mult[idx] *= factor;
                            }
                        }
                    }
                }
            }
        }

        // Items gained during the spin (item capsule, hustler) run their
        // per-spin effects in the same spin in Godot: the next `check_effects`
        // pass registers them before `check_values`.
        // Token capsules grant their tokens on destruction only if not drained.
        for (index, _, _) in entries.iter().copied() {
            if !exits[index].is_destroyed() || mult[index] == 0.0 {
                continue;
            }
            let type_id = self.deck[index].type_id as usize;
            let def = &self.data.symbols[type_id];
            let v0 = def.values.first().copied().unwrap_or(1.0) as i32;
            match def.name.as_str() {
                "essence_capsule" if !self.fp_affects(37, "essence_capsule") => {
                    self.essence_tokens += v0 * capsule_factor;
                }
                "reroll_capsule" if !self.fp_affects(37, "reroll_capsule") => {
                    self.reroll_tokens += v0 * capsule_factor;
                }
                "removal_capsule" if !self.fp_affects(37, "removal_capsule") => {
                    self.removal_tokens += v0 * capsule_factor;
                }
                _ => {}
            }
        }

        // Post-transform board-count symbols (`watermelon`, `cultist`,
        // `ruby`, `emerald`, `strawberry`; `diamond` is already reconciled above).
        for (index, _, _) in entries.iter().copied() {
            let sym_def = &self.data.symbols[self.deck[index].type_id as usize];
            let sym_name = sym_def.name.as_str();
            let sym_values = &sym_def.values;
            match sym_name {
                "diamond" => {
                    let count = entries
                        .iter()
                        .filter(|(other, _, _)| {
                            self.data.symbols[self.deck[*other].type_id as usize].name == "diamond"
                        })
                        .count() as i32
                        - 1;
                    let desired = count.max(0);
                    let prev = diamond_eachother_applied.get(&index).copied().unwrap_or(0);
                    spin_bonus[index] += desired - prev;
                }
                "watermelon" => {
                    let count = entries
                        .iter()
                        .filter(|(other, _, _)| {
                            self.data.symbols[self.deck[*other].type_id as usize].name == "watermelon"
                        })
                        .count() as i32
                        - 1;
                    spin_bonus[index] += count.max(0);
                }
                "cultist" => {
                    let total = entries
                        .iter()
                        .filter(|(other, _, _)| {
                            self.data.symbols[self.deck[*other].type_id as usize].name == "cultist"
                        })
                        .count() as i32;
                    spin_bonus[index] += (total - 1).max(0);
                    if total >= sym_values.get(2).copied().unwrap_or(3.0) as i32 {
                        spin_bonus[index] += sym_values.get(1).copied().unwrap_or(1.0) as i32;
                    }
                }
                "ruby" | "emerald" | "strawberry" => {
                    let count = entries
                        .iter()
                        .filter(|(other, _, _)| {
                            self.data.symbols[self.deck[*other].type_id as usize].name == sym_name
                        })
                        .count() as i32;
                    if count >= sym_values.get(1).copied().unwrap_or(2.0) as i32 {
                        spin_bonus[index] += sym_values.first().copied().unwrap_or(1.0) as i32;
                    }
                }
                _ => {}
            }
        }

        // Items gained during the spin (item capsule, hustler) run their
        // per-spin effects in the same spin in Godot: the next `check_effects`
        // pass registers them before `check_values`.
        for item_id in self.items_held.clone() {
            if let Some(rem) = start_item_counts.get_mut(&item_id) {
                if *rem > 0 {
                    *rem -= 1;
                    continue;
                }
            }
            let gained_copies = 1usize;
            let item = &self.data.items[item_id];
            let name = item.name.clone();
            let v0 = item.values.first().copied().unwrap_or(0.0);
            let v1 = item.values.get(1).copied().unwrap_or(0.0);
            let v2 = item.values.get(2).copied().unwrap_or(0.0);
            let flat: Option<(bool, &[&str], f64)> = match name.as_str() {
                "fruit_basket" => Some((true, &["fruit"][..], v0)),
                "cleaning_rag" => Some((true, &["gem"][..], v0)),
                "birdhouse" => Some((true, &["bird"][..], v0)),
                "happy_hour" => Some((true, &["booze"][..], v0)),
                "kyle_the_kernite" => Some((true, &["kyle"][..], v0)),
                "anthropology_degree" => Some((true, &["human"][..], v0)),
                "ritual_candle" => Some((true, &["fossillikes"][..], v0)),
                "holy_water" => Some((true, &["hex"][..], v0)),
                "chicken_coop" => Some((true, &["chickenstuff"][..], v2)),
                "nori_the_rabbit" => Some((false, &["rabbit", "rabbit_fluff"][..], v0)),
                "pizza_the_cat" => Some((false, &["cat"][..], v0)),
                "quigley_the_wolf" => Some((false, &["wolf"][..], v0)),
                "ricky_the_banana" => Some((false, &["banana", "banana_peel"][..], v0)),
                "rain_cloud" => Some((false, &["rain"][..], v0)),
                "watering_can" => Some((false, &["seed"][..], v1)),
                _ => None,
            };
            if let Some((is_group, tags, amount)) = flat {
                for (index, _, _) in entries.iter().copied() {
                    if exits[index].is_gone() {
                        continue;
                    }
                    let type_id = self.deck[index].type_id as usize;
                    let hit = tags.iter().any(|tag| {
                        if is_group {
                            self.has_group(type_id, tag)
                        } else {
                            self.data.symbols[type_id].name == *tag
                        }
                    });
                    if hit {
                        spin_bonus[index] += amount as i32 * gained_copies as i32;
                    }
                }
            }
            let mult_tag: Option<(bool, &str, f64)> = match name.as_str() {
                "wanted_poster" => Some((false, "thief", v0)),
                "jackolantern" => Some((true, "halloween", v0)),
                "maxwell_the_bear" => Some((false, "bear", v0)),
                "dwarven_anvil" => Some((false, "dwarf", v0)),
                "oswald_the_monkey" => Some((false, "monkey", v0)),
                "black_cat" => Some((false, "cat", v2)),
                "lucky_carrot" | "golden_carrot" => Some((false, "rabbit", v1)),
                "triple_coins" => Some((false, "coin", v0)),
                _ => None,
            };
            if let Some((is_group, tag, amount)) = mult_tag {
                for (index, _, _) in entries.iter().copied() {
                    if exits[index].is_gone() {
                        continue;
                    }
                    let type_id = self.deck[index].type_id as usize;
                    let hit = if is_group {
                        self.has_group(type_id, tag)
                    } else {
                        self.data.symbols[type_id].name == tag
                    };
                    if hit {
                        for _ in 0..gained_copies {
                            mult[index] *= amount;
                        }
                    }
                }
            }
            let flat_income = match name.as_str() {
                "pool_ball" | "horseshoe" | "bowling_ball" | "four_leaf_clover"
                | "coin_on_a_string" => v0 as i32,
                "egg_carton" => self.stored_eggs.min(v1 as i32) * v0 as i32,
                "fish_bowl" => self.stored_goldfish * v0 as i32,
                _ => 0,
            };
            extra_income += flat_income * gained_copies as i32;
        }

        if egg_became_chicken && self.has_essence("chicken_coop_essence") {
            let bonus = self
                .data
                .essence_index
                .get("chicken_coop_essence")
                .map(|id| {
                    self.data.essences[*id]
                        .values
                        .first()
                        .copied()
                        .unwrap_or(4.0) as i32
                })
                .unwrap_or(4);
            if let Some(essence_id) = self
                .data
                .essence_index
                .get("chicken_coop_essence")
                .copied()
            {
                self.try_destroy_essence(essence_id);
                self.add_permanent_group_bonus("chickenstuff", bonus);
            }
        }

        // Void symbols pay 1 coin for every adjacent empty cell and destroy
        // themselves when none is left.  Godot decides the destruction at
        // registration time (before anything has been destroyed this spin),
        // while the coin bonus is a conditional effect checked later, after
        // destroyed icons have turned into empty cells.  The two therefore
        // see slightly different neighbourhoods.
        if !void_effects.is_empty() {
            for &(index, x, y, _, threshold, protected) in &void_effects {
                if !protected
                    && !exits[index].is_gone()
                    && self.empty_neighbor_count(x, y) <= threshold
                {
                    if can_destroy(index) { exits[index] = SymbolExit::Destroyed; }
                }
            }
        }

        let frying_pan_essence = self
            .data
            .essence_index
            .get("frying_pan_essence")
            .copied()
            .filter(|id| self.essences_held.contains(id));
        let frying_pans = self
            .items_held
            .iter()
            .filter(|id| self.data.items[**id].name == "frying_pan")
            .count() as i32;
        if frying_pan_essence.is_some() || frying_pans > 0 {
            let mut fried = false;
            let egg_id = self.data.symbol_id("egg");
            let omelette_id = self.data.symbol_id("omelette");
            for (index, x, y) in entries.iter().copied() {
                if exits[index].is_gone()
                    || Some(self.deck[index].type_id as usize) != egg_id
                    || self.has_fine_print(21)
                {
                    continue;
                }
                let adjacent_pan = self
                    .neighbor_indexes(x, y, index)
                    .iter()
                    .any(|neighbor| {
                        !exits[*neighbor].is_gone()
                            && self.has_group(self.deck[*neighbor].type_id as usize, "omelettestuff")
                    });
                if adjacent_pan {
                    if can_destroy(index) { exits[index] = SymbolExit::Destroyed; }
                }
            }
            // The on-destroy effect also applies when another symbol kills
            // an egg; removing an egg is a separate event.
            for (index,_,_) in entries.iter().copied() {
                if exits[index].is_destroyed() && Some(self.deck[index].type_id as usize) == egg_id {
                    fried = true;
                    if let Some(omelette) = omelette_id {
                        for _ in 0..frying_pans + i32::from(frying_pan_essence.is_some()) { spawned.push(omelette); }
                    }
                }
            }
            if fried {
                if let Some(essence_id) = frying_pan_essence {
                    self.try_destroy_essence(essence_id);
                    let factor = self.data.essences[essence_id]
                            .values
                            .first()
                            .copied()
                            .unwrap_or(3.0);
                    self.multiply_permanent_name("omelette", factor);
                }
            }
        }
        let fossil_progress = self.fossil_progress() + entries.iter().filter(|(n,_,_)|
            exits[*n].is_gone() && self.has_group(self.deck[*n].type_id as usize,"fossillikes")).count() as i32;
        for (index,_,_) in entries.iter().copied() {
            let def = &self.data.symbols[self.deck[index].type_id as usize];
            if def.name == "frozen_fossil" && !exits[index].is_gone()
                && self.deck[index].times_displayed as i32 >= self.timed_destroy_threshold("frozen_fossil",def.values[0] as i32) - fossil_progress * def.values[1] as i32
                && can_destroy(index) { exits[index] = SymbolExit::Destroyed; }
        }
        dove_attempts.extend(deferred_dove_attempts);
        for (index,x,y) in entries.iter().copied() {
            if self.data.symbols[self.deck[index].type_id as usize].name == "dove" {
                let neighbors = self.neighbor_indexes(x,y,index);
                let count = neighbors.iter().filter(|n| dove_attempts.contains(n)).count() as i32
                    + neighbors.iter().filter(|n| dove_giver_blocks.contains(n)).count() as i32;
                let gain = self.data.symbols[self.deck[index].type_id as usize].values[0] as i32;
                self.deck[index].bonus += count * gain;
            }
        }

        let mut recorded_destroyed = vec![false; deck_len];
        for (index, _, _) in entries.iter().copied() {
            match exits[index] {
                SymbolExit::Destroyed => {
                    if deferred_givers.contains(&index) {
                        continue;
                    }
                    recorded_destroyed[index] = true;
                    self.record_destruction(self.deck[index].type_id);
                    if let Some(givers) = giver_destroyed_after_target.get(&index) {
                        for &g in givers {
                            if exits[g] == SymbolExit::Destroyed && !recorded_destroyed[g] {
                                recorded_destroyed[g] = true;
                                self.record_destruction(self.deck[g].type_id);
                            }
                        }
                    }
                }
                SymbolExit::Removed => {
                    let id = self.deck[index].type_id;
                    self.removed_history.push(id);
                    spin_bonus[index] += self.removal_payout(id as usize);
                    if self.data.symbols[id as usize].name == "oyster" {
                        if let Some(pearl) = self.data.symbol_id("pearl") { spawned.push(pearl); }
                    }
                }
                SymbolExit::Present => {}
            }
        }
        for (index, _, _) in entries.iter().copied() {
            if exits[index] == SymbolExit::Destroyed && !recorded_destroyed[index] {
                recorded_destroyed[index] = true;
                self.record_destruction(self.deck[index].type_id);
            }
        }
        let destroyed_count = exits.iter().filter(|exit| exit.is_destroyed()).count() as i32;
        let destroyed_mask: Vec<bool> = exits.iter().map(|exit| exit.is_destroyed()).collect();
        extra_income += self.tick_permanent_essences(&entries, &destroyed_mask, destroyed_count);

        for (index, _, _) in entries.iter().copied() {
            if !exits[index].is_destroyed() {
                continue;
            }
            let type_id = self.deck[index].type_id as usize;
            let name = self.data.symbols[type_id].name.as_str();
            self.queue_revivals(index,&mut spawned,&mut spawned_revivals);
            if self.has_group(type_id,"box") {
                if self.fp_affects(9, name) {
                    spin_bonus[index] -= self.fp_value(9, 0) as i32;
                }
                for &id in &self.items_held {
                    if self.data.items[id].name == "looting_glove" { mult[index] *= self.data.items[id].values[0]; }
                }
                if let Some(id) = looting_essence {
                    mult[index] *= self.data.essences[id].values[0];
                    if !self.spin_essence_triggers.contains(&id) { self.try_destroy_essence(id); }
                }
            }
            match name {
                "ore" => {
                    if !self.fp_affects(15, name) {
                        if !ore_spawned.contains(&index) {
                            spawned.extend(self.roll_ore_gems(type_id));
                        }
                        if let Some(essence_id) = self
                            .data
                            .essence_index
                            .get("x_ray_machine_essence")
                            .copied()
                            .filter(|id| self.essences_held.contains(id))
                        {
                            self.try_destroy_essence(essence_id);
                        }
                    }
                }
                "big_ore" => {
                    if !self.fp_affects(15, name) {
                        if !ore_spawned.contains(&index) {
                            spawned.extend(self.roll_ore_gems(type_id));
                        }
                        if let Some(id) = self.data.essence_index.get("x_ray_machine_essence").copied()
                            .filter(|id| self.essences_held.contains(id) && !self.spin_essence_triggers.contains(id)) {
                            self.try_destroy_essence(id);
                        }
                    }
                }
                "coconut" => {
                    if let Some(half) = self.data.symbol_id("coconut_half") {
                        for _ in 0..self.data.symbols[type_id]
                            .values
                            .first()
                            .copied()
                            .unwrap_or(2.0) as i32
                        {
                            spawned.push(half);
                        }
                    }
                }
                "lockbox" | "safe" | "treasure_chest" | "mega_chest" => {
                    spin_bonus[index] += self.data.symbols[type_id].values[0] as i32;
                }
                "chemical_seven" => spin_bonus[index] += self.data.symbols[type_id].values[0] as i32,
                "lucky_capsule" | "tedium_capsule" => {
                    spin_bonus[index] += self.data.symbols[type_id].values[0] as i32 * capsule_factor;
                }
                "mine" => {
                    if !mine_granted.contains(&index) {
                        if let Some(&id) = self.data.item_index.get("mining_pick") {
                            let is_new = !self.has_item("mining_pick");
                            self.grant_item(id);
                            self.trace_item_grant("mine", id);
                            if is_new {
                                self.refresh_board_after_new_item(&entries, &exits, &prev_types);
                            }
                        }
                    }
                }
                "golem" => {
                    if let Some(id) = self.data.symbol_id("ore") {
                        spawned.extend(std::iter::repeat(id).take(self.data.symbols[type_id].values[1] as usize));
                    }
                }
                "matryoshka_doll_1"|"matryoshka_doll_2"|"matryoshka_doll_3"|"matryoshka_doll_4" => {
                    let stage = name.chars().last().unwrap().to_digit(10).unwrap();
                    if let Some(id) = self.data.symbol_id(&format!("matryoshka_doll_{}",stage+1)) { spawned.push(id); }
                }
                "thief" => {
                    spin_bonus[index] += self.deck[index].times_displayed as i32
                        * self.data.symbols[type_id]
                            .values
                            .get(1)
                            .copied()
                            .unwrap_or(4.0) as i32;
                }
                "gambler" => {
                    spin_bonus[index] += self.deck[index].times_displayed as i32
                        * self.data.symbols[type_id]
                            .values
                            .get(1)
                            .copied()
                            .unwrap_or(2.0) as i32;
                }
                "hustler" => {
                    if !hustler_granted.contains(&index) {
                        let count = (self.data.symbols[type_id]
                            .values
                            .first()
                            .copied()
                            .unwrap_or(1.0) as i32
                            * self.capsule_multiplier())
                        .max(1);
                        if let Some(pool_ball) = self.data.item_index.get("pool_ball").copied() {
                            for _ in 0..count {
                                self.grant_item(pool_ball);
                                self.trace_item_grant("hustler", pool_ball);
                            }
                            extra_income += count
                                * self.data.items[pool_ball]
                                    .values
                                    .first()
                                    .copied()
                                    .unwrap_or(1.0) as i32;
                        }
                    }
                }
                "present" => {
                    // Present pays values[1] only when it is (or was) destroyed
                    // this spin, whichever effect removed it.
                    spin_bonus[index] += self.data.symbols[type_id]
                        .values
                        .get(1)
                        .copied()
                        .unwrap_or(10.0) as i32;
                }
                "banana" => {
                    if let Some(peel) = self.data.symbol_id("banana_peel") {
                        spawned.push(peel);
                    }
                }
                "peach" => {
                    if let Some(seed) = self.data.symbol_id("seed") {
                        spawned.push(seed);
                    }
                }
                "frozen_fossil" => {
                    if let Some(beast) = self.data.symbol_id("eldritch_beast") {
                        spawned.push(beast);
                    }
                }
                "pinata" => {
                    if let Some(candy) = self.data.symbol_id("candy") {
                        for _ in 0..self.data.symbols[type_id]
                            .values
                            .first()
                            .copied()
                            .unwrap_or(7.0) as i32
                        {
                            spawned.push(candy);
                        }
                    }
                }
                "urn" => {
                    if let Some(spirit) = self.data.symbol_id("spirit") {
                        let fp11 = if self.fp_affects(11, "urn") {
                            self.fp_value(11, 0) as i32
                        } else {
                            0
                        };
                        // Godot's `fp_mod -= fp.values[0]` + `mult - fp_mod` adds +fp11.
                        let count = (self.grave_robber_mult + fp11).max(0);
                        for _ in 0..count {
                            spawned.push(spirit);
                        }
                    }
                }
                "tomb" => {
                    if let Some(spirit) = self.data.symbol_id("spirit") {
                        let fp11 = if self.fp_affects(11, "tomb") {
                            self.fp_value(11, 0) as i32
                        } else {
                            0
                        };
                        let count = (self.data.symbols[type_id]
                            .values
                            .get(1)
                            .copied()
                            .unwrap_or(4.0) as i32
                            * self.grave_robber_mult
                            + fp11)
                            .max(0);
                        for _ in 0..count {
                            spawned.push(spirit);
                        }
                    }
                }
                "big_urn" => {
                    if let Some(spirit) = self.data.symbol_id("spirit") {
                        let fp11 = if self.fp_affects(11, "big_urn") {
                            self.fp_value(11, 0) as i32
                        } else {
                            0
                        };
                        let count = (self.data.symbols[type_id]
                            .values
                            .first()
                            .copied()
                            .unwrap_or(2.0) as i32
                            * self.grave_robber_mult
                            + fp11)
                            .max(0);
                        for _ in 0..count {
                            spawned.push(spirit);
                        }
                    }
                }
                "spirit" => {
                    if self.shrine_active && !self.has_item("undertaker") {
                        if let Some(organism) = self.pick_group("organism") {
                            spawned.push(organism);
                        }
                    }
                }
                "moon" => {
                    if let Some(cheese) = self.data.symbol_id("cheese") {
                        for _ in 0..self.data.symbols[type_id]
                            .values
                            .first()
                            .copied()
                            .unwrap_or(3.0) as i32
                        {
                            spawned.push(cheese);
                        }
                    }
                }
                "billionaire" => {
                    spin_bonus[index] += self.data.symbols[type_id]
                        .values
                        .get(1)
                        .copied()
                        .unwrap_or(39.0) as i32;
                }
                "void_fruit" | "void_creature" | "void_stone" => {
                    spin_bonus[index] += self.data.symbols[type_id]
                        .values
                        .get(2)
                        .copied()
                        .unwrap_or(8.0) as i32;
                }
                "target" => {
                    spin_bonus[index] += self.data.symbols[type_id]
                        .values
                        .first()
                        .copied()
                        .unwrap_or(10.0) as i32;
                }
                _ => {}
            }
        }

        let shrine_copies = self
            .items_held
            .iter()
            .filter(|id| self.data.items[**id].name == "shrine")
            .count();
        if shrine_copies > 0 {
            if let Some(spirit) = self.data.symbol_id("spirit") {
                let organisms = entries
                    .iter()
                    .filter(|(index, _, _)| {
                        exits[*index].is_destroyed()
                            && self.has_group(self.deck[*index].type_id as usize, "organism")
                    })
                    .count();
                for _ in 0..organisms * shrine_copies {
                    spawned.push(spirit);
                }
            }
        }

        if destroyed_count >= 3 {
            if let Some(essence_id) = self
                .data
                .essence_index
                .get("compost_heap_essence")
                .copied()
                .filter(|id| self.essences_held.contains(id))
            {
                let copies = self.essence_count("compost_heap_essence").max(1);
                let melons = self.data.essences[essence_id]
                    .values
                    .first()
                    .copied()
                    .unwrap_or(2.0) as i32
                    * copies;
                if let Some(watermelon) = self.data.symbol_id("watermelon") {
                    for _ in 0..melons {
                        spawned.push(watermelon);
                    }
                }
                self.try_destroy_essence(essence_id);
            }
        }
        if self.has_item("compost_heap") {
            self.compost_destroyed += destroyed_count as u32;
            let need = self
                .items_held
                .iter()
                .find(|id| self.data.items[**id].name == "compost_heap")
                .map(|id| {
                    self.data.items[*id]
                        .values
                        .first()
                        .copied()
                        .unwrap_or(3.0)
                        .max(1.0) as u32
                })
                .unwrap_or(3);
            while self.compost_destroyed >= need {
                self.compost_destroyed -= need;
                if let Some(seed) = self.data.symbol_id("seed") {
                    spawned.push(seed);
                }
            }
        } else {
            self.compost_destroyed = 0;
        }
        let added_count = spawned.len() as i32;
        if added_count > 0 {
            if let Some(essence_id) = self
                .data
                .essence_index
                .get("brown_pepper_essence")
                .copied()
                .filter(|id| self.essences_held.contains(id))
            {
                let gain = self.data.essences[essence_id]
                    .values
                    .first()
                    .copied()
                    .unwrap_or(10.0) as i32;
                extra_income += gain * added_count;
                self.try_destroy_essence(essence_id);
            }
        }
        if let Some(essence_id) = self
            .data
            .essence_index
            .get("shedding_season_essence")
            .copied()
            .filter(|id| self.essences_held.contains(id))
        {
            let rabbits = entries
                .iter()
                .filter(|(index, _, _)| {
                    !exits[*index].is_gone()
                        && self.data.symbols[self.deck[*index].type_id as usize].name == "rabbit"
                })
                .count();
            if rabbits > 0 {
                let values = &self.data.essences[essence_id].values;
                let chance = values.first().copied().unwrap_or(100.0);
                let count = values.get(1).copied().unwrap_or(5.0) as usize;
                if self.rng.unit() * 100.0 < chance {
                    if let Some(fluff) = self.data.symbol_id("rabbit_fluff") {
                        for _ in 0..count {
                            spawned.push(fluff);
                        }
                    }
                    self.try_destroy_essence(essence_id);
                }
            }
        }
        if let Some(essence_id) = self
            .data
            .essence_index
            .get("sunglasses_essence")
            .copied()
            .filter(|id| self.essences_held.contains(id))
        {
            let values = &self.data.essences[essence_id].values;
            let give = values.first().copied().unwrap_or(5.0) as i32;
            let need = values.get(1).copied().unwrap_or(3.0) as i32;
            if self.removal_tokens >= need.max(1) {
                self.removal_tokens += give;
                self.try_destroy_essence(essence_id);
            }
        }
        let survivors: Vec<usize> = entries
            .iter()
            .map(|(index, _, _)| *index)
            .filter(|index| !exits[*index].is_gone())
            .collect();
        // Godot checks item conditions in the first `check_effects` pass,
        // before any symbol effect has resolved, so peppers and lemons see
        // the board exactly as it was dealt.  Destroyed icons still count
        // as present here.
        let empty_count = (BOARD_SLOTS - entries.len()) as i32;
        let mut full_board_rewarded = empty_count == 0;
        let mut type_counts: HashMap<u16, i32> = HashMap::new();
        for (index, _, _) in entries.iter().copied() {
            *type_counts.entry(self.deck[index].type_id).or_default() += 1;
        }
        let post_max_same = type_counts.values().copied().max().unwrap_or(0);
        // `check_effects` re-runs item condition checks after mid-spin transformations
        // (`coal -> diamond`) and after icons have been destroyed, latching `symbol_trigger`
        // once true on any pass (`Item.tscn:1136`).
        let mut survivor_type_counts: HashMap<u16, i32> = HashMap::new();
        for index in &survivors {
            *survivor_type_counts
                .entry(self.deck[*index].type_id)
                .or_default() += 1;
        }
        let survivor_max_same = survivor_type_counts.values().copied().max().unwrap_or(0);
        let survivor_empty_count = (BOARD_SLOTS - survivors.len()) as i32;
        let survivor_all_different = survivor_type_counts.len() == survivors.len();
        let post_all_different = type_counts.len() == entries.len();
        let post_triple_adjacent = !self.clumped_members_of(&entries, 3, None).is_empty();
        let survivor_entries: Vec<(usize, usize, usize)> = entries
            .iter()
            .copied()
            .filter(|(index, _, _)| !exits[*index].is_gone())
            .collect();
        let survivor_triple_adjacent =
            !self.clumped_members_of(&survivor_entries, 3, None).is_empty();
        let any_all_different = dealt_all_different || post_all_different || survivor_all_different;
        let any_triple_adjacent =
            dealt_triple_adjacent || post_triple_adjacent || survivor_triple_adjacent;
        let mut purple_pepper_rewarded = any_triple_adjacent;
        let mut green_pepper_rewarded =
            dealt_max_same >= 3 || post_max_same >= 3 || survivor_max_same >= 3;        let destroyed_minerlikes = entries
            .iter()
            .filter(|(index, _, _)| {
                exits[*index].is_destroyed() && self.has_group(self.deck[*index].type_id as usize, "minerlikes")
            })
            .count() as i32;
        let pepper_items: i32 = self
            .items_held
            .iter()
            .filter(|id| {
                self.data.items[**id]
                    .groups
                    .iter()
                    .any(|group| group == "pepper")
            })
            .count() as i32
            * 2;
        for item_id in self.items_held.clone() {
            let item = &self.data.items[item_id];
            let name = item.name.as_str();
            let v0 = item.values.first().copied().unwrap_or(0.0) as i32;
            let v1 = item.values.get(1).copied().unwrap_or(0.0) as i32;
            let is_pepper = item.groups.iter().any(|group| group == "pepper");
            let gain = match name {
                "black_pepper" => v0 * destroyed_count,
                "brown_pepper" => v0 * added_count,
                "blue_pepper" if empty_count >= v1 || survivor_empty_count >= v1 => v0,
                "yellow_pepper" if empty_count == 0 => v0,
                "green_pepper"
                    if dealt_max_same >= v1 || post_max_same >= v1 || survivor_max_same >= v1 =>
                {
                    v0
                }
                "cyan_pepper"
                    if dealt_max_same < v1 || post_max_same < v1 || survivor_max_same < v1 =>
                {
                    v0
                }
                "red_pepper" if any_all_different => v0,
                "purple_pepper" if any_triple_adjacent => v0,
                "mining_pick" => {
                    if pre_spin_mining_picks > 0 {
                        pre_spin_mining_picks -= 1;
                        v0 * destroyed_minerlikes
                    } else {
                        0
                    }
                }
                "lemon" => 0,
                "chili_powder" => pepper_items,
                "shattered_mirror" => {
                    let charge = self.item_saved.entry(item_id).or_insert(0);
                    *charge += 1;
                    if *charge >= v1.max(1) {
                        *charge = 0;
                        v0
                    } else {
                        0
                    }
                }
                _ => 0,
            };
            let gain = if is_pepper && name != "white_pepper" && self.fp_affects(17, name) {
                gain - self.fp_value(17, 0) as i32
            } else {
                gain
            };
            if gain != 0 {
                item_gains_sink.push((self.data.items[item_id].name.clone(), gain));
            }
            extra_income += gain;
        }
        for (essence_name, triggered) in [
            ("red_pepper_essence", any_all_different),
            (
                "green_pepper_essence",
                dealt_max_same >= 3 || post_max_same >= 3 || survivor_max_same >= 3,
            ),            ("blue_pepper_essence", empty_count >= 3 || survivor_empty_count >= 3),
            ("yellow_pepper_essence", empty_count == 0),
            ("purple_pepper_essence", any_triple_adjacent),
            (
                "cyan_pepper_essence",
                dealt_max_same < 3 || post_max_same < 3 || survivor_max_same < 3,
            ),
        ] {
            if !triggered || !self.has_essence(essence_name) {
                continue;
            }
            if let Some(essence_id) = self.data.essence_index.get(essence_name).copied() {
                extra_income += self.data.essences[essence_id]
                    .values
                    .first()
                    .copied()
                    .unwrap_or(0.0) as i32;
                self.try_destroy_essence(essence_id);
            }
        }
        let mut lemon_essence_per_empty = 0i32;
        if let Some(lemon_essence) = self
            .data
            .essence_index
            .get("lemon_essence")
            .copied()
            .filter(|id| self.essences_held.contains(id))
        {
            let def = &self.data.essences[lemon_essence];
            let threshold = def.values.first().copied().unwrap_or(4.0) as i32;
            let per_empty = def.values.get(1).copied().unwrap_or(4.0) as i32;
            lemon_essence_per_empty = per_empty;
            if survivor_empty_count >= threshold.max(1) {
                self.try_destroy_essence(lemon_essence);
            }
        }

        // Godot batches shared-victim consumer payouts only when `c.giver.type == a.type`.
        // When one consumer of the same original type turns into `"empty"` in the same spin
        // while another survives, row-major `(y, x)` order determines which liveness group
        // claims `victim`'s effect hash first and suppresses the opposite group.
        let mut suppressed_feeds: HashSet<(usize, usize)> = HashSet::new();
        if !consumer_payouts.is_empty() {
            let mut groups: HashMap<(usize, u16), Vec<(usize, i32, bool)>> = HashMap::new();
            for &(consumer, victim, gain, is_perm) in &consumer_payouts {
                groups
                    .entry((victim, self.deck[consumer].type_id))
                    .or_default()
                    .push((consumer, gain, is_perm));
            }
            for ((victim, _), items) in groups {
                let has_gone = items.iter().any(|&(c, _, _)| exits[c].is_gone());
                let has_alive = items.iter().any(|&(c, _, _)| !exits[c].is_gone());
                if !(has_gone && has_alive) {
                    continue;
                }
                let first_consumer = items
                    .iter()
                    .map(|&(c, _, _)| c)
                    .min_by_key(|&c| self.board_slot_of(c).unwrap_or(usize::MAX))
                    .unwrap();
                let keep_gone = exits[first_consumer].is_gone();
                for (consumer, gain, is_perm) in items {
                    if exits[consumer].is_gone() != keep_gone {
                        if is_perm {
                            self.deck[consumer].bonus -= gain;
                        } else {
                            spin_bonus[consumer] -= gain;
                        }
                        suppressed_feeds.insert((consumer, victim));
                    }
                }
            }
            if !suppressed_feeds.is_empty() {
                dynamic_feeds.retain(|&(source, target, _)| !suppressed_feeds.contains(&(source, target)));
            }
            // In Godot (`Main.1.gd:1061-1068` + `Slot Icon.0.gd:482-483`), symbols in
            // `symbol_positions_tbd` run `.destroy()` first (recording `prev_data` and clearing
            // non-unconditional multipliers) before `tbd == false` consumption `value_bonus`
            // payouts apply to the destroyed consumer.
            for &(consumer, victim, gain, is_perm) in &consumer_payouts {
                if !is_perm
                    && gain != 0
                    && exits[consumer].is_destroyed()
                    && !suppressed_feeds.contains(&(consumer, victim))
                {
                    spin_bonus[consumer] -= gain;
                    let src_x = self.board_slot_of(consumer).map(|slot| slot % BOARD_COLS).unwrap_or(0);
                    prev_form_income[consumer] += spawned_value(gain, self.spin_column_mult[src_x]);
                }
            }
        }

        // Godot pays value-dependent consumption after pending destruction,
        // when later registered effects (such as buffing powder on the wine)
        // have resolved. Do not freeze the meal's value at the eater's turn.
        let feed_gains:Vec<_>=dynamic_feeds.iter().map(|&(source,target,factor)| {
            let x=self.board_slot_of(target).map(|slot|slot%BOARD_COLS).unwrap_or(0);
            let (sum,multiplier)=self.spin_coin_components(target,x,&spin_bonus,&mult);
            (source,(spawned_value(sum,multiplier) as f64*factor).round() as i32)
        }).collect();
        for (source,gain) in feed_gains {
            if exits[source].is_destroyed() {
                let src_x = self.board_slot_of(source).map(|slot| slot % BOARD_COLS).unwrap_or(0);
                prev_form_income[source] += spawned_value(gain, self.spin_column_mult[src_x]);
            } else {
                spin_bonus[source] += gain;
            }
        }
        extra_income += self.tick_essences(&entries, destroyed_count, &spin_bonus);
        self.tick_trigger_essences(&entries);
        // Second pass for `tax_evasion` / `tax_evasion_essence` / `FP 16` after
        // symbol conditional effects (e.g. `crow`) turn a symbol negative.
        self.resolve_negative_value_effects(
            &entries,
            &mult,
            &mut spin_bonus,
            &prev_form_income,
            tax_relief,
            tax_essence_bonus,
            fp16_pen,
            &mut tax_item_applied,
            &mut tax_essence_applied,
            &mut tax_essence_used,
            &mut fp16_applied,
        );
        let mut drained_slots = [false; BOARD_SLOTS];
        for &(index, x, y) in &entries {
            if mult[index] == 0.0 {
                drained_slots[y * BOARD_COLS + x] = true;
            }
        }
        let mut empty_slot_bonus = [0i32; BOARD_SLOTS];
        let lemon_per_empty: i32 = self
            .items_held
            .iter()
            .filter(|id| self.data.items[**id].name == "lemon")
            .map(|id| self.data.items[*id].values.first().copied().unwrap_or(1.0) as i32)
            .sum::<i32>()
            + lemon_essence_per_empty;
        if lemon_per_empty != 0 {
            for slot in 0..BOARD_SLOTS {
                let is_empty_after = !drained_slots[slot]
                    && match self.board.slots[slot] {
                        None => true,
                        Some(idx) => exits[idx].is_gone(),
                    };
                if is_empty_after {
                    empty_slot_bonus[slot] += lemon_per_empty;
                }
            }
        }
        for &(v_idx, vx, vy, gain, _, _) in &void_effects {
            if gain == 0 {
                continue;
            }
            for nslot in self.empty_neighbor_slots(vx, vy) {
                if !drained_slots[nslot] {
                    empty_slot_bonus[nslot] += gain;
                }
            }
            for other in self.neighbor_indexes(vx, vy, v_idx) {
                if exits[other].is_gone() {
                    if let Some(nslot) = self.board_slot_of(other) {
                        if !drained_slots[nslot] {
                            empty_slot_bonus[nslot] += gain;
                        }
                    }
                }
            }
        }
        if self.has_fine_print(26) {
            let fp26_pen = self.fp_value(26, 0) as i32;
            for slot in 0..BOARD_SLOTS {
                if let Some(idx) = self.board.slots[slot] {
                    if exits[idx].is_gone()
                        && self.effective_symbol_rarity(self.deck[idx].type_id as usize)
                            == "very_rare"
                    {
                        empty_slot_bonus[slot] -= fp26_pen;
                    }
                }
            }
        }
        for slot in 0..BOARD_SLOTS {
            if empty_slot_bonus[slot] < 0 {
                if tax_relief > 0 {
                    empty_slot_bonus[slot] += tax_relief;
                }
                if empty_slot_bonus[slot] < 0 {
                    if let Some(bonus) = tax_essence_bonus {
                        empty_slot_bonus[slot] += bonus;
                        tax_essence_used = true;
                    }
                }
                if empty_slot_bonus[slot] < 0 && fp16_pen > 0 {
                    empty_slot_bonus[slot] -= fp16_pen;
                }
            }
            if empty_slot_bonus[slot] != 0 {
                let empty_mult = uncond_slot_mult[slot] * self.spin_column_mult[slot % BOARD_COLS];
                empty_slot_bonus[slot] = spawned_value(empty_slot_bonus[slot], empty_mult);
                extra_income += empty_slot_bonus[slot];
            }
        }
        if tax_essence_used {
            if let Some(essence_id) = tax_essence {
                self.try_destroy_essence(essence_id);
            }
        }
        let (wildcard_deltas, shark_suit_slots) = self.apply_wildcard_values(
            &entries,
            &exits,
            &mult,
            &mut spin_bonus,
            &prev_form_income,
            &empty_slot_bonus,
        );

        extra_income += self.pre_spin_income;
        self.pre_spin_income = 0;
        self.last_item_gains = item_gains_sink;
        if self.diagnostics_enabled {
            for (name,coins) in self.last_item_gains.clone() {
                self.trace_extra("item", &name, coins);
            }
        }
        self.last_extra_income = extra_income;
        let mut income = extra_income;
        let mut symbol_income: Vec<(usize, i32)> = Vec::new();
        // Pre-spawn value state per slot: (sum before multiplier, multiplier,
        // final value). Spawned symbols placed in empty slots can still buff
        // surviving ones, so their values are adjusted after placement.
        let mut slot_state: [Option<(i32, f64, i32)>; BOARD_SLOTS] = [None; BOARD_SLOTS];
        let mut initial_fixed_coins = empty_slot_bonus;
        for (index, x, y) in entries.iter().copied() {
            // Godot counts every icon that is still displayed at the end of
            // the spin, including icons destroyed this spin (they are only
            // removed after `check_values`).  A cat eating milk still pays
            // the milk's own coin value.
            let type_id = self.deck[index].type_id as usize;
            // Godot's `get_value("coin")` adds every `value_bonus` (dog,
            // bee, dice, omelette, fine prints) *before* the multipliers,
            // and skips all multipliers when the product is negative.
            let (sum, multiplier) = self.spin_coin_components(index, x, &spin_bonus, &mult);
            let base_value = spawned_value(sum, multiplier);
            let value = base_value + prev_form_income[index];
            income += value;
            let slot = y * BOARD_COLS + x;
            if exits[index].is_gone() {
                initial_fixed_coins[slot] += value;
            } else {
                initial_fixed_coins[slot] += prev_form_income[index];
            }
            self.trace_payment(slot, type_id, "initial", sum, multiplier, value,
                match exits[index] { SymbolExit::Present => "present", SymbolExit::Destroyed => "destroyed", SymbolExit::Removed => "removed" }, 0);
            slot_state[slot] = Some((sum, multiplier, base_value));
            if value != 0 {
                symbol_income.push((slot, value));
            }
            if value > 0 {
                self.deck[index].times_coins_given += 1;
            }
        }

        let prior_one_time: [u8;BOARD_SLOTS] = std::array::from_fn(|slot| self.board.slots[slot].map(|index|
            u8::from(dog_targets.contains(&index)) | (u8::from(omelette_targets.contains(&index)) << 1)
                | (u8::from(ninja_mouse_targets.contains(&index)) << 2)
                | (u8::from(rusty_gear_targets.contains(&index)) << 3)).unwrap_or(0));
        // Reserve early births against the original occupied reels. Placeholder
        // indices are the exact indices the newborns get after removing victims.
        // Keep this separate from the deck until the initial pass is complete.
        let exit_map: HashMap<usize,SymbolExit> = exits.iter().copied().enumerate().collect();
        let (mut birth_board,before_clear_spawns) =
            self.plan_natural_births(&spawn_origins,&exit_map,deck_len);
        if let Some(ref bb) = birth_board {
            for &(index, x, y, _gain, threshold, protected) in &void_effects {
                if !protected
                    && !exits[index].is_gone()
                    && self.empty_neighbor_count_on(bb, x, y) <= threshold
                    && !cannot_destroy[index]
                    && !dove_protected[index]
                {
                    exits[index] = SymbolExit::Destroyed;
                    self.record_destruction(self.deck[index].type_id);
                    let type_id = self.deck[index].type_id as usize;
                    let death_pay = self.data.symbols[type_id].values.get(2).copied().unwrap_or(0.0) as i32;
                    let mut m = mult[index] * self.permanent_mult_for(&self.data.symbols[type_id]) * self.spin_column_mult[x];
                    for &item_id in &self.items_held {
                        if self.data.items[item_id].name == "looting_glove" {
                            m *= self.data.items[item_id].values[0];
                        }
                    }
                    if let Some(id) = looting_essence {
                        m *= self.data.essences[id].values[0];
                        if !self.spin_essence_triggers.contains(&id) {
                            self.try_destroy_essence(id);
                        }
                    }
                    income += (death_pay as f64 * m).round() as i32;
                    self.queue_revivals(index, &mut spawned, &mut spawned_revivals);
                    for &item_id in &self.items_held {
                        if self.data.items[item_id].name == "black_pepper" {
                            income += self.data.items[item_id].values.first().copied().unwrap_or(1.0) as i32;
                        }
                    }
                    if black_essence_rate > 0 {
                        income += black_essence_rate;
                        let id = self.data.essence_index["black_pepper_essence"];
                        if !self.spin_essence_triggers.contains(&id) {
                            self.try_destroy_essence(id);
                        }
                    }
                    if self.has_item("compost_heap") {
                        self.compost_destroyed += 1;
                        let need = self.data.items[self.data.item_index["compost_heap"]].values[0].max(1.0) as u32;
                        if self.compost_destroyed >= need {
                            self.compost_destroyed -= need;
                            if let Some(seed) = self.data.symbol_id("seed") {
                                spawned.push(seed);
                            }
                        }
                    }
                    if self.has_group(type_id, "organism") {
                        let count = self.items_held.iter().filter(|id| self.data.items[**id].name == "shrine").count();
                        if let Some(spirit) = self.data.symbol_id("spirit") {
                            spawned.extend(std::iter::repeat(spirit).take(count));
                        }
                    }
                }
            }
        }
        self.pay_later_full_board(
            birth_board.as_ref().map(|board|board.occupied()==BOARD_SLOTS).unwrap_or(false),
            &mut full_board_rewarded,&mut income);
        let surviving_arrows: Vec<(usize, usize, f64, Vec<usize>)> = surviving_arrows
            .into_iter()
            .filter(|(idx, _, _, _, _)| !exits[*idx].is_gone())
            .map(|(_, ax, ay, factor, dirs)| (ax, ay, factor, dirs))
            .collect();
        let mut removed: Vec<usize> = (0..deck_len).filter(|index| exits[*index].is_gone()).collect();
        self.board.remove_deck_indices(&removed);
        if let Some(board) = birth_board.as_mut() { board.remove_deck_indices(&removed); }
        removed.sort_unstable_by(|a, b| b.cmp(a));
        for index in removed {
            self.deck.remove(index);
        }
        let item_spawns = self.tick_items();
        let item_spawn_count = item_spawns.len() as i32;
        spawned.extend(item_spawns);
        let essence_spawn_count = self.queued_spin_symbols.len() as i32;
        spawned.append(&mut self.queued_spin_symbols);
        if let Some(board) = birth_board { self.board = board; }
        let mut spawned_indices: Vec<usize> = Vec::new();
        let mut late_births: Vec<usize> = Vec::new();
        for (order,type_id) in spawned.into_iter().enumerate() {
            income += self.note_symbol_added(type_id,true);
            let value = self.data.symbols[type_id].base_value;
            let mut symbol = Symbol::new(type_id,value);
            if let Some(&revivals) = spawned_revivals.get(&order) { symbol.revivals = revivals; }
            self.deck.push(symbol);
            let index = self.deck.len() - 1;
            // Godot's `add_tile` places each new symbol into a visible
            // empty slot right away; the end-of-spin board already shows it.
            if !before_clear_spawns.contains(&order) {
                late_births.push(index);
            }
            spawned_indices.push(index);
        }
        let all_adj = self.spin_all_adjacent;
        let corner_adj = self.spin_corner_adjacent;
        let fp22 = self.has_fine_print(22);
        let mut void_birth_empty_neighbors: HashMap<usize, Vec<usize>> = HashMap::new();
        {
            let data = self.data;
            let deck = &self.deck;
            self.board.add_symbols_observing(&late_births, &mut self.rng.reel(), |board, idx| {
                let sym_name = data.symbols[deck[idx].type_id as usize].name.as_str();
                if !matches!(sym_name, "void_fruit" | "void_creature" | "void_stone") {
                    return;
                }
                if let Some(slot) = board.slots.iter().position(|s| *s == Some(idx)) {
                    let (x, y) = (slot % BOARD_COLS, slot / BOARD_COLS);
                    let empties = adjacent_slots_with_flags(x, y, all_adj, corner_adj, fp22)
                        .into_iter()
                        .filter(|&nslot| board.slots[nslot].is_none() && !drained_slots[nslot])
                        .collect::<Vec<_>>();
                    void_birth_empty_neighbors.insert(idx, empties);
                }
            });
        }
        for &index in &spawned_indices {
            let type_id = self.deck[index].type_id as usize;
            if self.board_slot_of(index).is_none()
                && !self.is_deferred_symbol(index)
                && self.data.symbols[type_id].rarity != "none"
            {
                self.deck[index].times_displayed = 1;
            }
        }
        // Godot re-checks icons added this spin before `check_values`:
        // they can still be eaten, buffed by a neighbour, or destroyed.
        let history_before_spawn = self.destroyed_history.len();
        let void_paid_before_spawn = self.data.essence_index.get("void_portal_essence")
            .map(|id| self.spin_essence_triggers.contains(id)).unwrap_or(false);
        let (post_removed, extra_added) =
            self.apply_spawned_effects_with_mult(&spawned_indices, &slot_state, &prior_one_time, &type_counts, destroyed_count,
                &uncond_slot_mult, &swap_essence_slot_mult, &drained_slots, &initial_fixed_coins, &wildcard_deltas, &shark_suit_slots, &mut full_board_rewarded, &mut purple_pepper_rewarded, &mut green_pepper_rewarded, &surviving_arrows, &void_birth_empty_neighbors, &mut income);        let later_deaths = &self.destroyed_history[history_before_spawn..];
        let later_count = later_deaths.len() as i32;
        for &item_id in &self.items_held {
            let def = &self.data.items[item_id];
            let count = match def.name.as_str() {
                "black_pepper" => later_count,
                "mining_pick" => later_deaths.iter().filter(|id| self.has_group(**id as usize,"minerlikes")).count() as i32,
                _ => 0,
            };
            income += count * def.values.first().copied().unwrap_or(0.0) as i32;
        }
        if later_count > 0 && black_essence_rate > 0 {
            income += later_count * black_essence_rate;
            let id = self.data.essence_index["black_pepper_essence"];
            if !self.spin_essence_triggers.contains(&id) { self.try_destroy_essence(id); }
        }
        if void_paid_before_spawn { income += later_count * void_essence_rate; }
        if extra_added + item_spawn_count + essence_spawn_count > 0 {
            // Brown pepper counts every symbol added this spin, including
            // gems created when a newly spawned ore is destroyed and symbols
            // added by items at spin end.
            let delta = extra_added + item_spawn_count + essence_spawn_count;
            for item_id in self.items_held.clone() {
                let def = &self.data.items[item_id];
                if def.name == "brown_pepper" {
                    income += def.values.first().copied().unwrap_or(1.0) as i32 * delta;
                }
            }
        }
        if !post_removed.is_empty() {
            let mut unique = post_removed;
            unique.sort_unstable();
            unique.dedup();
            self.board.remove_deck_indices(&unique);
            unique.sort_unstable_by(|a, b| b.cmp(a));
            for index in unique {
                self.deck.remove(index);
            }
        }
        // Income-dependent item/essence payouts happen at `check_values`,
        // after spawned symbols have been added and counted.
        self.apply_item_income_conditions(&mut income);
        let dud_income = std::mem::take(&mut self.periodic_dud_income);
        income += dud_income;
        self.last_extra_income += dud_income;
        self.spin_all_adjacent = false;
        self.spin_corner_adjacent = false;
        self.spin_effect_essences.clear();
        self.last_symbol_income = symbol_income;
        self.last_effect_rng = self.rng.effect().take_log();
        self.last_reel_shuffle = self.rng.reel_shuffle().take_log();
        self.last_effect_shuffle = self.rng.effect_shuffle().take_log();
        self.finish_spin_diagnostics(income);
        income
    }

    fn board_slot_of(&self, index: usize) -> Option<usize> {
        self.board
            .slots
            .iter()
            .position(|slot| *slot == Some(index))
    }

    /// Item conditions are checked again after additions, before their new
    /// neighbours can consume them. A briefly full board pays once per spin.
    fn pay_later_full_board(&mut self, full:bool, rewarded:&mut bool, income:&mut i32) {
        if !full || *rewarded {return;}
        *rewarded=true;
        for id in self.items_held.clone() {
            if self.data.items[id].name!="yellow_pepper" {continue;}
            let gain = self.data.items[id].values[0] as i32;
            *income += gain;
            self.last_extra_income+=gain;
            if gain!=0 {self.last_item_gains.push(("yellow_pepper".to_owned(),gain));}
            self.trace_extra("item","yellow_pepper",gain);
        }
        if let Some(id)=self.data.essence_index.get("yellow_pepper_essence").copied()
            .filter(|id|self.essences_held.contains(id)) {
            let gain=self.data.essences[id].values[0] as i32;
            *income+=gain;
            self.last_extra_income+=gain;
            self.trace_extra("essence","yellow_pepper_essence",gain);
            self.try_destroy_essence(id);
        }
    }

    fn pay_later_board_peppers(
        &mut self,
        purple_rewarded: &mut bool,
        green_rewarded: &mut bool,
        income: &mut i32,
    ) {
        if !*purple_rewarded && !self.rusty_gear_members(3).is_empty() {
            *purple_rewarded = true;
            for id in self.items_held.clone() {
                if self.data.items[id].name != "purple_pepper" {
                    continue;
                }
                let gain = self.data.items[id].values[0] as i32;
                *income += gain;
                self.last_extra_income += gain;
                if gain != 0 {
                    self.last_item_gains.push(("purple_pepper".to_owned(), gain));
                }
                self.trace_extra("item", "purple_pepper", gain);
            }
            if let Some(id) = self
                .data
                .essence_index
                .get("purple_pepper_essence")
                .copied()
                .filter(|id| self.essences_held.contains(id))
            {
                let gain = self.data.essences[id].values[0] as i32;
                *income += gain;
                self.last_extra_income += gain;
                self.trace_extra("essence", "purple_pepper_essence", gain);
                self.try_destroy_essence(id);
            }
        }
        if !*green_rewarded {
            let mut counts: HashMap<u16, i32> = HashMap::new();
            for &slot in &self.board.slots {
                if let Some(idx) = slot {
                    *counts.entry(self.deck[idx].type_id).or_default() += 1;
                }
            }
            let max_same = counts.values().copied().max().unwrap_or(0);
            if max_same >= 3 {
                *green_rewarded = true;
                for id in self.items_held.clone() {
                    if self.data.items[id].name != "green_pepper" {
                        continue;
                    }
                    let gain = self.data.items[id].values[0] as i32;
                    *income += gain;
                    self.last_extra_income += gain;
                    if gain != 0 {
                        self.last_item_gains.push(("green_pepper".to_owned(), gain));
                    }
                    self.trace_extra("item", "green_pepper", gain);
                }
                if let Some(id) = self
                    .data
                    .essence_index
                    .get("green_pepper_essence")
                    .copied()
                    .filter(|id| self.essences_held.contains(id))
                {
                    let gain = self.data.essences[id].values[0] as i32;
                    *income += gain;
                    self.last_extra_income += gain;
                    self.trace_extra("essence", "green_pepper_essence", gain);
                    self.try_destroy_essence(id);
                }
            }
        }
    }

    /// Mirror the reference's short symbol queue, rather than treating all
    /// births as an end-of-spin batch. Pending destruction delays a flush;
    /// removals free their slots without turning into destruction events.
    fn plan_natural_births(
        &mut self, origins: &std::collections::BTreeMap<usize,usize>,
        exits: &HashMap<usize,SymbolExit>, first_new_index: usize,
    ) -> (Option<Board>,std::collections::BTreeSet<usize>) {
        let mut placed = std::collections::BTreeSet::new();
        if origins.is_empty() { return (None,placed); }
        let mut board = self.board.clone();
        let items:Vec<_>=origins.iter().filter(|(_,source)| **source == usize::MAX).map(|(&order,_)|order).collect();
        board.add_symbols(&items.iter().map(|order|first_new_index+order).collect::<Vec<_>>(),&mut self.rng.reel());
        placed.extend(items);
        let mut pending_destruction = false;
        for x in 0..BOARD_COLS {
            for y in 0..BOARD_ROWS {
                let Some(source) = self.board.slots[y*BOARD_COLS+x] else { continue; };
                match exits.get(&source).copied().unwrap_or(SymbolExit::Present) {
                    SymbolExit::Destroyed => pending_destruction = true,
                    SymbolExit::Removed => {
                        for reel in &mut board.reels {
                            for entry in reel { if *entry == Some(source) { *entry = None; } }
                        }
                        board.sync_slots();
                    }
                    SymbolExit::Present => {}
                }
                if pending_destruction { continue; }
                let orders:Vec<_>=origins.iter().filter(|(_,origin)| **origin == source).map(|(&order,_)|order).collect();
                board.add_symbols(&orders.iter().map(|order|first_new_index+order).collect::<Vec<_>>(),&mut self.rng.reel());
                placed.extend(orders);
            }
        }
        (if placed.is_empty() { None } else { Some(board) },placed)
    }

    fn rusty_gear_members(&self, threshold: usize) -> Vec<usize> {
        let mut seen = HashSet::new();
        let mut result = Vec::new();
        for &entry in &self.board.slots {
            let Some(index) = entry else { continue; };
            if !seen.insert(index) { continue; }
            let mut component = vec![index];
            let mut cursor = 0;
            while cursor < component.len() {
                let current = component[cursor]; cursor += 1;
                let Some(slot) = self.board_slot_of(current) else { continue; };
                for other in self.neighbor_indexes(slot % BOARD_COLS, slot / BOARD_COLS, current) {
                    if self.deck[other].type_id == self.deck[index].type_id && seen.insert(other) {
                        component.push(other);
                    }
                }
            }
            if component.len() >= threshold { result.extend(component); }
        }
        result
    }

    /// Item-driven type changes that Godot applies to newly added icons too
    /// (currently Quigley the Wolf's dog -> wolf conversion).
    fn spawn_type_after_items(&mut self, index: usize) -> usize {
        let type_id = self.deck[index].type_id as usize;
        if (self.has_item("quigley_the_wolf") || self.quigley_active) && self.data.symbols[type_id].name == "dog" {
            if let Some(wolf) = self.data.symbol_id("wolf") {
                self.deck[index].type_id = wolf as u16;
                self.deck[index].bonus = 0;
                self.deck[index].perm_mult = 1.0;
                return wolf;
            }
        }
        type_id
    }

    /// Permanent (non-spin) value of a symbol, matching Godot's
    /// `non_prev_final_value` used by dwarf/anvil payouts.
    fn non_prev_value(&self, index: usize) -> i32 {
        let def = &self.data.symbols[self.deck[index].type_id as usize];
        let sum = def.base_value + self.deck[index].bonus + self.permanent_bonus_for(def);
        (sum as f64 * self.deck[index].effective_multiplier() * self.permanent_mult_for(def)).round() as i32
    }

    /// A newly transformed chick/hen registers and resolves its own effects
    /// in this spin. Successful hatching takes priority over the frying pan.
    fn grow_chicken_and_lay(
        &mut self,
        index: usize,
        entries: &[(usize, usize, usize)],
        exits: &[SymbolExit],
        prev_types: &mut HashMap<usize, Vec<usize>>,
    ) -> (i32, Vec<usize>, bool, bool, Vec<(usize, usize, i32, f64)>) {
        let mut bonus = 0;
        let mut born = Vec::new();
        let mut egg_grew = false;
        let mut chick_grew = false;
        let mut transitions = Vec::new();
        loop {
            let id = self.deck[index].type_id as usize;
            let name = self.data.symbols[id].name.clone();
            let values = self.data.symbols[id].values.clone();
            if self.fp_affects(13, &name) { break; }
            match name.as_str() {
                "egg" | "chick" => {
                    let chance = values.first().copied().unwrap_or(10.0)
                        * if name == "egg" { self.item_multiplier("chicken_coop", 1) } else { 1.0 };
                    if self.rng.unit() * 100.0 >= chance { break; }
                    let next = if name == "egg" { "chick" } else { "chicken" };
                    let Some(next_id) = self.data.symbol_id(next) else { break; };
                    bonus += self.deck[index].current_value(self.data);
                    let old_bonus = self.deck[index].bonus;
                    let old_eff_mult = self.deck[index].effective_multiplier();
                    prev_types.entry(index).or_default().push(id);
                    transitions.push((id, next_id, old_bonus, old_eff_mult));
                    self.reset_transformed_symbol_stats(index, next_id);
                    egg_grew |= name == "egg";
                    chick_grew |= name == "chick";
                    self.refresh_transformed_symbol_rolls_with_prev(index, entries, exits, prev_types);
                }
                "chicken" => {
                    let factor = self.spawn_multiplier() * self.item_multiplier("chicken_coop", 0);
                    for (at, target, default) in [(0,"egg",5.0),(1,"golden_egg",1.0)] {
                        if self.rng.unit() * 100.0 < values.get(at).copied().unwrap_or(default) * factor {
                            if let Some(target_id) = self.data.symbol_id(target) {
                                born.push(target_id);
                                self.note_spawner_spawns(1);
                            }
                        }
                    }
                    break;
                }
                _ => break,
            }
        }
        (bonus, born, egg_grew, chick_grew, transitions)
    }

    fn clear_board_slots(&mut self, removed: &HashSet<usize>) {
        if removed.is_empty() {
            return;
        }
        for reel in 0..BOARD_COLS {
            for entry in self.board.reels[reel].iter_mut() {
                if entry.map(|index| removed.contains(&index)).unwrap_or(false) {
                    *entry = None;
                }
            }
        }
        self.board.sync_slots();
    }

    /// Item bonuses that apply to symbols which appeared mid-spin.
    fn apply_spawn_item_bonuses(&self, index: usize, states: &mut HashMap<usize, SpawnedValue>) {
        let type_id = self.deck[index].type_id as usize;
        let def = &self.data.symbols[type_id];
        let Some(state) = states.get_mut(&index) else {
            return;
        };
        let group = |tag: &str| def.groups.iter().any(|item| item == tag);
        let in_leftmost_col = self
            .board_slot_of(index)
            .map(|slot| slot % BOARD_COLS == 0)
            .unwrap_or(false);
        for item_id in &self.items_held {
            let item = &self.data.items[*item_id];
            let name = item.name.as_str();
            let v0 = item.values.first().copied().unwrap_or(0.0) as i32;
            let v1 = item.values.get(1).copied().unwrap_or(0.0) as i32;
            let v2 = item.values.get(2).copied().unwrap_or(0.0) as i32;
            let flat = match name {
                "fruit_basket" if group("fruit") => Some(v0),
                "cleaning_rag" if group("gem") => Some(v0),
                "birdhouse" if group("bird") => Some(v0),
                "happy_hour" if group("booze") => Some(v0),
                "kyle_the_kernite" if group("kyle") => Some(v0),
                "anthropology_degree" if group("human") => Some(v0),
                "ritual_candle" if group("fossillikes") => Some(v0),
                "holy_water" if group("hex") => Some(v0),
                "chicken_coop" if group("chickenstuff") => Some(v2),
                "nori_the_rabbit" if def.name == "rabbit" || def.name == "rabbit_fluff" => Some(v0),
                "pizza_the_cat" if def.name == "cat" => Some(v0),
                "quigley_the_wolf" if def.name == "wolf" => Some(v0),
                "ricky_the_banana" if def.name == "banana" || def.name == "banana_peel" => Some(v0),
                "rain_cloud" if def.name == "rain" => Some(v0),
                "watering_can" if def.name == "seed" => Some(v1),
                _ => None,
            };
            if let Some(amount) = flat {
                state.sum += amount;
            }
            let mult = match name {
                "wanted_poster" if def.name == "thief" => Some(item.values.first().copied().unwrap_or(1.0)),
                "jackolantern" if group("halloween") => Some(item.values.first().copied().unwrap_or(1.0)),
                "maxwell_the_bear" if def.name == "bear" => Some(item.values.first().copied().unwrap_or(1.0)),
                "dwarven_anvil" if def.name == "dwarf" => Some(item.values.first().copied().unwrap_or(1.0)),
                "oswald_the_monkey" if def.name == "monkey" => Some(item.values.first().copied().unwrap_or(1.0)),
                "black_cat" if def.name == "cat" => Some(item.values.get(2).copied().unwrap_or(1.0)),
                "lucky_carrot" | "golden_carrot" if def.name == "rabbit" => {
                    Some(item.values.get(1).copied().unwrap_or(1.0))
                }
                "triple_coins" if def.name == "coin" => Some(item.values.first().copied().unwrap_or(1.0)),
                "lefty_the_rabbit"
                    if in_leftmost_col && (def.name == "rabbit" || def.name == "rabbit_fluff") =>
                {
                    Some(item.values.get(1).copied().unwrap_or(1.0))
                }
                _ => None,
            };
            if let Some(factor) = mult {
                if factor != 1.0 {
                    state.mult *= factor;
                }
            }
        }
    }

    fn add_spawn_flat(
        states: &mut HashMap<usize, SpawnedValue>,
        survivor: &mut HashMap<usize, (usize, i32, f64, i32)>,
        _survivor_destroyed: &HashSet<usize>,
        index: usize,
        is_spawned: bool,
        amount: i32,
        income: &mut i32,
    ) {
        if amount == 0 {
            return;
        }
        if is_spawned {
            if let Some(state) = states.get_mut(&index) {
                state.sum += amount;
            }
        } else {
            if let Some((_, sum, mult, value)) = survivor.get_mut(&index) {
                *sum += amount;
                let new_value = spawned_value(*sum, *mult);
                *income += new_value - *value;
                *value = new_value;
            }
        }
    }

    fn multiply_spawn_target(
        states: &mut HashMap<usize, SpawnedValue>,
        survivor: &mut HashMap<usize, (usize, i32, f64, i32)>,
        _survivor_destroyed: &HashSet<usize>,
        index: usize,
        is_spawned: bool,
        factor: f64,
        income: &mut i32,
    ) {
        if factor == 1.0 {
            return;
        }
        if is_spawned {
            if let Some(state) = states.get_mut(&index) {
                state.mult *= factor;
            }
        } else {
            if let Some((_, sum, mult, value)) = survivor.get_mut(&index) {
                *mult *= factor;
                let new_value = spawned_value(*sum, *mult);
                *income += new_value - *value;
                *value = new_value;
            }
        }
    }

    /// Applies one adjacency effect from `source` onto `target`.
    fn can_destroy_spawn(
        &mut self, target: usize, states: &mut HashMap<usize,SpawnedValue>,
        survivor: &mut HashMap<usize,(usize,i32,f64,i32)>,
        gone: &HashSet<usize>, income: &mut i32,
    ) -> bool {
        self.can_destroy_spawn_with_dove_growth(target, states, survivor, gone, income, true)
    }

    fn is_intrinsically_indestructible(&self, target: usize) -> bool {
        let def = &self.data.symbols[self.deck[target].type_id as usize];
        (def.name == "spirit" && self.has_item("undertaker"))
            || (def.name == "coin" && self.has_fine_print(20))
            || (def.name == "egg" && self.has_fine_print(21))
            || (def.groups.iter().any(|g| g == "chest") && self.fp_affects(10, &def.name))
            || (def.groups.iter().any(|g| g == "void") && self.fp_affects(36, &def.name))
            || (def.groups.iter().any(|g| g == "capsule") && self.fp_affects(37, &def.name))
    }

    fn can_destroy_spawn_with_dove_growth(
        &mut self, target: usize, states: &mut HashMap<usize,SpawnedValue>,
        survivor: &mut HashMap<usize,(usize,i32,f64,i32)>,
        gone: &HashSet<usize>, income: &mut i32, allow_dove_growth: bool,
    ) -> bool {
        if self.is_intrinsically_indestructible(target) { return false; }
        let Some(slot) = self.board_slot_of(target) else { return false; };
        let doves: Vec<usize> = self.neighbor_indexes(slot % BOARD_COLS,slot / BOARD_COLS,target).into_iter()
            .filter(|&n| self.data.symbols[self.deck[n].type_id as usize].name == "dove").collect();
        if doves.is_empty() { return true; }
        if allow_dove_growth {
            for dove in doves {
                if self.spin_dove_blocks.insert((dove,target)) {
                    let gain = self.data.symbols[self.deck[dove].type_id as usize].values[0] as i32;
                    self.deck[dove].bonus += gain;
                    Self::add_spawn_flat(states,survivor,gone,dove,states.contains_key(&dove),gain,income);
                }
            }
        }
        false
    }

    fn apply_spawn_edge(
        &mut self,
        source: usize,
        target: usize,
        states: &mut HashMap<usize, SpawnedValue>,
        survivor: &mut HashMap<usize, (usize, i32, f64, i32)>,
        survivor_destroyed: &mut HashSet<usize>,
        survivor_removed: &mut HashSet<usize>,
        dog_applied: &mut HashSet<usize>,
        omelette_applied: &mut HashSet<usize>,
        ninja_mouse_applied: &mut HashSet<usize>,
        dynamic_feeds: &mut HashMap<(usize,usize),(f64,i32)>,
        income: &mut i32,
    ) {
        let target_is_spawned = states.contains_key(&target);
        if target_is_spawned {
            if !states.contains_key(&target) { return; }
        } else if !survivor.contains_key(&target) { return; }
        let source_is_spawned = states.contains_key(&source);
        if source_is_spawned && states.get(&source).map(|state| state.exit == SymbolExit::Removed).unwrap_or(true) {
            return;
        }
        if !source_is_spawned && (survivor_removed.contains(&source) || !survivor.contains_key(&source)) {
            return;
        }

        let source_type = self.deck[source].type_id as usize;
        let source_name = self.data.symbols[source_type].name.clone();
        let source_values = self.data.symbols[source_type].values.clone();
        let source_groups = self.data.symbols[source_type].groups.clone();
        let target_type = self.deck[target].type_id as usize;
        let target_name = self.data.symbols[target_type].name.clone();
        let target_groups = self.data.symbols[target_type].groups.clone();
        let target_has = |group: &str| target_groups.iter().any(|item| item == group);
        let source_has = |group: &str| source_groups.iter().any(|item| item == group);
        let v0 = source_values.first().copied().unwrap_or(0.0);

        let mut factor: Option<f64> = None;
        let mut destroy: Option<(f64, i32, bool)> = None; // (victim factor, flat gain, self destroy)
        let mut permanent_gain = 0;
        let mut remove_target = false;
        if target_name == "egg" && source_has("omelettestuff")
            && (self.has_item("frying_pan") || self.has_spin_essence("frying_pan_essence")) {
            destroy = Some((0.0,0,false));
        }
        match source_name.as_str() {
            "bee" if target_has("beelikes") => factor = Some(v0),
            "light_bulb" if target_has("gem") => factor = Some(v0),
            "beastmaster" if target_has("animal") => factor = Some(v0),
            "witch" if target_has("witchlikes") => factor = Some(v0),
            "farmer" if target_has("farmerlikes") => factor = Some(v0),
            "dame" if target_has("gem") => factor = Some(v0),
            "king_midas" if target_name == "coin" => factor = Some(v0),
            "chef" if target_has("food") => factor = Some(v0),
            "comedian" => {
                let mut m = 1.0;
                if target_has("funny") {
                    m *= v0;
                }
                if target_has("darkhumor") {
                    if let Some(&dh_id) = self.data.item_index.get("dark_humor") {
                        let copies = self
                            .items_held
                            .iter()
                            .filter(|held| **held == dh_id)
                            .count() as i32;
                        if copies > 0 {
                            m *= self.data.items[dh_id]
                                .values
                                .get(1)
                                .copied()
                                .unwrap_or(3.0)
                                .powi(copies);
                        }
                    }
                }
                if m > 1.0 {
                    factor = Some(m);
                }
            }
            "rain" if target_name == "flower" => factor = Some(v0),
            "billionaire" if target_name == "cheese" || target_name == "wine" => factor = Some(v0),
            "joker" if target_has("suit") => factor = Some(v0),
            "sun" if target_name == "flower" => factor = Some(v0),
            "moon" if target_has("night") => factor = Some(v0),
            "cat" if target_name == "milk" => destroy = Some((0.0, v0 as i32, false)),
            "mouse" if target_name == "cheese" => destroy = Some((0.0, v0 as i32, false)),
            "toddler" if target_has("toddlerlikes") => destroy = Some((0.0, v0 as i32, false)),
            "bear" if target_name == "honey" => destroy = Some((0.0, v0 as i32, false)),
            "miner" if target_has("minerlikes") => destroy = Some((0.0, v0 as i32, false)),
            "goldfish" if target_name == "bubble" => destroy = Some((0.0, v0 as i32, false)),
            "hooligan" if target_has("spiritbox") => destroy = Some((0.0, v0 as i32, false)),
            "mrs_fruit" if target_has("fruitlikes") => {
                destroy = Some((0.0, 0, false)); permanent_gain = v0 as i32;
            }
            "archaeologist" if target_has("archlikes") => {
                destroy = Some((0.0, 0, false)); permanent_gain = v0 as i32;
            }
            "pirate" if target_has("piratelikes") => {
                destroy = Some((0.0, 0, false)); permanent_gain = v0 as i32;
            }
            "diver" if target_has("poslikes") => {
                destroy = Some((0.0, 0, false)); permanent_gain = v0 as i32; remove_target = true;
            }
            "eldritch_beast" if target_has("fossillikes") => destroy = Some((0.0, 0, false)),
            "monkey" if target_has("monkeylikes") => destroy = Some((v0, 0, false)),
            "dwarf" if target_has("dwarflikes") => destroy = Some((v0, 0, false)),
            "dame" if target_name == "martini" => {
                destroy = Some((0.0, source_values.get(1).copied().unwrap_or(0.0) as i32, false))
            }
            "general_zaroff" if target_has("human") => destroy = Some((0.0, v0 as i32, false)),
            "bounty_hunter" if self.has_item("zaroffs_contract") && target_has("human") => {
                let contracts = self.items_held.iter().filter(|id| self.data.items[**id].name == "zaroffs_contract").count() as i32;
                let extra = if target_name == "thief" { v0 as i32 } else { 0 };
                destroy = Some((0.0,contracts * self.data.items[self.data.item_index["zaroffs_contract"]].values[0] as i32 + extra,false));
            }
            "bounty_hunter" if target_name == "thief" => destroy = Some((0.0, v0 as i32, false)),
            "key" if target_has("chest") => destroy = Some((0.0, 0, true)),
            "magic_key" if target_has("chest") => { destroy = Some((0.0,0,true)); factor = Some(v0); }
            "banana_peel" if target_name == "thief" || (target_name == "comedian" && self.has_spin_essence("dark_humor_essence")) => destroy = Some((0.0, 0, true)),
            "dwarf" if self.has_item("dwarven_anvil") && target_has("minerlikes") => destroy = Some((v0,0,false)),
            "robin_hood" if target_has("robinhates") => destroy = Some((0.0,source_values[3] as i32,false)),
            _ => {}
        }
        if source_name == "robin_hood" && target_has("robinlikes") {
            Self::add_spawn_flat(states,survivor,survivor_destroyed,target,target_is_spawned,source_values[2] as i32,income);
            let gain = self.grow_when_buffed(target);
            Self::add_spawn_flat(states,survivor,survivor_destroyed,target,target_is_spawned,gain,income);
        }
        if matches!((source_name.as_str(),target_name.as_str()),("ninja","mouse")|("mouse","ninja"))
            && self.has_item("ninja_and_mouse") && ninja_mouse_applied.insert(target) {
            Self::multiply_spawn_target(states,survivor,survivor_destroyed,target,target_is_spawned,self.item_multiplier("ninja_and_mouse",0),income);
        }
        if source_has("suit") && target_has("suit") {
            let source_black = matches!(source_name.as_str(),"clubs"|"spades");
            let target_black = matches!(target_name.as_str(),"clubs"|"spades");
            let copies = if source_black == target_black { 1 } else {
                self.items_held.iter().filter(|id| self.data.items[**id].name == "fifth_ace").count() as i32
            };
            Self::add_spawn_flat(states,survivor,survivor_destroyed,target,target_is_spawned,v0 as i32 * copies,income);
        }
        if source_name == "buffing_powder" {
            factor = Some(v0.powi(self.capsule_multiplier()));
        }
        let was_removed = states.get(&target).map(|s| s.exit == SymbolExit::Removed)
            .unwrap_or_else(|| survivor_removed.contains(&target));
        // Removal preserves the form's coin payout and registered multipliers.
        // A newborn pearl can be removed before a bulb/dame checks it; the buff
        // still applies, and the bulb must spend its charge. Ordinary consumers
        // must not turn that removal into a destruction or run death callbacks.
        let buffs_removed_form = factor.is_some() && destroy.is_none();
        if was_removed && !buffs_removed_form && !remove_target
            && !matches!(source_name.as_str(),"archaeologist"|"pirate") { return; }
        // A removed victim still feeds registered growth, without converting
        // the removal into a destruction or invoking its destroy callback.
        if destroy.is_some() && !remove_target && !was_removed {
            if self.is_intrinsically_indestructible(target) {
                return;
            }
            let target_ok =
                self.can_destroy_spawn(target, states, survivor, survivor_destroyed, income);
            let self_destroy = destroy.map(|(_, _, s)| s).unwrap_or(false);
            let source_ok = !self_destroy
                || self.can_destroy_spawn(source, states, survivor, survivor_destroyed, income);
            if !target_ok || !source_ok {
                return;
            }
        }

        if source_name == "light_bulb" && target_has("gem") {
            let threshold = source_values.get(1).copied().unwrap_or(5.0) as i32;
            let saved = if source_is_spawned {
                if let Some(state) = states.get_mut(&source) {
                    state.saved += 1;
                    self.deck[source].saved = state.saved;
                    state.saved
                } else {
                    0
                }
            } else {
                self.deck[source].saved += 1;
                self.deck[source].saved
            };
            let allow_dove_growth = self.has_item("void_portal") || self.has_item("compost_heap");
            if saved >= threshold && self.can_destroy_spawn_with_dove_growth(source,states,survivor,survivor_destroyed,income,allow_dove_growth) {
                if source_is_spawned {
                    if let Some(state) = states.get_mut(&source) {
                        state.exit = SymbolExit::Destroyed;
                    }
                } else {
                    survivor_destroyed.insert(source);
                }
            }
        }

        if let Some(factor) = factor {
            let gain = self.grow_when_buffed_by(target, source_name == "buffing_powder");
            Self::add_spawn_flat(states,survivor,survivor_destroyed,target,target_is_spawned,gain,income);
            Self::multiply_spawn_target(
                states,
                survivor,
                survivor_destroyed,
                target,
                target_is_spawned,
                factor,
                income,
            );
        }

        // Reverse bonuses: doglikes/beelikes/omelettestuff give their
        // adjacent dog/bee/omelette a flat bonus.
        if source_has("doglikes") && target_name == "dog" && dog_applied.insert(target) {
            let amount = self
                .data
                .symbol_id("dog")
                .and_then(|id| self.data.symbols[id].values.first().copied())
                .unwrap_or(2.0) as i32;
            Self::add_spawn_flat(states, survivor, survivor_destroyed, target, target_is_spawned, amount, income);
        }
        if source_has("omelettestuff") && target_name == "omelette" && omelette_applied.insert(target) {
            let amount = self
                .data
                .symbol_id("omelette")
                .and_then(|id| self.data.symbols[id].values.first().copied())
                .unwrap_or(2.0) as i32;
            Self::add_spawn_flat(states, survivor, survivor_destroyed, target, target_is_spawned, amount, income);
        }
        if source_has("beelikes") && target_name == "bee" {
            let amount = self
                .data
                .symbol_id("bee")
                .and_then(|id| self.data.symbols[id].values.get(1).copied())
                .unwrap_or(1.0) as i32;
            Self::add_spawn_flat(states, survivor, survivor_destroyed, target, target_is_spawned, amount, income);
        }

        if let Some((victim_factor, flat_gain, self_destroy)) = destroy {
            if !remove_target { self.note_consumption(source,target); }
            let _newly = if target_is_spawned {
                if let Some(state) = states.get_mut(&target) {
                    if remove_target || !state.exit.is_gone() {
                        state.exit = if remove_target { SymbolExit::Removed } else { SymbolExit::Destroyed };
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else if remove_target || !survivor_destroyed.contains(&target) {
                survivor_destroyed.insert(target);
                if remove_target { survivor_removed.insert(target); }
                true
            } else {
                false
            };
            {
                if permanent_gain != 0 {
                    self.deck[source].bonus += permanent_gain;
                }
                let gain = if victim_factor != 0.0 {
                    dynamic_feeds.entry((source,target)).or_insert((victim_factor,0));
                    0
                } else {
                    flat_gain + permanent_gain
                };
                Self::add_spawn_flat(states, survivor, survivor_destroyed, source, source_is_spawned, gain, income);
            }
            if self_destroy && self.can_destroy_spawn(source,states,survivor,survivor_destroyed,income) {
                if source_is_spawned {
                    if let Some(state) = states.get_mut(&source) {
                        state.exit = SymbolExit::Destroyed;
                    }
                } else {
                    survivor_destroyed.insert(source);
                }
            }
        }
    }

    /// Runs the post-spawn effect check for symbols added during the spin.
    /// Returns the deck indices that must be removed afterwards.
    #[cfg(test)]
    fn apply_spawned_effects(
        &mut self,
        first_wave: &[usize],
        slot_state: &[Option<(i32, f64, i32)>; BOARD_SLOTS],
        prior_one_time: &[u8; BOARD_SLOTS],
        initial_counts: &HashMap<u16, i32>,
        initial_destroyed: i32,
        full_board_rewarded: &mut bool,
        income: &mut i32,
    ) -> (Vec<usize>, i32) {
        let mut purple = false;
        let mut green = false;
        self.apply_spawned_effects_with_mult(
            first_wave,
            slot_state,
            prior_one_time,
            initial_counts,
            initial_destroyed,
            &[1.0; BOARD_SLOTS],
            &[1.0; BOARD_SLOTS],
            &[false; BOARD_SLOTS],
            &[0; BOARD_SLOTS],
            &[None; BOARD_SLOTS],
            &[false; BOARD_SLOTS],
            full_board_rewarded,
            &mut purple,
            &mut green,
            &[],
            &HashMap::new(),
            income,
        )
    }

    fn apply_spawned_effects_with_mult(
        &mut self,
        first_wave: &[usize],
        slot_state: &[Option<(i32, f64, i32)>; BOARD_SLOTS],
        prior_one_time: &[u8;BOARD_SLOTS],
        initial_counts: &HashMap<u16,i32>,
        initial_destroyed: i32,
        uncond_slot_mult: &[f64; BOARD_SLOTS],
        swap_essence_slot_mult: &[f64; BOARD_SLOTS],
        drained_slots: &[bool; BOARD_SLOTS],
        initial_fixed_coins: &[i32; BOARD_SLOTS],
        wildcard_deltas: &[Option<i32>; BOARD_SLOTS],
        shark_suit_slots: &[bool; BOARD_SLOTS],
        full_board_rewarded: &mut bool,
        purple_pepper_rewarded: &mut bool,
        green_pepper_rewarded: &mut bool,
        surviving_arrows: &[(usize, usize, f64, Vec<usize>)],
        void_birth_empty_neighbors: &HashMap<usize, Vec<usize>>,
        income: &mut i32,
    ) -> (Vec<usize>, i32) {
        if first_wave.is_empty() {
            return (Vec::new(), 0);
        }
        let mut arrow_hit: HashSet<(usize, usize)> = HashSet::new();
        let mut birth_empty_neighbors: HashMap<usize, Vec<usize>> =
            void_birth_empty_neighbors.clone();
        let mut states: HashMap<usize, SpawnedValue> = HashMap::new();
        let mut diagnostic_slots = self.diagnostics_enabled.then(HashMap::<usize,usize>::new);
        let mut newborn_slots: HashMap<usize, usize> = HashMap::new();
        let mut slot_fixed_coins = *initial_fixed_coins;
        let mut initial_positive: HashMap<usize, bool> = HashMap::new();
        let mut shark_wildcarded: HashSet<usize> = HashSet::new();
        let mut survivor: HashMap<usize, (usize, i32, f64, i32)> = HashMap::new();
        let mut survivor_destroyed: HashSet<usize> = HashSet::new();
        let mut survivor_removed: HashSet<usize> = HashSet::new();
        let mut dog_applied: HashSet<usize> = HashSet::new();
        let mut omelette_applied: HashSet<usize> = HashSet::new();
        let mut ninja_mouse_applied: HashSet<usize> = HashSet::new();
        let mut gear_applied: HashSet<usize> = HashSet::new();
        let mut item_done: HashSet<usize> = HashSet::new();
        let mut death_done: HashSet<usize> = HashSet::new();
        let mut edges: HashSet<(usize, usize)> = HashSet::new();
        let mut dynamic_feeds: HashMap<(usize,usize),(f64,i32)> = HashMap::new();
        let mut all_spawned: Vec<usize> = Vec::new();
        let mut conversion_bonus: HashMap<usize,i32> = HashMap::new();
        let mut pending: Vec<usize> = first_wave.to_vec();
        let mut extra_added = 0i32;
        let mut wave_drained_slots = *drained_slots;

        for &index in first_wave {
            if let Some(slot) = self.board_slot_of(index) {
                newborn_slots.insert(index, slot);
                if let Some(slots) = diagnostic_slots.as_mut() {
                    slots.insert(index, slot);
                }
            }
            let dog_tid = self.deck[index].type_id as usize;
            let was_dog = self.data.symbols[dog_tid].name == "dog";
            let slot_opt = self.board_slot_of(index);
            let dog_prev = if was_dog && (self.has_item("quigley_the_wolf") || self.quigley_active) {
                Some(slot_opt.map_or(0, |slot| self.quigley_dog_prev_value(index, slot % BOARD_COLS, slot / BOARD_COLS)))
            } else {
                None
            };
            let type_id = self.spawn_type_after_items(index);
            if was_dog && self.data.symbols[type_id].name == "wolf" {
                if let Some(prev) = dog_prev {
                    conversion_bonus.insert(index, prev);
                }
            }
            let def = &self.data.symbols[type_id];
            let base_perm = def.base_value + self.deck[index].bonus + self.permanent_bonus_for(def);
            let sum = base_perm
                - if self.has_fine_print(16) && base_perm < 0 {
                    self.fp_value(16, 0) as i32
                } else {
                    0
                };
            let x = slot_opt.map(|slot| slot % BOARD_COLS).unwrap_or(0);
            let swap_mult = slot_opt.map(|slot| swap_essence_slot_mult[slot]).unwrap_or(1.0);
            let mult = self.deck[index].effective_multiplier()
                * self.permanent_mult_for(def)
                * self.spin_column_mult[x]
                * swap_mult
                * if slot_opt.is_some_and(|slot| wave_drained_slots[slot]) { 0.0 } else { 1.0 };
            states.insert(
                index,
                SpawnedValue {
                    sum,
                    mult,
                    saved: 0,
                    exit: SymbolExit::Present,
                    visible: self.board_slot_of(index).is_some(),
                },
            );
            all_spawned.push(index);
        }
        for slot in 0..BOARD_SLOTS {
            let Some((mut sum, mult, mut value)) = slot_state[slot] else {
                continue;
            };
            let Some(index) = self.board.slots[slot] else {
                continue;
            };
            if states.contains_key(&index) {
                continue;
            }
            initial_positive.insert(index, value > 0);
            if shark_suit_slots[slot] {
                shark_wildcarded.insert(index);
            }
            if let Some(old_delta) = wildcard_deltas[slot] {
                sum -= old_delta;
                let raw_val = spawned_value(sum, mult);
                *income += raw_val - value;
                value = raw_val;
            }
            survivor.insert(index, (slot, sum, mult, value));
        }
        for (&index,(slot,_,_,_)) in &survivor {
            if prior_one_time[*slot] & 1 != 0 { dog_applied.insert(index); }
            if prior_one_time[*slot] & 2 != 0 { omelette_applied.insert(index); }
            if prior_one_time[*slot] & 4 != 0 { ninja_mouse_applied.insert(index); }
            if prior_one_time[*slot] & 8 != 0 { gear_applied.insert(index); }
        }

        let mut registered = HashSet::new();
        let mut rarity_registered = HashSet::new();
        let mut rule_values: HashMap<usize,(i32,f64)> = survivor.keys().chain(states.keys()).map(|&index| {
            let def = &self.data.symbols[self.deck[index].type_id as usize];
            (index,(self.permanent_bonus_for(def),self.permanent_mult_for(def)))
        }).collect();
        let mut counted_applied: HashMap<usize,i32> = survivor.keys().map(|&index|
            (index,self.counted_symbol_bonus(self.deck[index].type_id as usize,initial_counts))).collect();
        let history_before = self.destroyed_history.len();
        for _ in 0..4096 {
            self.pay_later_full_board(self.board.occupied()==BOARD_SLOTS,full_board_rewarded,income);
            self.pay_later_board_peppers(purple_pepper_rewarded, green_pepper_rewarded, income);
            let mut queued: Vec<usize> = Vec::new();
            let mut natural_origins = std::collections::BTreeMap::new();
            let mut queued_revivals: HashMap<usize,[u8;2]> = HashMap::new();
            // Native registration applies every visible newborn's rarity
            // modifier before checking its other effects. Hidden additions
            // do not qualify; later waves must not register a survivor twice.
            for &index in &pending {
                if !states.get(&index).map(|s| s.visible && !s.exit.is_gone()).unwrap_or(false) { continue; }
                let def = &self.data.symbols[self.deck[index].type_id as usize];
                if matches!(def.name.as_str(), "shiny_pebble" | "rabbit_fluff")
                    && rarity_registered.insert(index) {
                    self.spin_rarity_factor *= def.values.first().copied().unwrap_or(1.0);
                }
            }
            for &index in &pending {
                if !states.get(&index).map(|s| s.visible && !s.exit.is_gone()).unwrap_or(false) { continue; }
                if registered.insert(index) {
                    let additions_before = queued.len();
                    self.resolve_newborn_intrinsic(index,&mut states,&mut survivor,&mut survivor_destroyed,income,&mut queued);
                    for order in additions_before..queued.len() { natural_origins.insert(order,index); }
                    if let Some(prev) = conversion_bonus.remove(&index) {
                        *income += prev;
                    }
                    let def = &self.data.symbols[self.deck[index].type_id as usize];
                    rule_values.insert(index,(self.permanent_bonus_for(def),self.permanent_mult_for(def)));
                }
                if item_done.insert(index) { self.apply_spawn_item_bonuses(index,&mut states); }
                if !all_spawned.contains(&index) { all_spawned.push(index); }
            }

            let mut counts = initial_counts.clone();
            for (&index,state) in &states {
                if state.visible { *counts.entry(self.deck[index].type_id).or_default() += 1; }
            }
            let counted_indices: Vec<usize> = survivor.keys().chain(states.keys()).copied().collect();
            for index in counted_indices {
                if states.get(&index).map(|s| !s.visible).unwrap_or(false) { continue; }
                let desired = self.counted_symbol_bonus(self.deck[index].type_id as usize,&counts);
                let previous = counted_applied.insert(index,desired).unwrap_or(0);
                let spawned = states.contains_key(&index);
                Self::add_spawn_flat(&mut states,&mut survivor,&survivor_destroyed,index,spawned,desired-previous,income);
            }
            let targets: Vec<usize> = all_spawned.clone();
            if self.has_item("rusty_gear") {
                let id = self.data.item_index["rusty_gear"];
                let threshold = self.data.items[id].values[0] as usize;
                let v1 = self.data.items[id].values.get(1).copied().unwrap_or(2.0);
                let factor = if v1 > 1.0 { v1 } else { 2.0 };
                for index in self.rusty_gear_members(threshold) {
                    if gear_applied.insert(index) {
                        let is_spawned = states.contains_key(&index);
                        Self::multiply_spawn_target(&mut states,&mut survivor,&survivor_destroyed,index,is_spawned,factor,income);
                    }
                }
            }
            for &target in &targets {
                let Some(slot) = self.board_slot_of(target) else {
                    continue;
                };
                let (x, y) = (slot % BOARD_COLS, slot / BOARD_COLS);
                for source in self.neighbor_indexes(x, y, target) {
                    if edges.insert((source, target)) {
                        let source_removed = states
                            .get(&source)
                            .map(|s| s.exit == SymbolExit::Removed)
                            .unwrap_or_else(|| survivor_removed.contains(&source));
                        if !source_removed
                            && self.data.symbols[self.deck[source].type_id as usize].name == "card_shark"
                            && self.has_group(self.deck[target].type_id as usize, "suit")
                        {
                            shark_wildcarded.insert(target);
                        }
                        self.apply_spawn_edge(
                            source,
                            target,
                            &mut states,
                            &mut survivor,
                            &mut survivor_destroyed,
                            &mut survivor_removed,
                            &mut dog_applied,
                            &mut omelette_applied,
                            &mut ninja_mouse_applied,
                            &mut dynamic_feeds,
                            income,
                        );
                    }
                }
            }
            let sources: Vec<usize> = all_spawned.clone();
            for &source in &sources {
                let Some(slot) = self.board_slot_of(source) else {
                    continue;
                };
                let (x, y) = (slot % BOARD_COLS, slot / BOARD_COLS);
                for target in self.neighbor_indexes(x, y, source) {
                    if edges.insert((source, target)) {
                        let source_removed = states
                            .get(&source)
                            .map(|s| s.exit == SymbolExit::Removed)
                            .unwrap_or_else(|| survivor_removed.contains(&source));
                        if !source_removed
                            && self.data.symbols[self.deck[source].type_id as usize].name == "card_shark"
                            && self.has_group(self.deck[target].type_id as usize, "suit")
                        {
                            shark_wildcarded.insert(target);
                        }
                        self.apply_spawn_edge(
                            source,
                            target,
                            &mut states,
                            &mut survivor,
                            &mut survivor_destroyed,
                            &mut survivor_removed,
                            &mut dog_applied,
                            &mut omelette_applied,
                            &mut ninja_mouse_applied,
                            &mut dynamic_feeds,
                            income,
                        );
                    }
                }
            }
            if !self.has_item("holy_water") && !self.holy_water_active {
                for &index in &pending {
                    if !states.get(&index).is_some_and(|s| s.visible && !s.exit.is_gone()) {
                        continue;
                    }
                    let type_id = self.deck[index].type_id as usize;
                    if self.data.symbols[type_id].name != "hex_of_draining" {
                        continue;
                    }
                    let Some(slot) = self.board_slot_of(index) else {
                        continue;
                    };
                    let (x, y) = (slot % BOARD_COLS, slot / BOARD_COLS);
                    let mut possible: Vec<usize> = self
                        .neighbor_indexes(x, y, index)
                        .into_iter()
                        .filter(|&n| {
                            states
                                .get(&n)
                                .map(|s| s.visible && !s.exit.is_gone())
                                .unwrap_or_else(|| {
                                    !survivor_destroyed.contains(&n)
                                        && !survivor_removed.contains(&n)
                                })
                        })
                        .collect();
                    if possible.is_empty() {
                        continue;
                    }
                    self.rng.shuffle(&mut possible);
                    let target = possible[0];
                    let mut chance = self.data.symbols[type_id].values.first().copied().unwrap_or(30.0);
                    if self.fp_affects(8, "hex_of_draining") {
                        chance *= self.fp_value(8, 0).max(1.0);
                    }
                    if !self.fp_affects(13, "hex_of_draining") && self.rng.unit() * 100.0 < chance {
                        let is_spawned = states.contains_key(&target);
                        Self::multiply_spawn_target(
                            &mut states,
                            &mut survivor,
                            &survivor_destroyed,
                            target,
                            is_spawned,
                            0.0,
                            income,
                        );
                        if let Some(tslot) = self.board_slot_of(target) {
                            wave_drained_slots[tslot] = true;
                        }
                    }
                }
            }
            let offsets = [(-1i32,-1i32),(0,-1),(1,-1),(1,0),(1,1),(0,1),(-1,1),(-1,0)];
            for (ai, &(ax, ay, factor, ref dirs)) in surviving_arrows.iter().enumerate() {
                for &direction in dirs {
                    let (dx, dy) = offsets[direction - 1];
                    let (mut cx, mut cy) = (ax as i32 + dx, ay as i32 + dy);
                    while cx >= 0 && cy >= 0 && cx < BOARD_COLS as i32 && cy < BOARD_ROWS as i32 {
                        if let Some(target) = self.board.slots[cy as usize * BOARD_COLS + cx as usize] {
                            let is_active_spawn = states
                                .get(&target)
                                .map(|s| s.visible)
                                .unwrap_or(false);
                            if is_active_spawn && arrow_hit.insert((ai, target)) {
                                let gain = self.grow_when_buffed(target);
                                Self::add_spawn_flat(
                                    &mut states,
                                    &mut survivor,
                                    &survivor_destroyed,
                                    target,
                                    true,
                                    gain,
                                    income,
                                );
                                Self::multiply_spawn_target(
                                    &mut states,
                                    &mut survivor,
                                    &survivor_destroyed,
                                    target,
                                    true,
                                    factor,
                                    income,
                                );
                                if self.data.symbols[self.deck[target].type_id as usize].name == "target"
                                    && self.can_destroy_spawn(target, &mut states, &mut survivor, &mut survivor_destroyed, income)
                                {
                                    if let Some(s) = states.get_mut(&target) {
                                        s.exit = SymbolExit::Destroyed;
                                    }
                                }
                            }
                        }
                        cx += dx;
                        cy += dy;
                    }
                }
            }

            // Destroyed spawned symbols run their on-destroy effects.
            let mut newly_dead: Vec<usize> = states
                .iter()
                .filter(|(index, state)| state.exit.is_gone() && !death_done.contains(index))
                .map(|(index, _)| *index)
                .chain(survivor_destroyed.iter().filter(|index| !death_done.contains(index)).copied())
                .collect();
            newly_dead.sort_unstable_by_key(|&idx| {
                self.board_slot_of(idx)
                    .map(|slot| (slot % BOARD_COLS, slot / BOARD_COLS, idx))
                    .unwrap_or((usize::MAX, usize::MAX, idx))
            });
            let mut next: Vec<usize> = Vec::new();
            for &index in &newly_dead {
                let removed = states.get(&index).map(|s| s.exit == SymbolExit::Removed)
                    .unwrap_or_else(|| survivor_removed.contains(&index));
                if !removed { self.record_destruction(self.deck[index].type_id); }
            }
            let entries: Vec<_> = self.board.slots.iter().enumerate().filter_map(|(slot,index)|
                index.map(|index| (index,slot % BOARD_COLS,slot / BOARD_COLS))).collect();
            let mut dead_mask = vec![false;self.deck.len()];
            for (&index,state) in &states { dead_mask[index] = state.exit.is_destroyed(); }
            for &index in &survivor_destroyed { dead_mask[index] = !survivor_removed.contains(&index); }
            self.tick_trigger_essences(&entries);
            *income += self.tick_permanent_essences(&entries,&dead_mask,newly_dead.iter().filter(|&&i| dead_mask[i]).count() as i32);
            self.finish_charged_event_essences();
            for &index in &newly_dead {
                death_done.insert(index);
                let type_id = self.deck[index].type_id as usize;
                let name = self.data.symbols[type_id].name.clone();
                let values = self.data.symbols[type_id].values.clone();
                let removed = states.get(&index).map(|s| s.exit == SymbolExit::Removed)
                    .unwrap_or_else(|| survivor_removed.contains(&index));
                if removed {
                    self.removed_history.push(type_id as u16);
                    let payout = self.removal_payout(type_id);
                    let is_spawned = states.contains_key(&index);
                    Self::add_spawn_flat(
                        &mut states,
                        &mut survivor,
                        &survivor_destroyed,
                        index,
                        is_spawned,
                        payout,
                        income,
                    );
                    if name == "oyster" {
                        if let Some(pearl) = self.data.symbol_id("pearl") { queued.push(pearl); }
                    }
                    continue;
                }
                self.queue_revivals(index,&mut queued,&mut queued_revivals);
                if self.has_item("compost_heap") {
                    self.compost_destroyed += 1;
                    let need = self.data.items[self.data.item_index["compost_heap"]].values[0] as u32;
                    if self.compost_destroyed >= need.max(1) {
                        self.compost_destroyed -= need.max(1);
                        if let Some(seed) = self.data.symbol_id("seed") { queued.push(seed); }
                    }
                }
                if self.has_group(type_id,"organism") {
                    let count = self.items_held.iter().filter(|id| self.data.items[**id].name == "shrine").count();
                    if let Some(spirit) = self.data.symbol_id("spirit") { queued.extend(std::iter::repeat(spirit).take(count)); }
                }
                let mut death_payout = 0;
                match name.as_str() {
                    "ore" => {
                        if !self.fp_affects(15, &name) {
                            let floor = if self.has_spin_essence("x_ray_machine_essence") {
                                Rarity::VeryRare
                            } else if self.has_item("x_ray_machine") {
                                Rarity::Rare
                            } else {
                                Rarity::Common
                            };
                            if let Some(gem) = self.pick_group_min("gem", floor) {
                                queued.push(gem);
                            }
                        }
                    }
                    "big_ore" => {
                        if !self.fp_affects(15, &name) {
                            let floor = if self.has_spin_essence("x_ray_machine_essence") {
                                Rarity::VeryRare
                            } else if self.has_item("x_ray_machine") {
                                Rarity::Rare
                            } else {
                                Rarity::Common
                            };
                            for _ in 0..values.first().copied().unwrap_or(2.0) as i32 {
                                if let Some(gem) = self.pick_group_min("gem", floor) {
                                    queued.push(gem);
                                }
                            }
                        }
                    }
                    "present" => {
                        death_payout += values.get(1).copied().unwrap_or(10.0) as i32;
                    }
                    "lockbox" | "safe" | "treasure_chest" | "mega_chest" => {
                        death_payout += values.first().copied().unwrap_or(15.0) as i32;
                    }
                    "pinata" => {
                        if let Some(candy) = self.data.symbol_id("candy") {
                            for _ in 0..values.first().copied().unwrap_or(7.0) as i32 {
                                queued.push(candy);
                            }
                        }
                    }
                    "coconut" => {
                        if let Some(half) = self.data.symbol_id("coconut_half") {
                            for _ in 0..values.first().copied().unwrap_or(2.0) as i32 {
                                queued.push(half);
                            }
                        }
                    }
                    "banana" => { if let Some(id) = self.data.symbol_id("banana_peel") { queued.push(id); } }
                    "peach" => { if let Some(id) = self.data.symbol_id("seed") { queued.push(id); } }
                    "frozen_fossil" => { if let Some(id) = self.data.symbol_id("eldritch_beast") { queued.push(id); } }
                    "target" => death_payout += values.first().copied().unwrap_or(10.0) as i32,
                    "billionaire" => death_payout += values.get(1).copied().unwrap_or(39.0) as i32,
                    "urn" => {
                        if let Some(spirit) = self.data.symbol_id("spirit") {
                            let fp11 = if self.fp_affects(11, "urn") {
                                self.fp_value(11, 0) as i32
                            } else {
                                0
                            };
                            let count = (self.grave_robber_mult + fp11).max(0) as usize;
                            queued.extend(std::iter::repeat(spirit).take(count));
                        }
                    }
                    "tomb" | "big_urn" => {
                        if let Some(spirit) = self.data.symbol_id("spirit") {
                            let fp11 = if self.fp_affects(11, &name) {
                                self.fp_value(11, 0) as i32
                            } else {
                                0
                            };
                            let (index, values_at) = if name == "tomb" { (1, 4.0) } else { (0, 2.0) };
                            let count = values.get(index).copied().unwrap_or(values_at) as i32 * self.grave_robber_mult + fp11;
                            for _ in 0..count.max(0) {
                                queued.push(spirit);
                            }
                        }
                    }
                    "chemical_seven" => {
                        death_payout += values[0] as i32;
                        if let Some(&id) = self.data.item_index.get("lucky_seven") { self.grant_item(id); self.trace_item_grant("chemical_seven", id); }
                    }
                    "lucky_capsule"|"tedium_capsule" => {
                        death_payout += values[0] as i32 * self.capsule_multiplier();
                        if name == "tedium_capsule" {
                            for _ in 0..values[1] as i32 * self.capsule_multiplier() { self.symbol_forced_queue.push((Rarity::Common,false)); }
                        }
                    }
                    "removal_capsule" => self.removal_tokens += values[0] as i32 * self.capsule_multiplier(),
                    "reroll_capsule" => self.reroll_tokens += values[0] as i32 * self.capsule_multiplier(),
                    "essence_capsule" => self.essence_tokens += values[0] as i32 * self.capsule_multiplier(),
                    "rarity_capsule" => for _ in 0..values[0] as i32 * self.capsule_multiplier() { self.symbol_forced_queue.push((Rarity::Rare,true)); },
                    "item_capsule" => {
                        for _ in 0..values[0] as i32 * self.capsule_multiplier() {
                            let pool: Vec<usize> = self.item_pools[0].iter().copied().filter(|id| !self.items_held.contains(id) && !self.disabled_items.contains(id)).collect();
                            if !pool.is_empty() { let pick = pool[self.rng.range(0,pool.len())]; self.grant_item(pick); self.trace_item_grant("item_capsule", pick); }
                        }
                    }
                    "hustler" => {
                        if let Some(&id) = self.data.item_index.get("pool_ball") {
                            let count = values[0] as i32 * self.capsule_multiplier();
                            for _ in 0..count { self.grant_item(id); self.trace_item_grant("hustler", id); }
                            *income += count * self.data.items[id].values[0] as i32;
                        }
                    }
                    "time_capsule" => {
                        let pool: Vec<u16> = self.destroyed_history.iter().copied().filter(|&id| {
                            let d = &self.data.symbols[id as usize]; d.name != "time_capsule" && d.rarity != "none" && !d.groups.iter().any(|g| g == "time_capsule_effects")
                        }).collect();
                        for _ in 0..values[0] as i32 * self.capsule_multiplier() {
                            if !pool.is_empty() { queued.push(pool[self.rng.range(0,pool.len())] as usize); }
                        }
                    }
                    "golem" => if let Some(id) = self.data.symbol_id("ore") { queued.extend(std::iter::repeat(id).take(values[1] as usize)); },
                    "mine" => if let Some(&id) = self.data.item_index.get("mining_pick") { self.grant_item(id); self.trace_item_grant("mine", id); },
                    "matryoshka_doll_1"|"matryoshka_doll_2"|"matryoshka_doll_3"|"matryoshka_doll_4" => {
                        let stage = name.chars().last().unwrap().to_digit(10).unwrap();
                        if let Some(id) = self.data.symbol_id(&format!("matryoshka_doll_{}",stage+1)) { queued.push(id); }
                    }
                    "void_creature"|"void_fruit"|"void_stone" => death_payout += values[2] as i32,
                    "thief"|"gambler" => death_payout += self.deck[index].times_displayed as i32 * values[1] as i32,
                    "moon" => if let Some(id) = self.data.symbol_id("cheese") { queued.extend(std::iter::repeat(id).take(values[0] as usize)); },
                    "spirit" if self.shrine_active => if let Some(id) = self.pick_group("organism") { queued.push(id); },
                    _ => {}
                }
                let is_spawned = states.contains_key(&index);
                Self::add_spawn_flat(&mut states,&mut survivor,&survivor_destroyed,index,is_spawned,death_payout,income);
                if self.has_group(type_id,"box") {
                    if self.fp_affects(9, &name) {
                        Self::add_spawn_flat(
                            &mut states,
                            &mut survivor,
                            &survivor_destroyed,
                            index,
                            is_spawned,
                            -(self.fp_value(9, 0) as i32),
                            income,
                        );
                    }
                    let mut factor = self.item_multiplier("looting_glove",0);
                    if self.has_essence("looting_glove_essence") {
                        let id = self.data.essence_index["looting_glove_essence"];
                        factor *= self.data.essences[id].values[0];
                        if self.essences_held.contains(&id) && !self.spin_essence_triggers.contains(&id) { self.try_destroy_essence(id); }
                    }
                    Self::multiply_spawn_target(&mut states,&mut survivor,&survivor_destroyed,index,is_spawned,factor,income);
                }
                if matches!(name.as_str(),"ore"|"big_ore") && !self.fp_affects(15, &name) {
                    if let Some(id) = self.data.essence_index.get("x_ray_machine_essence").copied().filter(|id| self.essences_held.contains(id) && !self.spin_essence_triggers.contains(id)) { self.try_destroy_essence(id); }
                }
                if name == "egg" && (self.has_item("frying_pan") || self.has_spin_essence("frying_pan_essence")) {
                    let count = self.items_held.iter().filter(|id| self.data.items[**id].name == "frying_pan").count() + usize::from(self.has_spin_essence("frying_pan_essence"));
                    if let Some(id) = self.data.symbol_id("omelette") { queued.extend(std::iter::repeat(id).take(count)); }
                    if let Some(id) = self.data.essence_index.get("frying_pan_essence").copied().filter(|id| self.essences_held.contains(id) && !self.spin_essence_triggers.contains(id)) {
                        self.multiply_permanent_name("omelette",self.data.essences[id].values[0]); self.try_destroy_essence(id);
                    }
                }
            }

            if let Some(id) = self.data.essence_index.get("compost_heap_essence").copied().filter(|id|
                self.essences_held.contains(id) && !self.spin_essence_triggers.contains(id)) {
                let total = initial_destroyed as usize + self.destroyed_history.len() - history_before;
                // Earlier destructions were already included in the saved
                // main-pass compost counter before entering this stage.
                let threshold = self.data.essences[id].values.get(1).copied().unwrap_or(3.0) as usize;
                if total >= threshold {
                    if let Some(melon) = self.data.symbol_id("watermelon") {
                        queued.extend(std::iter::repeat(melon).take(self.data.essences[id].values[0] as usize));
                    }
                    self.try_destroy_essence(id);
                }
            }
            for (&index,previous) in &mut rule_values {
                let def = &self.data.symbols[self.deck[index].type_id as usize];
                let current = (self.permanent_bonus_for(def),self.permanent_mult_for(def));
                let delta = current.0 - previous.0;
                let factor = current.1 / previous.1.max(f64::MIN_POSITIVE);
                if let Some(state) = states.get_mut(&index) {
                    state.sum += delta; state.mult *= factor;
                } else if !survivor_removed.contains(&index) {
                    if let Some((_,sum,mult,value)) = survivor.get_mut(&index) {
                        *sum += delta; *mult *= factor;
                        let new_value = spawned_value(*sum,*mult);
                        *income += new_value - *value; *value = new_value;
                    }
                }
                *previous = current;
            }

            // A new food may receive a later neighbour's buff in this pass.
            // Recompute each registered feed from that current form's actual
            // value; only the difference is paid, never the meal twice.
            let mut feed_changes=Vec::new();
            for (&(source,target),(factor,paid)) in &mut dynamic_feeds {
                let value=if let Some(state)=states.get(&target) {
                    spawned_value(state.sum,state.mult)
                } else if let Some((_,sum,mult,_))=survivor.get(&target) {
                    spawned_value(*sum,*mult)
                } else {self.non_prev_value(target)};
                let gain=(value as f64 * *factor).round() as i32;
                feed_changes.push((source,gain-*paid));*paid=gain;
            }
            for (source,delta) in feed_changes {
                let spawned=states.contains_key(&source);
                Self::add_spawn_flat(&mut states,&mut survivor,&survivor_destroyed,source,spawned,delta,income);
            }

            let dead: HashSet<usize> = states
                .iter()
                .filter(|(_, state)| state.exit.is_gone())
                .map(|(index, _)| *index)
                .chain(survivor_destroyed.iter().copied())
                .collect();
            let exit_map: HashMap<usize,SymbolExit> = dead.iter().map(|&index|
                (index,if states.get(&index).map(|s| s.exit == SymbolExit::Removed)
                    .unwrap_or_else(|| survivor_removed.contains(&index)) { SymbolExit::Removed } else { SymbolExit::Destroyed })).collect();
            let wave_lemon_essence = self
                .data
                .essence_index
                .get("lemon_essence")
                .copied()
                .filter(|id| self.essences_held.contains(id));
            let wave_lemon_per_empty: i32 = self
                .items_held
                .iter()
                .filter(|id| self.data.items[**id].name == "lemon")
                .map(|id| self.data.items[*id].values.first().copied().unwrap_or(1.0) as i32)
                .sum::<i32>()
                + wave_lemon_essence
                    .map(|id| self.data.essences[id].values.get(1).copied().unwrap_or(4.0) as i32)
                    .unwrap_or(0);
            let wave_fp26 = if self.has_fine_print(26) {
                self.fp_value(26, 0) as i32
            } else {
                0
            };
            let wave_fp16 = if self.has_fine_print(16) {
                self.fp_value(16, 0) as i32
            } else {
                0
            };
            let wave_tax_relief: i32 = self
                .items_held
                .iter()
                .filter(|id| self.data.items[**id].name == "tax_evasion")
                .map(|id| self.data.items[*id].values.first().copied().unwrap_or(1.0) as i32)
                .sum();
            if wave_lemon_per_empty != 0 || wave_fp26 != 0 {
                for &idx in &dead {
                    if let Some(slot) = self.board_slot_of(idx) {
                        let drained = wave_drained_slots[slot]
                            || states.get(&idx).is_some_and(|s| s.mult == 0.0)
                            || survivor.get(&idx).is_some_and(|(_, _, m, _)| *m == 0.0);
                        if drained {
                            wave_drained_slots[slot] = true;
                            continue;
                        }
                        let mut empty_bonus = wave_lemon_per_empty;
                        if wave_fp26 != 0
                            && self.effective_symbol_rarity(self.deck[idx].type_id as usize)
                                == "very_rare"
                        {
                            empty_bonus -= wave_fp26;
                        }
                        if empty_bonus < 0 && wave_tax_relief > 0 {
                            empty_bonus += wave_tax_relief;
                        }
                        if empty_bonus < 0 && wave_fp16 > 0 {
                            empty_bonus -= wave_fp16;
                        }
                        if empty_bonus != 0 {
                            let empty_mult =
                                uncond_slot_mult[slot] * self.spin_column_mult[slot % BOARD_COLS];
                            let empty_coins = spawned_value(empty_bonus, empty_mult);
                            *income += empty_coins;
                            slot_fixed_coins[slot] += empty_coins;
                        }
                    }
                }
            }
            let (birth_board,early_births) = self.plan_natural_births(&natural_origins,&exit_map,self.deck.len());
            if let Some(board) = birth_board { self.board = board; }
            self.pay_later_full_board(self.board.occupied()==BOARD_SLOTS,full_board_rewarded,income);
            self.clear_board_slots(&dead);
            if !dead.is_empty() {
                if let Some(le_id) = wave_lemon_essence {
                    let threshold = self.data.essences[le_id].values.first().copied().unwrap_or(4.0) as i32;
                    if (BOARD_SLOTS - self.board.occupied()) as i32 >= threshold.max(1) {
                        self.try_destroy_essence(le_id);
                    }
                }
            }
            let first_new_index=self.deck.len();
            let late_births:Vec<_>=(0..queued.len()).filter(|order|!early_births.contains(order))
                .map(|order|first_new_index+order).collect();
            let all_adj = self.spin_all_adjacent;
            let corner_adj = self.spin_corner_adjacent;
            let fp22 = self.has_fine_print(22);
            let data = self.data;
            let drained_ref = &wave_drained_slots;
            self.board.add_symbols_observing(&late_births, &mut self.rng.reel(), |board, idx| {
                let Some(&type_id) = idx.checked_sub(first_new_index).and_then(|o| queued.get(o)) else {
                    return;
                };
                let sym_name = data.symbols[type_id].name.as_str();
                if !matches!(sym_name, "void_fruit" | "void_creature" | "void_stone") {
                    return;
                }
                if let Some(slot) = board.slots.iter().position(|s| *s == Some(idx)) {
                    let (x, y) = (slot % BOARD_COLS, slot / BOARD_COLS);
                    let empties = adjacent_slots_with_flags(x, y, all_adj, corner_adj, fp22)
                        .into_iter()
                        .filter(|&nslot| board.slots[nslot].is_none() && !drained_ref[nslot])
                        .collect::<Vec<_>>();
                    birth_empty_neighbors.insert(idx, empties);
                }
            });
            for (order,type_id) in queued.into_iter().enumerate() {
                *income += self.note_symbol_added(type_id,true);
                let value = self.data.symbols[type_id].base_value;
                let mut symbol = Symbol::new(type_id,value);
                if let Some(&revivals) = queued_revivals.get(&order) { symbol.revivals = revivals; }
                self.deck.push(symbol);
                let index = self.deck.len() - 1;
                if self.board_slot_of(index).is_none()
                    && !self.is_deferred_symbol(index)
                    && self.data.symbols[type_id].rarity != "none"
                {
                    self.deck[index].times_displayed = 1;
                }
                if let Some(slot) = self.board_slot_of(index) {
                    newborn_slots.insert(index, slot);
                    if let Some(slots) = diagnostic_slots.as_mut() {
                        slots.insert(index, slot);
                    }
                }
                let dog_tid = type_id;
                let was_dog = self.data.symbols[dog_tid].name == "dog";
                let slot_opt = self.board_slot_of(index);
                let dog_prev = if was_dog && (self.has_item("quigley_the_wolf") || self.quigley_active) {
                    Some(slot_opt.map_or(0, |slot| self.quigley_dog_prev_value(index, slot % BOARD_COLS, slot / BOARD_COLS)))
                } else {
                    None
                };
                let type_id = self.spawn_type_after_items(index);
                if was_dog && self.data.symbols[type_id].name == "wolf" {
                    if let Some(prev) = dog_prev {
                        conversion_bonus.insert(index, prev);
                    }
                }
                let def = &self.data.symbols[type_id];
                let base_perm = def.base_value + self.deck[index].bonus + self.permanent_bonus_for(def);
                let sum = base_perm
                    - if self.has_fine_print(16) && base_perm < 0 {
                        self.fp_value(16, 0) as i32
                    } else {
                        0
                    };
                let x = slot_opt.map(|slot| slot % BOARD_COLS).unwrap_or(0);
                let swap_mult = slot_opt.map(|slot| swap_essence_slot_mult[slot]).unwrap_or(1.0);
                let mult = self.deck[index].effective_multiplier()
                    * self.permanent_mult_for(def)
                    * self.spin_column_mult[x]
                    * swap_mult
                    * if slot_opt.is_some_and(|slot| wave_drained_slots[slot]) { 0.0 } else { 1.0 };
                states.insert(
                    index,
                    SpawnedValue {
                        sum,
                        mult,
                        saved: 0,
                        exit: SymbolExit::Present,
                        visible: self.board_slot_of(index).is_some(),
                    },
                );
                rule_values.insert(index,(self.permanent_bonus_for(def),self.permanent_mult_for(def)));
                all_spawned.push(index);
                next.push(index);
                extra_added += 1;
            }
            if next.is_empty() {
                break;
            }
            pending = next;
        }

        // A void symbol added during the spin also registers its empty-cell
        // effect in the next effect pass, so it pays for every adjacent empty
        // cell that is still empty at check_values time.
        let spawned_voids: Vec<(usize, usize, usize, usize, i32)> = states
            .iter()
            .filter_map(|(&index, state)| {
                if !state.visible {
                    return None;
                }
                let def = &self.data.symbols[self.spawn_type_after_items(index)];
                if !matches!(def.name.as_str(), "void_fruit" | "void_creature" | "void_stone") {
                    return None;
                }
                let slot = newborn_slots
                    .get(&index)
                    .copied()
                    .or_else(|| self.board_slot_of(index))?;
                Some((
                    index,
                    slot,
                    slot % BOARD_COLS,
                    slot / BOARD_COLS,
                    def.values.first().copied().unwrap_or(1.0) as i32,
                ))
            })
            .collect();
        for &(index, _slot, x, y, gain) in &spawned_voids {
            let mut paid_slots: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
            if let Some(empties) = birth_empty_neighbors.get(&index) {
                for &nslot in empties {
                    paid_slots.insert(nslot);
                }
            }
            for nslot in self.empty_neighbor_slots(x, y) {
                if !wave_drained_slots[nslot] {
                    paid_slots.insert(nslot);
                }
            }
            for nslot in paid_slots {
                *income += gain;
                slot_fixed_coins[nslot] += gain;
            }
        }

        // Godot evaluates wildcards (`Main.tscn:4565-4574`) right before `check_values()`,
        // after all newborn symbols and post-spawn interactions have resolved.
        let mut slot_wildcard_occ: [Option<usize>; BOARD_SLOTS] = [None; BOARD_SLOTS];
        for slot in 0..BOARD_SLOTS {
            let Some(occ) = self.board.slots[slot] else {
                continue;
            };
            let alive = if let Some(st) = states.get(&occ) {
                st.visible && !st.exit.is_gone()
            } else {
                !survivor_destroyed.contains(&occ) && !survivor_removed.contains(&occ)
            };
            if !alive {
                continue;
            }
            let tid = self.deck[occ].type_id as usize;
            let name = self.data.symbols[tid].name.as_str();
            let is_wc = name == "wildcard"
                || (name == "cat" && (self.has_item("copycat") || self.copycat_active))
                || (self.has_group(tid, "suit") && shark_wildcarded.contains(&occ));
            if is_wc {
                slot_wildcard_occ[slot] = Some(occ);
            }
        }
        if slot_wildcard_occ.iter().any(|occ| occ.is_some()) {
            let mut total_slot_coins = slot_fixed_coins;
            for (_, &(slot, sum, mult, _)) in &survivor {
                total_slot_coins[slot] += spawned_value(sum, mult);
            }
            for (&idx, st) in &states {
                if st.visible {
                    if let Some(&slot) = newborn_slots.get(&idx) {
                        total_slot_coins[slot] += spawned_value(st.sum, st.mult);
                    }
                }
            }
            for slot in 0..BOARD_SLOTS {
                let Some(occ) = slot_wildcard_occ[slot] else {
                    continue;
                };
                let (x, y) = (slot % BOARD_COLS, slot / BOARD_COLS);
                let mut best = 0i32;
                for nslot in self.adjacent_slots(x, y) {
                    if slot_wildcard_occ[nslot].is_some() {
                        continue;
                    }
                    best = best.max(total_slot_coins[nslot]);
                }
                let base = self.data.symbols[self.deck[occ].type_id as usize].base_value;
                let delta = best - base;
                if let Some(st) = states.get_mut(&occ) {
                    st.sum += delta;
                } else if let Some((_, sum, mult, val)) = survivor.get_mut(&occ) {
                    *sum += delta;
                    let new_val = spawned_value(*sum, *mult);
                    *income += new_val - *val;
                    *val = new_val;
                }
            }
        }

        let mut newborn_slot_totals = slot_fixed_coins;
        for (&idx, st) in &states {
            if st.visible {
                if let Some(&slot) = newborn_slots.get(&idx) {
                    newborn_slot_totals[slot] += spawned_value(st.sum, st.mult);
                }
            }
        }
        for (index, state) in &states {
            if state.visible {
                let value = spawned_value(state.sum, state.mult);
                *income += value;
                if let Some(slot) = diagnostic_slots.as_ref().and_then(|slots| slots.get(index)).copied() {
                    self.trace_payment(slot, self.deck[*index].type_id as usize, "newborn", state.sum, state.mult, value,
                        match state.exit { SymbolExit::Present => "present", SymbolExit::Destroyed => "destroyed", SymbolExit::Removed => "removed" },
                        all_spawned.iter().position(|i| i==index).unwrap_or(usize::MAX));
                }
                // Godot increments `times_coins_given` for every displayed
                // icon in `check_values`, using the combined slot coin total
                // (including `prev_data` coins from dead earlier occupants).
                let slot_total = newborn_slots
                    .get(index)
                    .map_or(value, |&slot| newborn_slot_totals[slot]);
                if slot_total > 0 {
                    self.deck[*index].times_coins_given += 1;
                }
            }
        }
        // A survivor buffed from 0 to a positive value by a new neighbour (or
        // changed by post-spawn wildcard evaluation) updates `times_coins_given`.
        for (index, (_, sum, mult, _)) in &survivor {
            let final_value = spawned_value(*sum, *mult);
            let was_pos = initial_positive.get(index).copied().unwrap_or(false);
            if final_value > 0 && !was_pos {
                self.deck[*index].times_coins_given += 1;
            } else if final_value <= 0 && was_pos {
                self.deck[*index].times_coins_given = self.deck[*index].times_coins_given.saturating_sub(1);
            }
        }
        if self.diagnostics_enabled {
            for (index, (slot,sum,mult,value)) in &survivor {
                let name = self.data.symbols[self.deck[*index].type_id as usize].name.clone();
                if let Some(trace) = self.last_spin_diagnostics.as_mut() {
                    if let Some(payment) = trace.slots[*slot].payments.iter_mut().find(|p| p.stage == "initial") {
                        payment.name = name;
                        payment.sum = *sum; payment.multiplier = *mult; payment.coins = *value;
                        if survivor_removed.contains(index) { payment.state = "removed"; }
                        else if survivor_destroyed.contains(index) { payment.state = "destroyed"; }
                    }
                }
            }
        }
        let mut removed: Vec<usize> = states
            .iter()
            .filter(|(_, state)| state.exit.is_gone())
            .map(|(index, _)| *index)
            .collect();
        removed.extend(survivor_destroyed.iter().copied());
        (removed, extra_added)
    }

    /// Item and essence payouts whose value depends on the final spin income.
    /// Godot evaluates these in `check_values`, after all effects and spawned
    /// symbols are resolved.
    fn apply_item_income_conditions(&mut self, income: &mut i32) {
        // Phase 1: items and essences that feed into Godot's `total_value` before
        // deferred special items (`black_cat`, `swear_jar`, `white_pepper`,
        // `white_pepper_essence`, `swear_jar_essence`) inspect that snapshot.        // Lucky seven pays once per group of `values[0]` held copies, during
        // check_values (not when the copy is picked up).
        if let Some(seven) = self.data.item_index.get("lucky_seven").copied() {
            let (needed, payout) = {
                let def = &self.data.items[seven];
                (
                    def.values.first().copied().unwrap_or(3.0).max(1.0) as usize,
                    def.values.get(1).copied().unwrap_or(77.0) as i32,
                )
            };
            loop {
                let count = self.items_held.iter().filter(|id| **id == seven).count();
                if count < needed {
                    break;
                }
                *income += payout;
                self.trace_extra("item", "lucky_seven", payout);
                let mut remaining = needed;
                let mut kept = Vec::with_capacity(self.items_held.len());
                for held in self.items_held.iter().copied() {
                    if held == seven && remaining > 0 {
                        remaining -= 1;
                    } else {
                        kept.push(held);
                    }
                }
                self.items_held = kept;
            }
        }
        let mut piggy_bank_done = false;
        for item_id in self.items_held.clone() {
            let item = &self.data.items[item_id];
            let name = item.name.clone();
            let v0 = item.values.first().copied().unwrap_or(0.0) as i32;
            let v1 = item.values.get(1).copied().unwrap_or(0.0) as i32;
            if v1 <= 0 {
                continue;
            }
            let diagnostic_income_before = *income;
            match name.as_str() {
                "bowling_ball_essence" | "horseshoe_essence" | "pool_ball_essence"
                | "four_leaf_clover_essence" => {
                    *income += v1;
                    let saved = self.item_saved.entry(item_id).or_insert(0);
                    *saved += 1;
                    if *saved >= v0.max(1) {
                        if let Some(position) =
                            self.items_held.iter().position(|id| *id == item_id)
                        {
                            self.items_held.remove(position);
                            self.item_saved.remove(&item_id);
                        }
                    }
                }
                "ancient_lizard_blade" => {
                    let need = item.values.get(2).copied().unwrap_or(2.0) as i32;
                    let floor = item.values.get(3).copied().unwrap_or(0.0) as i32;
                    let mut counts: HashMap<u16, i32> = HashMap::new();
                    for symbol in &self.deck {
                        if self.data.symbols[symbol.type_id as usize].name != "empty" {
                            *counts.entry(symbol.type_id).or_default() += 1;
                        }
                    }
                    let non_uniques = counts
                        .values()
                        .filter(|count| **count >= need.max(1))
                        .count() as i32;
                    *income += (v0 - non_uniques * v1).max(floor);
                }
                "void_portal" => {
                    *income += (self.destroyed_history.len() as i32 / v1.max(1)) * v0;
                }
                "piggy_bank" => {
                    // In `no_item_multi_diffs`: multiple copies still save/cost only 1 coin per spin.
                    if !piggy_bank_done {
                        piggy_bank_done = true;
                        *income -= v0;
                        *self.item_saved.entry(item_id).or_insert(0) += v0;
                    }                }
                _ => continue,
            }
            self.trace_extra("item", &name, *income - diagnostic_income_before);
        }
        if let Some(lizard) = self
            .data
            .essence_index
            .get("ancient_lizard_blade_essence")
            .copied()
            .filter(|id| self.essences_held.contains(id))
        {
            let copies = self.essence_count("ancient_lizard_blade_essence").max(1);
            let values = &self.data.essences[lizard].values;
            let v0 = values.first().copied().unwrap_or(40.0) as i32;
            let v1 = values.get(1).copied().unwrap_or(8.0) as i32;
            let need = values.get(2).copied().unwrap_or(2.0) as i32;
            let floor = values.get(3).copied().unwrap_or(0.0) as i32;
            let mut counts: HashMap<u16, i32> = HashMap::new();
            for symbol in &self.deck {
                if self.data.symbols[symbol.type_id as usize].name != "empty" {
                    *counts.entry(symbol.type_id).or_default() += 1;
                }
            }
            let non_uniques = counts
                .values()
                .filter(|count| **count >= need.max(1))
                .count() as i32;
            let gain = (v0 - non_uniques * v1).max(floor) * copies;
            *income += gain;
            self.trace_extra("essence", "ancient_lizard_blade_essence", gain);
            self.try_destroy_essence(lizard);
        }

        // Snapshot `total_value` after Phase 1 ordinary items/essences.
        let total_value = *income;

        // Phase 2: deferred items and essences that inspect `total_value`.
        for item_id in self.items_held.clone() {
            let item = &self.data.items[item_id];
            let name = item.name.clone();
            let v0 = item.values.first().copied().unwrap_or(0.0) as i32;
            let v1 = item.values.get(1).copied().unwrap_or(0.0) as i32;
            let v2 = item.values.get(2).copied().unwrap_or(0.0) as i32;
            if v1 <= 0 {
                continue;
            }
            let diagnostic_income_before = *income;
            match name.as_str() {
                "black_cat" => {
                    if total_value % v1 == 0 {
                        *income += v0;
                    }
                }
                "white_pepper" => {
                    if total_value % v1 == 0 {
                        let penalty = if self.fp_affects(17, "white_pepper") {
                            self.fp_value(17, 0) as i32
                        } else {
                            0
                        };
                        *income += v0 - penalty;
                    }
                }
                "swear_jar" => {
                    // The jar only swallows a coin when the spin earned little.
                    if v2 <= 0 || total_value < v2 {
                        *income -= v0;
                        *self.item_saved.entry(item_id).or_insert(0) += v0;
                    }
                }
                _ => continue,
            }
            self.trace_extra("item", &name, *income - diagnostic_income_before);
        }
        if let Some(white_pepper) = self
            .data
            .essence_index
            .get("white_pepper_essence")
            .copied()
            .filter(|id| self.essences_held.contains(id))
        {
            let copies = self.essence_count("white_pepper_essence").max(1);
            let (bonus, step) = {
                let def = &self.data.essences[white_pepper];
                (
                    def.values.first().copied().unwrap_or(30.0) as i32,
                    def.values.get(1).copied().unwrap_or(3.0) as i32,
                )
            };
            if step > 0 && total_value % step == 0 {
                let gain = bonus * copies;
                *income += gain;
                self.trace_extra("essence", "white_pepper_essence", gain);
                self.try_destroy_essence(white_pepper);
            }
        }
        if let Some(swear_jar) = self
            .data
            .essence_index
            .get("swear_jar_essence")
            .copied()
            .filter(|id| self.essences_held.contains(id))
        {
            let copies = self.essence_count("swear_jar_essence").max(1);
            let (limit, payout) = {
                let values = &self.data.essences[swear_jar].values;
                (
                    values.first().copied().unwrap_or(25.0) as i32,
                    values.get(1).copied().unwrap_or(50.0) as i32,
                )
            };
            if total_value <= limit {
                let gain = payout * copies;
                *income += gain;
                self.trace_extra("essence", "swear_jar_essence", gain);
                self.try_destroy_essence(swear_jar);
            }
        }
    }

    fn pay_rent(&mut self) {
        self.pay_rent_with_charge(true);
    }

    fn pay_rent_waived(&mut self) {
        self.pay_rent_with_charge(false);
    }

    fn pay_rent_with_charge(&mut self, charge: bool) {
        let due = self.rent_due();
        if charge {
            self.coins -= due;
        }
        self.recently_destroyed_items.retain(|(_, payments)| *payments > 0);
        for (_, payments) in &mut self.recently_destroyed_items {
            *payments -= 1;
        }
        self.rents_paid += 1;
        if self.has_essence("chili_powder_essence") {
            let count = self
                .data
                .essence_index
                .get("chili_powder_essence")
                .map(|id| {
                    self.data.essences[*id]
                        .values
                        .get(1)
                        .copied()
                        .unwrap_or(1.0) as usize
                })
                .unwrap_or(1);
            if let Some(essence_id) = self
                .data
                .essence_index
                .get("chili_powder_essence")
                .copied()
            {
                self.try_destroy_essence(essence_id);
            }
            self.pending_pepper_items += count as i32;
        }
        if self.rents_paid >= 12 {
            if !self.boss_fight {
                self.boss_fight = true;
                self.boss_hp = 1500;
            }
            self.spins_left = 10;
        } else {
            self.spins_left += 5 + (self.rents_paid / 2) as i32;
        }
        // Essence tokens banked from earlier comrade help convert into one
        // essence choice each at this payment, before the symbol reward.
        let pending_essences = self.essence_tokens.max(0);
        self.essence_tokens = 0;
        // A20 comrade help: the third payment and every odd payment after it.
        if self.rents_paid >= 3 && self.rents_paid % 2 == 1 {
            self.reroll_tokens += 1;
            self.removal_tokens += 1;
            self.essence_tokens += 1;
        }
        self.queue_extra_symbol_offers();
        let bag_count = self
            .items_held
            .iter()
            .filter(|id| self.data.items[**id].name == "bag_of_holding")
            .count() as i32;
        self.pending_bonus_items += bag_count;
        if self.pending_pepper_items > 0 {
            self.pending_essence_offers = pending_essences;
            self.pending_pepper_items -= 1;
            let offer = self.roll_pepper_reward();
            if !offer.is_empty() {
                self.pending_offer_followup = Some(FollowUp::SymbolReward);
                self.phase = Phase::ItemReward { offer };
                return;
            }
        }
        if pending_essences > 0 {
            self.pending_essence_offers = pending_essences;
            let offer = self.roll_essence_reward();
            self.phase = Phase::EssenceReward { offer };
        } else {
            let offer = self.roll_symbol_reward();
            self.phase = Phase::SymbolReward { offer };
        }
    }

    fn queue_extra_symbol_offers(&mut self) {
        self.pending_extra_symbol_offers += self.essence_count("frozen_pizza_essence");
    }

    fn roll_essence_reward(&mut self) -> Vec<usize> {
        let mut domain = self.essence_pool.clone();
        domain.sort_by(|left, right| {
            self.data.essences[*left]
                .name
                .cmp(&self.data.essences[*right].name)
        });
        self.rng.begin_essence_pick(self.rents_paid, &domain);
        let filtered: Vec<usize> = domain
            .iter()
            .copied()
            .filter(|id| {
                !self.essences_held.contains(id)
                    && !self.disabled_essences.contains(id)
                    && !self.is_recently_destroyed(&self.data.essences[*id].name)
            })
            .collect();
        let mut offer = Vec::with_capacity(3);
        for _ in 0..3 {
            if let Some(pick) = self.rng.pick_essence(&filtered) {
                offer.push(pick);
            }
        }
        offer.sort_by(|left, right| {
            self.data.essences[*left]
                .name
                .cmp(&self.data.essences[*right].name)
        });
        offer
    }

    fn grant_essence(&mut self, essence_id: usize) {
        if self.disabled_essences.contains(&essence_id) { self.disabled_essences.push(essence_id); return; }
        self.essences_held.push(essence_id);
    }

    fn add_symbols_deferred_credit(&mut self, tag: &str, count: i32) -> i32 {
        let mut total_payout = 0;
        if let Some(type_id) = self.data.symbol_id(tag) {
            let value = self.data.symbols[type_id].base_value;
            let count = count.max(0);
            for i in 0..count {
                self.deck.push(Symbol::new(type_id, value));
                if self.board.initialized {
                    self.board.add_symbol(self.deck.len() - 1, &mut self.rng.reel());
                }
                total_payout += self.note_symbol_added_with_batch(type_id, false, i == 0);
            }
        }
        total_payout
    }

    fn add_symbols(&mut self, tag: &str, count: i32) {
        let payout = self.add_symbols_deferred_credit(tag, count);
        self.credit_outside_spin(payout);
    }

    pub fn find_removable_symbol_by_name(&self, name: &str) -> Option<usize> {
        for reel in 0..BOARD_COLS {
            for &i in &self.board.deferred[reel] {
                if self.data.symbols[self.deck[i].type_id as usize].name == name
                    && self.can_remove_symbol(i)
                {
                    return Some(i);
                }
            }
        }
        if self.board.initialized {
            for reel in 0..BOARD_COLS {
                for entry in &self.board.reels[reel] {
                    if let Some(i) = *entry {
                        if self.data.symbols[self.deck[i].type_id as usize].name == name
                            && self.can_remove_symbol(i)
                        {
                            return Some(i);
                        }
                    }
                }
            }
        } else {
            for x in 0..BOARD_COLS {
                for y in 0..BOARD_ROWS {
                    if let Some(i) = self.board.slots[y * BOARD_COLS + x] {
                        if self.data.symbols[self.deck[i].type_id as usize].name == name
                            && self.can_remove_symbol(i)
                        {
                            return Some(i);
                        }
                    }
                }
            }
        }
        (0..self.deck.len()).find(|&i| {
            self.data.symbols[self.deck[i].type_id as usize].name == name
                && self.can_remove_symbol(i)
        })
    }

    pub fn symbol_effective_permanent_bonus(&self, index: usize) -> i32 {
        let sym = &self.deck[index];
        let def = &self.data.symbols[sym.type_id as usize];
        if def.name == "eldritch_beast" {
            sym.bonus
        } else {
            sym.bonus + self.permanent_bonus_for(def)
        }
    }

    pub fn symbol_effective_permanent_multiplier(&self, index: usize) -> f64 {
        let sym = &self.deck[index];
        let def = &self.data.symbols[sym.type_id as usize];
        sym.effective_multiplier() * self.permanent_mult_for(def)
    }

    #[cfg(test)]
    fn add_symbols_silent(&mut self, tag: &str, count: i32) {
        if let Some(type_id) = self.data.symbol_id(tag) {
            let value = self.data.symbols[type_id].base_value;
            for _ in 0..count.max(0) {
                self.deck.push(Symbol::new(type_id, value));
                if self.board.initialized {
                    self.board.add_symbol(self.deck.len() - 1, &mut self.rng.reel());
                }
            }
        }
    }

    fn note_symbol_added(&mut self, type_id: usize, in_spin: bool) -> i32 {
        self.note_symbol_added_with_batch(type_id, in_spin, true)
    }

    fn note_symbol_added_with_batch(&mut self, type_id: usize, in_spin: bool, batch_first: bool) -> i32 {
        let mut coins = 0;
        if !in_spin {
            if batch_first {
                coins += self.items_held.iter().filter(|id| self.data.items[**id].name == "brown_pepper")
                    .map(|id| self.data.items[*id].values[0] as i32).sum::<i32>();
                if let Some(id) = self.data.essence_index.get("brown_pepper_essence").copied().filter(|id| self.essences_held.contains(id)) {
                    coins += self.data.essences[id].values[0] as i32;
                    self.try_destroy_essence(id);
                }
            }
            // These counters advance on player additions, never on a bare
            // spin or on symbols generated by other symbols during a spin.
            for name in ["symbol_bomb_small_essence", "symbol_bomb_big_essence", "symbol_bomb_very_big_essence",
                "symbol_bomb_quantum_essence", "shattered_mirror_essence", "frozen_pizza_essence"] {
                let Some(id) = self.data.essence_index.get(name).copied().filter(|id| self.essences_held.contains(id)) else { continue; };
                let values = self.data.essences[id].values.clone();
                let count = self.essence_saved.entry(id).or_default();
                *count += 1;
                if *count < values[0] as i32 { continue; }
                match name {
                    "symbol_bomb_small_essence"|"symbol_bomb_big_essence"|"symbol_bomb_very_big_essence" => self.removal_tokens += values[1] as i32,
                    "symbol_bomb_quantum_essence" => {
                        if let Some(&item) = self.data.item_index.get("symbol_bomb_quantum") { self.grant_item(item); }
                    }
                    "shattered_mirror_essence" => coins += values[2] as i32,
                    _ => {}
                }
                self.try_destroy_essence(id);
            }
            for (name, group) in [
                ("lunchbox_essence", "food"),
                ("adoption_papers_essence", "animal"),
            ] {
                if !self.has_group(type_id, group) {
                    continue;
                }
                let Some(essence_id) = self
                    .data
                    .essence_index
                    .get(name)
                    .copied()
                    .filter(|id| self.essences_held.contains(id))
                else {
                    continue;
                };
                let threshold = self.data.essences[essence_id]
                    .values
                    .first()
                    .copied()
                    .unwrap_or(7.0) as i32;
                let payout = self.data.essences[essence_id]
                    .values
                    .get(1)
                    .copied()
                    .unwrap_or(0.0) as i32;
                let count = self.essence_saved.entry(essence_id).or_insert(0);
                *count += 1;
                if *count >= threshold.max(1) {
                    self.try_destroy_essence(essence_id);
                    coins += payout;
                }
            }
        }
        coins
    }

    fn credit_outside_spin(&mut self, coins: i32) {
        self.coins += coins;
        if self.boss_fight && coins > 0 {
            self.apply_boss_damage(coins.min(self.boss_hp));
            self.boss_hp = (self.boss_hp - coins).max(0);
            if self.boss_hp == 0 { self.boss_fight = false; self.won = true; self.phase = Phase::Done; }
        }
    }

    fn advance_after_essence(&mut self) {
        self.pending_essence_offers -= 1;
        if self.pending_essence_offers > 0 {
            let offer = self.roll_essence_reward();
            self.phase = Phase::EssenceReward { offer };
        } else {
            self.next_offer_phase(FollowUp::SymbolReward);
        }
    }

    pub fn choose_essence(&mut self, option: usize) {
        let Phase::EssenceReward { offer } = &self.phase else {
            return;
        };
        if let Some(essence_id) = offer.get(option).copied() {
            self.grant_essence(essence_id);
        }
        self.advance_after_essence();
    }

    pub fn skip_essence(&mut self) {
        if matches!(self.phase, Phase::EssenceReward { .. }) {
            self.token_pepper_income("pink_pepper");
            self.spend_pepper_essence("pink_pepper_essence");
            self.advance_after_essence();
        }
    }

    fn rent_reward_rarities(&self) -> [Rarity; 3] {
        match self.rents_paid {
            1..=5 => [Rarity::Uncommon; 3],
            6..=8 => [Rarity::Rare, Rarity::Uncommon, Rarity::Uncommon],
            9 => [Rarity::Rare, Rarity::Rare, Rarity::Uncommon],
            _ => [Rarity::Rare; 3],
        }
    }

    fn spin_rarity_chances(&self) -> (f64, f64, f64) {
        match self.rents_paid {
            0 => (0.0, 0.0, 0.0),
            1 => (0.1, 0.0, 0.0),
            2 => (0.2, 0.01, 0.0),
            3 => (0.25, 0.01, 0.0),
            4 => (0.29, 0.015, 0.005),
            _ => (0.3, 0.015, 0.005),
        }
    }

    /// Pops queued `forced_rarities` entries exactly like
    /// `Pop-up.get_forced_rarities`: at most `count` entries, and the first
    /// entry decides whether the whole batch is "this rarity or better".
    fn take_symbol_forced_rarities(&mut self, count: usize) -> (Vec<Rarity>, bool) {
        let or_better = self
            .symbol_forced_queue
            .first()
            .map(|(_, or_better)| *or_better)
            .unwrap_or(true);
        let take = count.min(self.symbol_forced_queue.len());
        let entries: Vec<Rarity> = self
            .symbol_forced_queue
            .drain(..take)
            .map(|(rarity, _)| rarity)
            .collect();
        (entries, or_better)
    }

    /// Picks one symbol from `rarity`, falling back to lower rarities when the
    /// bucket is empty. Returns false when no bucket has anything left.
    fn pick_offer_symbol(
        &mut self,
        mut rarity: Rarity,
        pools: &mut [Vec<usize>; 4],
        offer: &mut Vec<usize>,
    ) -> bool {
        loop {
            if !pools[rarity as usize].is_empty() {
                break;
            }
            rarity = match rarity {
                Rarity::VeryRare => Rarity::Rare,
                Rarity::Rare => Rarity::Uncommon,
                Rarity::Uncommon => Rarity::Common,
                Rarity::Common => return false,
            };
        }
        let name = match rarity {
            Rarity::Common => "common",
            Rarity::Uncommon => "uncommon",
            Rarity::Rare => "rare",
            Rarity::VeryRare => "very_rare",
        };
        let pool = &mut pools[rarity as usize];
        let pick = self.rng.pick_symbol(name, pool.len());
        offer.push(pool.remove(pick));
        true
    }

    fn roll_symbol_offer_from(
        &mut self,
        mut forced: Vec<Rarity>,
        or_better: bool,
        extra: usize,
    ) -> Vec<usize> {
        self.active_bonus_offer = None;
        self.refresh_symbol_pools();
        let (mut uncommon, mut rare, mut very_rare) = self.spin_rarity_chances();
        let lucky = self.rarity_lucky_factor();
        uncommon *= lucky;
        rare *= lucky;
        very_rare *= lucky;
        let factor = (if self.has_fine_print(23) {
            1.0 / self.fp_value(23, 0).max(1.0)
        } else {
            1.0
        }) * self.spin_rarity_penalty;
        let uncommon = uncommon * factor;
        let rare = rare * factor;
        let very_rare = very_rare * factor;
        let count = 3usize
            .saturating_sub(self.fp_value(30, 0) as usize + self.shattered_mirror_penalty())
            .max(1);
        if !forced.is_empty() {
            self.rng.forced_rarity().shuffle(&mut forced);
        }
        self.active_symbol_forced = forced.iter().map(|&r| (r, or_better)).collect();
        self.active_symbol_extra = extra;
        let total = count + extra;
        let mut offer = Vec::with_capacity(total);
        let mut pools: [Vec<usize>; 4] = [
            self.rarity_pools[0].clone(),
            self.rarity_pools[1].clone(),
            self.rarity_pools[2].clone(),
            self.rarity_pools[3].clone(),
        ];
        for index in 0..total {
            let roll = self.rng.symbol_rarity_roll();
            let mut rarity = if roll < very_rare && !pools[3].is_empty() {
                Rarity::VeryRare
            } else if roll < very_rare + rare && !pools[2].is_empty() {
                Rarity::Rare
            } else if roll < very_rare + rare + uncommon && !pools[1].is_empty() {
                Rarity::Uncommon
            } else {
                Rarity::Common
            };
            if index < forced.len() {
                if or_better {
                    if (forced[index] as usize) > (rarity as usize) {
                        rarity = forced[index];
                    }
                } else {
                    rarity = forced[index];
                }
            }
            if !self.pick_offer_symbol(rarity, &mut pools, &mut offer) {
                break;
            }
        }
        offer.sort_by(|left, right| {
            self.data.symbols[*left]
                .name
                .cmp(&self.data.symbols[*right].name)
        });
        self.note_offered(&offer);
        offer
    }

    fn roll_spin_reward(&mut self) -> Vec<usize> {
        let count = 3usize
            .saturating_sub(self.fp_value(30, 0) as usize + self.shattered_mirror_penalty())
            .max(1);
        let (forced, or_better) = self.take_symbol_forced_rarities(count);
        let extra = std::mem::take(&mut self.pending_extra_symbol_choices);
        self.roll_symbol_offer_from(forced, or_better, extra)
    }

    pub fn choose_spin(&mut self, option: usize) {
        let Phase::SpinReward { offer } = &self.phase else {
            return;
        };
        if let Some(type_id) = offer.get(option).copied() {
            let value = self.data.symbols[type_id].base_value;
            self.deck.push(Symbol::new(type_id, value));
            let index = self.deck.len() - 1;
            self.board.add_symbol(index, &mut self.rng.reel());
            let payout = self.note_symbol_added(type_id, false);
            self.credit_outside_spin(payout);
            if self.data.symbols[type_id].name != "coin" { self.taken_symbols.insert(type_id); self.passed_symbols.remove(&type_id); }
        }
        self.finish_spin_choice();
    }

    pub fn skip_spin(&mut self) {
        if matches!(self.phase, Phase::SpinReward { .. }) {
            self.finish_spin_choice();
            self.token_pepper_income("pink_pepper");
            self.spend_pepper_essence("pink_pepper_essence");
        }
    }

    fn finish_spin_choice(&mut self) {
        self.force_take_symbol = false;
        self.next_offer_phase(FollowUp::Ready);
    }

    /// Routes the next queued bonus offer (item/essence acquisition can queue
    /// guaranteed symbol offers), then falls back to the normal reward flow.
    fn next_offer_phase(&mut self, fallback: FollowUp) {
        if self.won { self.phase = Phase::Done; return; }
        let fallback = self.pending_offer_followup.take().unwrap_or(fallback);
        if self.pending_pepper_items > 0 {
            self.pending_pepper_items -= 1;
            let offer = self.roll_pepper_reward();
            if !offer.is_empty() {
                if fallback != FollowUp::Ready {
                    self.pending_offer_followup = Some(fallback);
                }
                self.phase = Phase::ItemReward { offer };
                return;
            }
        }
        if self.pending_essence_offers > 0 {
            if fallback != FollowUp::Ready {
                self.pending_offer_followup = Some(fallback);
            }
            let offer = self.roll_essence_reward();
            self.phase = Phase::EssenceReward { offer };
            return;
        }
        // The normal post-rent offer keeps its rarity guarantee and comes
        // before Frozen Pizza's extra offers, including after an essence.
        if fallback == FollowUp::SymbolReward {
            self.phase = Phase::SymbolReward { offer:self.roll_symbol_reward() };
            return;
        }
        let allow_bonus_items = fallback != FollowUp::SymbolReward;
        let queued = !self.pending_bonus_symbols.is_empty()
            || self.pending_extra_symbol_offers > 0
            || (allow_bonus_items && self.pending_bonus_items > 0);
        if queued && fallback != FollowUp::Ready { self.pending_offer_followup = Some(fallback); }
        if let Some(bonus) = self.pending_bonus_symbols.pop() {
            let offer = match bonus { BonusOffer::Any => self.roll_spin_reward(), BonusOffer::Rarity(rarity) => self.roll_bonus_symbol_offer(rarity), BonusOffer::Group(group) => self.roll_restricted_offer(Some(group)), BonusOffer::Passed => self.roll_restricted_offer(None) };
            self.active_bonus_offer = Some(bonus);
            self.phase = Phase::SpinReward { offer };
            return;
        }
        if self.pending_extra_symbol_offers > 0 {
            self.pending_extra_symbol_offers -= 1;
            let offer = self.roll_spin_reward();
            self.phase = Phase::SpinReward { offer };
            return;
        }
        if allow_bonus_items && self.pending_bonus_items > 0 {
            self.pending_bonus_items -= 1;
            let offer = self.roll_item_reward();
            self.phase = Phase::ItemReward { offer };
            return;
        }
        self.phase = match fallback {
            FollowUp::Ready => Phase::Ready,
            FollowUp::ItemReward => Phase::ItemReward {
                offer: self.roll_item_reward(),
            },
            FollowUp::SymbolReward => Phase::SymbolReward {
                offer: self.roll_symbol_reward(),
            },
        };
        if self.phase == Phase::Ready { self.activate_pending_fine_prints(); }
    }

    fn roll_bonus_symbol_offer(&mut self, rarity: Rarity) -> Vec<usize> {
        self.active_bonus_offer = Some(BonusOffer::Rarity(rarity));
        self.active_symbol_forced.clear();
        self.active_symbol_extra = 0;
        self.refresh_symbol_pools();
        let count = 3usize
            .saturating_sub(self.fp_value(30, 0) as usize + self.shattered_mirror_penalty())
            .max(1);
        let mut forced = vec![rarity; count];
        self.rng.forced_rarity().shuffle(&mut forced);
        let mut pools: [Vec<usize>; 4] = [
            self.rarity_pools[0].clone(),
            self.rarity_pools[1].clone(),
            self.rarity_pools[2].clone(),
            self.rarity_pools[3].clone(),
        ];
        let mut offer = Vec::with_capacity(count);
        for &target_rarity in &forced {
            let _ = self.rng.symbol_rarity_roll();
            if !self.pick_offer_symbol(target_rarity, &mut pools, &mut offer) {
                break;
            }
        }
        if offer.is_empty() {
            return self.roll_spin_reward();
        }
        offer.sort_by(|left, right| {
            self.data.symbols[*left]
                .name
                .cmp(&self.data.symbols[*right].name)
        });
        self.note_offered(&offer);
        offer
    }

    fn note_offered(&mut self, offer: &[usize]) {
        for &id in offer { if !self.taken_symbols.contains(&id) { self.passed_symbols.insert(id); } }
    }

    fn roll_restricted_offer(&mut self, group: Option<&str>) -> Vec<usize> {
        self.active_symbol_forced.clear(); self.active_symbol_extra = 0;
        self.refresh_symbol_pools();
        let mut pools: [Vec<usize>; 4] = std::array::from_fn(|i| self.rarity_pools[i].iter().copied().filter(|&id| match group {
            Some(g) => self.has_group(id, g), None => self.passed_symbols.contains(&id)
        }).collect());
        let (mut uncommon, mut rare, mut very_rare) = self.spin_rarity_chances();
        let factor = self.rarity_lucky_factor() * self.spin_rarity_penalty * if self.has_fine_print(23) { 1.0 / self.fp_value(23, 0).max(1.0) } else { 1.0 };
        uncommon *= factor; rare *= factor; very_rare *= factor;
        let count = 3usize.saturating_sub(self.fp_value(30, 0) as usize + self.shattered_mirror_penalty()).max(1);
        let mut offer = Vec::with_capacity(count);
        for _ in 0..count {
            let roll = self.rng.symbol_rarity_roll();
            let rarity = if roll < very_rare && !pools[3].is_empty() { Rarity::VeryRare }
                else if roll < very_rare + rare && !pools[2].is_empty() { Rarity::Rare }
                else if roll < very_rare + rare + uncommon && !pools[1].is_empty() { Rarity::Uncommon }
                else { Rarity::Common };
            if !self.pick_offer_symbol(rarity, &mut pools, &mut offer) {
                if let Some(coin) = self.data.symbol_id("coin") { offer.push(coin); }
            }
        }
        offer.sort_by(|a, b| self.data.symbols[*a].name.cmp(&self.data.symbols[*b].name));
        self.note_offered(&offer); offer
    }

    /// 碎镜（每份）会让符号奖励少一个选项。真机的普通旋后奖励和交租奖励
    /// 都会扣，所以两个入口共用这个计数。
    fn shattered_mirror_penalty(&self) -> usize {
        let items: usize = self.items_held
            .iter()
            .filter(|item_id| self.data.items[**item_id].name == "shattered_mirror")
            .map(|item_id| {
                self.data.items[*item_id]
                    .values
                    .get(2)
                    .copied()
                    .unwrap_or(1.0) as usize
            })
            .sum();
        let essences: usize = self.essences_held.iter().filter(|id| self.data.essences[**id].name == "shattered_mirror_essence")
            .map(|id| self.data.essences[*id].values[1] as usize).sum();
        items + essences
    }

    fn roll_symbol_reward(&mut self) -> Vec<usize> {
        let rarities = self.rent_reward_rarities();
        let count = 3usize
            .saturating_sub(self.fp_value(30, 0) as usize + self.shattered_mirror_penalty())
            .max(1);
        let extra = std::mem::take(&mut self.pending_extra_symbol_choices);
        // Match `Pop-up.0.gd:2892,2911-2916`: pop up to 3 queued forced rarities,
        // then append from the start of `rent_rarity_arr[..count]` up to length 3.
        let (mut forced, or_better) = self.take_symbol_forced_rarities(3);
        for &r in rarities.iter().take(count) {
            if forced.len() <= 2 {
                forced.push(r);
            } else {
                break;
            }
        }
        self.roll_symbol_offer_from(forced, or_better, extra)
    }

    fn roll_pepper_reward(&mut self) -> Vec<usize> {
        self.active_item_peppers = true;
        self.data
            .items
            .iter()
            .enumerate()
            .filter(|(_, def)| def.groups.iter().any(|g| g == "pepper"))
            .map(|(id, _)| id)
            .collect()
    }

    fn roll_item_reward(&mut self) -> Vec<usize> {
        self.active_item_peppers = false;
        // `Main.1.gd:2063-2068`: Fine Print 23 only divides `rarity_bonuses["symbols"]`,
        // never `rarity_bonuses["items"]`.
        let (uncommon, rare, very_rare) = match self.rents_paid {
            0 | 1 => (0.0, 0.0, 0.0),
            2 => (0.1, 0.0, 0.0),
            3 => (0.2, 0.025, 0.0),
            4 => (0.25, 0.025, 0.0),
            5 => (0.3, 0.0375, 0.0125),
            _ => (0.375, 0.05, 0.015),
        };
        let mut domains: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (index, rarity) in [
            Rarity::Common,
            Rarity::Uncommon,
            Rarity::Rare,
            Rarity::VeryRare,
        ]
        .iter()
        .enumerate()
        {
            let mut domain = self.item_pools[index].clone();
            domain.sort_by(|left, right| {
                self.data.items[*left]
                    .name
                    .cmp(&self.data.items[*right].name)
            });
            domains.insert(
                match rarity {
                    Rarity::Common => "common",
                    Rarity::Uncommon => "uncommon",
                    Rarity::Rare => "rare",
                    Rarity::VeryRare => "very_rare",
                }
                .to_string(),
                domain,
            );
        }
        self.rng.begin_item_pick(self.rents_paid, &domains);
        let mut offer = Vec::with_capacity(3);
        for _ in 0..3 {
            let roll = self.rng.item_rarity_roll(self.rents_paid);
            let rarity = if roll < very_rare {
                Rarity::VeryRare
            } else if roll < very_rare + rare {
                Rarity::Rare
            } else if roll < very_rare + rare + uncommon {
                Rarity::Uncommon
            } else {
                Rarity::Common
            };
            let filtered: Vec<usize> = self.item_pools[rarity as usize]
                .iter()
                .copied()
                .filter(|item| {
                    !self.items_held.contains(item)
                        && !self.disabled_items.contains(item)
                        && !self.is_recently_destroyed(&self.data.items[*item].name)
                })
                .collect();
            let name = match rarity {
                Rarity::Common => "common",
                Rarity::Uncommon => "uncommon",
                Rarity::Rare => "rare",
                Rarity::VeryRare => "very_rare",
            };
            if let Some(pick) = self.rng.pick_item(name, &filtered) {
                offer.push(pick);
            }
        }
        if let Some((min, wanted)) = self.item_offer_floor.take() {
            let min_index = min as usize;
            let qualifies = |data: &GameData, id: usize| {
                Rarity::parse(&data.items[id].rarity)
                    .map(|rarity| rarity as usize >= min_index)
                    .unwrap_or(false)
            };
            let mut forced = offer
                .iter()
                .filter(|id| qualifies(self.data, **id))
                .count();
            if forced < wanted {
                let mut candidates: Vec<usize> = (min_index..4)
                    .flat_map(|rarity| self.item_pools[rarity].clone())
                    .filter(|item| {
                        !self.items_held.contains(item)
                            && !self.disabled_items.contains(item)
                            && !self.is_recently_destroyed(&self.data.items[*item].name)
                            && !offer.contains(item)
                    })
                    .collect();
                for slot in offer.iter_mut() {
                    if forced >= wanted || candidates.is_empty() {
                        break;
                    }
                    if qualifies(self.data, *slot) {
                        continue;
                    }
                    let pick = self.rng.range(0, candidates.len());
                    *slot = candidates.swap_remove(pick);
                    forced += 1;
                }
            }
        }
        offer.sort_by(|left, right| {
            self.data.items[*left]
                .name
                .cmp(&self.data.items[*right].name)
        });
        offer
    }

    pub fn choose_symbol(&mut self, option: usize) {
        let Phase::SymbolReward { offer } = &self.phase else {
            return;
        };
        if let Some(type_id) = offer.get(option).copied() {
            let value = self.data.symbols[type_id].base_value;
            self.deck.push(Symbol::new(type_id, value));
            let index = self.deck.len() - 1;
            self.board.add_symbol(index, &mut self.rng.reel());
            let payout = self.note_symbol_added(type_id, false);
            self.credit_outside_spin(payout);
            if self.data.symbols[type_id].name != "coin" { self.taken_symbols.insert(type_id); self.passed_symbols.remove(&type_id); }
        }
        self.finish_symbol_choice();
    }

    pub fn skip_symbol(&mut self) {
        if matches!(self.phase, Phase::SymbolReward { .. }) {
            self.token_pepper_income("pink_pepper");
            self.spend_pepper_essence("pink_pepper_essence");
            self.finish_symbol_choice();
        }
    }

    fn finish_symbol_choice(&mut self) {
        self.next_offer_phase(FollowUp::ItemReward);
    }

    /// Advances a pending reward without granting anything. The real game can
    /// swallow a click when its animation timer has not finished; replaying
    /// that action must not add a symbol or fire skip-pepper effects.
    pub fn swallow_reward(&mut self) {
        match self.phase.clone() {
            Phase::SpinReward { .. } => self.finish_spin_choice(),
            Phase::SymbolReward { .. } => self.finish_symbol_choice(),
            Phase::ItemReward { .. } => self.next_offer_phase(FollowUp::Ready),
            Phase::EssenceReward { .. } => self.advance_after_essence(),
            _ => {}
        }
    }

    /// Explicit curriculum hook, never called by normal play or evaluation.
    /// Reuses acquisition effects without pretending the actor chose a card.
    pub fn grant_training_card(&mut self, kind: &str, name: &str, count: usize) -> Result<(), String> {
        if !matches!(self.phase, Phase::Ready) || self.done() {
            return Err("Training grants require a live pre-spin state".into());
        }
        if count == 0 || count > 10 || (kind == "essence" && count != 1) || name == "empty" {
            return Err("Invalid training grant count or empty symbol".into());
        }
        let id = match kind {
            "symbol" => self.data.symbol_index.get(name).copied(),
            "item" => self.data.item_index.get(name).copied(),
            "essence" => self.data.essence_index.get(name).copied(),
            _ => None,
        }.ok_or_else(|| format!("Unknown training card {kind}/{name}"))?;
        for _ in 0..count {
            match kind {
                "symbol" => {
                    self.add_symbols(name, 1);
                    if name != "coin" { self.taken_symbols.insert(id); self.passed_symbols.remove(&id); }
                }
                "item" => self.grant_item(id),
                "essence" => self.grant_essence(id),
                _ => unreachable!(),
            }
        }
        self.next_offer_phase(FollowUp::Ready);
        Ok(())
    }

    fn grant_item(&mut self, item_id: usize) {
        // Items stay in the inventory.  Godot only fires the one-shot effects
        // (barrel of dwarves, lunchbox, symbol bombs, ...) when the player
        // destroys the item, so they must not be cashed in on pickup.
        if self.disabled_items.contains(&item_id) { self.disabled_items.push(item_id); } else { self.items_held.push(item_id); }
    }

    /// Destroys an item the way the player's "use item" button does.
    pub fn use_item(&mut self, item_id: usize) -> bool {
        if !self.can_use_managed_item(item_id) { return false; }
        if self.data.items[item_id].name == "comfy_pillow" {
            self.use_comfy_pillow(false);
            return true;
        }
        let position = self.items_held.iter().position(|id| *id == item_id).unwrap();
        let def = &self.data.items[item_id]; let name = def.name.clone(); let values = def.values.clone();
        let needed = values.first().copied().unwrap_or(0.0).max(0.0) as usize;
        match name.as_str() {
            "coffee" => { self.spins_left += 1; self.rent_pending = false; }
            "devils_deal" => {
                self.add_symbols("dud", needed as i32);
                self.rent_pending = false;
                self.pay_rent_waived();
            }
            "barrel_o_dwarves" => self.add_symbols("dwarf", needed as i32),
            "goldilocks" => self.add_symbols("bear", needed as i32),
            "lunchbox" | "adoption_papers" => { let group = if name == "lunchbox" { "food" } else { "animal" }; for _ in 0..needed { self.pending_bonus_symbols.push(BonusOffer::Group(group)); } }
            "booster_pack" => {
                for _ in 0..values.get(2).copied().unwrap_or(1.0) as usize { self.pending_bonus_symbols.push(BonusOffer::Rarity(Rarity::Rare)); }
                for _ in 0..values.get(1).copied().unwrap_or(3.0) as usize { self.pending_bonus_symbols.push(BonusOffer::Rarity(Rarity::Uncommon)); }
                for _ in 0..needed { self.pending_bonus_symbols.push(BonusOffer::Rarity(Rarity::Common)); }
            }
            "symbol_bomb_small" | "symbol_bomb_big" | "symbol_bomb_very_big" => for _ in 0..needed { self.pending_bonus_symbols.push(BonusOffer::Any); },
            "symbol_bomb_quantum" => for _ in 0..needed { self.pending_bonus_symbols.push(BonusOffer::Passed); },
            "piggy_bank" | "swear_jar" => {
                let saved = self.item_saved.get(&item_id).copied().unwrap_or(0);
                let payout = ((saved as f64 * values.get(1).copied().unwrap_or(0.0)).round() as i32).max(0);
                self.coins += payout;
                if self.boss_fight {
                    self.apply_boss_damage(payout.min(self.boss_hp));
                    self.boss_hp = (self.boss_hp - payout).max(0);
                    if self.boss_hp == 0 { self.boss_fight = false; self.won = true; self.phase = Phase::Done; }
                }
            }
            "treasure_map" => { self.add_symbols("key", 1); self.add_symbols("treasure_chest", 1); }
            "blue_suits" => { self.add_symbols("clubs", 1); self.add_symbols("spades", 1); }
            "red_suits" => { self.add_symbols("hearts", 1); self.add_symbols("diamonds", 1); }
            _ => unreachable!(),
        }
        self.items_held.remove(position);
        if !self.items_held.contains(&item_id) {
            self.item_saved.remove(&item_id);
            self.item_ages.remove(&item_id);
            self.note_item_destroyed_by_name(&name);
        }
        if !self.pending_bonus_symbols.is_empty() { self.next_offer_phase(FollowUp::Ready); }
        if self.phase == Phase::Ready { self.activate_pending_fine_prints(); }
        true
    }

    pub fn choose_item(&mut self, option: usize) {
        let Phase::ItemReward { offer } = &self.phase else {
            return;
        };
        if let Some(item_id) = offer.get(option).copied() {
            self.grant_item(item_id);
        }
        self.activate_pending_fine_prints();
        self.next_offer_phase(FollowUp::Ready);
        self.zero_balance_gift();
    }

    pub fn skip_item(&mut self) {
        if matches!(self.phase, Phase::ItemReward { .. }) {
            self.token_pepper_income("pink_pepper");
            self.spend_pepper_essence("pink_pepper_essence");
            if let Some(id) = self.data.essence_index.get("bag_of_holding_essence").copied().filter(|id| self.essences_held.contains(id)) {
                self.pending_bonus_items += self.data.essences[id].values[0] as i32;
                self.try_destroy_essence(id);
            }
            self.activate_pending_fine_prints();
            self.next_offer_phase(FollowUp::Ready);
            self.zero_balance_gift();
        }
    }

    /// 真机（`game/Pop-up.tscn` 的 `add_item` 分支）在交租后的「选物品」
    /// 奖励链发完、且总余额恰好是 0 时，补 1 枚金币——下一次旋转要先花
    /// 1 块钱。房东战另补 1 点伤害（HP Sum → landlord.take_damage）。
    /// 只在物品链的最后一件处理完时判定；吞掉的点击不触发（真机同）。
    fn zero_balance_gift(&mut self) {
        if !matches!(self.phase, Phase::Ready) || self.coins != 0 {
            return;
        }
        self.coins += 1;
        if self.boss_fight {
            self.apply_boss_damage(1.min(self.boss_hp));
            self.boss_hp = (self.boss_hp - 1).max(0);
            if self.boss_hp == 0 {
                self.boss_fight = false;
                self.won = true;
                self.phase = Phase::Done;
            }
        }
    }

    pub fn reroll_cost(&self) -> i32 {
        1 + self.fp_value(24, 0) as i32
    }

    pub fn removal_cost(&self) -> i32 {
        1 + self.fp_value(25, 0) as i32
    }

    pub fn can_reroll(&self) -> bool {
        matches!(self.phase, Phase::SpinReward { .. } | Phase::SymbolReward { .. })
            && self.reroll_tokens >= self.reroll_cost()
    }

    pub fn reroll_reward(&mut self) {
        let cost = self.reroll_cost();
        if !self.can_reroll() {
            return;
        }
        // Re-rolling is another draw from the same offer, including its
        // rarity guarantee, restricted group and credit-card width.
        // `Pop-up.0.gd:3067-3072, 3586-3591` drops `"or_better"` on `reroll_pay`
        // and does not re-run `post_rent_symbol_choice`.
        let offer = match self.phase {
            Phase::SpinReward { .. } => match self.active_bonus_offer {
                Some(BonusOffer::Rarity(r)) => self.roll_bonus_symbol_offer(r),
                Some(BonusOffer::Group(g)) => self.roll_restricted_offer(Some(g)),
                Some(BonusOffer::Passed) => self.roll_restricted_offer(None),
                _ => {
                    let forced: Vec<Rarity> =
                        self.active_symbol_forced.iter().map(|&(r, _)| r).collect();
                    let extra = self.active_symbol_extra;
                    self.roll_symbol_offer_from(forced, false, extra)
                }
            },
            Phase::SymbolReward { .. } => {
                let forced: Vec<Rarity> =
                    self.active_symbol_forced.iter().map(|&(r, _)| r).collect();
                let extra = self.active_symbol_extra;
                self.roll_symbol_offer_from(forced, false, extra)
            }
            _ => return,
        };
        self.reroll_tokens -= cost;
        self.token_pepper_income("lime_pepper");
        self.spend_pepper_essence("lime_pepper_essence");
        if matches!(self.phase, Phase::SpinReward { .. }) {
            self.phase = Phase::SpinReward { offer };
        } else if matches!(self.phase, Phase::SymbolReward { .. }) {
            self.phase = Phase::SymbolReward { offer };
        }
    }

    fn token_pepper_income(&mut self, item_name: &str) {
        let mut total = 0;
        for id in &self.items_held {
            let def = &self.data.items[*id];
            if def.name == item_name {
                total += def.values.first().copied().unwrap_or(0.0) as i32;
            }
        }
        if total > 0 {
            self.credit_outside_spin(total);
        }
    }

    fn spend_pepper_essence(&mut self, essence_name: &str) {
        if let Some(essence_id) = self
            .data
            .essence_index
            .get(essence_name)
            .copied()
            .filter(|id| self.essences_held.contains(id))
        {
            let payout = self.data.essences[essence_id]
                .values
                .first()
                .copied()
                .unwrap_or(0.0) as i32;
            self.try_destroy_essence(essence_id);
            self.credit_outside_spin(payout);
        }
    }

    pub fn can_remove_symbol(&self, deck_index: usize) -> bool {
        let Some(symbol) = self.deck.get(deck_index) else {
            return false;
        };
        let def = &self.data.symbols[symbol.type_id as usize];
        if def.name == "dud" {
            return false;
        }
        if def.name == "coin" && self.has_fine_print(20) {
            return false;
        }
        if def.name == "egg" && self.has_fine_print(21) {
            return false;
        }
        if def.groups.iter().any(|group| group == "void") && self.fp_affects(36, &def.name) {
            return false;
        }
        true
    }

    pub fn remove_symbol(&mut self, deck_index: usize) {
        let cost = self.removal_cost();
        if self.removal_tokens < cost || !self.can_remove_symbol(deck_index) {
            return;
        }
        self.removal_tokens -= cost;
        self.token_pepper_income("gray_pepper");
        self.spend_pepper_essence("gray_pepper_essence");
        let id = self.deck[deck_index].type_id;
        self.removed_history.push(id);
        let payout = self.removal_payout(id as usize);
        self.credit_outside_spin(payout);
        self.board.remove_deck_indices(&[deck_index]);
        self.deck.remove(deck_index);
        if self.data.symbols[id as usize].name == "oyster" { self.add_symbols("pearl",1); }
        self.refresh_symbol_pools();
        if self.phase == Phase::Ready { self.activate_pending_fine_prints(); }
    }
}

include!("catalog_effects.rs");

#[cfg(test)]
#[path = "catalog_regression.rs"]
mod catalog_regression;

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> GameData {
        GameData::load(crate::default_data_dir()).expect("game data should load")
    }

    fn legacy_pre_spin_observation(state: &RunState<'_>, type_id: usize) -> serde_json::Value {
        let def = &state.data.symbols[type_id];
        let rules = state.pre_spin_consumer_rules();
        let consumers: Vec<_> = rules.iter().filter(|(target, _, _, _)| {
            if *target == "suit" { def.groups.iter().any(|group| group == "suit") }
            else { def.name == *target }
        }).collect();
        serde_json::json!({"removed": !consumers.is_empty(),
            "cash_per_symbol": consumers.iter().map(|(_, payout, _, _)| *payout).sum::<i32>(),
            "consumer_count": consumers.len(),
            "stored_as_egg": def.name == "egg" && state.has_item("egg_carton") && !state.has_fine_print(21),
            "stored_as_goldfish": def.name == "goldfish" && state.has_item("fish_bowl")})
    }

    #[test]
    fn batched_pre_spin_observations_match_legacy_without_rng_changes() {
        let data = data();
        let mut state = RunState::new(&data, 1234567);
        let ids: Vec<_> = (0..data.symbols.len()).collect();
        let rng_states = |state: &mut RunState<'_>| [state.rng.reel().state_pair(),
            state.rng.reel_shuffle().state_pair(), state.rng.effect().state_pair(),
            state.rng.effect_shuffle().state_pair(), state.rng.oil_can().state_pair(),
            state.rng.fineprint().state_pair(), state.rng.forced_rarity().state_pair()];
        for setup in 0..4 {
            if setup == 1 {
                for name in ["coin_on_a_string", "coin_on_a_string", "flush", "egg_carton", "fish_bowl", "lint_roller"] {
                    state.items_held.push(data.item_index[name]);
                }
                for name in ["coin_on_a_string_essence", "flush_essence", "flush_essence", "egg_carton_essence",
                    "fish_bowl_essence", "lint_roller_essence", "barrel_o_dwarves_essence"] {
                    state.essences_held.push(data.essence_index[name]);
                }
            } else if setup == 2 {
                state.fine_prints.extend([20, 21]);
            } else if setup == 3 {
                state.disabled_items = std::mem::take(&mut state.items_held);
                state.disabled_essences = std::mem::take(&mut state.essences_held);
            }
            let before = rng_states(&mut state);
            let expected: Vec<_> = ids.iter().map(|&id| legacy_pre_spin_observation(&state, id)).collect();
            assert_eq!(state.pre_spin_symbol_observations(&ids), expected);
            for (&id, expected) in ids.iter().zip(&expected) {
                assert_eq!(&state.pre_spin_symbol_observation(id), expected);
            }
            assert!(state.pre_spin_symbol_observations(&[]).is_empty());
            assert_eq!(rng_states(&mut state), before);
        }
    }

    #[test]
    #[ignore = "manual microbenchmark; timing is informational only"]
    fn benchmark_batched_pre_spin_observations() {
        let data = data();
        let mut state = RunState::new(&data, 1234567);
        state.items_held.extend(0..data.items.len());
        state.essences_held.extend(0..data.essences.len());
        for count in [3usize, 30, data.symbols.len()] {
            let ids: Vec<_> = (0..count).map(|id| id % data.symbols.len()).collect();
            let repetitions = 2000;
            let started = std::time::Instant::now();
            for _ in 0..repetitions {
                let values: Vec<_> = ids.iter().map(|&id| legacy_pre_spin_observation(&state, id)).collect();
                std::hint::black_box(values);
            }
            let old = started.elapsed();
            let started = std::time::Instant::now();
            for _ in 0..repetitions { std::hint::black_box(state.pre_spin_symbol_observations(&ids)); }
            let new = started.elapsed();
            eprintln!("pre-spin observations: candidates={count}, repetitions={repetitions}, legacy_ms={:.3}, shared_ms={:.3}, speedup={:.3}",
                old.as_secs_f64() * 1000.0, new.as_secs_f64() * 1000.0, old.as_secs_f64() / new.as_secs_f64());
        }
    }

    #[test]
    fn seed_text_matches_godot_first_board() {
        let data = data();
        let mut state = RunState::new_with_seed_text(&data, "B2AG00000000");
        state.spin();
        let names: Vec<&str> = state
            .board
            .slots
            .iter()
            .map(|slot| {
                slot.map(|index| data.symbols[state.deck[index].type_id as usize].name.as_str())
                    .unwrap_or("empty")
            })
            .collect();
        assert_eq!(
            names,
            vec![
                "dud", "coin", "empty", "dud", "empty",
                "empty", "flower", "empty", "empty", "empty",
                "empty", "pearl", "empty", "empty", "empty",
                "empty", "cherry", "empty", "dud", "cat",
            ]
        );
    }

    #[test]
    fn seed_text_matches_godot_first_boards_for_twenty_seeds() {
        let data = data();
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../alignment/fixtures/first_boards.json");
        let fixtures: serde_json::Map<String, serde_json::Value> = serde_json::from_str(
            &std::fs::read_to_string(&path).expect("first board fixture"),
        )
        .expect("valid fixture json");
        for (seed, expected) in fixtures {
            let mut state = RunState::new_with_seed_text(&data, &seed);
            state.spin();
            let names: Vec<&str> = state
                .board
                .slots
                .iter()
                .map(|slot| {
                    slot.map(|index| {
                        data.symbols[state.deck[index].type_id as usize].name.as_str()
                    })
                    .unwrap_or("empty")
                })
                .collect();
            let expected: Vec<&str> = expected
                .as_array()
                .expect("board array")
                .iter()
                .map(|value| value.as_str().expect("board name"))
                .collect();
            assert_eq!(names, expected, "seed {seed}");
        }
    }

    #[test]
    fn seed_text_matches_godot_first_three_spins() {
        let data = data();
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../alignment/fixtures/first_three_spins.json");
        let fixtures: serde_json::Map<String, serde_json::Value> = serde_json::from_str(
            &std::fs::read_to_string(&path).expect("first three spins fixture"),
        )
        .expect("valid fixture json");
        for (seed, spins) in fixtures {
            let mut state = RunState::new_with_seed_text(&data, &seed);
            for expected in spins.as_array().expect("spin array") {
                state.spin();
                let board: Vec<&str> = state
                    .board
                    .slots
                    .iter()
                    .map(|slot| {
                        slot.map(|index| {
                            data.symbols[state.deck[index].type_id as usize].name.as_str()
                        })
                        .unwrap_or("empty")
                    })
                    .collect();
                let expected_board: Vec<&str> = expected["board"]
                    .as_array()
                    .expect("board")
                    .iter()
                    .map(|value| value.as_str().expect("name"))
                    .collect();
                assert_eq!(board, expected_board, "seed {seed} spin {}", expected["spin"]);
                let Phase::SpinReward { offer } = &state.phase else {
                    panic!("seed {seed}: expected spin reward");
                };
                let mut offers: Vec<&str> = offer
                    .iter()
                    .map(|index| data.symbols[*index].name.as_str())
                    .collect();
                offers.sort();
                let mut expected_offers: Vec<&str> = expected["offers"]
                    .as_array()
                    .expect("offers")
                    .iter()
                    .map(|value| value.as_str().expect("offer"))
                    .collect();
                expected_offers.sort();
                assert_eq!(offers, expected_offers, "seed {seed} spin {}", expected["spin"]);
                if let Some(chosen) = expected["chosen"].as_str() {
                    let option = offer
                        .iter()
                        .position(|index| data.symbols[*index].name == chosen)
                        .unwrap_or_else(|| panic!("seed {seed}: chosen {chosen} missing"));
                    state.choose_spin(option);
                }
            }
        }
    }

    #[test]
    fn seed_text_matches_godot_first_five_spins_and_item_offer() {
        let data = data();
        let spins_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../alignment/fixtures/first_five_spins.json");
        let items_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../alignment/fixtures/first_item_offers.json");
        let spins_fixture: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(&spins_path).expect("five spins"))
                .expect("valid five spins");
        let items_fixture: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(&items_path).expect("item offers"))
                .expect("valid item offers");
        for (seed, spins) in spins_fixture {
            let mut state = RunState::new_with_seed_text(&data, &seed);
            for expected in spins.as_array().expect("spin array") {
                state.spin();
                let board: Vec<&str> = state
                    .board
                    .slots
                    .iter()
                    .map(|slot| {
                        slot.map(|index| {
                            data.symbols[state.deck[index].type_id as usize].name.as_str()
                        })
                        .unwrap_or("empty")
                    })
                    .collect();
                let expected_board: Vec<&str> = expected["board"]
                    .as_array()
                    .expect("board")
                    .iter()
                    .map(|value| value.as_str().expect("name"))
                    .collect();
                assert_eq!(board, expected_board, "seed {seed} spin {}", expected["spin"]);
                let (offer, is_spin) = match &state.phase {
                    Phase::SpinReward { offer } => (offer.clone(), true),
                    Phase::SymbolReward { offer } => (offer.clone(), false),
                    other => panic!("seed {seed}: unexpected phase {other:?}"),
                };
                let mut offers: Vec<&str> = offer
                    .iter()
                    .map(|index| data.symbols[*index].name.as_str())
                    .collect();
                offers.sort();
                let mut expected_offers: Vec<&str> = expected["offers"]
                    .as_array()
                    .expect("offers")
                    .iter()
                    .map(|value| value.as_str().expect("offer"))
                    .collect();
                expected_offers.sort();
                assert_eq!(offers, expected_offers, "seed {seed} spin {}", expected["spin"]);
                if let Some(chosen) = expected["chosen"].as_str() {
                    let option = offer
                        .iter()
                        .position(|index| data.symbols[*index].name == chosen)
                        .unwrap_or_else(|| panic!("seed {seed}: chosen {chosen} missing"));
                    if is_spin {
                        state.choose_spin(option);
                    } else {
                        state.choose_symbol(option);
                    }
                }
            }
            let Phase::ItemReward { offer } = &state.phase else {
                panic!("seed {seed}: expected item reward");
            };
            let mut items: Vec<&str> = offer
                .iter()
                .map(|index| data.items[*index].name.as_str())
                .collect();
            items.sort();
            let mut expected_items: Vec<&str> = items_fixture[&seed]
                .as_array()
                .expect("item offers")
                .iter()
                .map(|value| value.as_str().expect("item"))
                .collect();
            expected_items.sort();
            assert_eq!(items, expected_items, "seed {seed} item offer");
        }
    }

    #[test]
    fn seed_text_matches_godot_first_offers_for_twenty_seeds() {
        let data = data();
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../alignment/fixtures/first_offers.json");
        let fixtures: serde_json::Map<String, serde_json::Value> = serde_json::from_str(
            &std::fs::read_to_string(&path).expect("first offer fixture"),
        )
        .expect("valid fixture json");
        for (seed, expected) in fixtures {
            let mut state = RunState::new_with_seed_text(&data, &seed);
            state.spin();
            let Phase::SpinReward { offer } = &state.phase else {
                panic!("seed {seed}: expected spin reward");
            };
            let names: Vec<&str> = offer
                .iter()
                .map(|index| data.symbols[*index].name.as_str())
                .collect();
            let expected: Vec<&str> = expected
                .as_array()
                .expect("offer array")
                .iter()
                .map(|value| value.as_str().expect("offer name"))
                .collect();
            assert_eq!(names, expected, "seed {seed}");
        }
    }

    #[test]
    fn recycling_item_banks_a_reroll_token_each_spin() {
        let data = data();
        let mut state = RunState::new(&data, 60);
        state.items_held.push(data.item_index["recycling"]);
        state.resolve_spin_effects();
        assert_eq!(state.reroll_tokens, 1);
        state.resolve_spin_effects();
        assert_eq!(state.reroll_tokens, 2);
    }

    #[test]
    fn ancient_lizard_blade_pays_less_for_duplicate_stacks() {
        let data = data();
        let mut state = RunState::new(&data, 61);
        let coin = data.symbol_id("coin").expect("coin");
        let rabbit = data.symbol_id("rabbit").expect("rabbit");
        state.deck.clear();
        for _ in 0..2 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
            state.deck.push(Symbol::new(rabbit, data.symbols[rabbit].base_value));
        }
        for slot in 0..4 {
            state.board.slots[slot] = Some(slot);
        }
        state.items_held.push(data.item_index["ancient_lizard_blade"]);
        assert_eq!(state.resolve_spin_effects(), 11);
    }

    #[test]
    fn ancient_lizard_blade_essence_pays_flat_until_duplicates_pile_up() {
        let data = data();
        let mut state = RunState::new(&data, 62);
        let coin = data.symbol_id("coin").expect("coin");
        let rabbit = data.symbol_id("rabbit").expect("rabbit");
        state.deck.clear();
        for _ in 0..2 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
            state.deck.push(Symbol::new(rabbit, data.symbols[rabbit].base_value));
        }
        for slot in 0..4 {
            state.board.slots[slot] = Some(slot);
        }
        state
            .essences_held
            .push(data.essence_index["ancient_lizard_blade_essence"]);
        assert_eq!(state.resolve_spin_effects(), 28);
        assert!(!state.has_essence("ancient_lizard_blade_essence"));
    }

    #[test]
    fn tax_evasion_item_covers_negative_symbols_every_spin() {
        let data = data();
        let mut state = RunState::new(&data, 63);
        let magpie = data.symbol_id("magpie").expect("magpie");
        state.deck.clear();
        state.deck.push(Symbol::new(magpie, data.symbols[magpie].base_value));
        state.board.slots[0] = Some(0);
        state.items_held.push(data.item_index["tax_evasion"]);
        assert_eq!(state.resolve_spin_effects(), 0);
    }

    #[test]
    fn copycat_turns_cats_into_wildcards() {
        let data = data();
        let mut state = RunState::new(&data, 64);
        let diamond = data.symbol_id("diamond").expect("diamond");
        let cat = data.symbol_id("cat").expect("cat");
        state.deck.clear();
        state.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
        state.deck.push(Symbol::new(cat, data.symbols[cat].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.items_held.push(data.item_index["copycat"]);
        // Diamond in the `eachother` group counts itself out: 5. The
        // wildcard cat copies that 5.
        assert_eq!(state.resolve_spin_effects(), 10);
    }

    #[test]
    fn chicken_coop_buffs_chickenstuff_each_spin() {
        let data = data();
        let mut state = RunState::new(&data, 65);
        let chicken = data.symbol_id("chicken").expect("chicken");
        state.deck.clear();
        state.deck.push(Symbol::new(chicken, data.symbols[chicken].base_value));
        state.board.slots[0] = Some(0);
        state.items_held.push(data.item_index["chicken_coop"]);
        assert_eq!(state.resolve_spin_effects(), 4);
    }

    #[test]
    fn boss_fight_ends_when_damage_reaches_zero() {
        let data = data();
        let mut state = RunState::new(&data, 9);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..5 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state.rents_paid = 12;
        state.boss_fight = true;
        state.boss_hp = 5;
        state.coins = 10;
        state.spins_left = 10;
        state.spin();
        assert!(state.won);
        assert!(state.done());
    }

    #[test]
    fn boss_income_damage_generates_fine_prints() {
        let data = data();
        let mut state = RunState::new(&data, 11);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..5 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state.rents_paid = 12;
        state.boss_fight = true;
        state.boss_hp = 1500;
        state.spins_left = 10;
        state.coins = 10;
        state.add_permanent_name_bonus("coin", 29);
        assert!(state.fine_prints.is_empty());
        let outcome = state.spin();
        assert_eq!(outcome.income, 150);
        assert_eq!(state.boss_hp, 1350);
        assert_eq!(state.pending_fine_prints.len(), 3);
        assert!(state.fine_prints.is_empty(), "clauses wait until the symbol choice finishes");
        state.skip_spin();
        assert_eq!(state.fine_prints.len(), 3);
    }

    #[test]
    fn paying_rent_does_not_add_fine_prints() {
        let data = data();
        let mut state = RunState::new(&data, 12);
        state.deck.clear();
        state.coins = 100;
        state.spins_left = 1;
        let outcome = state.spin();
        assert!(outcome.rent_paid);
        assert_eq!(state.rents_paid, 1);
        assert!(state.fine_prints.is_empty());
    }

    #[test]
    fn boss_fine_print_pool_skips_legacy_theft_clauses() {
        let data = data();
        let mut state = RunState::new(&data, 11);
        state.boss_fight = true;
        state.boss_hp = 1500;
        for _ in 0..20 {
            state.apply_boss_damage(150);
            state.activate_pending_fine_prints();
        }
        assert!(!state.fine_prints.is_empty());
        for legacy in [1u32, 2, 3, 5, 6, 7] {
            assert!(!state.fine_prints.contains(&legacy));
        }
    }

    #[test]
    fn static_fine_prints_may_be_drawn_without_their_named_symbol() {
        let data = data();
        let mut state = RunState::new(&data, 11);
        assert!(!state.deck.iter().any(|s| data.symbols[s.type_id as usize].name == "egg"));
        assert_eq!(state.draw_fine_print(vec![21]),Some((21,None)));
        assert_eq!(state.draw_fine_print(vec![18]),Some((18,None)));
    }

    #[test]
    fn time_capsule_copies_a_destroyed_symbol() {
        let data = data();
        let mut state = RunState::new(&data, 7);
        let dud = data.symbol_id("dud").expect("dud");
        let capsule = data.symbol_id("time_capsule").expect("time capsule");
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        state.deck.push(Symbol::new(capsule, 0));
        for _ in 0..4 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state.destroyed_history.push(coin as u16);
        state.spin();
        assert!(state
            .deck
            .iter()
            .all(|symbol| symbol.type_id as usize != capsule));
        assert!(state
            .deck
            .iter()
            .any(|symbol| symbol.type_id as usize == coin));
    }

    #[test]
    fn compost_heap_turns_destroyed_symbols_into_seeds() {
        let data = data();
        let mut state = RunState::new(&data, 8);
        let dud = data.symbol_id("dud").expect("dud");
        let seed = data.symbol_id("seed").expect("seed");
        let compost = data.item_index["compost_heap"];
        state.deck.clear();
        for _ in 0..5 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state.items_held.push(compost);
        state.compost_destroyed = 3;
        state.spin();
        assert!(state
            .deck
            .iter()
            .any(|symbol| symbol.type_id as usize == seed));
    }

    #[test]
    fn triple_coins_multiplies_coin_income() {
        let data = data();
        let mut state = RunState::new(&data, 3);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..5 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state.items_held.push(data.item_index["triple_coins"]);
        let outcome = state.spin();
        assert_eq!(outcome.income, 15);
    }

    #[test]
    fn rusty_gear_doubles_clumped_types_only() {
        // Godot's `make_clumps` groups *adjacent* identical icons; rusty gear
        // needs a connected clump of at least three, and only those members
        // receive the multiplier.  Counting all copies on the board is wrong.
        let data = data();
        let cherry = data.symbol_id("cherry").expect("cherry");

        // Three connected cherries (0,0), (1,0), (0,1) plus one isolated one.
        let mut clumped = RunState::new(&data, 4);
        clumped.deck.clear();
        for _ in 0..4 {
            clumped
                .deck
                .push(Symbol::new(cherry, data.symbols[cherry].base_value));
        }
        for (slot, index) in [(0, 0), (1, 1), (5, 2), (19, 3)] {
            clumped.board.slots[slot] = Some(index);
        }
        clumped.items_held.push(data.item_index["rusty_gear"]);
        assert_eq!(clumped.resolve_spin_effects(), 7);

        // Same four copies, but none adjacent: no clump, no multiplier.
        let mut scattered = RunState::new(&data, 4);
        scattered.deck.clear();
        for _ in 0..4 {
            scattered
                .deck
                .push(Symbol::new(cherry, data.symbols[cherry].base_value));
        }
        for (slot, index) in [(0, 0), (2, 1), (4, 2), (19, 3)] {
            scattered.board.slots[slot] = Some(index);
        }
        scattered.items_held.push(data.item_index["rusty_gear"]);
        assert_eq!(scattered.resolve_spin_effects(), 4);
    }

    #[test]
    fn lefty_the_rabbit_sheds_fluff_every_ten_saved_coins() {
        let data = data();
        let mut state = RunState::new(&data, 5);
        let coin = data.symbol_id("coin").expect("coin");
        let fluff = data.symbol_id("rabbit_fluff").expect("rabbit fluff");
        state.deck.clear();
        state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        state.items_held.push(data.item_index["lefty_the_rabbit"]);
        state.lefty_saved = 9;
        state.spin();
        assert_eq!(state.lefty_saved, 0);
        assert!(state
            .deck
            .iter()
            .any(|symbol| symbol.type_id as usize == fluff));
    }

    #[test]
    fn lemon_pays_one_coin_per_empty_slot() {
        let data = data();
        let mut state = RunState::new(&data, 6);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        state.items_held.push(data.item_index["lemon"]);
        let outcome = state.spin();
        assert_eq!(outcome.income, 20);
    }

    #[test]
    fn bag_of_holding_adds_an_extra_item_offer() {
        let data = data();
        let mut state = RunState::new(&data, 10);
        state.items_held.push(data.item_index["bag_of_holding"]);
        assert_eq!(state.roll_item_reward().len(), 3);
        state.pay_rent_waived();
        assert!(matches!(state.phase, Phase::SymbolReward { .. }));
        state.skip_symbol();
        assert!(matches!(state.phase, Phase::ItemReward { ref offer } if offer.len() == 3));
        state.skip_item();
        assert!(matches!(state.phase, Phase::ItemReward { ref offer } if offer.len() == 3));
        state.skip_item();
        assert_eq!(state.phase, Phase::Ready);
    }

    #[test]
    fn time_machine_speeds_up_coal_growth() {
        let data = data();
        let mut state = RunState::new(&data, 12);
        let coal = data.symbol_id("coal").expect("coal");
        let diamond = data.symbol_id("diamond").expect("diamond");
        state.deck.clear();
        let mut symbol = Symbol::new(coal, data.symbols[coal].base_value);
        symbol.times_displayed = 14;
        state.deck.push(symbol);
        state.items_held.push(data.item_index["time_machine"]);
        state.spin();
        assert_eq!(state.deck[0].type_id as usize, diamond);
    }

    #[test]
    fn token_peppers_pay_when_tokens_are_used() {
        let data = data();
        let mut state = RunState::new(&data, 13);
        let coin = data.symbol_id("coin").expect("coin");
        for _ in 0..5 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state.items_held.push(data.item_index["gray_pepper"]);
        state.items_held.push(data.item_index["lime_pepper"]);
        state.removal_tokens = 1;
        state.remove_symbol(0);
        assert_eq!(state.coins, 7);
        state.coins = 0;
        state.reroll_tokens = 1;
        state.phase = Phase::SpinReward { offer: Vec::new() };
        state.reroll_reward();
        assert_eq!(state.coins, 6);
    }

    #[test]
    fn pink_pepper_pays_when_a_reward_is_skipped() {
        let data = data();
        let mut state = RunState::new(&data, 14);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        state.items_held.push(data.item_index["pink_pepper"]);
        let outcome = state.spin();
        assert_eq!(outcome.income, 1);
        state.phase = Phase::SpinReward { offer: Vec::new() };
        let before = state.coins;
        state.skip_spin();
        assert_eq!(state.coins, before + 2);
    }

    #[test]
    fn gray_pepper_essence_pays_on_removal_and_is_consumed() {
        let data = data();
        let mut state = RunState::new(&data, 36);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..3 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state
            .essences_held
            .push(data.essence_index["gray_pepper_essence"]);
        state.removal_tokens = 1;
        state.remove_symbol(0);
        assert_eq!(state.coins, 31);
        assert!(!state.has_essence("gray_pepper_essence"));
        assert_eq!(state.deck.len(), 2);
    }

    #[test]
    fn lime_pepper_essence_pays_on_reroll_and_is_consumed() {
        let data = data();
        let mut state = RunState::new(&data, 37);
        state
            .essences_held
            .push(data.essence_index["lime_pepper_essence"]);
        state.reroll_tokens = 1;
        state.phase = Phase::SpinReward { offer: Vec::new() };
        state.reroll_reward();
        assert_eq!(state.coins, 31);
        assert!(!state.has_essence("lime_pepper_essence"));
    }

    #[test]
    fn pink_pepper_essence_pays_on_skip_and_is_consumed() {
        let data = data();
        let mut state = RunState::new(&data, 38);
        state
            .essences_held
            .push(data.essence_index["pink_pepper_essence"]);
        state.phase = Phase::SpinReward { offer: Vec::new() };
        state.skip_spin();
        assert_eq!(state.coins, 21);
        assert!(!state.has_essence("pink_pepper_essence"));
    }

    #[test]
    fn lemon_essence_pays_per_empty_slot_and_pops_at_four() {
        let data = data();
        let mut state = RunState::new(&data, 39);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..2 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state.essences_held.push(data.essence_index["lemon_essence"]);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 2 + 18 * 4);
        assert!(!state.has_essence("lemon_essence"));
    }

    #[test]
    fn clear_sky_lets_the_sun_reach_the_whole_board() {
        let data = data();
        let mut state = RunState::new(&data, 15);
        let sun = data.symbol_id("sun").expect("sun");
        let flower = data.symbol_id("flower").expect("flower");
        let dud = data.symbol_id("dud").expect("dud");
        state.deck.clear();
        state.deck.push(Symbol::new(sun, data.symbols[sun].base_value));
        state.deck.push(Symbol::new(flower, data.symbols[flower].base_value));
        for _ in 0..18 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state.items_held.push(data.item_index["clear_sky"]);
        let outcome = state.spin();
        assert_eq!(outcome.income, 8);
    }

    #[test]
    fn shrine_turns_destroyed_organisms_into_spirits() {
        let data = data();
        let mut state = RunState::new(&data, 11);
        let coin = data.symbol_id("coin").expect("coin");
        let creature = data.symbol_id("void_creature").expect("void creature");
        let spirit = data.symbol_id("spirit").expect("spirit");
        state.deck.clear();
        for _ in 0..19 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state.deck.push(Symbol::new(creature, 0));
        state.items_held.push(data.item_index["shrine"]);
        state.spin();
        assert!(state
            .deck
            .iter()
            .any(|symbol| symbol.type_id as usize == spirit));
    }

    #[test]
    fn rent_four_consumes_banked_essence_tokens() {
        let data = data();
        let mut state = RunState::new(&data, 3);
        state.rents_paid = 3;
        state.coins = 1000;
        state.spins_left = 1;
        state.essence_tokens = 2;
        state.pay_rent();
        assert!(matches!(state.phase, Phase::EssenceReward { .. }));
        assert_eq!(state.pending_essence_offers, 2);
        state.choose_essence(0);
        assert!(matches!(state.phase, Phase::EssenceReward { .. }));
        assert_eq!(state.essences_held.len(), 1);
        state.choose_essence(0);
        // Some essences queue a guaranteed bonus symbol offer first.
        assert!(matches!(
            state.phase,
            Phase::SymbolReward { .. } | Phase::SpinReward { .. }
        ));
        assert_eq!(state.essences_held.len(), 2);
        assert_eq!(state.pending_essence_offers, 0);
        // Rent 4 is even, so this payment does not bank new tokens.
        assert_eq!(state.essence_tokens, 0);
    }

    #[test]
    fn essence_capsule_grants_tokens_and_destroys_itself() {
        let data = data();
        let mut state = RunState::new(&data, 5);
        let capsule = data.symbol_id("essence_capsule").expect("essence capsule");
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..19 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state.deck.push(Symbol::new(capsule, 0));
        state.spins_left = 10;
        state.spin();
        assert_eq!(state.essence_tokens, 1);
        assert!(state
            .deck
            .iter()
            .all(|symbol| symbol.type_id as usize != capsule));
    }

    #[test]
    fn horseshoe_essence_charges_then_pays_out() {
        let data = data();
        let mut state = RunState::new(&data, 6);
        let essence = data.essence_index["horseshoe_essence"];
        state.essences_held.push(essence);
        state.essence_saved.insert(essence, 29);
        let payout = state.tick_essences(&[], 0, &[]);
        assert_eq!(payout, 2);
        assert!(state.essences_held.is_empty());
    }

    #[test]
    fn horseshoe_essence_pays_every_spin_until_it_expires() {
        let data = data();
        let mut state = RunState::new(&data, 40);
        let essence = data.essence_index["horseshoe_essence"];
        state.essences_held.push(essence);
        assert_eq!(state.tick_essences(&[], 0, &[]), 2);
        assert_eq!(state.tick_essences(&[], 0, &[]), 2);
        assert!(state.has_essence("horseshoe_essence"));
        state.essence_saved.insert(essence, 29);
        assert_eq!(state.tick_essences(&[], 0, &[]), 2);
        assert!(!state.has_essence("horseshoe_essence"));
    }

    #[test]
    fn lefty_essence_triples_leftmost_rabbits_then_expires() {
        let data = data();
        let mut state = RunState::new(&data, 42);
        let rabbit = data.symbol_id("rabbit").expect("rabbit");
        state.deck.clear();
        for _ in 0..6 {
            state.deck.push(Symbol::new(rabbit, data.symbols[rabbit].base_value));
        }
        state
            .essences_held
            .push(data.essence_index["lefty_the_rabbit_essence"]);
        for (slot, deck_index) in [(0, 0), (5, 1), (10, 2), (15, 3), (1, 4), (6, 5)] {
            state.board.slots[slot] = Some(deck_index);
        }
        let income = state.resolve_spin_effects();
        let base = data.symbols[rabbit].base_value as i32;
        assert_eq!(income, 4 * base * 3 + 2 * base);
        assert!(!state.has_essence("lefty_the_rabbit_essence"));
    }

    #[test]
    fn watering_can_essence_pays_on_seed_symbols() {
        let data = data();
        let mut state = RunState::new(&data, 54);
        let seed = data.symbol_id("seed").expect("seed");
        state.deck.clear();
        state.deck.push(Symbol::new(seed, data.symbols[seed].base_value));
        state.board.slots[0] = Some(0);
        state.fine_prints.push(34);
        state
            .essences_held
            .push(data.essence_index["watering_can_essence"]);
        let income = state.resolve_spin_effects();
        assert_eq!(income, data.symbols[seed].base_value as i32 + 20);
        assert!(state.has_essence("watering_can_essence"));
    }

    #[test]
    fn brown_pepper_essence_pays_per_added_symbol_then_dies() {
        let data = data();
        let mut state = RunState::new(&data, 55);
        let coin = data.symbol_id("coin").expect("coin");
        let fluff = data.symbol_id("rabbit_fluff").expect("rabbit fluff");
        state.deck.clear();
        for _ in 0..10 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state.items_held.push(data.item_index["lefty_the_rabbit"]);
        state.lefty_saved = 9;
        state
            .essences_held
            .push(data.essence_index["brown_pepper_essence"]);
        let outcome = state.spin();
        // 10 coins + 10 from the brown pepper essence + the spawned
        // rabbit fluff's own 2-coin value.
        assert_eq!(outcome.income, 22);
        assert!(!state.has_essence("brown_pepper_essence"));
        assert!(state
            .deck
            .iter()
            .any(|symbol| symbol.type_id as usize == fluff));
    }

    #[test]
    fn shedding_season_essence_spawns_fluff_and_dies() {
        let data = data();
        let mut state = RunState::new(&data, 56);
        let rabbit = data.symbol_id("rabbit").expect("rabbit");
        let fluff = data.symbol_id("rabbit_fluff").expect("rabbit fluff");
        state.deck.clear();
        state.deck.push(Symbol::new(rabbit, data.symbols[rabbit].base_value));
        state.board.slots[0] = Some(0);
        state
            .essences_held
            .push(data.essence_index["shedding_season_essence"]);
        let income = state.resolve_spin_effects();
        // The rabbit pays 1; all five fluff icons use available visible cells.
        assert_eq!(income, 11);
        assert!(!state.has_essence("shedding_season_essence"));
        assert_eq!(
            state
                .deck
                .iter()
                .filter(|symbol| symbol.type_id as usize == fluff)
                .count(),
            5
        );
    }

    #[test]
    fn sunglasses_essence_trades_tokens_and_dies() {
        let data = data();
        let mut state = RunState::new(&data, 57);
        state.removal_tokens = 2;
        state
            .essences_held
            .push(data.essence_index["sunglasses_essence"]);
        state.resolve_spin_effects();
        assert_eq!(state.removal_tokens, 2);
        assert!(state.has_essence("sunglasses_essence"));
        state.removal_tokens = 3;
        state.resolve_spin_effects();
        assert_eq!(state.removal_tokens, 8);
        assert!(!state.has_essence("sunglasses_essence"));
    }

    #[test]
    fn treasure_map_essence_adds_key_and_chest_after_33_spins() {
        let data = data();
        let mut state = RunState::new(&data, 58);
        let deck_len = state.deck.len();
        state
            .essences_held
            .push(data.essence_index["treasure_map_essence"]);
        for _ in 0..32 {
            state.tick_essences(&[], 0, &[]);
        }
        assert_eq!(state.deck.len(), deck_len);
        assert!(state.has_essence("treasure_map_essence"));
        state.tick_essences(&[], 0, &[]);
        assert!(!state.has_essence("treasure_map_essence"));
        assert_eq!(state.queued_spin_symbols.len(), 2);
        let names: Vec<&str> = state.queued_spin_symbols
            .iter()
            .map(|id| data.symbols[*id].name.as_str())
            .collect();
        assert_eq!(names, vec!["key", "mega_chest"]);
    }

    #[test]
    fn popsicle_makes_essences_trigger_twice_before_dying() {
        let data = data();
        let mut state = RunState::new(&data, 52);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..3 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        for index in 0..3 {
            state.board.slots[index] = Some(index);
        }
        state.items_held.push(data.item_index["popsicle"]);
        state
            .essences_held
            .push(data.essence_index["white_pepper_essence"]);
        assert_eq!(state.resolve_spin_effects(), 33);
        assert!(state.has_essence("white_pepper_essence"));
        assert_eq!(state.resolve_spin_effects(), 33);
        assert!(!state.has_essence("white_pepper_essence"));
    }

    #[test]
    fn popsicle_essence_dies_with_the_essence_it_protects() {
        let data = data();
        let mut state = RunState::new(&data, 53);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..3 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        for index in 0..3 {
            state.board.slots[index] = Some(index);
        }
        state
            .essences_held
            .push(data.essence_index["popsicle_essence"]);
        state
            .essences_held
            .push(data.essence_index["white_pepper_essence"]);
        assert_eq!(state.resolve_spin_effects(), 33);
        assert!(state.has_essence("white_pepper_essence"));
        assert!(state.has_essence("popsicle_essence"));
        assert_eq!(state.resolve_spin_effects(), 33);
        assert!(!state.has_essence("white_pepper_essence"));
        assert!(!state.has_essence("popsicle_essence"));
    }

    #[test]
    fn devils_deal_waives_rent_when_destroyed() {
        let data = data();
        let mut state = RunState::new(&data, 51);
        state.deck.clear();
        state.items_held.push(data.item_index["devils_deal"]);
        state.spins_left = 1;
        state.coins = 0;
        let outcome = state.spin();
        assert!(outcome.rent_paid);
        assert_eq!(state.rents_paid, 1);
        assert_eq!(state.coins, 0);
        assert!(state
            .items_held
            .iter()
            .all(|id| data.items[*id].name != "devils_deal"));
        assert!(matches!(state.phase, Phase::SymbolReward { .. }));
    }

    #[test]
    fn coffee_buys_one_more_spin_when_rent_is_short() {
        let data = data();
        let mut state = RunState::new(&data, 50);
        state.deck.clear();
        state.items_held.push(data.item_index["coffee"]);
        state.spins_left = 1;
        state.coins = 0;
        let outcome = state.spin();
        assert!(!outcome.rent_paid);
        assert!(!state.done());
        assert_eq!(state.spins_left, 1);
        assert!(state
            .items_held
            .iter()
            .all(|id| data.items[*id].name != "coffee"));
    }

    #[test]
    fn dove_protects_adjacent_symbols_and_grows() {
        let data = data();
        let mut state = RunState::new(&data, 49);
        let dove = data.symbol_id("dove").expect("dove");
        let billionaire = data.symbol_id("billionaire").expect("billionaire");
        state.deck.clear();
        state.deck.push(Symbol::new(dove, data.symbols[dove].base_value));
        state
            .deck
            .push(Symbol::new(billionaire, data.symbols[billionaire].base_value));
        state.items_held.push(data.item_index["guillotine"]);
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        let _ = state.resolve_spin_effects();
        assert!(state
            .deck
            .iter()
            .any(|symbol| symbol.type_id as usize == billionaire));
        assert_eq!(state.deck[0].bonus, 1);
    }

    #[test]
    fn credit_card_adds_seventeen_symbol_choices_every_seven_spins() {
        let data = data();
        let mut state = RunState::new(&data, 48);
        state.deck.clear();
        state.items_held.push(data.item_index["credit_card"]);
        for _ in 0..6 {
            state.resolve_spin_effects();
        }
        assert_eq!(state.pending_extra_symbol_choices, 0);
        state.resolve_spin_effects();
        assert_eq!(state.credit_card_saved, 0);
        assert_eq!(state.pending_extra_symbol_choices, 17);
        let offer = state.roll_symbol_reward();
        assert_eq!(offer.len(), 3 + 17);
        assert_eq!(state.pending_extra_symbol_choices, 0);
    }

    #[test]
    fn telescope_charges_every_three_spins() {
        let data = data();
        let mut state = RunState::new(&data, 46);
        state.deck.clear();
        state.items_held.push(data.item_index["telescope"]);
        state.resolve_spin_effects();
        assert_eq!(state.telescope_saved, 1);
        state.resolve_spin_effects();
        assert_eq!(state.telescope_saved, 2);
        state.resolve_spin_effects();
        assert_eq!(state.telescope_saved, 0);
    }

    #[test]
    fn telescope_essence_and_protractor_adjacency_flags() {
        let data = data();
        let mut state = RunState::new(&data, 47);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..5 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state.board.slots[0] = Some(0);
        state.board.slots[6] = Some(1);
        state.board.slots[5] = Some(2);
        state.board.slots[19] = Some(3);
        state.spin_all_adjacent = true;
        assert_eq!(state.neighbor_indexes(0, 0, 0), vec![2, 1, 3]);
        state.spin_all_adjacent = false;
        state.spin_corner_adjacent = true;
        let middle = state.neighbor_indexes(1, 1, 1);
        assert!(middle.contains(&0));
        assert!(middle.contains(&3));
        assert!(middle.contains(&2));
        let corner = state.neighbor_indexes(0, 0, 0);
        assert!(corner.contains(&1));
        assert!(corner.contains(&2));
        assert!(corner.contains(&3));
    }

    #[test]
    fn lucky_seven_essence_makes_chemical_seven_common() {
        let data = data();
        let mut state = RunState::new(&data, 45);
        let essence = data.essence_index["lucky_seven_essence"];
        let seven = data.symbol_id("chemical_seven").expect("chemical seven");
        state.essences_held.push(essence);
        for _ in 0..6 {
            assert_eq!(state.tick_essences(&[], 0, &[]), 0);
        }
        assert!(state.has_essence("lucky_seven_essence"));
        assert_eq!(state.tick_essences(&[], 0, &[]), 0);
        assert!(!state.has_essence("lucky_seven_essence"));
        assert!(state.rarity_pools[Rarity::Uncommon as usize]
            .iter()
            .all(|id| *id != seven));
        assert!(state.rarity_pools[Rarity::Common as usize].contains(&seven));
    }

    #[test]
    fn piggy_bank_essence_hatches_after_twenty_five_spins() {
        let data = data();
        let mut state = RunState::new(&data, 43);
        let essence = data.essence_index["piggy_bank_essence"];
        state.essences_held.push(essence);
        for _ in 0..24 {
            assert_eq!(state.tick_essences(&[], 0, &[]), -2);
        }
        assert!(state.has_essence("piggy_bank_essence"));
        assert_eq!(state.tick_essences(&[], 0, &[]), 150);
        assert!(!state.has_essence("piggy_bank_essence"));
    }

    #[test]
    fn swear_jar_essence_pays_out_on_a_weak_spin() {
        let data = data();
        let mut state = RunState::new(&data, 44);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        state
            .essences_held
            .push(data.essence_index["swear_jar_essence"]);
        state.board.slots[0] = Some(0);
        let income = state.resolve_spin_effects();
        assert_eq!(income, 1 + 50);
        assert!(!state.has_essence("swear_jar_essence"));
    }

    #[test]
    fn egg_carton_essence_pays_per_removed_egg_and_expires() {
        let data = data();
        let mut state = RunState::new(&data, 41);
        let egg = data.symbol_id("egg").expect("egg");
        let essence = data.essence_index["egg_carton_essence"];
        state.deck.clear();
        for _ in 0..3 {
            state.deck.push(Symbol::new(egg, data.symbols[egg].base_value));
        }
        state.essences_held.push(essence);
        state.store_eggs_and_fish();
        assert_eq!(state.pre_spin_income, 3 * 12);
        assert!(state.deck.is_empty());
        assert!(state.has_essence("egg_carton_essence"));
        for _ in 0..9 {
            state.deck.push(Symbol::new(egg, data.symbols[egg].base_value));
        }
        state.store_eggs_and_fish();
        assert_eq!(state.pre_spin_income, 12 * 12);
        assert!(!state.has_essence("egg_carton_essence"));
    }

    #[test]
    fn freezer_pizza_essence_adds_an_extra_symbol_offer() {
        let data = data();
        let mut state = RunState::new(&data, 12);
        let essence = data.essence_index["frozen_pizza_essence"];
        let coin = data.symbol_id("coin").expect("coin");
        state.essences_held.push(essence);
        state.deck.clear();
        for _ in 0..5 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state.spins_left = 10;
        state.spin();
        assert!(matches!(state.phase, Phase::SpinReward { .. }));
        state.skip_spin();
        assert!(matches!(state.phase, Phase::SpinReward { .. }));
        state.skip_spin();
        assert!(matches!(state.phase, Phase::Ready));
        // One spin charged one use out of five.
        assert!(state.essences_held.contains(&essence));
    }

    #[test]
    fn booster_pack_essence_does_not_queue_offers_on_acquisition() {
        // 真机（Item.0.gd:2902）的 booster_pack_essence 是个靠 saved_value
        // 充能、到点自毁的道具，拿到时不会立刻插三选一。此前这里会凭空
        // 塞进 3 次"同稀有度三连"，导致整局后面多出三次决策。
        let data = data();
        let mut state = RunState::new(&data, 21);
        let essence = data.essence_index["booster_pack_essence"];
        state.grant_essence(essence);
        assert!(state.essences_held.contains(&essence));
        assert!(state.pending_bonus_symbols.is_empty());
    }

    #[test]
    fn goldilocks_adds_bears_when_used() {
        let data = data();
        let mut state = RunState::new(&data, 22);
        state.deck.clear();
        let item = data.item_index["goldilocks"];
        let count = data.items[item].values.first().copied().unwrap_or(3.0) as i32;
        state.grant_item(item);
        assert!(state.items_held.contains(&item));
        assert_eq!(state.deck.len(), 0);
        state.use_item(item);
        let bears = state
            .deck
            .iter()
            .filter(|symbol| data.symbols[symbol.type_id as usize].name == "bear")
            .count() as i32;
        assert_eq!(bears, count.max(0));
        assert!(!state.items_held.contains(&item));
    }

    #[test]
    fn coin_on_a_string_consumes_coins_for_three_each() {
        let data = data();
        let mut state = RunState::new(&data, 24);
        let coin = data.symbol_id("coin").expect("coin");
        let dud = data.symbol_id("dud").expect("dud");
        state.deck.clear();
        for _ in 0..3 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        for _ in 0..5 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state.items_held.push(data.item_index["coin_on_a_string"]);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 10, "3 coins x 3 + the item's own 1 coin");
        assert!(state
            .deck
            .iter()
            .all(|symbol| symbol.type_id as usize != coin));
    }

    #[test]
    fn flush_consumes_suits_for_twelve_each() {
        let data = data();
        let mut state = RunState::new(&data, 25);
        let dud = data.symbol_id("dud").expect("dud");
        let clubs = data.symbol_id("clubs").expect("clubs");
        let spades = data.symbol_id("spades").expect("spades");
        state.deck.clear();
        state.deck.push(Symbol::new(clubs, data.symbols[clubs].base_value));
        state.deck.push(Symbol::new(spades, data.symbols[spades].base_value));
        for _ in 0..5 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state.items_held.push(data.item_index["flush"]);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 24);
        assert!(state
            .deck
            .iter()
            .all(|symbol| data.symbols[symbol.type_id as usize].name != "clubs"
                && data.symbols[symbol.type_id as usize].name != "spades"));
    }

    #[test]
    fn cleaning_rag_essence_doubles_gems() {
        let data = data();
        let mut state = RunState::new(&data, 46);
        let pearl = data.symbol_id("pearl").expect("pearl");
        let dud = data.symbol_id("dud").expect("dud");
        state.deck.clear();
        for _ in 0..5 {
            state
                .deck
                .push(Symbol::new(pearl, data.symbols[pearl].base_value));
        }
        for _ in 0..3 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state
            .essences_held
            .push(data.essence_index["cleaning_rag_essence"]);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 10, "five pearls at 1 become 2 each");
        assert!(!state.has_essence("cleaning_rag_essence"));
        assert!(state
            .deck
            .iter()
            .filter(|symbol| data.symbols[symbol.type_id as usize].name == "pearl")
            .all(|symbol| ((symbol.current_value(&data) + state.symbol_rule_bonus(symbol.type_id as usize)) as f64 * state.symbol_rule_multiplier(symbol.type_id as usize)).round() as i32 == 2));
    }

    #[test]
    fn compost_heap_essence_turns_three_deaths_into_watermelons() {
        let data = data();
        let mut state = RunState::new(&data, 45);
        let billionaire = data.symbol_id("billionaire").expect("billionaire");
        state.deck.clear();
        for _ in 0..3 {
            state.deck.push(Symbol::new(
                billionaire,
                data.symbols[billionaire].base_value,
            ));
        }
        state.items_held.push(data.item_index["guillotine"]);
        state
            .essences_held
            .push(data.essence_index["compost_heap_essence"]);
        for slot in 0..3 {
            state.board.slots[slot] = Some(slot);
        }
        state.resolve_spin_effects();
        assert!(!state.has_essence("compost_heap_essence"));
        let melons = state
            .deck
            .iter()
            .filter(|symbol| data.symbols[symbol.type_id as usize].name == "watermelon")
            .count();
        assert_eq!(melons, 2);
    }

    #[test]
    fn ricky_the_banana_essence_buffs_bananas_permanently() {
        let data = data();
        let mut state = RunState::new(&data, 44);
        let banana = data.symbol_id("banana").expect("banana");
        let dud = data.symbol_id("dud").expect("dud");
        state.deck.clear();
        for _ in 0..3 {
            state
                .deck
                .push(Symbol::new(banana, data.symbols[banana].base_value));
        }
        for _ in 0..4 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state
            .essences_held
            .push(data.essence_index["ricky_the_banana_essence"]);
        state.spins_left = 10;
        state.spin();
        assert!(!state.has_essence("ricky_the_banana_essence"));
        assert!(state
            .deck
            .iter()
            .filter(|symbol| data.symbols[symbol.type_id as usize].name == "banana")
            .all(|symbol| ((symbol.current_value(&data) + state.symbol_rule_bonus(symbol.type_id as usize)) as f64 * state.symbol_rule_multiplier(symbol.type_id as usize)).round() as i32 == 3));
    }

    #[test]
    fn zaroffs_contract_lets_the_bounty_hunt_humans() {
        let data = data();
        let mut state = RunState::new(&data, 42);
        let bounty = data.symbol_id("bounty_hunter").expect("bounty");
        let farmer = data.symbol_id("farmer").expect("farmer");
        let thief = data.symbol_id("thief").expect("thief");
        state.deck.clear();
        state.deck.push(Symbol::new(bounty, data.symbols[bounty].base_value));
        state.deck.push(Symbol::new(farmer, data.symbols[farmer].base_value));
        state.deck.push(Symbol::new(thief, data.symbols[thief].base_value));
        state.items_held.push(data.item_index["zaroffs_contract"]);
        state.board.slots[0] = Some(1);
        state.board.slots[1] = Some(0);
        state.board.slots[2] = Some(2);
        let income = state.resolve_spin_effects();
        // Bounty 1 + farmer 2 + thief -1 + farmer contract 25 + thief
        // contract 25 + normal bounty 20 + thief on-destroy 4.
        assert_eq!(income, 76, "bounty + farmer + thief values and payouts");
    }

    #[test]
    fn cursed_katana_makes_ninjas_scale_with_ninja_count() {
        let data = data();
        let mut state = RunState::new(&data, 43);
        let ninja = data.symbol_id("ninja").expect("ninja");
        state.deck.clear();
        for _ in 0..2 {
            state
                .deck
                .push(Symbol::new(ninja, data.symbols[ninja].base_value));
        }
        state.items_held.push(data.item_index["cursed_katana"]);
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        let income = state.resolve_spin_effects();
        assert_eq!(income, 6, "two ninjas with one katana: 3 each");
    }

    #[test]
    fn recycling_essence_arrives_as_reroll_tokens() {
        let data = data();
        let mut state = RunState::new(&data, 39);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..20 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state
            .essences_held
            .push(data.essence_index["recycling_essence"]);
        state.spins_left = 10;
        state.spin();
        assert_eq!(state.reroll_tokens, 5);
        assert!(!state.has_essence("recycling_essence"));
    }

    #[test]
    fn tax_evasion_essence_covers_a_negative_symbol_once() {
        let data = data();
        let mut state = RunState::new(&data, 40);
        let magpie = data.symbol_id("magpie").expect("magpie");
        state.deck.clear();
        state.deck.push(Symbol::new(magpie, data.symbols[magpie].base_value));
        state
            .essences_held
            .push(data.essence_index["tax_evasion_essence"]);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 24, "magpie's -1 plus the essence's 25");
        assert!(!state.has_essence("tax_evasion_essence"));
    }

    #[test]
    fn looting_glove_essence_boosts_a_box_once() {
        let data = data();
        let mut state = RunState::new(&data, 41);
        let key = data.symbol_id("key").expect("key");
        let lockbox = data.symbol_id("lockbox").expect("lockbox");
        state.deck.clear();
        state.deck.push(Symbol::new(key, data.symbols[key].base_value));
        state
            .deck
            .push(Symbol::new(lockbox, data.symbols[lockbox].base_value));
        state
            .essences_held
            .push(data.essence_index["looting_glove_essence"]);
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        let income = state.resolve_spin_effects();
        assert_eq!(income, 57, "key 1 + (lockbox base 1 + destroy payout 15) x 3.5");
        assert!(!state.has_essence("looting_glove_essence"));
    }

    #[test]
    fn yellow_pepper_essence_pays_when_the_board_is_full() {
        let data = data();
        let mut state = RunState::new(&data, 38);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..20 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state
            .essences_held
            .push(data.essence_index["yellow_pepper_essence"]);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 40, "20 coins + the essence's 20");
        assert!(!state.has_essence("yellow_pepper_essence"));
    }

    #[test]
    fn checkered_flag_essence_grows_slow_symbols_every_spin() {
        let data = data();
        let mut state = RunState::new(&data, 37);
        let owl = data.symbol_id("owl").expect("owl");
        let dud = data.symbol_id("dud").expect("dud");
        state.deck.clear();
        state.deck.push(Symbol::new(owl, data.symbols[owl].base_value));
        for _ in 0..4 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state
            .essences_held
            .push(data.essence_index["checkered_flag_essence"]);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 2, "owl's 1 base plus its 1 growth");
        let essence = data.essence_index["checkered_flag_essence"];
        assert!(state.has_essence("checkered_flag_essence"));
        assert_eq!(state.essence_saved.get(&essence).copied().unwrap_or(0), 1);
    }

    #[test]
    fn conveyor_belts_multiply_spawn_chances() {
        let data = data();
        let mut state = RunState::new(&data, 36);
        let belt = data.item_index["conveyor_belt"];
        assert_eq!(state.spawn_multiplier(), 1.0);
        state.items_held.push(belt);
        assert_eq!(state.spawn_multiplier(), 2.0);
        state.items_held.push(belt);
        assert_eq!(state.spawn_multiplier(), 4.0);
    }

    #[test]
    fn special_items_gate_on_one_total_value_snapshot() {
        // Godot computes `total_value` (icons + ordinary items) once and
        // uses it for swear_jar and white_pepper.  Their own payouts must
        // not change what the other one sees.
        let data = data();
        let mut state = RunState::new(&data, 41);
        state.items_held.clear();
        state
            .items_held
            .push(data.item_index["swear_jar"]);
        state
            .items_held
            .push(data.item_index["white_pepper"]);
        // Three icon coins plus one ordinary item coin = 4, not a multiple
        // of three, so white_pepper must stay silent even after the jar
        // takes the running total down to three.
        let mut income = 4;
        state.apply_item_income_conditions(&mut income);
        assert_eq!(income, 3);
    }

    #[test]
    fn white_pepper_essence_pays_on_multiples_of_three() {
        let data = data();
        let mut state = RunState::new(&data, 35);
        let coin = data.symbol_id("coin").expect("coin");
        let dud = data.symbol_id("dud").expect("dud");
        state.deck.clear();
        for _ in 0..3 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        for _ in 0..5 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state
            .essences_held
            .push(data.essence_index["white_pepper_essence"]);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 33, "three coins plus the essence's 30");
        assert!(!state.has_essence("white_pepper_essence"));
    }

    #[test]
    fn triple_coins_essence_permanently_buffs_coins() {
        let data = data();
        let mut state = RunState::new(&data, 33);
        let coin = data.symbol_id("coin").expect("coin");
        let dud = data.symbol_id("dud").expect("dud");
        state.deck.clear();
        for _ in 0..3 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        for _ in 0..5 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state.essences_held.push(data.essence_index["triple_coins_essence"]);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 9, "three coins at 1 + the essence's 2 bonus");
        assert!(!state.has_essence("triple_coins_essence"));
        assert!(state
            .deck
            .iter()
            .filter(|symbol| data.symbols[symbol.type_id as usize].name == "coin")
            .all(|symbol| ((symbol.current_value(&data) + state.symbol_rule_bonus(symbol.type_id as usize)) as f64 * state.symbol_rule_multiplier(symbol.type_id as usize)).round() as i32 == 3));
    }

    #[test]
    fn nori_the_rabbit_essence_boosts_rabbits_and_fluff() {
        let data = data();
        let mut state = RunState::new(&data, 34);
        let rabbit = data.symbol_id("rabbit").expect("rabbit");
        let dud = data.symbol_id("dud").expect("dud");
        state.deck.clear();
        for _ in 0..4 {
            state
                .deck
                .push(Symbol::new(rabbit, data.symbols[rabbit].base_value));
        }
        for _ in 0..4 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state
            .essences_held
            .push(data.essence_index["nori_the_rabbit_essence"]);
        state.spins_left = 10;
        state.spin();
        assert!(!state.has_essence("nori_the_rabbit_essence"));
        assert!(state
            .deck
            .iter()
            .filter(|symbol| data.symbols[symbol.type_id as usize].name == "rabbit")
            .all(|symbol| ((symbol.current_value(&data) + state.symbol_rule_bonus(symbol.type_id as usize)) as f64 * state.symbol_rule_multiplier(symbol.type_id as usize)).round() as i32 == 2));
    }

    #[test]
    fn shattered_mirror_pays_out_every_seven_spins() {
        let data = data();
        let mut state = RunState::new(&data, 28);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..20 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        let mirror = data.item_index["shattered_mirror"];
        state.items_held.push(mirror);
        state.item_saved.insert(mirror, 6);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 44, "20 coins + one 24-coin mirror payout");
        assert_eq!(state.item_saved.get(&mirror).copied().unwrap_or(0), 0);
    }

    #[test]
    fn shattered_mirror_removes_one_symbol_choice() {
        let data = data();
        let mut state = RunState::new(&data, 29);
        let mirror = data.item_index["shattered_mirror"];
        let plain = state.roll_symbol_reward();
        let plain_spin = state.roll_spin_reward();
        state.items_held.push(mirror);
        let reduced = state.roll_symbol_reward();
        let reduced_spin = state.roll_spin_reward();
        assert_eq!(plain.len(), 3);
        assert_eq!(reduced.len(), 2);
        // 普通旋后奖励也要扣：真机持有碎镜时不会给 3 个候选。
        assert_eq!(plain_spin.len(), 3);
        assert_eq!(reduced_spin.len(), 2);
    }

    #[test]
    fn sunglasses_generate_removal_tokens_once_the_stash_is_large() {
        let data = data();
        let mut state = RunState::new(&data, 30);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..20 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        state.items_held.push(data.item_index["sunglasses"]);
        state.removal_tokens = 3;
        state.spins_left = 10;
        state.spin();
        assert_eq!(state.removal_tokens, 4);
    }

    #[test]
    fn dishwasher_turns_twelve_spins_into_an_essence_token() {
        let data = data();
        let mut state = RunState::new(&data, 31);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..20 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        let dishwasher = data.item_index["dishwasher"];
        state.items_held.push(dishwasher);
        state.item_saved.insert(dishwasher, 11);
        state.spins_left = 10;
        state.spin();
        assert_eq!(state.essence_tokens, 1);
        assert_eq!(state.item_saved.get(&dishwasher).copied().unwrap_or(0), 0);
    }

    #[test]
    fn looting_glove_raises_the_box_payout() {
        let data = data();
        let mut state = RunState::new(&data, 32);
        let key = data.symbol_id("key").expect("key");
        let lockbox = data.symbol_id("lockbox").expect("lockbox");
        state.deck.clear();
        state.deck.push(Symbol::new(key, data.symbols[key].base_value));
        state
            .deck
            .push(Symbol::new(lockbox, data.symbols[lockbox].base_value));
        state.items_held.push(data.item_index["looting_glove"]);
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        let income = state.resolve_spin_effects();
        assert_eq!(income, 25, "key 1 + lockbox 1 + 15 x 1.5");
        assert!(state
            .deck
            .iter()
            .all(|symbol| data.symbols[symbol.type_id as usize].name != "lockbox"));
    }

    #[test]
    fn oil_can_doubles_the_best_column_after_five_spins() {
        let data = data();
        let mut state = RunState::new(&data, 26);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..20 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        let oil_can = data.item_index["oil_can"];
        state.items_held.push(oil_can);
        state.item_saved.insert(oil_can, 4);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 24, "20 coins + one doubled column of four");
        assert_eq!(state.item_saved.get(&oil_can).copied().unwrap_or(0), 0);
    }

    #[test]
    fn oil_can_charges_one_spin_at_a_time() {
        let data = data();
        let mut state = RunState::new(&data, 27);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..20 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        let oil_can = data.item_index["oil_can"];
        state.items_held.push(oil_can);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 20, "no column doubles before the charge fills");
        assert_eq!(state.item_saved.get(&oil_can).copied().unwrap_or(0), 1);
    }

    #[test]
    fn turtle_and_rabbit_essence_buffs_both_permanently() {
        let data = data();
        let mut state = RunState::new(&data, 70);
        let rabbit = data.symbol_id("rabbit").expect("rabbit");
        let turtle = data.symbol_id("turtle").expect("turtle");
        state.deck.clear();
        state.deck.push(Symbol::new(rabbit, data.symbols[rabbit].base_value));
        state.deck.push(Symbol::new(turtle, data.symbols[turtle].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state
            .essences_held
            .push(data.essence_index["turtle_and_rabbit_essence"]);
        let income = state.resolve_spin_effects();
        assert!(!state.has_essence("turtle_and_rabbit_essence"));
        assert_eq!(
            state.permanent_name_bonus.get("rabbit").copied(),
            Some(2)
        );
        assert_eq!(
            state.permanent_name_bonus.get("turtle").copied(),
            Some(2)
        );
        // rabbit 1+2, turtle 0+2
        assert_eq!(income, 5);
    }

    #[test]
    fn ninja_and_mouse_essence_buffs_both_permanently() {
        let data = data();
        let mut state = RunState::new(&data, 71);
        let ninja = data.symbol_id("ninja").expect("ninja");
        let mouse = data.symbol_id("mouse").expect("mouse");
        state.deck.clear();
        state.deck.push(Symbol::new(ninja, data.symbols[ninja].base_value));
        state.deck.push(Symbol::new(mouse, data.symbols[mouse].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state
            .essences_held
            .push(data.essence_index["ninja_and_mouse_essence"]);
        let income = state.resolve_spin_effects();
        assert!(!state.has_essence("ninja_and_mouse_essence"));
        // ninja (2+2, no other ninja) + mouse (1+2)
        assert_eq!(income, 7);
    }

    #[test]
    fn rain_cloud_essence_buffs_rain_and_flower() {
        let data = data();
        let mut state = RunState::new(&data, 72);
        let rain = data.symbol_id("rain").expect("rain");
        let flower = data.symbol_id("flower").expect("flower");
        state.deck.clear();
        state.deck.push(Symbol::new(rain, data.symbols[rain].base_value));
        state.deck.push(Symbol::new(flower, data.symbols[flower].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state
            .essences_held
            .push(data.essence_index["rain_cloud_essence"]);
        let income = state.resolve_spin_effects();
        assert!(!state.has_essence("rain_cloud_essence"));
        // rain 2+1, flower (1+1)*2 from the rain multiplier
        assert_eq!(income, 7);
    }

    #[test]
    fn cursed_katana_essence_needs_two_ninjas() {
        let data = data();
        let mut state = RunState::new(&data, 73);
        let ninja = data.symbol_id("ninja").expect("ninja");
        state.deck.clear();
        state.deck.push(Symbol::new(ninja, data.symbols[ninja].base_value));
        state.board.slots[0] = Some(0);
        state
            .essences_held
            .push(data.essence_index["cursed_katana_essence"]);
        state.resolve_spin_effects();
        assert!(state.has_essence("cursed_katana_essence"));
        state
            .deck
            .push(Symbol::new(ninja, data.symbols[ninja].base_value));
        state.board = Board::empty();
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        let income = state.resolve_spin_effects();
        assert!(!state.has_essence("cursed_katana_essence"));
        // each ninja is 2 base + 3 permanent bonus - 1 ninja penalty
        assert_eq!(income, 8);
    }

    #[test]
    fn suit_symbols_bonus_each_other_and_reward_three_suits() {
        let data = data();
        let mut state = RunState::new(&data, 104);
        let clubs = data.symbol_id("clubs").expect("clubs");
        let spades = data.symbol_id("spades").expect("spades");
        state.deck.clear();
        state.deck.push(Symbol::new(clubs, 1));
        state.deck.push(Symbol::new(clubs, 1));
        state.deck.push(Symbol::new(spades, 1));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.board.slots[2] = Some(2);
        // Three suits: each gains +1; the middle suit receives two neighbour
        // bonuses, the ends one each.
        assert_eq!(state.resolve_spin_effects(), 10);
    }

    #[test]
    fn card_shark_turns_an_adjacent_suit_into_a_wildcard() {
        let data = data();
        let mut state = RunState::new(&data, 105);
        let shark = data.symbol_id("card_shark").expect("card shark");
        let clubs = data.symbol_id("clubs").expect("clubs");
        let gem = data.symbol_id("diamond").expect("diamond symbol");
        state.deck.clear();
        state.deck.push(Symbol::new(shark, 0));
        state.deck.push(Symbol::new(clubs, 1));
        state.deck.push(Symbol::with_current_value(gem, 10, &data));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.board.slots[2] = Some(2);
        // The suit is worth as much as the 10-value neighbour.
        assert!(state.resolve_spin_effects() >= 14);
    }

    #[test]
    fn wildcard_values_do_not_propagate_through_chain() {
        let data = data();
        let mut state = RunState::new(&data, 107);
        let diamond = data.symbol_id("diamond").expect("diamond");
        let wildcard = data.symbol_id("wildcard").expect("wildcard");
        state.deck.clear();
        state.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
        state.deck.push(Symbol::new(wildcard, 0));
        state.deck.push(Symbol::new(wildcard, 0));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.board.slots[7] = Some(2);
        // Only direct non-wildcard neighbours are copied (`not adj_icon.wildcarded`).
        assert_eq!(state.resolve_spin_effects(), 10);
    }

    #[test]
    fn fifth_ace_essence_buffs_all_suits() {
        let data = data();
        let mut state = RunState::new(&data, 74);
        let mut deck = Vec::new();
        for name in ["clubs", "spades", "diamonds", "hearts"] {
            let id = data.symbol_id(name).expect(name);
            deck.push(Symbol::new(id, data.symbols[id].base_value));
        }
        state.deck = deck;
        for slot in 0..4 {
            state.board.slots[slot] = Some(slot);
        }
        state
            .essences_held
            .push(data.essence_index["fifth_ace_essence"]);
        state.resolve_spin_effects();
        assert!(!state.has_essence("fifth_ace_essence"));
        assert_eq!(
            state.permanent_group_bonus.get("suit").copied(),
            Some(1)
        );
    }

    #[test]
    fn copycat_essence_needs_a_clump_of_five_cats() {
        let data = data();
        let mut state = RunState::new(&data, 75);
        let cat = data.symbol_id("cat").expect("cat");
        state.deck.clear();
        for _ in 0..5 {
            state.deck.push(Symbol::new(cat, data.symbols[cat].base_value));
        }
        for (deck_index, slot) in [(0, 0), (1, 1), (2, 2), (3, 5), (4, 6)] {
            state.board.slots[slot] = Some(deck_index);
        }
        state
            .essences_held
            .push(data.essence_index["copycat_essence"]);
        state.resolve_spin_effects();
        assert!(!state.has_essence("copycat_essence"));
        assert!(state.copycat_active);
        assert_eq!(
            state.permanent_name_mult.get("cat").copied(),
            Some(1.5)
        );
    }

    #[test]
    fn clear_sky_essence_doubles_sun_and_moon_and_reaches_whole_board() {
        let data = data();
        let mut state = RunState::new(&data, 76);
        let sun = data.symbol_id("sun").expect("sun");
        let moon = data.symbol_id("moon").expect("moon");
        state.deck.clear();
        state.deck.push(Symbol::new(sun, data.symbols[sun].base_value));
        state.deck.push(Symbol::new(moon, data.symbols[moon].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state
            .essences_held
            .push(data.essence_index["clear_sky_essence"]);
        let income = state.resolve_spin_effects();
        assert!(!state.has_essence("clear_sky_essence"));
        assert!(state.clear_sky_active);
        assert_eq!(income, 12);
    }

    #[test]
    fn mining_pick_essence_pays_after_five_miners_die() {
        let data = data();
        let mut state = RunState::new(&data, 77);
        let ore = data.symbol_id("ore").expect("ore");

        state
            .essences_held
            .push(data.essence_index["mining_pick_essence"]);
        for _ in 0..5 { state.record_destruction(ore as u16); }
        assert_eq!(state.resolve_spin_effects(), 50);
        assert!(!state.has_essence("mining_pick_essence"));
    }

    #[test]
    fn mobius_strip_essence_multiplies_boxes_after_seven_deaths() {
        let data = data();
        let mut state = RunState::new(&data, 78);
        let box_id = data.symbol_id("lockbox").expect("lockbox");

        state
            .essences_held
            .push(data.essence_index["mobius_strip_essence"]);
        for _ in 0..7 { state.record_destruction(box_id as u16); }
        state.resolve_spin_effects();
        assert!(!state.has_essence("mobius_strip_essence"));
        assert_eq!(
            state.permanent_group_mult.get("box").copied(),
            Some(1.5)
        );
    }

    #[test]
    fn void_party_essence_multiplies_void_symbols() {
        let data = data();
        let mut state = RunState::new(&data, 79);
        let void_id = data.symbol_id("void_creature").expect("void");

        state
            .essences_held
            .push(data.essence_index["void_party_essence"]);
        for _ in 0..5 { state.record_destruction(void_id as u16); }
        state.resolve_spin_effects();
        assert!(!state.has_essence("void_party_essence"));
        assert_eq!(
            state.permanent_group_mult.get("void").copied(),
            Some(1.5)
        );
    }

    #[test]
    fn void_portal_essence_pays_per_eight_destroyed_symbols() {
        let data = data();
        let mut state = RunState::new(&data, 80);
        let ore = data.symbol_id("ore").expect("ore");
        for _ in 0..7 {
            state.destroyed_history.push(ore as u16);
        }
        let dud = data.symbol_id("dud").expect("dud");
        state.deck.clear();
        let mut symbol = Symbol::new(dud, 0);
        symbol.times_displayed = 33;
        state.deck.push(symbol);
        state.board.slots[0] = Some(0);
        state
            .essences_held
            .push(data.essence_index["void_portal_essence"]);
        let income = state.resolve_spin_effects();
        assert!(!state.has_essence("void_portal_essence"));
        assert_eq!(income, 8);
    }

    #[test]
    fn credit_card_essence_adds_27_symbol_choices_before_dying() {
        let data = data();
        let mut state = RunState::new(&data, 81);
        state
            .essences_held
            .push(data.essence_index["credit_card_essence"]);
        state.resolve_spin_effects();
        assert!(!state.has_essence("credit_card_essence"));
        assert_eq!(state.roll_symbol_reward().len(), 30);
    }

    fn trigger_permanent_essence<'a>(
        data: &'a GameData,
        essence: &str,
        deck: &[&str],
        destroyed_flags: &[bool],
        seed: u64,
    ) -> (RunState<'a>, i32) {
        let mut state = RunState::new(data, seed);
        state.deck.clear();
        for name in deck {
            let id = data.symbol_id(name).expect(name);
            state.deck.push(Symbol::new(id, data.symbols[id].base_value));
        }
        state
            .essences_held
            .push(data.essence_index[essence]);
        let entries: Vec<(usize, usize, usize)> = deck
            .iter()
            .enumerate()
            .map(|(index, _)| (index, index % BOARD_COLS, index / BOARD_COLS))
            .collect();
        let consumer = match essence {
            "dwarven_anvil_essence" => Some("dwarf"), "jackolantern_essence" => Some("toddler"),
            "maxwell_the_bear_essence" => Some("bear"), "oswald_the_monkey_essence" => Some("monkey"),
            "wanted_poster_essence" => Some("bounty_hunter"), "zaroffs_contract_essence" => Some("general_zaroff"),
            _ => None,
        };
        if let Some(consumer) = consumer {
            if let Some(source) = deck.iter().position(|name| *name == consumer) {
                for (target,&dead) in destroyed_flags.iter().enumerate() {
                    if dead { state.note_consumption(source,target); }
                }
            }
        }
        let payout = state.tick_permanent_essences(
            &entries,
            destroyed_flags,
            destroyed_flags.iter().filter(|flag| **flag).count() as i32,
        );
        (state, payout)
    }

    #[test]
    fn dark_humor_essence_buffs_funny_after_a_comedian_dies() {
        let data = data();
        let (state, _) = trigger_permanent_essence(
            &data,
            "dark_humor_essence",
            &["comedian", "banana_peel"],
            &[true, false],
            82,
        );
        assert!(!state.has_essence("dark_humor_essence"));
        assert_eq!(state.permanent_group_bonus.get("funny").copied(), Some(2));
    }

    #[test]
    fn dwarven_anvil_essence_multiplies_dwarves() {
        let data = data();
        let (state, _) = trigger_permanent_essence(
            &data,
            "dwarven_anvil_essence",
            &["ore", "dwarf"],
            &[true, false],
            83,
        );
        assert_eq!(
            state.permanent_name_mult.get("dwarf").copied(),
            Some(1.5)
        );
    }

    #[test]
    fn jackolantern_essence_multiplies_halloween() {
        let data = data();
        let (state, _) = trigger_permanent_essence(
            &data,
            "jackolantern_essence",
            &["candy", "toddler"],
            &[true, false],
            84,
        );
        assert_eq!(
            state.permanent_group_mult.get("halloween").copied(),
            Some(1.5)
        );
    }

    #[test]
    fn maxwell_essence_multiplies_bears() {
        let data = data();
        let (state, _) = trigger_permanent_essence(
            &data,
            "maxwell_the_bear_essence",
            &["honey", "bear"],
            &[true, false],
            85,
        );
        assert_eq!(state.permanent_name_mult.get("bear").copied(), Some(1.5));
    }

    #[test]
    fn oswald_essence_multiplies_monkeys() {
        let data = data();
        let (state, _) = trigger_permanent_essence(
            &data,
            "oswald_the_monkey_essence",
            &["banana", "monkey"],
            &[true, false],
            86,
        );
        assert_eq!(state.permanent_name_mult.get("monkey").copied(), Some(2.0));
    }

    #[test]
    fn wanted_poster_essence_multiplies_bounty_hunters() {
        let data = data();
        let (state, _) = trigger_permanent_essence(
            &data,
            "wanted_poster_essence",
            &["thief", "bounty_hunter"],
            &[true, false],
            87,
        );
        assert_eq!(
            state
                .permanent_name_mult
                .get("bounty_hunter")
                .copied(),
            Some(2.5)
        );
    }

    #[test]
    fn zaroffs_contract_essence_pays_for_a_human_kill() {
        let data = data();
        let (state, payout) = trigger_permanent_essence(
            &data,
            "zaroffs_contract_essence",
            &["thief", "general_zaroff"],
            &[true, false],
            88,
        );
        assert_eq!(payout, 50);
        assert!(!state.has_essence("zaroffs_contract_essence"));
    }

    #[test]
    fn grave_robber_essence_doubles_tomb_spirits() {
        let data = data();
        let (state, _) = trigger_permanent_essence(
            &data,
            "grave_robber_essence",
            &["tomb", "ore"],
            &[true, false],
            89,
        );
        assert_eq!(state.grave_robber_mult, 2);
        assert!(!state.has_essence("grave_robber_essence"));
    }

    #[test]
    fn shrine_essence_activates_after_four_spirits_die() {
        let data = data();
        let mut state = RunState::new(&data, 90);
        let spirit = data.symbol_id("spirit").expect("spirit");

        state.essences_held.push(data.essence_index["shrine_essence"]);
        for _ in 0..4 { state.record_destruction(spirit as u16); }
        let entries: Vec<(usize, usize, usize)> = Vec::new();
        let destroyed: Vec<bool> = Vec::new();
        state.tick_permanent_essences(&entries, &destroyed, 0);
        assert!(state.shrine_active);
        assert!(!state.has_essence("shrine_essence"));
    }

    #[test]
    fn frying_pan_essence_fries_eggs_next_to_omelettes() {
        let data = data();
        let mut state = RunState::new(&data, 91);
        let egg = data.symbol_id("egg").expect("egg");
        let omelette = data.symbol_id("omelette").expect("omelette");
        state.deck.clear();
        state.deck.push(Symbol::new(egg, data.symbols[egg].base_value));
        state.deck.push(Symbol::new(omelette, data.symbols[omelette].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state
            .essences_held
            .push(data.essence_index["frying_pan_essence"]);
        let income = state.resolve_spin_effects();
        assert!(!state.has_essence("frying_pan_essence"));
        assert_eq!(
            state.permanent_name_mult.get("omelette").copied(),
            Some(3.0)
        );
        // The egg pays 1; the adjacent omelette gets the egg's +2 reverse
        // bonus, so (3 + 2) x 3 = 15. The pan-spawned omelette lands off-screen
        // in this artificial board, so it pays nothing.
        assert_eq!(income, 31, "egg 1 + two omelettes (base 3 + one adjacency bonus 2) x 3");
    }

    #[test]
    fn fine_print_21_blocks_frying_pan() {
        let data = data();
        let mut state = RunState::new(&data, 91);
        let egg = data.symbol_id("egg").expect("egg");
        let omelette = data.symbol_id("omelette").expect("omelette");
        state.deck.clear();
        state.deck.push(Symbol::new(egg, data.symbols[egg].base_value));
        state.deck.push(Symbol::new(omelette, data.symbols[omelette].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state
            .essences_held
            .push(data.essence_index["frying_pan_essence"]);
        state.fine_prints.push(21);
        let income = state.resolve_spin_effects();
        assert!(state.has_essence("frying_pan_essence"));
        assert_eq!(income, 6);
    }

    #[test]
    fn slow_fine_print_only_affects_its_dynamic_icon() {
        let data = data();
        let mut state = RunState::new(&data, 22);
        let snail = data.symbol_id("snail").expect("snail");
        let turtle = data.symbol_id("turtle").expect("turtle");
        state.deck.clear();
        state.deck.push(Symbol::new(snail, 0));
        state.deck.push(Symbol::new(turtle, 0));
        state.deck[0].times_displayed = 2;
        state.deck[1].times_displayed = 2;
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.fine_prints.push(12);
        state.fine_print_icons.insert(12, "snail".to_string());
        let income = state.resolve_spin_effects();
        assert_eq!(income, 4);
    }

    #[test]
    fn hex_of_destruction_destroys_adjacent_symbols() {
        let data = data();
        let mut state = RunState::new(&data, 21);
        let hex = data.symbol_id("hex_of_destruction").expect("hex");
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        state.deck.push(Symbol::new(hex, 0));
        for _ in 0..5 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        for (slot, index) in state.board.slots.iter_mut().enumerate().take(6) {
            *index = Some(slot);
        }
        state.fine_prints.push(8);
        state.fine_print_icons.insert(8, "hex_of_destruction".to_string());
        for _ in 0..20 {
            state.resolve_spin_effects();
            if !state.destroyed_history.is_empty() {
                break;
            }
        }
        assert!(!state.destroyed_history.is_empty());
    }

    #[test]
    fn midas_bomb_destroys_neighbours_and_pays_seven_times() {
        let data = data();
        let mut state = RunState::new(&data, 106);
        let bomb = data.symbol_id("midas_bomb").expect("midas bomb");
        let coin = data.symbol_id("coin").expect("coin");
        let cat = data.symbol_id("cat").expect("cat");
        state.deck.clear();
        state.deck.push(Symbol::new(bomb, 0));
        state.deck.push(Symbol::new(coin, 1));
        state.deck.push(Symbol::new(cat, 1));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.board.slots[12] = Some(2);
        let income = state.resolve_spin_effects();
        // Bomb 0 + destroyed coin 1 + destroyed cat 1 + 7 coin payout.
        assert_eq!(income, 8, "adjacent coin 1 x 7 + distant cat 1");
        assert_eq!(state.deck.len(), 1);
    }

    #[test]
    fn unremovable_symbols_follow_fine_prints() {
        let data = data();
        let mut state = RunState::new(&data, 23);
        let coin_pos = state
            .deck
            .iter()
            .position(|symbol| data.symbols[symbol.type_id as usize].name == "coin")
            .expect("coin");
        let dud_pos = state
            .deck
            .iter()
            .position(|symbol| data.symbols[symbol.type_id as usize].name == "dud")
            .expect("dud");
        assert!(state.can_remove_symbol(coin_pos));
        assert!(!state.can_remove_symbol(dud_pos));
        state.fine_prints.push(20);
        assert!(!state.can_remove_symbol(coin_pos));

        let egg = data.symbol_id("egg").expect("egg");
        state
            .deck
            .push(Symbol::new(egg, data.symbols[egg].base_value));
        let egg_pos = state.deck.len() - 1;
        assert!(state.can_remove_symbol(egg_pos));
        state.fine_prints.push(21);
        assert!(!state.can_remove_symbol(egg_pos));

        let stone = data.symbol_id("void_stone").expect("void stone");
        let fruit = data.symbol_id("void_fruit").expect("void fruit");
        state.deck.push(Symbol::new(stone, 0));
        state.deck.push(Symbol::new(fruit, 0));
        let stone_pos = state.deck.len() - 2;
        let fruit_pos = state.deck.len() - 1;
        state.fine_prints.push(36);
        state
            .fine_print_icons
            .insert(36, "void_stone".to_string());
        assert!(!state.can_remove_symbol(stone_pos));
        assert!(state.can_remove_symbol(fruit_pos));
    }

    #[test]
    fn reroll_essence_makes_dice_max_and_expires() {
        let data = data();
        let mut state = RunState::new(&data, 24);
        let d3 = data.symbol_id("d3").expect("d3");
        state.deck.clear();
        state.deck.push(Symbol::new(d3, 0));
        state.board.slots[0] = Some(0);
        state.essences_held.push(data.essence_index["reroll_essence"]);
        for _ in 0..100 {
            let income = state.resolve_spin_effects();
            assert!((2..=3).contains(&income), "d3 rerolls only its 1");
            if !state.has_essence("reroll_essence") { break; }
        }
        assert_eq!(state.reroll_essence_rerolls,10);
        assert!(!state.has_essence("reroll_essence"));
    }

    #[test]
    fn conveyor_belt_essence_double_spawns_after_five() {
        let data = data();
        let mut state = RunState::new(&data, 25);
        state
            .essences_held
            .push(data.essence_index["conveyor_belt_essence"]);
        for _ in 0..4 {
            state.note_spawner_spawns(1);
        }
        assert!(state.has_essence("conveyor_belt_essence"));
        assert_eq!(state.spawn_multiplier(), 1.0);
        state.note_spawner_spawns(1);
        assert!(!state.has_essence("conveyor_belt_essence"));
        assert_eq!(state.spawn_multiplier(), 2.0);
    }

    #[test]
    fn chicken_coop_essence_triggers_on_same_spin_growth_chain() {
        let data = data();
        let mut state = RunState::new(&data, 26);
        let egg = data.symbol_id("egg").expect("egg");
        state.deck.clear();
        for _ in 0..20 {
            state.deck.push(Symbol::new(egg, data.symbols[egg].base_value));
        }
        for slot in 0..20 {
            state.board.slots[slot] = Some(slot);
        }
        state.items_held.push(data.item_index["chicken_coop"]);
        state
            .essences_held
            .push(data.essence_index["chicken_coop_essence"]);
        for _ in 0..200 {
            state.resolve_spin_effects();
            if !state.has_essence("chicken_coop_essence") {
                break;
            }
            for sym in &mut state.deck {
                sym.type_id = egg as u16;
            }
        }
        assert!(!state.has_essence("chicken_coop_essence"));
        assert!(state
            .permanent_group_bonus
            .get("chickenstuff")
            .copied()
            .unwrap_or(0)
            >= 4);
    }

    #[test]
    fn oil_can_essence_respins_and_expires() {
        let data = data();
        let mut state = RunState::new(&data, 27);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..5 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        for slot in 0..5 {
            state.board.slots[slot] = Some(slot);
        }
        state
            .essences_held
            .push(data.essence_index["oil_can_essence"]);
        for _ in 0..6 {
            state.apply_oil_can_essence();
        }
        assert!(state.has_essence("oil_can_essence"));
        assert!(state.spin_column_mult.iter().any(|value| *value == 2.0));
        state.apply_oil_can_essence();
        assert!(!state.has_essence("oil_can_essence"));
    }

    #[test]
    fn swapping_device_essence_doubles_top_symbols_and_expires() {
        let data = data();
        let mut state = RunState::new(&data, 28);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..3 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        for slot in 0..3 {
            state.board.slots[slot] = Some(slot);
        }
        state
            .essences_held
            .push(data.essence_index["swapping_device_essence"]);
        assert_eq!(state.resolve_spin_effects(), 5);
        for _ in 1..7 {
            state.resolve_spin_effects();
        }
        assert!(!state.has_essence("swapping_device_essence"));
    }

    #[test]
    fn chili_powder_essence_adds_a_pepper_after_rent() {
        let data = data();
        let mut state = RunState::new(&data, 29);
        state.deck.clear();
        state.coins = 100;
        state.spins_left = 1;
        state
            .essences_held
            .push(data.essence_index["chili_powder_essence"]);
        let outcome = state.spin();
        assert!(outcome.rent_paid);
        assert!(!state.has_essence("chili_powder_essence"));
        let Phase::ItemReward { offer } = &state.phase else { panic!("expected pepper choice"); };
        assert!(offer.iter().all(|id| data.items[*id].groups.iter().any(|group| group == "pepper")));
        state.choose_item(0);
        assert!(matches!(state.phase, Phase::SymbolReward { .. }));
        assert!(state
            .items_held
            .iter()
            .any(|id| data.items[*id].groups.iter().any(|group| group == "pepper")));
    }

    #[test]
    fn comfy_pillow_essence_skips_two_spins_for_a_very_rare_item() {
        let data = data();
        let mut state = RunState::new(&data, 30);
        state.deck.clear();
        state.coins = 100;
        state.spins_left = 2;
        state
            .essences_held
            .push(data.essence_index["comfy_pillow_essence"]);
        let outcome = state.spin();
        assert!(outcome.rent_paid);
        assert_eq!(outcome.income, 0);
        assert!(!state.has_essence("comfy_pillow_essence"));
        state.choose_symbol(0);
        match &state.phase {
            Phase::ItemReward { offer } => assert!(offer
                .iter()
                .any(|id| data.items[*id].rarity == "very_rare")),
            other => panic!("expected item reward, got {other:?}"),
        }
    }

    #[test]
    fn zero_balance_after_rent_item_chain_gifts_one_coin() {
        let data = data();
        let mut state = RunState::new(&data, 30);
        state.deck.clear();
        state.coins = 100;
        state.pay_rent();
        state.choose_symbol(0);
        assert!(matches!(state.phase, Phase::ItemReward { .. }));
        // The gift fires at the end of the post-rent item chain when the
        // balance is exactly zero (Pop-up.tscn add_item branch).
        state.coins = 0;
        state.choose_item(0);
        assert_eq!(state.coins, 1);
        assert!(matches!(state.phase, Phase::Ready));
    }

    #[test]
    fn zero_balance_gift_only_when_balance_is_exactly_zero() {
        let data = data();
        let mut state = RunState::new(&data, 30);
        state.deck.clear();
        state.coins = 100;
        state.pay_rent();
        state.choose_symbol(0);
        assert!(matches!(state.phase, Phase::ItemReward { .. }));
        state.coins = 2;
        state.skip_item();
        assert_eq!(state.coins, 2);
        assert!(matches!(state.phase, Phase::Ready));
    }

    #[test]
    fn comfy_pillow_item_skips_the_last_spin_for_a_rare_item() {
        let data = data();
        let mut state = RunState::new(&data, 31);
        state.deck.clear();
        state.coins = 100;
        state.spins_left = 1;
        state.items_held.push(data.item_index["comfy_pillow"]);
        let outcome = state.spin();
        assert!(outcome.rent_paid);
        assert_eq!(outcome.income, 0);
        assert!(state.has_item("comfy_pillow"));
        state.choose_symbol(0);
        match &state.phase {
            Phase::ItemReward { offer } => assert!(offer.iter().any(|id| {
                matches!(data.items[*id].rarity.as_str(), "rare" | "very_rare")
            })),
            other => panic!("expected item reward, got {other:?}"),
        }
    }

    #[test]
    fn swapping_device_item_moves_a_receiver_next_to_its_source() {
        let data = data();
        let mut state = RunState::new(&data, 103);
        let dog = data.symbol_id("dog").expect("dog");
        let coin = data.symbol_id("coin").expect("coin");
        let receiver = data.symbol_id("archaeologist").expect("archaeologist");
        state.deck.clear();
        state.deck.push(Symbol::new(dog, 0));
        state.deck.push(Symbol::new(coin, 0));
        state.deck.push(Symbol::new(receiver, 0));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.board.slots[12] = Some(2);
        state.items_held.push(data.item_index["swapping_device"]);
        state.apply_swapping_device();
        assert_eq!(state.board.slots[1], Some(2));
        assert_eq!(state.board.slots[12], Some(1));
    }

    #[test]
    fn rusty_gear_essence_multiplies_an_adjacent_triple() {
        let data = data();
        let mut state = RunState::new(&data, 92);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..3 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        for slot in 0..3 {
            state.board.slots[slot] = Some(slot);
        }
        state
            .essences_held
            .push(data.essence_index["rusty_gear_essence"]);
        let income = state.resolve_spin_effects();
        assert!(!state.has_essence("rusty_gear_essence"));
        assert_eq!(state.permanent_name_mult.get("coin"), None);
        assert!(state
            .deck
            .iter()
            .all(|sym| (sym.effective_multiplier() - 1.5).abs() < 1e-9));        assert_eq!(income, 6);
    }

    #[test]
    fn guillotine_essence_ends_the_run_at_a_billion_coins() {
        let data = data();
        let mut state = RunState::new(&data, 93);
        state.coins = 1_000_000_000;
        state
            .essences_held
            .push(data.essence_index["guillotine_essence"]);
        state.spin();
        assert!(state.done());
        assert!(!state.won);
    }

    #[test]
    fn coffee_essence_buys_extra_spins_instead_of_ending_the_run() {
        let data = data();
        let mut state = RunState::new(&data, 23);
        state.spins_left = 1;
        state.coins = 0;
        state.essences_held.push(data.essence_index["coffee_essence"]);
        state.spin();
        assert!(!state.done());
        assert!(state.spins_left > 0);
        assert!(!state.has_essence("coffee_essence"));
    }

    #[test]
    fn management_toggles_are_locked_until_next_spin() {
        let data = data();
        let mut state = RunState::new(&data, 44);
        let id = data.item_index["lunchbox"];
        state.items_held.push(id);
        assert!(state.toggle_managed(false, id));
        assert!(!state.has_item("lunchbox"));
        assert!(!state.toggle_managed(false, id));
        assert!(!state.use_item(id));
        state.spin();
        while matches!(state.phase, Phase::SpinReward { .. }) { state.skip_spin(); }
        assert!(state.toggle_managed(false, id));
        assert!(state.has_item("lunchbox"));
        assert!(!state.toggle_managed(false, id));
    }

    #[test]
    fn lunchbox_and_adoption_papers_add_symbols_when_used() {
        let data = data();
        let mut state = RunState::new(&data, 94);
        for (name, group) in [("lunchbox", "food"), ("adoption_papers", "animal")] {
            let id = data.item_index[name];
            let before = state.deck.len();
            state.grant_item(id);
            assert!(state.use_item(id));
            for _ in 0..3 {
                let Phase::SpinReward { offer } = &state.phase else { panic!("missing group offer"); };
                assert!(!offer.is_empty());
                assert!(offer.iter().all(|id| data.symbols[*id].name == "coin" || data.symbols[*id].groups.iter().any(|g| g == group)));
                state.choose_spin(0);
            }
            assert_eq!(state.deck.len(), before + 3);
            assert!(matches!(state.phase, Phase::Ready));
            assert!(!state.items_held.contains(&id));
        }
    }

    #[test]
    fn lunchbox_essence_pays_after_seven_food_symbols_are_added() {
        let data = data();
        let mut state = RunState::new(&data, 101);
        state.coins = 0;
        state
            .essences_held
            .push(data.essence_index["lunchbox_essence"]);
        state.add_symbols("cherry", 6);
        assert!(state.has_essence("lunchbox_essence"));
        assert_eq!(state.coins, 0);
        state.add_symbols("cherry", 1);
        assert!(!state.has_essence("lunchbox_essence"));
        assert_eq!(state.coins, 33);
    }

    #[test]
    fn adoption_papers_essence_pays_after_seven_animal_symbols_are_added() {
        let data = data();
        let mut state = RunState::new(&data, 102);
        state.coins = 0;
        state
            .essences_held
            .push(data.essence_index["adoption_papers_essence"]);
        state.add_symbols("rabbit", 6);
        assert!(state.has_essence("adoption_papers_essence"));
        state.add_symbols("rabbit", 1);
        assert!(!state.has_essence("adoption_papers_essence"));
        assert_eq!(state.coins, 77);
    }

    #[test]
    fn shedding_season_item_adds_fluff_when_rabbits_spin() {
        let data = data();
        let mut state = RunState::new(&data, 95);
        let rabbit = data.symbol_id("rabbit").expect("rabbit");
        state.deck.clear();
        state.deck.push(Symbol::new(rabbit, data.symbols[rabbit].base_value));
        state.board.slots[0] = Some(0);
        for _ in 0..100 {
            state.items_held.push(data.item_index["shedding_season"]);
        }
        state.resolve_spin_effects();
        let fluff = data.symbol_id("rabbit_fluff").expect("fluff");
        assert_eq!(
            state
                .deck
                .iter()
                .filter(|symbol| symbol.type_id as usize == fluff)
                .count(),
            1
        );
    }

    #[test]
    fn void_portal_item_pays_per_eight_destroyed_symbols() {
        let data = data();
        let mut state = RunState::new(&data, 96);
        let ore = data.symbol_id("ore").expect("ore");
        for _ in 0..16 {
            state.destroyed_history.push(ore as u16);
        }
        state.items_held.push(data.item_index["void_portal"]);
        assert_eq!(state.resolve_spin_effects(), 2);
    }

    #[test]
    fn void_party_item_reanimates_destroyed_void_symbols() {
        let data = data();
        let mut state = RunState::new(&data, 97);
        let void_id = data.symbol_id("void_creature").expect("void");
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        state.deck.push(Symbol::new(void_id, 0));
        for _ in 1..BOARD_SLOTS {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        for slot in 0..BOARD_SLOTS {
            state.board.slots[slot] = Some(slot);
        }
        for _ in 0..40 {
            state.items_held.push(data.item_index["void_party"]);
        }
        state.resolve_spin_effects();
        assert!(state
            .deck
            .iter()
            .any(|symbol| symbol.type_id as usize == void_id));
        assert!(state.deck.len() > BOARD_SLOTS - 1);
    }

    #[test]
    fn mobius_strip_item_reanimates_destroyed_boxes() {
        let data = data();
        let mut state = RunState::new(&data, 98);
        let key = data.symbol_id("magic_key").expect("magic key");
        let box_id = data.symbol_id("lockbox").expect("lockbox");
        state.deck.clear();
        state.deck.push(Symbol::new(key, data.symbols[key].base_value));
        state.deck.push(Symbol::new(box_id, data.symbols[box_id].base_value));
        state.board.slots[6] = Some(0);
        state.board.slots[7] = Some(1);
        for _ in 0..40 {
            state.items_held.push(data.item_index["mobius_strip"]);
        }
        state.resolve_spin_effects();
        assert!(state
            .deck
            .iter()
            .any(|symbol| symbol.type_id as usize == box_id));
        assert!(state.deck.len() > 1);
    }

    #[test]
    fn frying_pan_item_fries_eggs_without_destroying_itself() {
        let data = data();
        let mut state = RunState::new(&data, 99);
        let egg = data.symbol_id("egg").expect("egg");
        let omelette = data.symbol_id("omelette").expect("omelette");
        state.deck.clear();
        state.deck.push(Symbol::new(egg, data.symbols[egg].base_value));
        state.deck.push(Symbol::new(omelette, data.symbols[omelette].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.items_held.push(data.item_index["frying_pan"]);
        // Fine print 13 suppresses the egg's own chance effect.
        state.fine_prints.push(13);
        state.fine_print_icons.insert(13,"egg".to_string());
        state.resolve_spin_effects();
        assert!(state
            .deck
            .iter()
            .all(|symbol| symbol.type_id as usize != egg));
        assert_eq!(
            state
                .deck
                .iter()
                .filter(|symbol| symbol.type_id as usize == omelette)
                .count(),
            2
        );
        assert!(state.has_item("frying_pan"));
        assert!(state
            .permanent_name_mult
            .get("omelette")
            .copied()
            .unwrap_or(1.0)
            <= 1.0);
    }

    #[test]
    fn periodic_dud_does_not_trigger_non_spin_essences_and_credits_brown_pepper() {
        let data = data();
        let mut state = RunState::new(&data, 100);
        let mirror = data.essence_index["shattered_mirror_essence"];
        let bp = data.item_index["brown_pepper"];
        state.essences_held.push(mirror);
        state.essence_saved.insert(mirror, 6);
        state.items_held.push(bp);
        state.total_spins = 15;
        state.spins_left = 5;
        let coins_before = state.coins;
        state.diagnostics_enabled = true;
        let step = state.spin();
        // Periodic dud must not pop shattered_mirror_essence (77 coins outside spin).
        assert!(state.has_essence("shattered_mirror_essence"));
        assert_eq!(state.essence_saved.get(&mirror).copied().unwrap_or(0), 6);
        // Brown pepper payout flows into the spin income and coins match income - 1.
        assert!(step.income > 0);
        assert_eq!(state.coins, coins_before - 1 + step.income);
        assert_eq!(
            state.last_spin_diagnostics.as_ref().expect("diag").income,
            step.income
        );
    }

    #[test]
    fn mid_spin_food_spawn_does_not_advance_lunchbox_essence() {
        let data = data();
        let mut state = RunState::new(&data, 101);
        let cow = data.symbol_id("cow").expect("cow");
        let lunchbox = data.essence_index["lunchbox_essence"];
        state.deck.clear();
        for _ in 0..5 {
            state.deck.push(Symbol::new(cow, data.symbols[cow].base_value));
        }
        state.essences_held.push(lunchbox);
        state.essence_saved.insert(lunchbox, 6);
        state.board.slots[0] = Some(0);
        state.board.initialized = true;
        state.resolve_spin_effects();
        // Mid-spin milk spawn must not pop lunchbox_essence.
        assert!(state.has_essence("lunchbox_essence"));
        assert_eq!(state.essence_saved.get(&lunchbox).copied().unwrap_or(0), 6);
    }

    #[test]
    fn tax_evasion_essence_applies_before_wildcard() {
        let data = data();
        let mut state = RunState::new(&data, 102);
        let robin = data.symbol_id("robin_hood").expect("robin_hood");
        let wild = data.symbol_id("wildcard").expect("wildcard");
        state.deck.clear();
        state.deck.push(Symbol::new(robin, data.symbols[robin].base_value));
        state.deck.push(Symbol::new(wild, data.symbols[wild].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.essences_held.push(data.essence_index["tax_evasion_essence"]);
        let income = state.resolve_spin_effects();
        // robin_hood (-4 + 25 = 21) + wildcard (copies 21) = 42
        assert_eq!(income, 42);
        assert!(!state.has_essence("tax_evasion_essence"));
    }

    #[test]
    fn dove_protects_key_and_chest_pair_from_destruction() {
        let data = data();
        let mut state = RunState::new(&data, 103);
        let dove = data.symbol_id("dove").expect("dove");
        let key = data.symbol_id("key").expect("key");
        let chest = data.symbol_id("treasure_chest").expect("treasure_chest");
        // Case 1: dove adjacent to both key and chest -> protects both, gains +2.
        state.deck.clear();
        state.deck.push(Symbol::new(dove, data.symbols[dove].base_value));
        state.deck.push(Symbol::new(key, data.symbols[key].base_value));
        state.deck.push(Symbol::new(chest, data.symbols[chest].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.board.slots[5] = Some(2);
        state.resolve_spin_effects();
        assert_eq!(state.deck.len(), 3);
        assert_eq!(state.deck[0].bonus, 2);

        // Case 2: dove adjacent ONLY to key -> protects key and chest, gains +1.
        let mut state2 = RunState::new(&data, 104);
        state2.deck.clear();
        state2.deck.push(Symbol::new(dove, data.symbols[dove].base_value));
        state2.deck.push(Symbol::new(key, data.symbols[key].base_value));
        state2.deck.push(Symbol::new(chest, data.symbols[chest].base_value));
        state2.board.slots[0] = Some(0);
        state2.board.slots[1] = Some(1);
        state2.board.slots[2] = Some(2);
        state2.resolve_spin_effects();
        assert_eq!(state2.deck.len(), 3);
        assert_eq!(state2.deck[0].bonus, 1);
    }

    #[test]
    fn lemon_empty_slot_bonus_is_copied_by_wildcard() {
        let data = data();
        let mut state = RunState::new(&data, 105);
        let key = data.symbol_id("key").expect("key");
        let safe = data.symbol_id("safe").expect("safe");
        let wild = data.symbol_id("wildcard").expect("wildcard");
        state.deck.clear();
        state.deck.push(Symbol::new(key, data.symbols[key].base_value));
        state.deck.push(Symbol::new(safe, data.symbols[safe].base_value));
        state.deck.push(Symbol::new(wild, data.symbols[wild].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.board.slots[2] = Some(2);
        state.items_held.push(data.item_index["lemon"]);
        let income = state.resolve_spin_effects();
        // lemon pays 19 empty slots (19) + key (1) + safe (31) + wildcard copying safe (31 + 1 = 32) = 83
        assert_eq!(income, 83);
    }

    #[test]
    fn rusty_gear_does_not_apply_to_mid_spin_coal_to_diamond() {
        let data = data();
        let mut state = RunState::new(&data, 106);
        let diamond = data.symbol_id("diamond").expect("diamond");
        let coal = data.symbol_id("coal").expect("coal");
        state.deck.clear();
        for _ in 0..3 {
            state.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
        }
        state.deck.push(Symbol::new(coal, data.symbols[coal].base_value));
        state.deck[3].times_displayed = 20;
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.board.slots[2] = Some(2);
        state.board.slots[5] = Some(3);
        state.items_held.push(data.item_index["rusty_gear"]);
        let income = state.resolve_spin_effects();
        // 3 existing diamonds get rusty_gear (2x) + eachother(+3): 3 * (8 * 2) = 48.
        // Mid-spin transformed coal->diamond does NOT get rusty_gear: 8 * 1 = 8. Total = 56.
        assert_eq!(income, 56);
    }

    #[test]
    fn quigley_dog_to_wolf_preserves_comedian_multiplier() {
        let data = data();
        let mut state = RunState::new(&data, 107);
        let dog = data.symbol_id("dog").expect("dog");
        let comedian = data.symbol_id("comedian").expect("comedian");
        let toddler = data.symbol_id("toddler").expect("toddler");
        state.deck.clear();
        state.deck.push(Symbol::new(dog, data.symbols[dog].base_value));
        state.deck.push(Symbol::new(comedian, data.symbols[comedian].base_value));
        state.deck.push(Symbol::new(toddler, data.symbols[toddler].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.board.slots[5] = Some(2);
        state.items_held.push(data.item_index["quigley_the_wolf"]);
        let income = state.resolve_spin_effects();
        // dog->wolf: dog (1 + 2) * 3 (comedian) = 9 prev + 3 wolf = 12; comedian = 3; toddler = 1 * 3 = 3. Total = 18.
        assert_eq!(income, 18);
    }

    #[test]
    fn periodic_dud_brown_pepper_does_not_block_white_pepper() {
        let data = data();
        let mut state = RunState::new(&data, 108);
        let cat = data.symbol_id("cat").expect("cat");
        let flower = data.symbol_id("flower").expect("flower");
        state.deck.clear();
        state.deck.push(Symbol::new(cat, data.symbols[cat].base_value));
        state.deck.push(Symbol::new(flower, data.symbols[flower].base_value));
        state.deck.push(Symbol::new(cat, data.symbols[cat].base_value));
        state.items_held.push(data.item_index["brown_pepper"]);
        state.items_held.push(data.item_index["white_pepper"]);
        state.total_spins = 30;
        state.spins_left = 5;
        state.rng.begin_spin(31);
        state.add_dud_if_due();
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.board.slots[2] = Some(2);
        state.board.slots[3] = Some(3);
        let income = state.resolve_spin_effects();
        // Symbols pay 1 + 1 + 1 + 0 = 3 (multiple of 3), so white_pepper pays +3, plus periodic dud brown_pepper +1 = 7.
        assert_eq!(income, 7);
    }

    #[test]
    fn dove_growth_on_chemical_seven_and_spirit_follows_destroyed_cond_effects() {
        let data = data();
        // 1. dove + chemical_seven alone -> dove bonus stays 0
        let mut s1 = RunState::new(&data, 109);
        let dove = data.symbol_id("dove").expect("dove");
        let c7 = data.symbol_id("chemical_seven").expect("chemical_seven");
        s1.deck.clear();
        s1.deck.push(Symbol::new(dove, data.symbols[dove].base_value));
        s1.deck.push(Symbol::new(c7, data.symbols[c7].base_value));
        s1.board.slots[0] = Some(0);
        s1.board.slots[1] = Some(1);
        s1.resolve_spin_effects();
        assert_eq!(s1.deck.len(), 2);
        assert_eq!(s1.deck[0].bonus, 0);

        // 2. dove + spirit (at 3rd coin) + adjacent hooligan -> hooligan puts `destroyed == true` first -> dove bonus +1
        let mut s2 = RunState::new(&data, 110);
        let spirit = data.symbol_id("spirit").expect("spirit");
        let hooligan = data.symbol_id("hooligan").expect("hooligan");
        s2.deck.clear();
        s2.deck.push(Symbol::new(dove, data.symbols[dove].base_value));
        s2.deck.push(Symbol::new(spirit, data.symbols[spirit].base_value));
        s2.deck.push(Symbol::new(hooligan, data.symbols[hooligan].base_value));
        s2.deck[1].times_coins_given = 3;
        s2.board.slots[0] = Some(0);
        s2.board.slots[1] = Some(1);
        s2.board.slots[2] = Some(2);
        s2.resolve_spin_effects();
        assert_eq!(s2.deck[0].bonus, 1);

        // 2b. dove + spirit (at 3rd coin) + adjacent magic_key -> magic_key checks `chest` group first -> dove bonus stays 0
        let mut s2b = RunState::new(&data, 110);
        let magic_key = data.symbol_id("magic_key").expect("magic_key");
        s2b.deck.clear();
        s2b.deck.push(Symbol::new(dove, data.symbols[dove].base_value));
        s2b.deck.push(Symbol::new(spirit, data.symbols[spirit].base_value));
        s2b.deck.push(Symbol::new(magic_key, data.symbols[magic_key].base_value));
        s2b.deck[1].times_coins_given = 3;
        s2b.board.slots[0] = Some(0);
        s2b.board.slots[1] = Some(1);
        s2b.board.slots[2] = Some(2);
        s2b.resolve_spin_effects();
        assert_eq!(s2b.deck[0].bonus, 0);

        // 3. dove + bubble (at 2nd coin) + void_portal -> void_portal matches any symbol -> dove bonus +1
        let mut s3 = RunState::new(&data, 111);
        let bubble = data.symbol_id("bubble").expect("bubble");
        s3.deck.clear();
        s3.deck.push(Symbol::new(dove, data.symbols[dove].base_value));
        s3.deck.push(Symbol::new(bubble, data.symbols[bubble].base_value));
        s3.deck[1].times_coins_given = 2;
        s3.board.slots[0] = Some(0);
        s3.board.slots[1] = Some(1);
        s3.items_held.push(data.item_index["void_portal"]);
        s3.resolve_spin_effects();
        assert_eq!(s3.deck[0].bonus, 1);

        // 4. dove + bubble (at 2nd coin) + unrelated frying_pan (only eggs) -> dove bonus stays 0
        let mut s4 = RunState::new(&data, 112);
        s4.deck.clear();
        s4.deck.push(Symbol::new(dove, data.symbols[dove].base_value));
        s4.deck.push(Symbol::new(bubble, data.symbols[bubble].base_value));
        s4.deck[1].times_coins_given = 2;
        s4.board.slots[0] = Some(0);
        s4.board.slots[1] = Some(1);
        s4.items_held.push(data.item_index["frying_pan"]);
        s4.resolve_spin_effects();
        assert_eq!(s4.deck[0].bonus, 0);
    }

    #[test]
    fn wildcard_respects_fp22_and_corner_adjacency() {
        let data = data();
        let wildcard = data.symbol_id("wildcard").expect("wildcard");
        let diamond = data.symbol_id("diamond").expect("diamond");
        let coin = data.symbol_id("coin").expect("coin");

        // With FP 22, vertical neighbor below wildcard is NOT adjacent.
        let mut s1 = RunState::new(&data, 113);
        s1.fine_prints.push(22);
        s1.deck.clear();
        s1.deck.push(Symbol::new(wildcard, data.symbols[wildcard].base_value));
        s1.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
        s1.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        s1.board.slots[0] = Some(0); // (0, 0)
        s1.board.slots[5] = Some(1); // (0, 1) vertically below -> blocked by FP 22
        s1.board.slots[1] = Some(2); // (1, 0) horizontally adjacent -> value 1
        assert_eq!(s1.resolve_spin_effects(), 1 + 5 + 1);

        // With protractor_essence active (`spin_corner_adjacent`), a corner wildcard sees all board slots.
        let mut s2 = RunState::new(&data, 114);
        s2.essences_held.push(data.essence_index["protractor_essence"]);
        s2.deck.clear();
        s2.deck.push(Symbol::new(wildcard, data.symbols[wildcard].base_value));
        s2.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
        s2.board.slots[0] = Some(0); // corner (0, 0)
        s2.board.slots[14] = Some(1); // (4, 2) far away, seen via corner_adjacent
        assert_eq!(s2.resolve_spin_effects(), 5 + 5);
    }

    #[test]
    fn wildcard_sees_lemon_essence_empty_slot_bonus() {
        let data = data();
        let mut state = RunState::new(&data, 115);
        let wildcard = data.symbol_id("wildcard").expect("wildcard");
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        state.deck.push(Symbol::new(wildcard, data.symbols[wildcard].base_value));
        state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        state.essences_held.push(data.essence_index["lemon_essence"]);
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        // 18 empty slots * 4 = 72 from lemon_essence; wildcard copies max adjacent slot (empty = 4).
        assert_eq!(state.resolve_spin_effects(), 72 + 4 + 1);
    }

    #[test]
    fn robin_hood_and_crow_tax_evasion_and_fp16_timing() {
        let data = data();
        // Robin Hood (-4 initial) triggers tax_evasion_essence BEFORE its +25 payout -> 46.
        let mut s1 = RunState::new(&data, 116);
        let robin = data.symbol_id("robin_hood").expect("robin_hood");
        s1.deck.clear();
        s1.deck.push(Symbol::new(robin, data.symbols[robin].base_value));
        s1.deck[0].times_displayed = 4; // instant trigger on 4th display
        s1.essences_held.push(data.essence_index["tax_evasion_essence"]);
        s1.board.slots[0] = Some(0);
        assert_eq!(s1.resolve_spin_effects(), 46);
        assert!(!s1.has_essence("tax_evasion_essence"));

        // Crow starts at +2, drops to -1 on 4th display, then FP 16 reduces it to -2.
        let mut s2 = RunState::new(&data, 117);
        s2.fine_prints.push(16);
        let crow = data.symbol_id("crow").expect("crow");
        s2.deck.clear();
        s2.deck.push(Symbol::new(crow, data.symbols[crow].base_value));
        s2.deck[0].times_displayed = 4;
        s2.board.slots[0] = Some(0);
        assert_eq!(s2.resolve_spin_effects(), -2);
    }

    #[test]
    fn wine_matures_even_when_eaten_by_dwarf() {
        let data = data();
        let mut state = RunState::new(&data, 118);
        let dwarf = data.symbol_id("dwarf").expect("dwarf");
        let wine = data.symbol_id("wine").expect("wine");
        state.deck.clear();
        state.deck.push(Symbol::new(dwarf, data.symbols[dwarf].base_value));
        state.deck.push(Symbol::new(wine, data.symbols[wine].base_value));
        state.deck[1].times_displayed = 7; // preregister increments to 8th display
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        // Wine (base 2) matures (+1 -> 3) before dwarf consumes it for 3 * 10 = 30; dwarf pays 1 + 30 = 31, wine pays 3 -> 34.
        assert_eq!(state.resolve_spin_effects(), 34);
    }

    #[test]
    fn clumps_for_purple_pepper_and_rusty_gear_ignore_fp22() {
        let data = data();
        let mut state = RunState::new(&data, 119);
        state.fine_prints.push(22);
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        state.items_held.push(data.item_index["purple_pepper"]);
        state.items_held.push(data.item_index["rusty_gear"]);
        // Vertical 3-in-a-column clump at (0,0), (0,1), (0,2).
        state.board.slots[0] = Some(0);
        state.board.slots[5] = Some(1);
        state.board.slots[10] = Some(2);
        // 3 coins * 2 (rusty_gear) = 6, plus purple_pepper = 5 -> 11.
        assert_eq!(state.resolve_spin_effects(), 11);
    }

    #[test]
    fn removed_poslikes_keep_pre_registered_effects() {
        let data = data();
        // Diver at (1,0) removes corner anchor at (0,0); anchor still gets its +4 corner bonus.
        let mut s1 = RunState::new(&data, 120);
        let anchor = data.symbol_id("anchor").expect("anchor");
        let diver = data.symbol_id("diver").expect("diver");
        s1.deck.clear();
        s1.deck.push(Symbol::new(anchor, data.symbols[anchor].base_value));
        s1.deck.push(Symbol::new(diver, data.symbols[diver].base_value));
        s1.board.slots[0] = Some(0); // corner (0, 0)
        s1.board.slots[1] = Some(1); // (1, 0)
        // anchor (1 + 4 = 5) + diver (2 + 1 bonus = 3) = 8.
        assert_eq!(s1.resolve_spin_effects(), 8);

        // Diver at (0,0) removes crab at (1,0); crab still buffs crab at (2,0).
        let mut s2 = RunState::new(&data, 121);
        let crab = data.symbol_id("crab").expect("crab");
        s2.deck.clear();
        s2.deck.push(Symbol::new(diver, data.symbols[diver].base_value));
        s2.deck.push(Symbol::new(crab, data.symbols[crab].base_value));
        s2.deck.push(Symbol::new(crab, data.symbols[crab].base_value));
        s2.board.slots[0] = Some(0); // diver
        s2.board.slots[1] = Some(1); // removed crab (gets +3 from surviving crab -> 4)
        s2.board.slots[2] = Some(2); // surviving crab (gets +3 from removed crab -> 4)
        // diver (2 + 1 = 3) + crab1 (4) + crab2 (4) = 11.
        assert_eq!(s2.resolve_spin_effects(), 11);
    }

    #[test]
    fn lemon_bonus_on_destroyed_symbol_is_multiplied_by_buffing_powder() {
        let data = data();
        let mut state = RunState::new(&data, 122);
        let buffing_powder = data.symbol_id("buffing_powder").expect("buffing_powder");
        let spirit = data.symbol_id("spirit").expect("spirit");
        state.deck.clear();
        state.deck.push(Symbol::new(buffing_powder, data.symbols[buffing_powder].base_value));
        state.deck.push(Symbol::new(spirit, data.symbols[spirit].base_value));
        state.deck[1].times_coins_given = 3; // spirit self-destructs on spin
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.items_held.push(data.item_index["lemon"]);
        // buffing_powder becomes empty (+1) + spirit (6*2) + spirit empty (1*2)
        // + 2 adjacent empty slots ((0,1), (1,1): +2 each) + 16 remaining empty slots (16) = 35.
        assert_eq!(state.resolve_spin_effects(), 35);
    }

    #[test]
    fn dove_gets_dual_bonus_on_key_with_adjacent_consumer() {
        let data = data();
        let mut state = RunState::new(&data, 123);
        let dove = data.symbol_id("dove").expect("dove");
        let key = data.symbol_id("key").expect("key");
        let safe = data.symbol_id("safe").expect("safe");
        let miner = data.symbol_id("miner").expect("miner");
        state.deck.clear();
        state.deck.push(Symbol::new(dove, data.symbols[dove].base_value));
        state.deck.push(Symbol::new(key, data.symbols[key].base_value));
        state.deck.push(Symbol::new(safe, data.symbols[safe].base_value));
        state.deck.push(Symbol::new(miner, data.symbols[miner].base_value));
        state.board.slots[10] = Some(0); // dove (0, 2)
        state.board.slots[5] = Some(1);  // key (0, 1) adjacent to dove, safe, miner
        state.board.slots[0] = Some(2);  // safe (0, 0) not adjacent to dove
        state.board.slots[6] = Some(3);  // miner (1, 1) adjacent to key (not dove)
        state.resolve_spin_effects();
        // key gets both check_dove_conditionals (+1) and miner's destroyed==true effect (+1) -> dove +2.
        assert_eq!(state.deck[0].bonus, 2);
    }

    #[test]
    fn rusty_gear_triggers_after_coal_to_diamond_when_not_triggered_earlier() {
        let data = data();
        let mut state = RunState::new(&data, 124);
        let diamond = data.symbol_id("diamond").expect("diamond");
        let coal = data.symbol_id("coal").expect("coal");
        state.deck.clear();
        state.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
        state.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
        let mut c = Symbol::new(coal, data.symbols[coal].base_value);
        c.times_displayed = 20;
        state.deck.push(c);
        state.board.slots[0] = Some(0); // (0, 0) diamond
        state.board.slots[1] = Some(1); // (1, 0) diamond
        state.board.slots[2] = Some(2); // (2, 0) coal -> diamond
        state.items_held.push(data.item_index["rusty_gear"]);
        // All 3 diamonds form a clump after coal transforms: (5 + 2) * 2 * 3 = 42.
        assert_eq!(state.resolve_spin_effects(), 42);
    }

    #[test]
    fn lemon_on_destroyed_symbol_ignores_non_unconditional_multipliers() {
        let data = data();
        let mut state = RunState::new(&data, 125);
        let candy = data.symbol_id("candy").expect("candy");
        let toddler = data.symbol_id("toddler").expect("toddler");
        state.deck.clear();
        state.deck.push(Symbol::new(candy, data.symbols[candy].base_value));
        state.deck.push(Symbol::new(toddler, data.symbols[toddler].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.items_held.push(data.item_index["jackolantern"]);
        state.items_held.push(data.item_index["lemon"]);
        // candy: 1 * 2 = 2 (jackolantern multiplies candy, NOT the empty-cell lemon +1)
        // toddler (also halloween): (1 + 6) * 2 = 14
        // 19 empty cells (18 + destroyed candy): 19 * 1 = 19 -> total = 35 (not 36).
        assert_eq!(state.resolve_spin_effects(), 35);
    }

    #[test]
    fn fine_print_11_matches_godot_double_negative_on_spiritboxes() {
        let data = data();
        let mut state = RunState::new(&data, 126);
        let hooligan = data.symbol_id("hooligan").expect("hooligan");
        let urn = data.symbol_id("urn").expect("urn");
        state.deck.clear();
        state.deck.push(Symbol::new(hooligan, data.symbols[hooligan].base_value));
        state.deck.push(Symbol::new(urn, data.symbols[urn].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.fine_prints.push(11);
        state.fine_print_icons.insert(11, "urn".to_owned());
        state.resolve_spin_effects();
        assert_eq!(
            state.deck.iter().filter(|s| data.symbols[s.type_id as usize].name == "spirit").count(),
            2
        );
    }

    #[test]
    fn destroyed_light_bulb_still_doubles_mid_spin_coal_to_diamond() {
        let data = data();
        let mut state = RunState::new(&data, 127);
        let diamond = data.symbol_id("diamond").expect("diamond");
        let dame = data.symbol_id("dame").expect("dame");
        let light_bulb = data.symbol_id("light_bulb").expect("light_bulb");
        let coal = data.symbol_id("coal").expect("coal");
        state.deck.clear();
        state.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
        state.deck.push(Symbol::new(dame, data.symbols[dame].base_value));
        let mut bulb = Symbol::new(light_bulb, data.symbols[light_bulb].base_value);
        bulb.saved = 4;
        state.deck.push(bulb);
        let mut c = Symbol::new(coal, data.symbols[coal].base_value);
        c.times_displayed = 20;
        state.deck.push(c);
        state.board.slots[7] = Some(0);  // diamond (2, 1)
        state.board.slots[8] = Some(1);  // dame (3, 1)
        state.board.slots[13] = Some(2); // light_bulb (3, 2) -> destroyed on diamond (saved 4 -> 5)
        state.board.slots[14] = Some(3); // coal (4, 2) -> diamond mid-spin
        state.items_held.push(data.item_index["cleaning_rag"]);
        // diamond: (5+1+1)*2*2 = 28, dame: 2, light_bulb: 1, coal->diamond: (5+1+1)*2*2 = 28 -> 59.
        assert_eq!(state.resolve_spin_effects(), 59);
    }

    #[test]
    fn dove_protected_key_blocks_second_key_from_opening_same_chest() {
        let data = data();
        let mut state = RunState::new(&data, 128);
        let dove = data.symbol_id("dove").expect("dove");
        let key = data.symbol_id("key").expect("key");
        let lockbox = data.symbol_id("lockbox").expect("lockbox");
        state.deck.clear();
        state.deck.push(Symbol::new(dove, data.symbols[dove].base_value));
        state.deck.push(Symbol::new(key, data.symbols[key].base_value));
        state.deck.push(Symbol::new(key, data.symbols[key].base_value));
        state.deck.push(Symbol::new(lockbox, data.symbols[lockbox].base_value));
        state.board.slots[2] = Some(0);  // dove (2, 0)
        state.board.slots[6] = Some(1);  // key #1 (1, 1): adjacent to dove and lockbox
        state.board.slots[11] = Some(2); // key #2 (1, 2): adjacent to lockbox only
        state.board.slots[12] = Some(3); // lockbox (2, 2)
        // dove (2+1) + key #1 (1) + key #2 (1) + lockbox (1) = 6; lockbox stays unopened.
        assert_eq!(state.resolve_spin_effects(), 6);
        assert_eq!(state.deck.len(), 4);
        assert_eq!(state.deck[0].bonus, 1);
    }

    #[test]
    fn lemon_pays_again_when_newborn_is_destroyed_in_same_spin() {
        let data = data();
        let mut state = RunState::new(&data, 129);
        let dud = data.symbol_id("dud").expect("dud");
        let mrs_fruit = data.symbol_id("mrs_fruit").expect("mrs_fruit");
        let coconut = data.symbol_id("coconut").expect("coconut");
        state.deck.clear();
        for slot in 0..BOARD_SLOTS {
            let tid = match slot {
                13 => mrs_fruit,
                19 => coconut,
                _ => dud,
            };
            state.deck.push(Symbol::new(tid, data.symbols[tid].base_value));
            state.board.slots[slot] = Some(slot);
        }
        state.items_held.push(data.item_index["lemon"]);
        // mrs_fruit (2+2=4) + coconut (1) + coconut's empty slot lemon (1)
        // + newborn coconut_half (2) + coconut_half's empty slot lemon (1) = 9.
        assert_eq!(state.resolve_spin_effects(), 9);
    }

    #[test]
    fn comedian_with_dark_humor_multiplies_newborn_spirit() {
        let data = data();
        let mut state = RunState::new(&data, 130);
        let dud = data.symbol_id("dud").expect("dud");
        let comedian = data.symbol_id("comedian").expect("comedian");
        let urn = data.symbol_id("urn").expect("urn");
        let hooligan = data.symbol_id("hooligan").expect("hooligan");
        state.deck.clear();
        for slot in 0..BOARD_SLOTS {
            let tid = match slot {
                7 => comedian,
                13 => urn,
                17 => hooligan,
                _ => dud,
            };
            state.deck.push(Symbol::new(tid, data.symbols[tid].base_value));
            state.board.slots[slot] = Some(slot);
        }
        state.items_held.push(data.item_index["dark_humor"]);
        // comedian (3) + urn (1*3=3) + hooligan (2+6=8) + newborn spirit (6*3=18) = 32.
        assert_eq!(state.resolve_spin_effects(), 32);
    }

    #[test]
    fn fp26_and_fp16_apply_to_empty_cell_left_by_destroyed_very_rare() {
        let data = data();
        let mut state = RunState::new(&data, 131);
        let mega_chest = data.symbol_id("mega_chest").expect("mega_chest");
        let magic_key = data.symbol_id("magic_key").expect("magic_key");
        state.deck.clear();
        state.deck.push(Symbol::new(mega_chest, data.symbols[mega_chest].base_value));
        state.deck.push(Symbol::new(magic_key, data.symbols[magic_key].base_value));
        state.board.slots[1] = Some(0);
        state.board.slots[2] = Some(1);
        state.fine_prints.push(16);
        state.fine_prints.push(26);
        // mega_chest ((3 - 1 + 100) * 3 = 306) + magic_key (2) + mega_chest empty (-1 FP26 - 1 FP16 = -2) = 306.
        assert_eq!(state.resolve_spin_effects(), 306);
    }

    #[test]
    fn midas_bomb_only_triggers_dove_bonus_for_neighbors_with_destroyed_cond_effect() {
        let data = data();
        let mut state = RunState::new(&data, 132);
        let bomb = data.symbol_id("midas_bomb").expect("midas_bomb");
        let dog = data.symbol_id("dog").expect("dog");
        let dove = data.symbol_id("dove").expect("dove");
        let cat = data.symbol_id("cat").expect("cat");
        let anchor = data.symbol_id("anchor").expect("anchor");
        state.deck.clear();
        state.deck.push(Symbol::new(bomb, data.symbols[bomb].base_value));
        state.deck.push(Symbol::new(dog, data.symbols[dog].base_value));
        state.deck.push(Symbol::new(dog, data.symbols[dog].base_value));
        state.deck.push(Symbol::new(dove, data.symbols[dove].base_value));
        state.deck.push(Symbol::new(cat, data.symbols[cat].base_value));
        state.deck.push(Symbol::new(anchor, data.symbols[anchor].base_value));
        state.deck.push(Symbol::new(dove, data.symbols[dove].base_value));
        state.board.slots[5] = Some(0);  // midas_bomb (0, 1)
        state.board.slots[1] = Some(1);  // dog #1 (1, 0): no consumer neighbor
        state.board.slots[6] = Some(2);  // dog #2 (1, 1): adjacent to cat
        state.board.slots[2] = Some(3);  // dove #1 (2, 0): sees dog #1 & dog #2
        state.board.slots[10] = Some(4); // cat (0, 2): no consumer neighbor
        state.board.slots[11] = Some(5); // anchor (1, 2): adjacent to cat
        state.board.slots[16] = Some(6); // dove #2 (1, 3): sees cat & anchor
        state.resolve_spin_effects();
        // midas_bomb (index 0) is removed after self-destruction, shifting dove indices by -1.
        assert_eq!(state.deck[2].bonus, 1);
        assert_eq!(state.deck[5].bonus, 1);
    }

    #[test]
    fn mixed_dead_and_alive_same_type_consumers_only_pay_first_group() {
        let data = data();
        // Subcase A: destroyed toddler (4, 1) precedes alive toddler (3, 2) in row-major order.
        let mut state = RunState::new(&data, 133);
        let zaroff = data.symbol_id("general_zaroff").expect("general_zaroff");
        let toddler = data.symbol_id("toddler").expect("toddler");
        let candy = data.symbol_id("candy").expect("candy");
        state.deck.clear();
        state.deck.push(Symbol::new(zaroff, data.symbols[zaroff].base_value));
        state.deck.push(Symbol::new(toddler, data.symbols[toddler].base_value));
        state.deck.push(Symbol::new(candy, data.symbols[candy].base_value));
        state.deck.push(Symbol::new(toddler, data.symbols[toddler].base_value));
        state.board.slots[4] = Some(0);  // general_zaroff (4, 0)
        state.board.slots[9] = Some(1);  // toddler #1 (4, 1) - destroyed, row-major slot 9
        state.board.slots[8] = Some(2);  // candy (3, 1)
        state.board.slots[13] = Some(3); // toddler #2 (3, 2) - alive, row-major slot 13
        // zaroff (1 + 25 = 26) + toddler #1 (1 + 6 = 7) + candy (1) + toddler #2 (1, suppressed) = 35.
        assert_eq!(state.resolve_spin_effects(), 35);

        // Subcase B: alive mrs_fruit (0, 0) precedes destroyed mrs_fruit (1, 1) in row-major order.
        let mut state2 = RunState::new(&data, 134);
        let mrs_fruit = data.symbol_id("mrs_fruit").expect("mrs_fruit");
        let banana = data.symbol_id("banana").expect("banana");
        state2.deck.clear();
        state2.deck.push(Symbol::new(mrs_fruit, data.symbols[mrs_fruit].base_value));
        state2.deck.push(Symbol::new(mrs_fruit, data.symbols[mrs_fruit].base_value));
        state2.deck.push(Symbol::new(banana, data.symbols[banana].base_value));
        state2.deck.push(Symbol::new(zaroff, data.symbols[zaroff].base_value));
        state2.board.slots[0] = Some(0);  // mrs_fruit #1 (0, 0) - alive, row-major slot 0
        state2.board.slots[6] = Some(1);  // mrs_fruit #2 (1, 1) - destroyed, row-major slot 6
        state2.board.slots[5] = Some(2);  // banana (0, 1)
        state2.board.slots[12] = Some(3); // general_zaroff (2, 1)
        state2.resolve_spin_effects();
        // mrs_fruit #2 is destroyed (index 1 removed); survivor mrs_fruit #1 keeps +1 bonus.
        assert_eq!(state2.deck[0].bonus, 1);
    }

    #[test]
    fn buffing_powder_scales_amethyst_and_pear_growth_with_capsule_machine() {
        let data = data();
        let mut state = RunState::new(&data, 135);
        let powder = data.symbol_id("buffing_powder").expect("buffing_powder");
        let amethyst = data.symbol_id("amethyst").expect("amethyst");
        state.deck.clear();
        state.deck.push(Symbol::new(powder, data.symbols[powder].base_value));
        state.deck.push(Symbol::new(amethyst, data.symbols[amethyst].base_value));
        state.board.slots[0] = Some(0);
        state.board.slots[1] = Some(1);
        state.items_held.push(data.item_index["capsule_machine"]);
        state.items_held.push(data.item_index["capsule_machine"]);
        state.essences_held.push(data.essence_index["capsule_machine_essence"]);
        // Two capsule_machines + capsule_machine_essence give multiplier 2^(2*2*3) = 4096,
        // while amethyst permanent growth checks presence once per type: 1 * 2 * 3 = +6 -> (1 + 6) * 4096 = 28672.
        assert_eq!(state.resolve_spin_effects(), 28672);
        assert_eq!(state.deck[0].bonus, 6);
    }

    #[test]
    fn wildcard_and_copycat_copy_post_spawn_slot_values_and_skip_destroyed_wildcards() {
        let data = data();
        // Subcase A: wildcard adjacent to urn -> spirit on a full board with lemon copies 1 + 1 + 6 = 8.
        let mut state = RunState::new(&data, 136);
        let wildcard = data.symbol_id("wildcard").expect("wildcard");
        let urn = data.symbol_id("urn").expect("urn");
        let hooligan = data.symbol_id("hooligan").expect("hooligan");
        let dud = data.symbol_id("dud").expect("dud");
        state.deck.clear();
        state.deck.push(Symbol::new(wildcard, data.symbols[wildcard].base_value));
        state.deck.push(Symbol::new(urn, data.symbols[urn].base_value));
        state.deck.push(Symbol::new(hooligan, data.symbols[hooligan].base_value));
        for slot in 0..3 {
            state.board.slots[slot] = Some(slot);
        }
        for slot in 3..BOARD_SLOTS {
            state.deck.push(Symbol::new(dud, data.symbols[dud].base_value));
            state.board.slots[slot] = Some(slot);
        }
        state.items_held.push(data.item_index["lemon"]);
        // hooligan (8) + urn->spirit slot (1 + 1 + 6 = 8) + wildcard (8) = 24.
        assert_eq!(state.resolve_spin_effects(), 24);

        // Subcase B: destroyed copycat cat loses wildcarded status on destruction (`change_type("empty")`).
        let mut state2 = RunState::new(&data, 137);
        let diamond = data.symbol_id("diamond").expect("diamond");
        let cat = data.symbol_id("cat").expect("cat");
        let bomb = data.symbol_id("midas_bomb").expect("midas_bomb");
        state2.deck.clear();
        state2.deck.push(Symbol::new(dud, data.symbols[dud].base_value));
        state2.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
        state2.deck.push(Symbol::new(cat, data.symbols[cat].base_value));
        state2.deck.push(Symbol::new(bomb, data.symbols[bomb].base_value));
        for slot in 0..4 {
            state2.board.slots[slot] = Some(slot);
        }
        for slot in 4..BOARD_SLOTS {
            state2.deck.push(Symbol::new(dud, data.symbols[dud].base_value));
            state2.board.slots[slot] = Some(slot);
        }
        state2.items_held.push(data.item_index["copycat"]);
        // diamond (5) + bombed cat (1 * 7 = 7, not copying diamond) = 12.
        assert_eq!(state2.resolve_spin_effects(), 12);
    }

    #[test]
    fn peppers_latch_across_dealt_and_post_coal_transformation_boards() {
        let data = data();
        let diamond = data.symbol_id("diamond").expect("diamond");
        let coal = data.symbol_id("coal").expect("coal");

        // 1. Two diamonds + one maturing coal: dealt max_same == 2 (< 3) latches cyan_pepper (+3),
        //    and post-transformation max_same == 3 latches green_pepper (+3).
        let mut s1 = RunState::new(&data, 138);
        s1.deck.clear();
        s1.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
        s1.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
        let mut mat_coal = Symbol::new(coal, data.symbols[coal].base_value);
        mat_coal.times_displayed = 20;
        s1.deck.push(mat_coal);
        s1.board.slots[0] = Some(0);
        s1.board.slots[1] = Some(1);
        s1.board.slots[2] = Some(2);
        s1.items_held.push(data.item_index["cyan_pepper"]);
        s1.items_held.push(data.item_index["green_pepper"]);
        // 3 diamonds (7 * 3 = 21) + cyan_pepper (3) + green_pepper (3) = 27.
        assert_eq!(s1.resolve_spin_effects(), 27);

        // 2. Two young coals + one maturing coal clumped: dealt board latches green_pepper (+3) and purple_pepper (+5).
        let mut s2 = RunState::new(&data, 139);
        s2.deck.clear();
        s2.deck.push(Symbol::new(coal, data.symbols[coal].base_value));
        s2.deck.push(Symbol::new(coal, data.symbols[coal].base_value));
        let mut mat_coal2 = Symbol::new(coal, data.symbols[coal].base_value);
        mat_coal2.times_displayed = 20;
        s2.deck.push(mat_coal2);
        s2.board.slots[0] = Some(0);
        s2.board.slots[1] = Some(1);
        s2.board.slots[2] = Some(2);
        s2.items_held.push(data.item_index["green_pepper"]);
        s2.items_held.push(data.item_index["purple_pepper"]);
        // 1 diamond (5) + green_pepper (3) + purple_pepper (5) = 13.
        assert_eq!(s2.resolve_spin_effects(), 13);
    }

    #[test]
    fn find_removable_symbol_follows_reel_icon_array_order() {
        let data = data();
        let pearl = data.symbol_id("pearl").expect("pearl");
        let coin = data.symbol_id("coin").expect("coin");
        let mut state = RunState::new(&data, 140);
        state.deck.clear();
        state.deck.push(Symbol::new(pearl, data.symbols[pearl].base_value)); // 0: off-screen earlier in reel 0
        state.deck.push(Symbol::new(pearl, data.symbols[pearl].base_value)); // 1: visible later in reel 0
        state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        state.board.initialized = true;
        state.board.reels[0] = vec![Some(0), Some(2), Some(2), Some(2), Some(1), Some(2)];
        state.board.positions[0] = vec![-1, 0, 1, 2, 3, 4];
        state.board.sync_slots();
        assert_eq!(state.find_removable_symbol_by_name("pearl"), Some(0));
    }

    #[test]
    fn gone_tomb_and_oyster_still_roll_spin_spawn_with_conveyor_belt() {
        let data = data();
        let hooligan = data.symbol_id("hooligan").expect("hooligan");
        let tomb = data.symbol_id("tomb").expect("tomb");
        let diver = data.symbol_id("diver").expect("diver");
        let oyster = data.symbol_id("oyster").expect("oyster");

        let mut s1 = RunState::new(&data, 142);
        s1.deck.clear();
        s1.deck.push(Symbol::new(hooligan, data.symbols[hooligan].base_value));
        s1.deck.push(Symbol::new(tomb, data.symbols[tomb].base_value));
        s1.board.slots[0] = Some(0);
        s1.board.slots[1] = Some(1);
        s1.items_held.push(data.item_index["conveyor_belt"]);
        s1.essences_held.push(data.essence_index["conveyor_belt_essence"]);
        // Verify it runs cleanly without panicking and spawns at least tomb death spirits (4).
        let _ = s1.resolve_spin_effects();
        assert!(s1.deck.iter().filter(|sym| data.symbols[sym.type_id as usize].name == "spirit").count() >= 4);

        let mut s2 = RunState::new(&data, 143);
        s2.deck.clear();
        s2.deck.push(Symbol::new(diver, data.symbols[diver].base_value));
        s2.deck.push(Symbol::new(oyster, data.symbols[oyster].base_value));
        s2.board.slots[0] = Some(0);
        s2.board.slots[1] = Some(1);
        let _ = s2.resolve_spin_effects();
        assert!(s2.deck.iter().any(|sym| data.symbols[sym.type_id as usize].name == "pearl"));
    }

    #[test]
    fn rusty_gear_essence_triggers_incrementally_during_quigley_dog_conversions() {
        let data = data();
        let wolf = data.symbol_id("wolf").expect("wolf");
        let dog = data.symbol_id("dog").expect("dog");
        let mut state = RunState::new(&data, 144);
        state.deck.clear();
        state.deck.push(Symbol::new(wolf, data.symbols[wolf].base_value)); // 0: (2, 1) -> slot 7
        state.deck.push(Symbol::new(dog, data.symbols[dog].base_value));   // 1: (1, 2) -> slot 11
        state.deck.push(Symbol::new(dog, data.symbols[dog].base_value));   // 2: (1, 3) -> slot 16
        state.deck.push(Symbol::new(dog, data.symbols[dog].base_value));   // 3: (3, 2) -> slot 13
        state.board.slots[7] = Some(0);
        state.board.slots[11] = Some(1);
        state.board.slots[16] = Some(2);
        state.board.slots[13] = Some(3);
        state.items_held.push(data.item_index["quigley_the_wolf"]);
        state.essences_held.push(data.essence_index["rusty_gear_essence"]);
        let _ = state.resolve_spin_effects();
        assert!((state.deck[0].perm_mult - 1.5).abs() < 1e-9);
        assert!((state.deck[1].perm_mult - 1.5).abs() < 1e-9);
        assert!((state.deck[2].perm_mult - 1.5).abs() < 1e-9);
        assert!((state.deck[3].perm_mult - 1.0).abs() < 1e-9);
        assert!(!state.has_essence("rusty_gear_essence"));
    }

    #[test]
    fn lefty_the_rabbit_multiplies_newborn_rabbit_fluff_in_leftmost_column() {
        let data = data();
        let rabbit = data.symbol_id("rabbit").expect("rabbit");
        let fluff = data.symbol_id("rabbit_fluff").expect("rabbit_fluff");
        let mut state = RunState::new(&data, 147);
        state.deck.clear();
        state.deck.push(Symbol::new(rabbit, data.symbols[rabbit].base_value));
        state.deck.push(Symbol::new(fluff, data.symbols[fluff].base_value));
        state.board.slots[0] = Some(0);
        state.items_held.push(data.item_index["lefty_the_rabbit"]);
        let mut states = HashMap::new();
        states.insert(
            1,
            SpawnedValue {
                sum: data.symbols[fluff].base_value,
                mult: 1.0,
                saved: 0,
                exit: SymbolExit::Present,
                visible: true,
            },
        );
        state.board.slots[5] = Some(1);
        state.apply_spawn_item_bonuses(1, &mut states);
        assert!((states[&1].mult - 2.0).abs() < 1e-9);
    }

    #[test]
    fn looting_glove_essence_consumed_in_main_pass_does_not_boost_newborn_box() {
        let data = data();
        let key = data.symbol_id("key").expect("key");
        let lockbox = data.symbol_id("lockbox").expect("lockbox");
        let capsule = data.symbol_id("time_capsule").expect("time_capsule");
        let void_stone = data.symbol_id("void_stone").expect("void_stone");
        let dud = data.symbol_id("dud").expect("dud");
        let mut verified = false;
        for seed in 1..50u64 {
            let mut s = RunState::new(&data, seed);
            s.deck.clear();
            s.deck.push(Symbol::new(lockbox, data.symbols[lockbox].base_value));
            s.deck.push(Symbol::new(key, data.symbols[key].base_value));
            let mut cap = Symbol::new(capsule, data.symbols[capsule].base_value);
            cap.times_displayed = 1;
            s.deck.push(cap);
            s.board.slots[0] = Some(0);
            s.board.slots[1] = Some(1);
            for slot in 2..19 {
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
            s.board.slots[19] = Some(2);
            s.destroyed_history.push(void_stone as u16);
            s.essences_held.push(data.essence_index["looting_glove_essence"]);
            let income = s.resolve_spin_effects();
            if income == 65 || income == 85 {
                // lockbox ((1 + 15) * 3.5 = 56) + key (1) + time_capsule (0) + newborn void_stone (8, NOT 28) = 65.
                assert_eq!(income, 65);
                assert!(!s.has_essence("looting_glove_essence"));
                verified = true;
                break;
            }
        }
        assert!(verified);
    }

    #[test]
    fn oil_can_does_not_auto_respin_under_manual_decisions() {
        let data = data();
        let mut state = RunState::new(&data, 27);
        state.manual_decisions = true;
        let coin = data.symbol_id("coin").expect("coin");
        state.deck.clear();
        for _ in 0..20 {
            state.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        }
        let oil_can = data.item_index["oil_can"];
        state.items_held.push(oil_can);
        state.item_saved.insert(oil_can, 4);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 20);
        assert!(state.spin_column_mult.iter().all(|&m| (m - 1.0).abs() < 1e-9));
    }

    #[test]
    fn newborn_hex_of_draining_destroyed_by_eldritch_beast_does_not_drain_it() {
        let data = data();
        let eldritch = data.symbol_id("eldritch_beast").expect("eldritch_beast");
        let time_capsule = data.symbol_id("time_capsule").expect("time_capsule");
        let hex_draining = data.symbol_id("hex_of_draining").expect("hex_of_draining");
        let dud = data.symbol_id("dud").expect("dud");
        for seed in 1..40u64 {
            let mut s = RunState::new(&data, seed);
            s.deck.clear();
            s.deck.push(Symbol::new(eldritch, data.symbols[eldritch].base_value));
            let mut cap = Symbol::new(time_capsule, 0);
            cap.times_displayed = 1;
            s.deck.push(cap);
            s.board.slots = [None; BOARD_SLOTS];
            s.board.slots[8] = Some(0);
            s.board.slots[13] = Some(1);
            for slot in 0..BOARD_SLOTS {
                if s.board.slots[slot].is_some() {
                    continue;
                }
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
            s.destroyed_history.push(hex_draining as u16);
            let income = s.resolve_spin_effects();
            // eldritch_beast (4 + 1 from destroyed_history + 1 from newborn hex_of_draining = 6) + hex_of_draining (3) = 9; never drained to 3.
            assert_eq!(income, 9, "seed {seed} drained eldritch_beast");
        }
    }

    #[test]
    fn newborn_hex_of_draining_drains_adjacent_symbol() {
        let data = data();
        let cat = data.symbol_id("cat").expect("cat");
        let time_capsule = data.symbol_id("time_capsule").expect("time_capsule");
        let hex_draining = data.symbol_id("hex_of_draining").expect("hex_of_draining");
        let dud = data.symbol_id("dud").expect("dud");
        let mut drained = false;
        let mut undrained = false;
        for seed in 1..40u64 {
            let mut s = RunState::new(&data, seed);
            s.deck.clear();
            s.deck.push(Symbol::new(cat, data.symbols[cat].base_value));
            let mut cap = Symbol::new(time_capsule, 0);
            cap.times_displayed = 1;
            s.deck.push(cap);
            s.board.slots = [None; BOARD_SLOTS];
            s.board.slots[0] = Some(0);
            s.board.slots[1] = Some(1);
            for slot in 2..BOARD_SLOTS {
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
            s.destroyed_history.push(hex_draining as u16);
            let income = s.resolve_spin_effects();
            if income == 3 {
                drained = true;
            } else if income == 4 {
                undrained = true;
            }
        }
        assert!(drained && undrained, "expected newborn hex_of_draining to drain cat (income=3) on some seeds and miss (income=4) on others");
    }

    #[test]
    fn destroyed_dwarf_consumption_bonus_is_not_multiplied_by_dwarven_anvil() {
        let data = data();
        let mut s = RunState::new(&data, 1);
        let zaroff = data.symbol_id("general_zaroff").expect("general_zaroff");
        let beer = data.symbol_id("beer").expect("beer");
        let dwarf = data.symbol_id("dwarf").expect("dwarf");
        let dud = data.symbol_id("dud").expect("dud");
        s.deck.clear();
        s.deck.push(Symbol::new(zaroff, data.symbols[zaroff].base_value));
        s.deck.push(Symbol::new(beer, data.symbols[beer].base_value));
        s.deck.push(Symbol::new(dwarf, data.symbols[dwarf].base_value));
        s.board.slots = [None; BOARD_SLOTS];
        s.board.slots[9] = Some(0);
        s.board.slots[12] = Some(1);
        s.board.slots[13] = Some(2);
        for slot in 0..BOARD_SLOTS {
            if s.board.slots[slot].is_some() {
                continue;
            }
            s.deck.push(Symbol::new(dud, 0));
            s.board.slots[slot] = Some(s.deck.len() - 1);
        }
        s.items_held.push(data.item_index["dwarven_anvil"]);
        let income = s.resolve_spin_effects();
        // zaroff (1 + 25 = 26) + beer (1) + dwarf (1*2 + 10 = 12, NOT 22) = 39.
        assert_eq!(income, 39);
    }

    #[test]
    fn three_cultists_receive_threshold_bonus() {
        let data = data();
        let mut s = RunState::new(&data, 1);
        let cultist = data.symbol_id("cultist").expect("cultist");
        let dud = data.symbol_id("dud").expect("dud");
        s.deck.clear();
        for _ in 0..3 {
            s.deck.push(Symbol::new(cultist, data.symbols[cultist].base_value));
        }
        s.board.slots = [None; BOARD_SLOTS];
        s.board.slots[0] = Some(0);
        s.board.slots[1] = Some(1);
        s.board.slots[2] = Some(2);
        for slot in 3..BOARD_SLOTS {
            s.deck.push(Symbol::new(dud, 0));
            s.board.slots[slot] = Some(s.deck.len() - 1);
        }
        let income = s.resolve_spin_effects();
        // 3 cultists: base 0 + 2 (other cultists) + 1 (>= 3 threshold) = 3 each -> 9.
        assert_eq!(income, 9);
    }

    #[test]
    fn lemon_essence_does_not_pay_on_drained_destroyed_slot() {
        let data = data();
        let hex_draining = data.symbol_id("hex_of_draining").expect("hex_of_draining");
        let hex_destruction = data.symbol_id("hex_of_destruction").expect("hex_of_destruction");
        let dud = data.symbol_id("dud").expect("dud");
        let mut verified = false;
        for seed in 1..200u64 {
            let mut s = RunState::new(&data, seed);
            s.deck.clear();
            s.deck.push(Symbol::new(hex_draining, data.symbols[hex_draining].base_value));
            s.deck.push(Symbol::new(hex_destruction, data.symbols[hex_destruction].base_value));
            s.deck.push(Symbol::new(dud, 0));
            s.board.slots = [None; BOARD_SLOTS];
            s.board.slots[0] = Some(0);
            s.board.slots[2] = Some(1);
            s.board.slots[1] = Some(2);
            // Leave slots 5, 6, 7 empty so survivor_empty_count reaches 4 when slot 1 is destroyed,
            // and hex_of_draining/hex_of_destruction can only target slot 1 (non-empty).
            for slot in 3..BOARD_SLOTS {
                if matches!(slot, 5 | 6 | 7) {
                    continue;
                }
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
            s.essences_held.push(data.essence_index["lemon_essence"]);
            let income = s.resolve_spin_effects();
            if s.board.slots[1].is_none() && income == 18 {
                // Both hexes (3+3=6) + 3 pre-empty slots * 4 = 12 => 18; drained destroyed slot 1 adds 0 (not 4).
                verified = true;
                break;
            }
        }
        assert!(verified);
    }

    #[test]
    fn newborn_symbol_placed_in_drained_slot_remains_drained() {
        let data = data();
        let hex_draining = data.symbol_id("hex_of_draining").expect("hex_of_draining");
        let ore = data.symbol_id("ore").expect("ore");
        let miner = data.symbol_id("miner").expect("miner");
        let dud = data.symbol_id("dud").expect("dud");
        let mut verified = false;
        for seed in 1..200u64 {
            let mut s = RunState::new(&data, seed);
            s.deck.clear();
            s.deck.push(Symbol::new(hex_draining, data.symbols[hex_draining].base_value));
            s.deck.push(Symbol::new(ore, data.symbols[ore].base_value));
            s.deck.push(Symbol::new(miner, data.symbols[miner].base_value));
            s.board.slots = [None; BOARD_SLOTS];
            s.board.slots[0] = Some(0);
            s.board.slots[1] = Some(1);
            s.board.slots[2] = Some(2);
            // Leave slots 5, 6 empty so hex_of_draining only targets non-empty slot 1 (ore).
            for slot in 3..BOARD_SLOTS {
                if matches!(slot, 5 | 6) {
                    continue;
                }
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
            let income = s.resolve_spin_effects();
            if s.board.slots[1].is_some()
                && s.board.slots[5].is_none()
                && s.board.slots[6].is_none()
                && income == 24
            {
                // hex_of_draining (3) + drained ore (0) + miner (1 + 20 = 21) + newborn gem in drained slot 1 (0) = 24.
                verified = true;
                break;
            }
        }
        assert!(verified);
    }

    #[test]
    fn surviving_arrow_multiplies_newborn_coconut_half_eaten_by_monkey() {
        let data = data();
        let arrow = data.symbol_id("bronze_arrow").expect("bronze_arrow");
        let coconut = data.symbol_id("coconut").expect("coconut");
        let monkey = data.symbol_id("monkey").expect("monkey");
        let dud = data.symbol_id("dud").expect("dud");
        let mut verified = false;
        for seed in 1..200u64 {
            let mut s = RunState::new(&data, seed);
            s.deck.clear();
            s.deck.push(Symbol::new(arrow, 0));
            s.deck.push(Symbol::new(coconut, data.symbols[coconut].base_value));
            s.deck.push(Symbol::new(monkey, data.symbols[monkey].base_value));
            s.board.slots = [None; BOARD_SLOTS];
            s.board.slots[0] = Some(0); // bronze_arrow at (0,0)
            s.board.slots[1] = Some(1); // coconut at (1,0)
            s.board.slots[2] = Some(2); // monkey at (2,0)
            // Keep slot 6 empty? No, fill 3..19 with dud so coconut_half spawns into freed slot 1 (in arrow beam!).
            for slot in 3..BOARD_SLOTS {
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
            let income = s.resolve_spin_effects();
            // When arrow at (0,0) points right (+x): coconut (1*2=2) + visible coconut_half at slot 1 (2*2=4)
            // + monkey at slot 2 ((1 + 2*6 + 4*6)*2 = 74) = 80 (without fix: coconut_half=2, monkey=50 -> 54).
            if income == 80 {
                verified = true;
                break;
            }
        }
        assert!(verified);
    }

    #[test]
    fn destroyed_hex_of_destruction_still_destroys_registered_target() {
        let data = data();
        let hex_destruction = data.symbol_id("hex_of_destruction").expect("hex_of_destruction");
        let eldritch = data.symbol_id("eldritch_beast").expect("eldritch_beast");
        let diamond = data.symbol_id("diamond").expect("diamond");
        let dud = data.symbol_id("dud").expect("dud");
        let mut verified = false;
        for seed in 1..100u64 {
            let mut s = RunState::new(&data, seed);
            s.deck.clear();
            s.deck.push(Symbol::new(hex_destruction, data.symbols[hex_destruction].base_value));
            s.deck.push(Symbol::new(eldritch, data.symbols[eldritch].base_value));
            s.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
            s.board.slots = [None; BOARD_SLOTS];
            s.board.slots[1] = Some(0); // hex_of_destruction at (1,0)
            s.board.slots[5] = Some(1); // eldritch_beast at (0,1), destroys hex at slot 1
            s.board.slots[7] = Some(2); // diamond at (2,1), adjacent to hex at slot 1
            for slot in 0..BOARD_SLOTS {
                if s.board.slots[slot].is_some() {
                    continue;
                }
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
            s.resolve_spin_effects();
            if s.board.slots[1].is_none() && s.board.slots[7].is_none() {
                verified = true;
                break;
            }
        }
        assert!(verified);
    }

    #[test]
    fn key_opens_adjacent_lockbox_and_destroys_itself_before_lockpick() {
        let data = data();
        let lockbox = data.symbol_id("lockbox").expect("lockbox");
        let key = data.symbol_id("key").expect("key");
        let dud = data.symbol_id("dud").expect("dud");
        for seed in 1..30u64 {
            let mut s = RunState::new(&data, seed);
            s.deck.clear();
            s.deck.push(Symbol::new(lockbox, data.symbols[lockbox].base_value));
            s.deck.push(Symbol::new(key, data.symbols[key].base_value));
            s.board.slots = [None; BOARD_SLOTS];
            s.board.slots[1] = Some(0);
            s.board.slots[7] = Some(1);
            for slot in 0..BOARD_SLOTS {
                if s.board.slots[slot].is_some() {
                    continue;
                }
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
            s.items_held.push(data.item_index["lockpick"]);
            s.resolve_spin_effects();
            assert!(
                s.board.slots[1].is_none() && s.board.slots[7].is_none(),
                "seed {seed}: key must open lockbox and destroy itself before lockpick"
            );
        }
    }

    #[test]
    fn destroyed_diamond_still_receives_eachother_bonus() {
        let data = data();
        let diamond = data.symbol_id("diamond").expect("diamond");
        let hex_destruction = data.symbol_id("hex_of_destruction").expect("hex_of_destruction");
        let dud = data.symbol_id("dud").expect("dud");
        let mut verified = false;
        for seed in 1..100u64 {
            let mut s = RunState::new(&data, seed);
            s.deck.clear();
            s.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
            s.deck.push(Symbol::new(hex_destruction, data.symbols[hex_destruction].base_value));
            s.deck.push(Symbol::new(diamond, data.symbols[diamond].base_value));
            s.board.slots = [None; BOARD_SLOTS];
            s.board.slots[0] = Some(0);
            s.board.slots[1] = Some(1);
            s.board.slots[2] = Some(2);
            for slot in 3..BOARD_SLOTS {
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
            let income = s.resolve_spin_effects();
            if s.board.slots[2].is_none() && s.board.slots[0].is_some() {
                // Both diamonds (5 + 1 = 6 each) + hex_of_destruction (3) = 15 (not 14).
                assert_eq!(income, 15);
                verified = true;
                break;
            }
        }
        assert!(verified);
    }

    #[test]
    fn fine_print_37_disables_hustler_self_destruct_and_pool_ball_grant() {
        let data = data();
        let mut s = RunState::new(&data, 1);
        let hustler = data.symbol_id("hustler").expect("hustler");
        let dud = data.symbol_id("dud").expect("dud");
        s.deck.clear();
        s.deck.push(Symbol::new(hustler, data.symbols[hustler].base_value));
        s.board.slots = [None; BOARD_SLOTS];
        s.board.slots[0] = Some(0);
        for slot in 1..BOARD_SLOTS {
            s.deck.push(Symbol::new(dud, 0));
            s.board.slots[slot] = Some(s.deck.len() - 1);
        }
        s.dynamic_clause37 = true;
        s.fine_prints.push(37);
        s.fine_print_icons.insert(37, "hustler".to_owned());
        let income = s.resolve_spin_effects();
        assert_eq!(income, -7);
        assert!(s.board.slots[0].is_some());
        assert!(!s.has_item("pool_ball"));
    }

    #[test]
    fn fine_print_8_hex_of_destruction_only_doubles_chance_after_hex_turn() {
        let data = data();
        let hex_destruction = data.symbol_id("hex_of_destruction").expect("hex_of_destruction");
        let dud = data.symbol_id("dud").expect("dud");
        let mut before_hits = 0usize;
        let mut after_hits = 0usize;
        for seed in 1000..1200u64 {
            let mut s1 = RunState::new(&data, seed);
            s1.deck.clear();
            s1.deck.push(Symbol::new(dud, 0));
            s1.deck.push(Symbol::new(hex_destruction, data.symbols[hex_destruction].base_value));
            s1.board.slots = [None; BOARD_SLOTS];
            s1.board.slots[2] = Some(0); // dud BEFORE hex in column-major order
            s1.board.slots[3] = Some(1); // hex_of_destruction
            s1.fine_prints.push(8);
            s1.fine_print_icons.insert(8, "hex_of_destruction".to_owned());
            s1.resolve_spin_effects();
            if s1.board.slots[2].is_none() {
                before_hits += 1;
            }

            let mut s2 = RunState::new(&data, seed);
            s2.deck.clear();
            s2.deck.push(Symbol::new(hex_destruction, data.symbols[hex_destruction].base_value));
            s2.deck.push(Symbol::new(dud, 0));
            s2.board.slots = [None; BOARD_SLOTS];
            s2.board.slots[3] = Some(0); // hex_of_destruction
            s2.board.slots[8] = Some(1); // dud AFTER hex in column-major order
            s2.fine_prints.push(8);
            s2.fine_print_icons.insert(8, "hex_of_destruction".to_owned());
            s2.resolve_spin_effects();
            if s2.board.slots[8].is_none() {
                after_hits += 1;
            }
        }
        assert!(before_hits < 90, "before_hits={before_hits} should be ~30%");
        assert!(after_hits >= 100, "after_hits={after_hits} should be ~60%");
    }

    #[test]
    fn arrow_multiplies_quigley_dog_prev_form_income() {
        let data = data();
        let dog = data.symbol_id("dog").expect("dog");
        let toddler = data.symbol_id("toddler").expect("toddler");
        let arrow = data.symbol_id("bronze_arrow").expect("bronze_arrow");
        let dud = data.symbol_id("dud").expect("dud");
        let mut verified = false;
        for seed in 1..200u64 {
            let mut s = RunState::new(&data, seed);
            s.deck.clear();
            s.deck.push(Symbol::new(dog, data.symbols[dog].base_value));
            s.deck.push(Symbol::new(toddler, data.symbols[toddler].base_value));
            s.deck.push(Symbol::new(arrow, 0));
            s.board.slots = [None; BOARD_SLOTS];
            s.board.slots[1] = Some(0); // dog at (1,0) -> wolf (2 + 1 = 3), prev dog (1 + 2 = 3)
            s.board.slots[5] = Some(1); // toddler at (0,1)
            s.board.slots[7] = Some(2); // bronze_arrow at (2,1)
            for slot in 0..BOARD_SLOTS {
                if s.board.slots[slot].is_some() {
                    continue;
                }
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
            s.items_held.push(data.item_index["quigley_the_wolf"]);
            let income = s.resolve_spin_effects();
            // When bronze_arrow at (2,1) points up-left at slot 1 (1,0):
            // prev dog (3 * 2 = 6) + wolf (3 * 2 = 6) + toddler (1) = 13 (not 10).
            if income == 13 {
                verified = true;
                break;
            }
        }
        assert!(verified);
    }

    #[test]
    fn destroyed_arrow_still_multiplies_beam_symbols() {
        let data = data();
        let hex_destruction = data.symbol_id("hex_of_destruction").expect("hex_of_destruction");
        let silver_arrow = data.symbol_id("silver_arrow").expect("silver_arrow");
        let key = data.symbol_id("key").expect("key");
        let dud = data.symbol_id("dud").expect("dud");
        let mut verified = false;
        for seed in 1..400u64 {
            let mut s = RunState::new(&data, seed);
            s.deck.clear();
            s.deck.push(Symbol::new(hex_destruction, data.symbols[hex_destruction].base_value));
            s.deck.push(Symbol::new(silver_arrow, 0));
            s.deck.push(Symbol::new(key, data.symbols[key].base_value));
            s.board.slots = [None; BOARD_SLOTS];
            s.board.slots[11] = Some(0); // hex_of_destruction at (1,2)
            s.board.slots[7] = Some(1); // silver_arrow at (2,1)
            s.board.slots[2] = Some(2); // key at (2,0), base value 1
            for slot in 0..BOARD_SLOTS {
                if s.board.slots[slot].is_some() {
                    continue;
                }
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
            let income = s.resolve_spin_effects();
            // When hex_of_destruction destroys silver_arrow AND silver_arrow points North at key:
            // key (1 * 3 = 3) + hex_of_destruction (3) = 6 (whereas skipped arrow gives 1 + 3 = 4).
            if s.destroyed_history.contains(&(silver_arrow as u16)) && income == 6 {
                verified = true;
                break;
            }
        }
        assert!(verified);
    }

    #[test]
    fn fp16_push_front_triggers_on_magpie_before_birdhouse() {
        let data = data();
        let magpie = data.symbol_id("magpie").expect("magpie");
        let dud = data.symbol_id("dud").expect("dud");

        let mut s1 = RunState::new(&data, 1);
        s1.deck.clear();
        s1.deck.push(Symbol::new(magpie, data.symbols[magpie].base_value));
        s1.board.slots = [None; BOARD_SLOTS];
        s1.board.slots[0] = Some(0);
        for slot in 1..BOARD_SLOTS {
            s1.deck.push(Symbol::new(dud, 0));
            s1.board.slots[slot] = Some(s1.deck.len() - 1);
        }
        s1.items_held.push(data.item_index["birdhouse"]);
        s1.fine_prints.push(16);
        // magpie (-1) -> FP 16 (-1) -> birdhouse (+1) = -1 (not 0).
        assert_eq!(s1.resolve_spin_effects(), -1);

        let mut s2 = RunState::new(&data, 1);
        s2.deck.clear();
        s2.deck.push(Symbol::new(magpie, data.symbols[magpie].base_value));
        s2.board.slots = [None; BOARD_SLOTS];
        s2.board.slots[0] = Some(0);
        for slot in 1..BOARD_SLOTS {
            s2.deck.push(Symbol::new(dud, 0));
            s2.board.slots[slot] = Some(s2.deck.len() - 1);
        }
        s2.items_held.push(data.item_index["birdhouse"]);
        s2.items_held.push(data.item_index["tax_evasion"]);
        // magpie (-1) -> tax_evasion (+1) -> birdhouse (+1) = +1 (not 0).
        assert_eq!(s2.resolve_spin_effects(), 1);
    }

    #[test]
    fn newborn_void_stone_pays_adjacent_empty_slots_before_later_newborns_fill_them() {
        let data = data();
        let void_stone = data.symbol_id("void_stone").expect("void_stone");
        let coin = data.symbol_id("coin").expect("coin");
        let dud = data.symbol_id("dud").expect("dud");
        let mut s = RunState::new(&data, 1);
        s.deck.clear();
        s.deck.push(Symbol::new(void_stone, data.symbols[void_stone].base_value));
        s.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        s.board.slots = [None; BOARD_SLOTS];
        s.board.slots[1] = Some(0); // void_stone placed when slot 0 was empty
        s.board.slots[0] = Some(1); // coin later filled slot 0
        // Leave slot 2 empty so void_stone survives; fill slots 3..20 with dud.
        for slot in 3..BOARD_SLOTS {
            s.deck.push(Symbol::new(dud, 0));
            s.board.slots[slot] = Some(s.deck.len() - 1);
        }
        let mut birth_empties = HashMap::new();
        birth_empties.insert(0usize, vec![0usize]);
        let mut income = 0;
        let mut fb = false;
        let mut pp = false;
        let mut gp = false;
        s.apply_spawned_effects_with_mult(
            &[0, 1],
            &[None; BOARD_SLOTS],
            &[0; BOARD_SLOTS],
            &HashMap::new(),
            0,
            &[1.0; BOARD_SLOTS],
            &[1.0; BOARD_SLOTS],
            &[false; BOARD_SLOTS],
            &[0; BOARD_SLOTS],
            &[None; BOARD_SLOTS],
            &[false; BOARD_SLOTS],
            &mut fb,
            &mut pp,
            &mut gp,
            &[],
            &birth_empties,
            &mut income,
        );
        // void_stone (0) + coin (1) + slot 0 birth-time empty (1) + slot 2 end empty (1) = 3.
        assert_eq!(income, 3);
    }

    #[test]
    fn destroyed_newborn_void_stone_still_pays_birth_empty_neighbor() {
        let data = data();
        let void_stone = data.symbol_id("void_stone").expect("void_stone");
        let coin = data.symbol_id("coin").expect("coin");
        let dud = data.symbol_id("dud").expect("dud");
        let mut s = RunState::new(&data, 1);
        s.deck.clear();
        s.deck.push(Symbol::new(void_stone, data.symbols[void_stone].base_value));
        s.deck.push(Symbol::new(coin, data.symbols[coin].base_value));
        s.board.reels = std::array::from_fn(|_| Vec::new());
        for col in 0..BOARD_COLS {
            s.board.reels[col] = vec![None; BOARD_ROWS];
            s.board.positions[col] = (0..BOARD_ROWS as i32).collect();
        }
        s.board.reels[1][0] = Some(0); // slot 1: void_stone placed when slot 0 was empty
        s.board.reels[0][0] = Some(1); // slot 0: coin later filled slot 0, leaving no empty neighbors
        for slot in 2..BOARD_SLOTS {
            s.deck.push(Symbol::new(dud, 0));
            s.board.reels[slot % BOARD_COLS][slot / BOARD_COLS] = Some(s.deck.len() - 1);
        }
        s.board.sync_slots();
        let mut birth_empties = HashMap::new();
        birth_empties.insert(0usize, vec![0usize]);
        let mut income = 0;
        let mut fb = false;
        let mut pp = false;
        let mut gp = false;
        s.apply_spawned_effects_with_mult(
            &[0, 1],
            &[None; BOARD_SLOTS],
            &[0; BOARD_SLOTS],
            &HashMap::new(),
            0,
            &[1.0; BOARD_SLOTS],
            &[1.0; BOARD_SLOTS],
            &[false; BOARD_SLOTS],
            &[0; BOARD_SLOTS],
            &[None; BOARD_SLOTS],
            &[false; BOARD_SLOTS],
            &mut fb,
            &mut pp,
            &mut gp,
            &[],
            &birth_empties,
            &mut income,
        );
        // void_stone destroys itself (+8) + coin (1) + slot 0 birth-time empty (1) = 10.
        assert_eq!(income, 10);
    }

    #[test]
    fn newborn_spirit_in_negative_essence_capsule_slot_does_not_increment_times_coins_given() {
        let data = data();
        let spirit = data.symbol_id("spirit").expect("spirit");
        let dud = data.symbol_id("dud").expect("dud");
        let mut s = RunState::new(&data, 1);
        s.deck.clear();
        s.deck.push(Symbol::new(spirit, data.symbols[spirit].base_value));
        s.board.slots = [None; BOARD_SLOTS];
        s.board.slots[0] = Some(0);
        for slot in 1..BOARD_SLOTS {
            s.deck.push(Symbol::new(dud, 0));
            s.board.slots[slot] = Some(s.deck.len() - 1);
        }
        let mut fixed = [0i32; BOARD_SLOTS];
        fixed[0] = -12; // e.g. dead essence_capsule in slot 0
        let mut income = -12;
        let mut fb = false;
        let mut pp = false;
        let mut gp = false;
        s.apply_spawned_effects_with_mult(
            &[0],
            &[None; BOARD_SLOTS],
            &[0; BOARD_SLOTS],
            &HashMap::new(),
            0,
            &[1.0; BOARD_SLOTS],
            &[1.0; BOARD_SLOTS],
            &[false; BOARD_SLOTS],
            &fixed,
            &[None; BOARD_SLOTS],
            &[false; BOARD_SLOTS],
            &mut fb,
            &mut pp,
            &mut gp,
            &[],
            &HashMap::new(),
            &mut income,
        );
        assert_eq!(income, -6);
        assert_eq!(s.deck[0].times_coins_given, 0);
    }

    #[test]
    fn pick_group_rarity_ignores_fp23_and_newborn_ore_respects_fp15() {
        let data = data();
        let ore = data.symbol_id("ore").expect("ore");
        let dud = data.symbol_id("dud").expect("dud");
        // Verify FP 23 does NOT affect in-spin pick_group_rarity (only post-spin offers).
        let mut no_fp = RunState::new(&data, 7);
        no_fp.rents_paid = 5;
        let mut with_fp = RunState::new(&data, 7);
        with_fp.rents_paid = 5;
        with_fp.fine_prints.push(23);
        let mut non_common_no_fp = 0usize;
        let mut non_common_with_fp = 0usize;
        for seed in 1..=200u32 {
            no_fp.rng.begin_spin(seed);
            if let Some(id) = no_fp.pick_group_min("gem", Rarity::Common) {
                if data.symbols[id].rarity != "common" {
                    non_common_no_fp += 1;
                }
            }
            with_fp.rng.begin_spin(seed);
            if let Some(id) = with_fp.pick_group_min("gem", Rarity::Common) {
                if data.symbols[id].rarity != "common" {
                    non_common_with_fp += 1;
                }
            }
        }
        assert_eq!(
            non_common_with_fp, non_common_no_fp,
            "FP 23 must not affect in-spin pick_group_rarity (only post-spin offers)"
        );

        // Verify newborn ore with FP 15 does not spawn a gem or consume x_ray_machine_essence.
        let mut s = RunState::new(&data, 1);
        let miner = data.symbol_id("miner").expect("miner");
        s.deck.clear();
        s.deck.push(Symbol::new(ore, data.symbols[ore].base_value));
        s.deck.push(Symbol::new(miner, data.symbols[miner].base_value));
        s.board.slots = [None; BOARD_SLOTS];
        s.board.slots[0] = Some(0);
        s.board.slots[1] = Some(1);
        for slot in 2..BOARD_SLOTS {
            s.deck.push(Symbol::new(dud, 0));
            s.board.slots[slot] = Some(s.deck.len() - 1);
        }
        s.fine_prints.push(15);
        s.fine_print_icons.insert(15, "ore".to_string());
        s.essences_held.push(data.essence_index["x_ray_machine_essence"]);
        let mut income = 0;
        let mut fb = false;
        let mut pp = false;
        let mut gp = false;
        let mut slot_state = [None; BOARD_SLOTS];
        slot_state[1] = Some((1, 1.0, 1));
        let deck_before = s.deck.len();
        let (destroyed, _) = s.apply_spawned_effects_with_mult(
            &[0],
            &slot_state,
            &[0; BOARD_SLOTS],
            &HashMap::new(),
            0,
            &[1.0; BOARD_SLOTS],
            &[1.0; BOARD_SLOTS],
            &[false; BOARD_SLOTS],
            &[0; BOARD_SLOTS],
            &[None; BOARD_SLOTS],
            &[false; BOARD_SLOTS],
            &mut fb,
            &mut pp,
            &mut gp,
            &[],
            &HashMap::new(),
            &mut income,
        );
        assert_eq!(destroyed, vec![0], "expected miner to destroy newborn ore");
        assert_eq!(s.deck.len(), deck_before, "FP 15 ore should not spawn a gem");
        assert!(s.has_essence("x_ray_machine_essence"));
    }

    #[test]
    fn mine_granting_new_mining_pick_refreshes_board_effect_rng() {
        let data = data();
        let mine = data.symbol_id("mine").expect("mine");
        let d5 = data.symbol_id("d5").expect("d5");
        let dud = data.symbol_id("dud").expect("dud");
        let make_state = |has_pick: bool| {
            let mut s = RunState::new(&data, 42);
            s.deck.clear();
            let mut m = Symbol::new(mine, data.symbols[mine].base_value);
            m.times_coins_given = 3; // destroys on this spin and grants mining_pick
            s.deck.push(m);
            s.deck.push(Symbol::new(d5, data.symbols[d5].base_value));
            s.board.slots = [None; BOARD_SLOTS];
            s.board.slots[0] = Some(0);
            s.board.slots[1] = Some(1);
            for slot in 2..BOARD_SLOTS {
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
            if has_pick {
                s.items_held.push(data.item_index["mining_pick"]);
            }
            s.rng.begin_spin(1);
            s
        };
        let mut s_new = make_state(false);
        let mut s_existing = make_state(true);
        let _ = s_new.resolve_spin_effects();
        let _ = s_existing.resolve_spin_effects();
        assert!(s_new.has_item("mining_pick"));
        // Granting a *new* mining_pick refreshes board effect rolls (consuming extra RNG for d5).
        assert_ne!(
            s_new.rng.unit(),
            s_existing.rng.unit(),
            "new mining_pick from mine should refresh board effect RNG"
        );
    }

    #[test]
    fn tomb_rolls_six_percent_spirit_before_grave_robber_destroy_roll() {
        let data = data();
        let tomb = data.symbol_id("tomb").expect("tomb");
        let dud = data.symbol_id("dud").expect("dud");
        let mut found_spirit_first = false;
        for spin in 1..=200u32 {
            // Check raw draw sequence: if first roll < 0.06, tomb spawns spirit
            // regardless of whether grave_robber (second roll < 0.25) destroys it.
            let mut probe = RunState::new(&data, 99);
            probe.rng.begin_spin(spin);
            let r0 = probe.rng.unit();
            let r1 = probe.rng.unit();
            if r0 < 0.06 && r1 >= 0.25 {
                let mut s = RunState::new(&data, 99);
                s.deck.clear();
                s.deck.push(Symbol::new(tomb, data.symbols[tomb].base_value));
                s.board.slots = [None; BOARD_SLOTS];
                s.board.slots[0] = Some(0);
                for slot in 1..BOARD_SLOTS {
                    s.deck.push(Symbol::new(dud, 0));
                    s.board.slots[slot] = Some(s.deck.len() - 1);
                }
                s.items_held.push(data.item_index["grave_robber"]);
                s.rng.begin_spin(spin);
                let _ = s.resolve_spin_effects();
                assert!(
                    s.deck.iter().any(|sym| data.symbols[sym.type_id as usize].name == "spirit"),
                    "spin {spin}: r0={r0} should have triggered tomb 6% before grave_robber r1={r1}"
                );
                found_spirit_first = true;
                break;
            }
        }
        assert!(found_spirit_first, "did not find spin with r0 < 0.06 && r1 >= 0.25");
    }

    #[test]
    fn pink_pepper_skip_damage_keeps_new_fine_prints_pending_until_next_choice() {
        let data = data();
        let mut s = RunState::new(&data, 1);
        s.boss_fight = true;
        s.boss_hp = 151;
        s.fine_print_counter = 149;
        s.items_held.push(data.item_index["pink_pepper"]);
        s.phase = Phase::SpinReward { offer: vec![] };
        s.skip_spin();
        assert_eq!(s.boss_hp, 149);
        assert!(s.fine_prints.is_empty());
        assert_eq!(s.pending_fine_prints.len(), 3);
    }

    #[test]
    fn reroll_essence_with_fp29_skips_zero_and_overwrites_on_effective_one() {
        let data = data();
        let d3 = data.symbol_id("d3").expect("d3");
        let re = data.essence_index["reroll_essence"];
        let mut s = RunState::new(&data, 1);
        s.deck.clear();
        s.deck.push(Symbol::new(d3, data.symbols[d3].base_value));
        s.board.slots = [None; BOARD_SLOTS];
        s.board.slots[0] = Some(0);
        s.essences_held.push(re);
        s.spin_effect_essences.insert(re);
        s.fine_prints.push(29);

        let mult = vec![1.0];
        let mut bonus = vec![0];

        // Under FP 29 alone (current_bonus=0):
        // roll=1 -> effective 0 < 1 -> no reroll, pays 0.
        let (b1, f1) = s.roll_die_with_face("d3", 3, Some(1), 0);
        assert_eq!((b1, f1), (1, 1));
        assert_eq!(s.reroll_essence_rerolls, 0);
        bonus[0] = b1;
        assert_eq!(s.spin_coin_components(0, 0, &bonus, &mult).0, 0);

        // roll=2 -> effective 1 < 2 -> rerolls to 3, overwriting FP 29.
        let (b2, f2) = s.roll_die_with_face("d3", 3, Some(2), 0);
        assert_eq!((b2, f2), (4, 3));
        assert_eq!(s.reroll_essence_rerolls, 1);
        bonus[0] = b2;
        assert_eq!(s.spin_coin_components(0, 0, &bonus, &mult).0, 3);

        // Under FP 29 + FP 16 (pre-roll FP 16 sets current_bonus=-1):
        s.fine_prints.push(16);
        let entries = vec![(0, 0, 0)];
        let prev_inc = vec![0];
        let mut tax_item = HashSet::new();
        let mut tax_ess_applied = HashSet::new();
        let mut tax_ess = false;
        let mut fp16 = HashSet::new();
        bonus[0] = 0;
        s.resolve_negative_value_effects(
            &entries, &mult, &mut bonus, &prev_inc, 0, None, 1,
            &mut tax_item, &mut tax_ess_applied, &mut tax_ess, &mut fp16,
        );
        assert_eq!(bonus[0], -1);
        assert!(fp16.contains(&0));

        s.reroll_essence_rerolls = 0;
        // roll=1 (eff=-1) and roll=2 (eff=0) must not trigger reroll_essence.
        let (b3, f3) = s.roll_die_with_face("d3", 3, Some(1), bonus[0]);
        assert_eq!((b3, f3), (1, 1));
        let (b4, f4) = s.roll_die_with_face("d3", 3, Some(2), bonus[0]);
        assert_eq!((b4, f4), (2, 2));
        assert_eq!(s.reroll_essence_rerolls, 0);

        // roll=3 (eff=3-1-1=1 < 2) triggers reroll_essence and overwrites both FP 29 and FP 16 -> sum 3.
        let (b5, f5) = s.roll_die_with_face("d3", 3, Some(3), bonus[0]);
        assert_eq!((b5, f5), (5, 3));
        assert_eq!(s.reroll_essence_rerolls, 1);
        bonus[0] += b5;
        assert_eq!(s.spin_coin_components(0, 0, &bonus, &mult).0, 3);
    }

    #[test]
    fn destroyed_ore_queues_gem_before_later_pass1_and_pass2_spawners() {
        let data = data();
        let miner = data.symbol_id("miner").expect("miner");
        let ore = data.symbol_id("ore").expect("ore");
        let golem = data.symbol_id("golem").expect("golem");
        let dud = data.symbol_id("dud").expect("dud");
        let mut s = RunState::new(&data, 7);
        s.deck.clear();
        // Slot 0: miner, Slot 1: ore (destroyed in Pass 1), Slot 2: golem (times_displayed=5, spawns 5 ores in Pass 2).
        s.deck.push(Symbol::new(miner, data.symbols[miner].base_value));
        s.deck.push(Symbol::new(ore, data.symbols[ore].base_value));
        let mut g = Symbol::new(golem, data.symbols[golem].base_value);
        g.times_displayed = 5;
        s.deck.push(g);
        s.board.slots = [None; BOARD_SLOTS];
        s.board.slots[0] = Some(0);
        s.board.slots[1] = Some(1);
        s.board.slots[2] = Some(2);
        for slot in 3..BOARD_SLOTS {
            s.deck.push(Symbol::new(dud, 0));
            s.board.slots[slot] = Some(s.deck.len() - 1);
        }
        s.rng.begin_spin(1);
        let _ = s.resolve_spin_effects();
        // Only 2 slots freed (ore + golem); ore's gem is queued before golem's 5 ores, so a gem must appear on board.
        let has_gem = s.board.slots.iter().flatten().any(|&idx| {
            s.has_group(s.deck[idx].type_id as usize, "gem")
        });
        assert!(has_gem, "expected ore's gem to be placed on board before golem's ores");
    }

    #[test]
    fn adjacent_general_zaroffs_mutually_destroy_each_other() {
        let data = data();
        let zaroff = data.symbol_id("general_zaroff").expect("general_zaroff");
        let dud = data.symbol_id("dud").expect("dud");
        let mut s = RunState::new(&data, 3);
        s.deck.clear();
        s.deck.push(Symbol::new(zaroff, data.symbols[zaroff].base_value));
        s.deck.push(Symbol::new(zaroff, data.symbols[zaroff].base_value));
        s.board.slots = [None; BOARD_SLOTS];
        s.board.slots[0] = Some(0);
        s.board.slots[1] = Some(1);
        for slot in 2..BOARD_SLOTS {
            s.deck.push(Symbol::new(dud, 0));
            s.board.slots[slot] = Some(s.deck.len() - 1);
        }
        s.rng.begin_spin(1);
        let inc = s.resolve_spin_effects();
        // Both zaroffs (base 1 + eat payout 25 = 26 each -> 52 total) are destroyed.
        assert_eq!(inc, (data.symbols[zaroff].base_value + 25) * 2);
        let zaroffs_left = s
            .deck
            .iter()
            .filter(|sym| data.symbols[sym.type_id as usize].name == "general_zaroff")
            .count();
        assert_eq!(zaroffs_left, 0);
    }

    #[test]
    fn mine_granted_mining_pick_does_not_pay_for_pass1_initial_ore_but_pays_for_newborn_ore() {
        let data = data();
        let mine = data.symbol_id("mine").expect("mine");
        let miner = data.symbol_id("miner").expect("miner");
        let ore = data.symbol_id("ore").expect("ore");
        let dud = data.symbol_id("dud").expect("dud");
        let mut s = RunState::new(&data, 9);
        s.deck.clear();
        // Slot 0: mine ready to break (times_coins_given=3), Slot 1: initial ore, Slot 6: miner (adjacent to both).
        let mut m = Symbol::new(mine, data.symbols[mine].base_value);
        m.times_coins_given = 3;
        s.deck.push(m);
        s.deck.push(Symbol::new(ore, data.symbols[ore].base_value));
        s.deck.push(Symbol::new(miner, data.symbols[miner].base_value));
        s.board.slots = [None; BOARD_SLOTS];
        s.board.slots[0] = Some(0);
        s.board.slots[1] = Some(1);
        s.board.slots[6] = Some(2);
        for slot in 0..BOARD_SLOTS {
            if s.board.slots[slot].is_none() {
                s.deck.push(Symbol::new(dud, 0));
                s.board.slots[slot] = Some(s.deck.len() - 1);
            }
        }
        s.diagnostics_enabled = true;
        s.rng.begin_spin(1);
        let _ = s.resolve_spin_effects();
        assert!(s.has_item("mining_pick"));
        let mp_gain: i32 = s
            .last_item_gains
            .iter()
            .filter(|(name, _)| name == "mining_pick")
            .map(|(_, g)| *g)
            .sum();
        assert_eq!(mp_gain, 0, "new mining_pick must not retroactively pay for Pass-1 initial ore");
    }

    #[test]
    fn activating_fp4_and_fp14_with_brown_pepper_batches_single_boss_damage_rng() {
        let data = data();
        let bp = data.item_index["brown_pepper"];
        let dud = data.symbol_id("dud").expect("dud");
        let hex = data.symbol_id("hex_of_destruction").expect("hex_of_destruction");

        let mut state_batched = RunState::new(&data, 123);
        state_batched.boss_fight = true;
        state_batched.boss_hp = 1500;
        state_batched.items_held.push(bp);
        let init_coins = state_batched.coins;
        let init_duds = state_batched.deck.iter().filter(|s| s.type_id as usize == dud).count();
        let init_hexes = state_batched.deck.iter().filter(|s| s.type_id as usize == hex).count();
        state_batched.pending_fine_prints.push((4, None));
        state_batched.pending_fine_prints.push((14, None));
        state_batched.activate_pending_fine_prints();

        assert_eq!(state_batched.boss_hp, 1498);
        assert_eq!(state_batched.coins, init_coins + 2);
        assert_eq!(
            state_batched.deck.iter().filter(|s| s.type_id as usize == dud).count(),
            init_duds + 1
        );
        assert_eq!(
            state_batched.deck.iter().filter(|s| s.type_id as usize == hex).count(),
            init_hexes + 1
        );

        let mut state_single = RunState::new(&data, 123);
        state_single.boss_fight = true;
        state_single.boss_hp = 1500;
        state_single.items_held.push(bp);
        state_single.apply_boss_damage(2);

        assert_eq!(
            state_batched.rng.fineprint().randf(),
            state_single.rng.fineprint().randf(),
            "activating FP 4 and FP 14 together must consume a single boss take_damage RNG burst"
        );
    }

    #[test]
    fn tax_evasion_essence_covers_multiple_negative_symbols_in_same_spin() {
        let data = data();
        let mut state = RunState::new(&data, 40);
        let magpie = data.symbol_id("magpie").expect("magpie");
        let dud = data.symbol_id("dud").expect("dud");
        state.deck.clear();
        state.deck.push(Symbol::new(magpie, data.symbols[magpie].base_value));
        state.deck.push(Symbol::new(magpie, data.symbols[magpie].base_value));
        for _ in 0..18 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state
            .essences_held
            .push(data.essence_index["tax_evasion_essence"]);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 48, "both magpies (-1) must receive +25 before essence destroys");
        assert!(!state.has_essence("tax_evasion_essence"));
    }

    #[test]
    fn crow_minus_three_triggers_tax_evasion_essence_before_birdhouse() {
        let data = data();
        let mut state = RunState::new(&data, 40);
        let crow = data.symbol_id("crow").expect("crow");
        let dud = data.symbol_id("dud").expect("dud");
        state.deck.clear();
        let mut c = Symbol::new(crow, data.symbols[crow].base_value);
        c.times_displayed = 3;
        state.deck.push(c);
        for _ in 0..19 {
            state.deck.push(Symbol::new(dud, 0));
        }
        state.items_held.push(data.item_index["birdhouse"]);
        state
            .essences_held
            .push(data.essence_index["tax_evasion_essence"]);
        state.spins_left = 10;
        let outcome = state.spin();
        assert_eq!(outcome.income, 25, "crow (2 - 3 = -1) must trigger tax_evasion_essence (+25) before birdhouse (+1)");
        assert!(!state.has_essence("tax_evasion_essence"));
    }

    #[test]
    fn manual_oil_can_respins_chosen_column_and_multiplies_only_that_column() {
        let data = data();
        let mut s = RunState::new(&data, 101);
        s.manual_decisions = true;
        let coin = data.symbol_id("coin").expect("coin");
        s.deck.clear();
        for _ in 0..20 {
            s.deck.push(Symbol::new(coin, 1));
        }
        let oil_can = data.item_index["oil_can"];
        s.items_held.push(oil_can);
        s.item_saved.insert(oil_can, 4);
        s.manual_oil_can.push((false, Some(2)));
        s.spins_left = 10;
        let outcome = s.spin();
        // 16 coins * 1 + 4 coins in col 2 * 2 = 24
        assert_eq!(outcome.income, 24);
        assert_eq!(s.spin_column_mult, [1.0, 1.0, 2.0, 1.0, 1.0]);
    }

    #[test]
    fn manual_swap_essence_swaps_board_slots_doubles_both_and_tracks_saved() {
        let data = data();
        let mut s = RunState::new(&data, 202);
        s.manual_decisions = true;
        let pearl = data.symbol_id("pearl").expect("pearl");
        let coin = data.symbol_id("coin").expect("coin");
        s.deck.clear();
        for _ in 0..19 {
            s.deck.push(Symbol::new(coin, 1));
        }
        s.deck.push(Symbol::new(pearl, 1));
        let ess = data.essence_index["swapping_device_essence"];
        s.essences_held.push(ess);
        s.spins_left = 10;
        s.manual_swaps.push((true, 0, 19));
        let outcome = s.spin();
        // 18 symbols * 1 + 2 swapped slots * 2 = 22
        assert_eq!(outcome.income, 22);
        assert_eq!(s.essence_saved.get(&ess).copied().unwrap_or(0), 1);
    }

    #[test]
    fn oil_can_triggers_on_fifth_spin_not_fourth() {
        let data = data();
        let mut s = RunState::new(&data, 102);
        s.manual_decisions = true;
        let coin = data.symbol_id("coin").expect("coin");
        s.deck.clear();
        for _ in 0..20 {
            s.deck.push(Symbol::new(coin, 1));
        }
        let oil_can = data.item_index["oil_can"];
        s.items_held.push(oil_can);
        s.spins_left = 10;
        for expected_saved in 1..=4 {
            let outcome = s.spin();
            assert_eq!(outcome.income, 20);
            assert_eq!(s.spin_column_mult, [1.0; 5]);
            assert_eq!(s.item_saved.get(&oil_can).copied().unwrap_or(0), expected_saved);
            s.skip_spin();
        }
        s.manual_oil_can.push((false, Some(3)));
        let outcome = s.spin();
        assert_eq!(outcome.income, 24);
        assert_eq!(s.spin_column_mult, [1.0, 1.0, 1.0, 2.0, 1.0]);
        assert_eq!(s.item_saved.get(&oil_can).copied().unwrap_or(0), 0);
    }

    #[test]
    fn bag_of_holding_second_item_offer_activates_pending_fine_prints_after_first_item() {
        let data = data();
        let mut s = RunState::new(&data, 77);
        s.boss_fight = true;
        s.boss_hp = 1000;
        s.pending_fine_prints.push((24, None));
        s.pending_bonus_items = 2;
        s.next_offer_phase(FollowUp::Ready);
        assert!(matches!(s.phase, Phase::ItemReward { .. }));
        assert_eq!(s.pending_fine_prints.len(), 1, "first ItemReward must not activate pending fine prints");
        assert!(!s.fine_prints.contains(&24));
        s.skip_item();
        assert!(matches!(s.phase, Phase::ItemReward { .. }));
        assert!(s.pending_fine_prints.is_empty());
        assert!(s.fine_prints.contains(&24));

        // Also cover bag_of_holding (FollowUp::ItemReward queued via pending_offer_followup).
        let mut s2 = RunState::new(&data, 78);
        s2.boss_fight = true;
        s2.boss_hp = 1000;
        s2.pending_fine_prints.push((24, None));
        s2.pending_bonus_items = 1;
        s2.next_offer_phase(FollowUp::ItemReward);
        assert!(matches!(s2.phase, Phase::ItemReward { .. }));
        assert_eq!(s2.pending_fine_prints.len(), 1);
        s2.choose_item(0);
        assert!(matches!(s2.phase, Phase::ItemReward { .. }));
        assert!(s2.pending_fine_prints.is_empty());
        assert!(s2.fine_prints.contains(&24));
    }

    #[test]
    fn midas_bomb_multiplies_already_destroyed_adjacent_symbols() {
        let data = data();
        let mut s = RunState::new(&data, 404);
        let chest = data.symbol_id("treasure_chest").expect("treasure_chest");
        let key = data.symbol_id("key").expect("key");
        let bomb = data.symbol_id("midas_bomb").expect("midas_bomb");
        let dud = data.symbol_id("dud").expect("dud");
        s.deck.clear();
        for slot in 0..BOARD_SLOTS {
            let sym_id = match slot {
                0 => chest, // row 0, col 0
                5 => key,   // row 1, col 0
                6 => bomb,  // row 1, col 1
                _ => dud,
            };
            s.deck.push(Symbol::new(sym_id, data.symbols[sym_id].base_value));
            s.board.slots[slot] = Some(slot);
        }
        // key (slot 5) destroys treasure_chest (slot 0, base 2 + payout 50 = 52) and self (base 1),
        // then midas_bomb (slot 6) multiplies both already-destroyed neighbors by x7:
        // (52 + 1) * 7 = 371.
        assert_eq!(s.resolve_spin_effects(), 371);
    }

    #[test]
    fn swapping_device_essence_doubles_newborn_landing_in_swapped_slot() {
        let data = data();
        let mut s = RunState::new(&data, 303);
        s.manual_decisions = true;
        let monkey = data.symbol_id("monkey").expect("monkey");
        let banana = data.symbol_id("banana").expect("banana");
        let dud = data.symbol_id("dud").expect("dud");
        s.deck.clear();
        s.deck.push(Symbol::new(monkey, data.symbols[monkey].base_value));
        s.deck.push(Symbol::new(banana, data.symbols[banana].base_value));
        for _ in 0..18 {
            s.deck.push(Symbol::new(dud, 0));
        }
        s.board.slots = [None; BOARD_SLOTS];
        for slot in 0..BOARD_SLOTS {
            s.board.slots[slot] = Some(slot);
        }
        s.board.reels = [
            vec![Some(0), Some(5), Some(10), Some(15), None],
            vec![Some(1), Some(6), Some(11), Some(16), None],
            vec![Some(2), Some(7), Some(12), Some(17), None],
            vec![Some(3), Some(8), Some(13), Some(18), None],
            vec![Some(4), Some(9), Some(14), Some(19), None],
        ];
        s.board.positions = [
            vec![0, 1, 2, 3, -1],
            vec![0, 1, 2, 3, -1],
            vec![0, 1, 2, 3, -1],
            vec![0, 1, 2, 3, -1],
            vec![0, 1, 2, 3, -1],
        ];
        s.board.initialized = true;
        let ess = data.essence_index["swapping_device_essence"];
        s.essences_held.push(ess);
        s.manual_swap_essence_slots = Some((1, 19));
        s.diagnostics_enabled = true;
        s.rng.begin_spin(1);
        let _ = s.resolve_spin_effects();
        let diag = s.last_spin_diagnostics.as_ref().expect("diag");
        let peel = diag.slots[1]
            .payments
            .iter()
            .find(|p| p.name == "banana_peel")
            .expect("newborn banana_peel in slot 1");
        assert_eq!(peel.multiplier, 2.0, "newborn landing in swapped slot 1 must keep 2x");
    }

    #[test]
    fn destroyed_history_records_lockbox_before_key_regardless_of_column_order() {
        let data = data();
        let mut s = RunState::new(&data, 505);
        let key = data.symbol_id("key").expect("key");
        let lockbox = data.symbol_id("lockbox").expect("lockbox");
        let dud = data.symbol_id("dud").expect("dud");
        s.deck.clear();
        for slot in 0..BOARD_SLOTS {
            let sym_id = match slot {
                0 => key,     // x=0, y=0 (earlier column)
                1 => lockbox, // x=1, y=0 (later column, destroyed first by key)
                _ => dud,
            };
            s.deck.push(Symbol::new(sym_id, data.symbols[sym_id].base_value));
            s.board.slots[slot] = Some(slot);
        }
        let _ = s.resolve_spin_effects();
        assert_eq!(
            s.destroyed_history,
            vec![lockbox as u16, key as u16],
            "Godot records lockbox destruction before key self-destruction"
        );
    }

    #[test]
    fn newborn_light_bulb_persists_saved_charge_to_deck() {
        let data = data();
        let mut s = RunState::new(&data, 506);
        let capsule = data.symbol_id("time_capsule").expect("time_capsule");
        let bulb = data.symbol_id("light_bulb").expect("light_bulb");
        let diamond = data.symbol_id("diamond").expect("diamond");
        let dud = data.symbol_id("dud").expect("dud");
        s.deck.clear();
        for slot in 0..BOARD_SLOTS {
            let sym_id = match slot {
                0 => capsule,
                1 => diamond,
                _ => dud,
            };
            s.deck.push(Symbol::new(sym_id, data.symbols[sym_id].base_value));
            s.board.slots[slot] = Some(slot);
        }
        s.destroyed_history.push(bulb as u16);
        let _ = s.resolve_spin_effects();
        let nb = s
            .deck
            .iter()
            .find(|sym| sym.type_id as usize == bulb)
            .expect("newborn light_bulb");
        assert_eq!(nb.times_displayed, 1);
        assert_eq!(nb.saved, 1);
    }

    #[test]
    fn destroyed_robin_hood_still_pays_slow_bonus() {
        let data = data();
        let mut s = RunState::new(&data, 507);
        let zaroff = data.symbol_id("general_zaroff").expect("general_zaroff");
        let robin = data.symbol_id("robin_hood").expect("robin_hood");
        let dud = data.symbol_id("dud").expect("dud");
        s.deck.clear();
        for slot in 0..BOARD_SLOTS {
            let sym_id = match slot {
                0 => zaroff,
                1 => robin,
                _ => dud,
            };
            let mut sym = Symbol::new(sym_id, data.symbols[sym_id].base_value);
            if slot == 1 {
                sym.times_displayed = 3; // reaches 4 on this spin
            }
            s.deck.push(sym);
            s.board.slots[slot] = Some(slot);
        }
        // general_zaroff (1 + 25 = 26) + destroyed robin_hood (-4 + 25 = 21) = 47
        assert_eq!(s.resolve_spin_effects(), 47);
    }
}
