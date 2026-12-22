"""Replay recorded Real-Godot trajectories through Rust lockstep_audit and cluster first divergences."""
import argparse
import gzip
import json
import os
import subprocess
import sys
from collections import Counter
from pathlib import Path

ALIGN_DIR = Path(__file__).resolve().parent
REPO_ROOT = ALIGN_DIR.parent
DEFAULT_TRAJ = ALIGN_DIR / "trajectories_100.jsonl.gz"
DEFAULT_EXE_NAME = "lockstep_audit.exe" if sys.platform.startswith("win") else "lockstep_audit"
DEFAULT_RUST_EXE = REPO_ROOT / "rust" / "target" / "release" / "examples" / DEFAULT_EXE_NAME
DEFAULT_DATA_DIR = Path(os.environ.get("LBAL_DATA_DIR") or (REPO_ROOT / "game" / "JSON"))
DEFAULT_REPORT_OUT = ALIGN_DIR / "diff_report_latest.json"


def deck_multiset(deck):
    return Counter(s["name"] for s in deck)


def deck_stats_multiset(deck):
    return Counter(
        (
            s["name"],
            round(float(s.get("bonus", 0.0)), 4),
            round(float(s.get("multiplier", 1.0)), 4),
            round(float(s.get("saved", 0.0)), 4),
        )
        for s in deck
        if not s.get("pending")
    )


def item_multiset(items):
    return Counter((it["name"], bool(it.get("disabled", False))) for it in items)


def fp_set(fps):
    if isinstance(fps, dict):
        fps = fps.get("clauses", [])
    out = []
    for fp in fps:
        if isinstance(fp, dict):
            num = fp.get("num", fp.get("number", 0))
            tgt = fp.get("target", fp.get("dynamic_icon", ""))
            pend = bool(fp.get("pending", False))
            out.append((int(num), str(tgt), pend))
    return sorted(out)


def compare_snapshots(nat: dict, rus: dict) -> tuple[list[str], dict]:
    diffs = {}
    keys = []

    for k in ("spins", "rents", "spins_left", "rent_due", "coins", "boss"):
        if k in nat and k in rus and nat[k] != rus[k]:
            keys.append(k)
            diffs[k] = [nat[k], rus[k]]

    if (nat.get("boss") or rus.get("boss")) and "hp" in nat and "hp" in rus and nat["hp"] != rus["hp"]:
        keys.append("hp")
        diffs["hp"] = [nat["hp"], rus["hp"]]

    for k in ("rerolls", "removals", "essence_tokens"):
        if k in nat and k in rus and nat[k] != rus[k]:
            keys.append(k)
            diffs[k] = [nat[k], rus[k]]

    if nat.get("board") and rus.get("board") and nat["board"] != rus["board"]:
        keys.append("board")
        diffs["board"] = [nat["board"], rus["board"]]

    if "offer" in nat and nat["offer"] is not None:
        nat_off = nat["offer"]
        rus_off = rus.get("offer", [])
        if sorted(nat_off) != sorted(rus_off):
            keys.append("offer")
            diffs["offer"] = [nat_off, rus_off]

    if "deck" in nat:
        nd = deck_multiset(nat["deck"])
        rd = deck_multiset(rus.get("deck", []))
        if nd != rd:
            keys.append("deck")
            diffs["deck"] = [dict(nd - rd), dict(rd - nd)]
        else:
            ns = deck_stats_multiset(nat["deck"])
            rs = deck_stats_multiset(rus.get("deck", []))
            if ns != rs:
                keys.append("deck_stats")
                diffs["deck_stats"] = [
                    [list(k) + [v] for k, v in (ns - rs).items()],
                    [list(k) + [v] for k, v in (rs - ns).items()],
                ]

    if "items" in nat:
        ni = item_multiset(nat["items"])
        ri = item_multiset(rus.get("items", []))
        if ni != ri:
            keys.append("items")
            diffs["items"] = [
                [list(k) + [v] for k, v in (ni - ri).items()],
                [list(k) + [v] for k, v in (ri - ni).items()],
            ]

    if "fine_prints" in nat:
        nf = fp_set(nat["fine_prints"])
        rf = fp_set(rus.get("fine_prints", []))
        if nf != rf:
            keys.append("fine_prints")
            diffs["fine_prints"] = [nf, rf]

    if "destroyed" in nat and len(nat["destroyed"]) != len(rus.get("destroyed", [])):
        keys.append("destroyed")
        diffs["destroyed"] = [Counter(nat["destroyed"]), Counter(rus.get("destroyed", []))]

    if "removed" in nat and len(nat["removed"]) != len(rus.get("removed", [])):
        keys.append("removed")
        diffs["removed"] = [Counter(nat["removed"]), Counter(rus.get("removed", []))]

    return keys, diffs


