"""Compare SMAT with independent attempts and other methods from offline JSONL.

Each line records one candidate at a predeclared checkpoint. Costs (USD) and
seconds are cumulative, including failed attempts. Give all independent
attempts at the same checkpoint the same checkpoint number, with attempt IDs
1..k. Other groups deliver one program. Missing checkpoint and attempt default
to 1. Use identical model settings, permissions, inputs and test IDs for each
pair. Failed runs have an empty passed list and still incur their actual cost.

Example with --k 2 --cost-usd 1 --seconds 60
{"task":"parser","category":"coupled","trial":1,"group":"independent","attempt":1,"tests":["a","b"],"passed":["a"],"cost_usd":0.4,"seconds":50}
{"task":"parser","category":"coupled","trial":1,"group":"independent","attempt":2,"tests":["a","b"],"passed":["b"],"cost_usd":0.6,"seconds":58}
{"task":"parser","category":"coupled","trial":1,"group":"smat","tests":["a","b"],"passed":["a","b"],"cost_usd":0.9,"seconds":54}

Optional groups: single, task, fixed_append, fixed_edit, dynamic_append, gad, gad_no_split.
For GAD comparisons supply internal_success (boolean) and tokens (integer)
on every gad and gad_no_split checkpoint. Use max_nodes=1 for gad_no_split.
Use coupled, loose, or sequential as the category. Every task/trial must
include every supplied group. Results are JSON. Rates are in [0,1] and
differences ending in _pp are percentage points. No model requests are made.
"""

import argparse
import json
import statistics
import sys
from collections import defaultdict
from decimal import Decimal, InvalidOperation


def require(ok, message):
    if not ok:
        raise ValueError(message)


def amount(value):
    require(type(value) in (int, Decimal), "expected a JSON number")
    number = Decimal(value)
    require(number.is_finite() and 0 <= number <= Decimal("1e12"), "invalid amount")
    return number


def limit(value):
    try:
        return amount(Decimal(value))
    except (ValueError, InvalidOperation) as error:
        raise argparse.ArgumentTypeError("expected a nonnegative finite number") from error


def test_ids(values):
    require(isinstance(values, list) and all(isinstance(v, str) and v for v in values),
            "test IDs must be a list of nonempty strings")
    require(len(values) == len(set(values)), "duplicate test ID")
    return set(values)


def read_rows(lines, k):
    tasks, groups = {}, set()
    runs = defaultdict(dict)
    for line_number, line in enumerate(lines, 1):
        try:
            row = json.loads(line, parse_float=Decimal)
            task, category, group = row["task"], row["category"], row["group"]
            require(isinstance(task, str) and task, "missing task name")
            require(category in ("coupled", "loose", "sequential"), "unknown category")
            require(group in ("independent", "smat", "single", "task", "fixed_append",
                              "fixed_edit", "dynamic_append", "gad", "gad_no_split"), "unknown group")
            trial = row["trial"]
            step, attempt = row.get("checkpoint", 1), row.get("attempt", 1)
            require(all(type(n) is int and n > 0 for n in (trial, step, attempt)),
                    "trial, checkpoint and attempt must be positive integers")
            require(attempt <= (k if group == "independent" else 1), "invalid attempt")
            tests, passed = test_ids(row["tests"]), test_ids(row["passed"])
            require(tests and passed <= tests, "missing tests or unexpected passed ID")
            require(tasks.setdefault(task, (category, tests)) == (category, tests),
                    "inconsistent category or hidden tests")
            groups.add(group)
            attempts = runs[task, trial].setdefault(group, {}).setdefault(step, {})
            require(attempt not in attempts, "duplicate checkpoint for attempt")
            metrics = {}
            if group in ("gad", "gad_no_split"):
                require(type(row["internal_success"]) is bool, "expected internal_success boolean")
                require(type(row["tokens"]) is int and row["tokens"] >= 0, "invalid tokens")
                metrics = dict(internal_success=row["internal_success"], tokens=row["tokens"])
            attempts[attempt] = (amount(row["cost_usd"]), amount(row["seconds"]), passed, metrics)
        except (ValueError, KeyError, TypeError, InvalidOperation) as error:
            raise ValueError(f"line {line_number}: {error}") from error
    require({"independent", "smat"} <= groups, "need independent and smat groups")
    return tasks, groups, runs


