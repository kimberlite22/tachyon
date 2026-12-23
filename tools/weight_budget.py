"""Compare packaged Windows smoke measurements against tools/weight-budget.json."""
import json
import os
from pathlib import Path

DEFAULT_BUDGET = Path(__file__).with_name("weight-budget.json")


def load_budget(path=DEFAULT_BUDGET):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def _fmt_number(value, unit):
    if value is None:
        return "n/a"
    if unit == "MiB":
        return f"{value:.1f} MiB"
    if unit == "ms":
        return f"{int(round(value))} ms"
    return f"{int(value)} {unit}"


def _fmt_delta(delta, unit):
    if delta is None:
        return "n/a"
    if unit == "MiB":
        return f"{delta:+.1f} MiB"
    if unit == "ms":
        return f"{int(round(delta)):+d} ms"
    return f"{int(delta):+d}"


def evaluate(measurements, budget=None):
    """Return (report_lines, failures) comparing measurements against the budget."""
    budget = load_budget() if budget is None else budget
    lines = ["Weight budget (Windows smoke, old vs new):"]
    failures = []
    for key, spec in budget["metrics"].items():
        if key not in measurements:
            label = spec.get("label", key)
            lines.append(f"  {label}: no measurement")
            if spec.get("enforce"):
                failures.append(f"{label} was not measured")
            continue
        actual = measurements[key]
        baseline = spec.get("baseline")
        unit = spec.get("unit", "")
        label = spec.get("label", key)
        enforce = bool(spec.get("enforce"))
        max_inc = spec.get("max_increase")
        if baseline is None:
            reason = spec.get("reason", "no baseline yet")
            lines.append(f"  {label}: {_fmt_number(actual, unit)} (report-only: {reason})")
            continue
        delta = actual - baseline
        if enforce and max_inc is not None:
            limit = baseline + max_inc
            over = actual > limit
            status = "FAIL" if over else "OK"
            line = (
                f"  {label}: {_fmt_number(baseline, unit)} -> {_fmt_number(actual, unit)} "
                f"({_fmt_delta(delta, unit)}, limit {_fmt_number(limit, unit)}) [{status}]"
            )
            lines.append(line)
            if over:
                failures.append(
                    f"{label} grew from {_fmt_number(baseline, unit)} to {_fmt_number(actual, unit)} "
                    f"({_fmt_delta(delta, unit)}, limit {_fmt_number(limit, unit)})"
                )
        else:
            reason = spec.get("reason", "too variable for a hard limit")
            lines.append(
                f"  {label}: {_fmt_number(baseline, unit)} -> {_fmt_number(actual, unit)} "
                f"({_fmt_delta(delta, unit)}, report-only: {reason})"
            )
    return lines, failures


def check(measurements, *, enforce=True, budget_path=DEFAULT_BUDGET, summary_path=None):
    """Print old vs new, append to GITHUB_STEP_SUMMARY if set, and raise on failure."""
    lines, failures = evaluate(measurements, load_budget(budget_path))
    if not enforce:
        lines.append("Weight budget gate disabled for this run. Other smoke assertions still apply.")
    if failures:
        lines.append("Weight budget exceeded." if enforce else "These measurements would have failed the gate.")
        lines.append("The manual report-only option is --no-weight-gate or TACHYON_NO_WEIGHT_GATE=1.")
    report = "\n".join(lines)
    print(report, flush=True)
    target = summary_path if summary_path is not None else os.environ.get("GITHUB_STEP_SUMMARY")
    if target:
        with open(target, "a", encoding="utf-8") as handle:
            handle.write("\n" + report + "\n")
    if failures:
        detail = "; ".join(failures)
        if not enforce:
            print(
                f"Weight budget gate disabled (--no-weight-gate / TACHYON_NO_WEIGHT_GATE=1); "
                f"would have failed: {detail}",
                flush=True,
            )
            return failures
        raise AssertionError(
            f"Weight budget exceeded: {detail}. A manual build with weight_report_only, "
            f"--no-weight-gate or TACHYON_NO_WEIGHT_GATE=1 reports the measurement without enforcing it."
        )
    return []