def read_trajectory_lines(traj_path: Path):
    if traj_path.suffix == ".gz":
        with gzip.open(traj_path, "rt", encoding="utf-8") as f:
            for line in f:
                if line.strip():
                    yield line
    else:
        with traj_path.open("r", encoding="utf-8") as f:
            for line in f:
                if line.strip():
                    yield line


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--traj", default=str(DEFAULT_TRAJ))
    parser.add_argument("--exe", default=str(DEFAULT_RUST_EXE))
    parser.add_argument("--data-dir", default=str(DEFAULT_DATA_DIR))
    parser.add_argument("--out", default=str(DEFAULT_REPORT_OUT))
    args = parser.parse_args()
    traj_path = Path(args.traj)
    rust_exe = Path(args.exe)
    data_dir = Path(args.data_dir)
    report_out = Path(args.out)

    env = os.environ.copy()
    env["LBAL_DATA_DIR"] = str(data_dir)
    proc = subprocess.Popen(
        [str(rust_exe)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        env=env,
    )

    def rpc(cmd: dict) -> dict:
        proc.stdin.write(json.dumps(cmd, ensure_ascii=False) + "\n")
        proc.stdin.flush()
        line = proc.stdout.readline()
        if not line:
            raise RuntimeError("lockstep_audit exited: " + proc.stderr.read())
        return json.loads(line)

    episodes = []
    for line in read_trajectory_lines(traj_path):
        r = json.loads(line)
        if "won" in r and "error" not in r:
            episodes.append(r)

    exact_match = 0
    coin_match = 0
    first_divs = []
    cat_counts = Counter()
    spin_counts = Counter()
    unsupported_ops = Counter()

    try:
        for ep in episodes:
            seed = ep["seed_text"]
            rus = rpc({"cmd": "reset", "seed": seed})
            had_oil_or_swap = False
            stale_icon_types = False
            ep_coin_ok = True
            ep_exact_ok = True
            first_div = None
            prev_nat = ep["init"]

            events = ep["events"]
            idx = 0
            while idx < len(events):
                ev = events[idx]
                op = ev["op"]
                kind = op["op"]
                if kind == "spin":
                    mid_end = idx + 1
                    while mid_end < len(events) and events[mid_end]["op"]["op"] in ("oil_can", "oil_can_deny", "swap"):
                        mid_end += 1
                    if mid_end > idx + 1:
                        had_oil_or_swap = True
                        rpc({"cmd": "queue_mid_spin", "ops": [events[j]["op"] for j in range(idx + 1, mid_end)]})
                        idx = mid_end - 1
                        ev = events[idx]
                    rus = rpc({"cmd": "spin"})
                elif kind == "take":
                    rus = rpc({"cmd": "take", "name": op["name"]})
                elif kind == "skip":
                    rus = rpc({"cmd": "skip"})
                elif kind == "reroll":
                    rus = rpc({"cmd": "reroll"})
                elif kind == "remove":
                    rus = rpc({"cmd": "remove", "name": op["name"]})
                elif kind == "toggle":
                    rus = rpc({"cmd": "toggle", "name": op["name"]})
                elif kind == "destroy":
                    rus = rpc({"cmd": "destroy", "name": op["name"]})
                elif kind == "comfy_pillow":
                    rus = rpc({"cmd": "comfy_pillow", "accept": op["accept"], "essence": op["essence"]})
                elif kind == "rent_item":
                    rus = rpc({"cmd": "rent_item", "reply": op["reply"]})
                else:
                    had_oil_or_swap = True
                    unsupported_ops[kind] += 1
                    if first_div is None:
                        first_div = {
                            "seed": seed,
                            "step": idx,
                            "spin": prev_nat.get("spins", 0),
                            "op": op,
                            "keys": [f"unsupported_op:{kind}"],
                            "diffs": {},
                            "had_oil_or_swap": had_oil_or_swap,
                            "items": [it["name"] for it in prev_nat.get("items", [])],
                            "fine_prints": prev_nat.get("fine_prints", []),
                        }
                        ep_exact_ok = False
                    break

                nat = ev["after"]
                if "error" in rus:
                    ep_exact_ok = False
                    ep_coin_ok = False
                    if first_div is None:
                        first_div = {
                            "seed": seed,
                            "step": idx,
                            "spin": nat.get("spins", prev_nat.get("spins", 0)),
                            "op": op,
                            "keys": ["rust_error:" + rus["error"]],
                            "diffs": {"rust_state": rus.get("state", {})},
                            "had_oil_or_swap": had_oil_or_swap,
                            "items": [it["name"] for it in prev_nat.get("items", [])],
                            "fine_prints": prev_nat.get("fine_prints", []),
                        }
                    break

                keys, diffs = compare_snapshots(nat, rus)
                prev_pending_fp = {num for num, _, pend in fp_set(prev_nat.get("fine_prints", [])) if pend}
                curr_active_fp = {num for num, _, pend in fp_set(nat.get("fine_prints", [])) if not pend}
                activated_add_fp = bool((prev_pending_fp & curr_active_fp) & {4, 14})
                if kind in ("spin", "remove") or (kind == "take" and op.get("phase") == "add_tile"):
                    stale_icon_types = False
                if (
                    kind == "destroy"
                    or (kind == "take" and op.get("phase") == "add_tile_prompt")
                    or activated_add_fp
                ):
                    stale_icon_types = True
                if stale_icon_types and set(keys) <= {"board", "deck", "deck_stats"}:
                    keys = []
                    diffs = {}
                if "coins" in keys:
                    ep_coin_ok = False
                if keys:
                    ep_exact_ok = False
                    if first_div is None:
                        first_div = {
                            "seed": seed,
                            "step": idx,
                            "spin": nat.get("spins", prev_nat.get("spins", 0)),
                            "op": op,
                            "keys": keys,
                            "diffs": diffs,
                            "had_oil_or_swap": had_oil_or_swap,
                            "prev_board": prev_nat.get("board", []),
                            "items": [it["name"] for it in prev_nat.get("items", [])],
                            "fine_prints": prev_nat.get("fine_prints", []),
                        }
                    break
                prev_nat = nat
                idx += 1

            if ep_exact_ok:
                exact_match += 1
            if ep_coin_ok:
                coin_match += 1
            if first_div is not None:
                first_divs.append(first_div)
                sig = "+".join(first_div["keys"])
                cat_counts[sig] += 1
                spin_counts[first_div["spin"]] += 1
    finally:
        proc.terminate()
        proc.wait(timeout=2)

    summary = {
        "total_episodes": len(episodes),
        "exact_match": exact_match,
        "coin_match": coin_match,
        "diverged": len(first_divs),
        "category_counts": cat_counts.most_common(30),
        "spin_counts": sorted(spin_counts.items())[:25],
        "first_divs": first_divs,
    }
    report_out.write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")

    supported_total = len(episodes) - sum(unsupported_ops.values())
    supported_divs = [d for d in first_divs if not any(k.startswith("unsupported_op:") for k in d["keys"])]
    print(f"=== LOCKSTEP AUDIT: {exact_match}/{len(episodes)} EXACT MATCH, {coin_match}/{len(episodes)} COIN MATCH ===")
    print(f"=== SUPPORTED EPISODES (excl. {sum(unsupported_ops.values())} oil_can/swap): {exact_match}/{supported_total} EXACT, {supported_total - len(supported_divs)}/{supported_total} EXACT_SUPPORTED ===")
    print("Top divergence signatures:")
    for sig, cnt in cat_counts.most_common(20):
        print(f"  {cnt:3d}  {sig}")
    print("\nEarliest divergence spins:")
    for sp, cnt in sorted(spin_counts.items())[:15]:
        print(f"  spin {sp:3d}: {cnt}")
    print("\nFirst 12 divergence examples:")
    for d in sorted(first_divs, key=lambda x: (x["spin"], x["step"]))[:12]:
        print(f"  seed={d['seed']} spin={d['spin']} op={d['op']} keys={d['keys']} items={d['items']} diffs={json.dumps(d['diffs'], ensure_ascii=False)[:220]}")


if __name__ == "__main__":
    main()