def select(checkpoints, count, test_count, budget, seconds):
    # Select by checkpoint order alone. A later regression still counts.
    previous, chosen = {}, None
    for step, attempts in sorted(checkpoints.items()):
        require(len(attempts) == count, f"checkpoint {step} has incomplete attempts")
        for attempt, (cost, duration, _, _) in attempts.items():
            old_cost, old_duration = previous.get(attempt, (0, 0))
            require(cost >= old_cost and duration >= old_duration, "decreasing cost or time")
            previous[attempt] = cost, duration
        cost = sum(item[0] for item in attempts.values())
        wall = max(item[1] for item in attempts.values())
        if cost <= budget and wall <= seconds:
            successes = [item[2] for item in attempts.values()]
            chosen = dict(checkpoint=step, cost_usd=cost, seconds=wall,
                          coverage=len(set.union(*successes)) / test_count,
                          solved=int(any(len(ids) == test_count for ids in successes)),
                          **attempts[1][3])
    require(chosen is not None, "no affordable checkpoint; include earlier checkpoints")
    return chosen


def aggregate(pairs, groups):
    # Average trials within each task first so frequently rerun tasks cannot
    # dominate the comparison or the leave-one-task-out result.
    by_task = defaultdict(list)
    for pair in pairs:
        by_task[pair["task"]].append(pair["results"])
    scores = {}
    for group in sorted(groups):
        scores[group] = {
            key: statistics.fmean(statistics.fmean(run[group][key] for run in trials)
                                  for trials in by_task.values())
            for key in ("coverage", "solved", "cost_usd", "seconds")
        }
    paired = {}
    for group in sorted(groups - {"smat"}):
        paired[group] = {}
        for key in ("coverage", "solved"):
            deltas = [100 * statistics.fmean(run["smat"][key] - run[group][key]
                                              for run in trials)
                      for trials in by_task.values()]
            paired[group][key] = dict(
                mean_pp=statistics.fmean(deltas),
                task_sd_pp=statistics.stdev(deltas) if len(deltas) > 1 else None,
                without_largest_gain_pp=statistics.fmean(sorted(deltas)[:-1])
                if len(deltas) > 1 else None,
            )
    result = dict(tasks=len(by_task), pairs=len(pairs), means=scores, smat_minus=paired)
    for group in groups & {"gad", "gad_no_split"}:
        accepted = [p["results"][group] for p in pairs if p["results"][group]["internal_success"]]
        scores[group]["false_accept_rate"] = (
            statistics.fmean(1 - run["solved"] for run in accepted) if accepted else None
        )
    if {"gad", "gad_no_split"} <= groups:
        common = [p["results"] for p in pairs if p["results"]["gad"]["solved"]
                  and p["results"]["gad_no_split"]["solved"]]
        result["gad_ablation"] = dict(
            solved_gain_pp=100 * (scores["gad"]["solved"] - scores["gad_no_split"]["solved"]),
            jointly_solved=len(common),
            median_tokens={g: statistics.median(r[g]["tokens"] for r in common) if common else None
                           for g in ("gad", "gad_no_split")},
        )
    return result


