#!/usr/bin/env python3
"""Summarize browser_perf.py JSONL and the matching, unchanged raw stderr logs."""
import argparse
from collections import defaultdict
from itertools import pairwise
import json
import math
from pathlib import Path
import statistics


def distribution(values):
    if not values:
        return None
    values = sorted(values)
    return {
        "count": len(values),
        "p50": statistics.median(values),
        "p95": values[math.ceil(len(values) * 0.95) - 1],
        "max": values[-1],
    }


def process_changes(samples):
    seconds = (samples[-1]["monotonic_ns"] - samples[0]["monotonic_ns"]) / 1e9
    result = {}
    for role in samples[0]["processes"]:
        snapshots = [sample["processes"][role] for sample in samples]
        delta = sum(
            end[process][0] - start[process][0]
            for start, end in pairwise(snapshots) for process in start.keys() & end.keys()
        )
        pss = [sum(record[1] for record in snapshot.values()) for snapshot in snapshots]
        result[role] = {
            "cpu_cores_lower_bound": round(delta / samples[0]["tick_hz"] / seconds, 3),
            "pss_kib": distribution(pss),
            "last_processes": len(snapshots[-1]),
        }
    return result


def parse_record(line):
    parts = line.split()[1:]
    if any("=" not in field for field in parts):
        return None
    fields = dict(field.split("=", 1) for field in parts)
    numbers = {"pid", "at_us", "elapsed_us"}
    stage = fields.get("stage")
    if stage == "exchange":
        numbers |= {"ok", "base64_bytes"}
    if stage == "gpui_paint":
        numbers.add("ok")
        if not fields.get("image"):
            return None
    numbers |= {"bytes", "base64_bytes", "replaced"} & fields.keys()
    if not stage or len(fields) != len(parts) or not all(fields.get(k, "").isdigit() for k in numbers):
        return None
    return fields


def frame_stats(text):
    elapsed = defaultdict(list)
    first_paint = set()
    times = defaultdict(list)
    counts = defaultdict(int)
    for line in text.splitlines():
        if not line.startswith("browser-perf "):
            continue
        fields = parse_record(line)
        if fields is None:
            counts["malformed_records"] += 1
            continue
        stage = fields["stage"]
        if stage == "gpui_paint":
            image = (fields["pid"], fields["image"])
            if fields["ok"] != "1" or image in first_paint:
                continue
            first_paint.add(image)
            times[fields["pid"]].append(int(fields["at_us"]))
        if stage == "exchange":
            if fields["ok"] == "0":
                stage = "exchange_error"
            else:
                stage = "exchange_frame" if int(fields["base64_bytes"]) else "exchange_no_frame"
        elapsed[stage].append(int(fields["elapsed_us"]))
        for field in ("bytes", "base64_bytes", "replaced"):
            if field in fields:
                counts[f"{stage}_{field}"] += int(fields[field])
    return {
        "elapsed_us": {stage: distribution(values) for stage, values in elapsed.items()},
        "first_gpui_paint_gap_us": distribution([
            finish - start for values in times.values() for start, finish in pairwise(values)
        ]),
        "totals": counts,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("samples", type=Path)
    parser.add_argument("--log", action="append", default=[], help="role=PATH (as passed to runner)")
    args = parser.parse_args()
    logs = dict(log.split("=", 1) for log in args.log)
    phases = defaultdict(list)
    operations = defaultdict(list)
    for line in args.samples.read_text().splitlines():
        sample = json.loads(line)
        if "processes" in sample:
            phases[sample["phase"]].append(sample)
        elif "elapsed_ns" in sample:
            operations[sample["phase"]].append(sample["elapsed_ns"] / 1_000_000)
    result = {"operation_ms": {name: distribution(times) for name, times in operations.items()}}
    for phase, samples in phases.items():
        if len(samples) < 2:
            continue
        row = result[phase] = {
            "seconds": (samples[-1]["monotonic_ns"] - samples[0]["monotonic_ns"]) / 1e9,
            "processes": process_changes(samples),
        }
        for role, path in logs.items():
            start = samples[0]["logs"][role]
            end = samples[-1]["logs"][role]
            with Path(path).open("rb") as file:
                if start > 0:
                    file.seek(start - 1)
                    prefix = file.read(1)
                else:
                    prefix = b"\n"
                segment = file.read(end - start)
                if prefix != b"\n":
                    segment = segment.partition(b"\n")[2]
                complete, _, _ = segment.rpartition(b"\n")
                row[role] = frame_stats(complete.decode(errors="replace"))
    print(json.dumps(result, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