def compare(lines, k, budget, seconds):
    require(k > 0 and amount(budget) > 0 and amount(seconds) > 0, "limits must be positive")
    tasks, groups, runs = read_rows(lines, k)
    pairs = []
    for (task, trial), rows in sorted(runs.items()):
        category, tests = tasks[task]
        try:
            require(rows.keys() == groups, f"missing groups: {sorted(groups - rows.keys())}")
            reference = select(rows["independent"], k, len(tests), budget, seconds)
            results = {"independent": reference}
            for group in sorted(groups - {"independent"}):
                results[group] = select(rows[group], 1, len(tests), reference["cost_usd"], seconds)
        except ValueError as error:
            raise ValueError(f"{task} trial {trial}: {error}") from error
        paired = {
            group: dict(
                coverage_pp=100 * (results["smat"]["coverage"] - other["coverage"]),
                solved_pp=100 * (results["smat"]["solved"] - other["solved"]),
                cost_usd=results["smat"]["cost_usd"] - other["cost_usd"],
                seconds=results["smat"]["seconds"] - other["seconds"],
            ) for group, other in results.items() if group != "smat"
        }
        pairs.append(dict(task=task, category=category, trial=trial, results=results,
                          smat_minus=paired))
    categories = {pair["category"] for pair in pairs}
    return {
        "k": k, "max_usd": budget, "max_seconds": seconds,
        "independent_metrics": {"coverage": "Union@k", "solved": "pass@k"},
        "overall": aggregate(pairs, groups),
        "by_category": {name: aggregate([p for p in pairs if p["category"] == name], groups)
                        for name in sorted(categories)},
        "pairs": pairs,
    }


def self_test():
    lines = [line for line in __doc__.splitlines() if line.startswith("{")]
    smat = json.loads(lines[-1])
    # A cheaper earlier solution succeeds. The latest affordable one regresses.
    lines.append(json.dumps(dict(smat, checkpoint=2, cost_usd=1, passed=["a"])))
    lines.append(json.dumps(dict(smat, checkpoint=3, cost_usd=1.01)))
    report = compare(lines, 2, 2, 60)
    pair = report["pairs"][0]["results"]
    assert pair["independent"]["coverage"] == 1 and pair["independent"]["solved"] == 0
    assert pair["smat"]["checkpoint"] == 2 and pair["smat"]["coverage"] == 0.5
    assert report["overall"]["smat_minus"]["independent"]["coverage"]["mean_pp"] == -50
    extra = [json.dumps(dict(json.loads(line), task="other", category="sequential"))
             for line in lines[:3]]
    both = compare(lines + extra, 2, 2, 60)
    assert both["overall"]["smat_minus"]["independent"]["coverage"]["mean_pp"] == -25
    assert both["overall"]["smat_minus"]["independent"]["coverage"]["without_largest_gain_pp"] == -50
    assert both["by_category"]["sequential"]["means"]["smat"]["solved"] == 1
    gad = [json.dumps(dict(smat, group=g, tokens=50, internal_success=True,
                           passed=["a"] if g == "gad_no_split" else ["a", "b"]))
           for g in ("gad", "gad_no_split")]
    comparison = compare(lines + gad, 2, 2, 60)["overall"]
    assert comparison["gad_ablation"]["solved_gain_pp"] == 100
    assert comparison["gad_ablation"]["jointly_solved"] == 0
    assert comparison["means"]["gad_no_split"]["false_accept_rate"] == 1
    for invalid in (lines[1:], lines + lines, lines + [json.dumps(dict(smat, trial=2))]):
        try:
            compare(invalid, 2, 2, 60)
        except ValueError:
            continue
        raise AssertionError("accepted incomplete or duplicated input")
    print("SMAT benchmark self-test passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("input", nargs="?", type=argparse.FileType("r", encoding="utf-8"), default=sys.stdin)
    parser.add_argument("--k", type=int, help="number of independent attempts per trial")
    parser.add_argument("--cost-usd", type=limit, help="per-task cost cap before matching")
    parser.add_argument("--seconds", type=limit, help="per-task wall-clock cap")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        self_test()
    elif None in (args.k, args.cost_usd, args.seconds):
        parser.error("specify --k, --cost-usd and --seconds")
    else:
        try:
            print(json.dumps(compare(args.input, args.k, args.cost_usd, args.seconds),
                             default=float, indent=2, allow_nan=False))
        except (ValueError, InvalidOperation) as error:
            parser.error(str(error))
