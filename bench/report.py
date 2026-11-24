#!/usr/bin/env python3
"""Turns run.sh and raw.sh result files into Markdown tables, one pair per device.

    bench/report.py --device "Loop device on NVMe" a.json b.json --device "SSD" c.json

Each file is one column. Cells show the median of the runs and, in brackets,
the lowest and highest run; "failed" marks a workload the tool could not
finish. The second table gives the driver's CPU seconds per run: the FUSE
daemon's time when run.sh was given --driver, otherwise the reader's system
time, which is where a kernel driver's work is charged.
"""

import json
import statistics
import sys
from collections.abc import Callable

Run = dict[str, float]

MIB = 2**20


def rate(key: str, scale: float = 1) -> Callable[[Run], float]:
    return lambda r: r[key] / scale / r["wall_s"]


# (row title, workload, value of one run)
ROWS: list[tuple[str, str, Callable[[Run], float]]] = [
    ("W1 sequential read, MiB/s", "W1", lambda r: r["bw_mib_s"]),
    ("W2 small files, files/s", "W2", rate("files")),
    ("W2 small files, MiB/s", "W2", rate("bytes", MIB)),
    ("W3 cold walk, entries/s", "W3", rate("entries")),
    *[(f"W4 {c}, MiB/s", f"W4-{c}", rate("bytes", MIB)) for c in ("zlib", "lzvn", "lzfse", "lzbitmap")],
    ("W5 random 4 KiB, IOPS", "W5", lambda r: r["iops"]),
    ("W5 random 4 KiB, p50 µs", "W5", lambda r: r["p50_us"]),
    ("W5 random 4 KiB, p99 µs", "W5", lambda r: r["p99_us"]),
]


def number(x: float) -> str:
    return f"{x:,.0f}" if abs(x) >= 100 else f"{x:.1f}"


def cell(values: list[float]) -> str:
    if not values:
        return "—"
    if len(values) == 1:
        return number(values[0])
    return f"{number(statistics.median(values))} ({number(min(values))}–{number(max(values))})"


def runs_of(result: dict, workload: str) -> list[Run]:
    return [r for r in result["runs"] if r["workload"] == workload and "error" not in r]


def failed(result: dict, workload: str) -> bool:
    return any(r["workload"] == workload and "error" in r for r in result["runs"])


def column(result: dict, workload: str, value: Callable[[Run], float]) -> str:
    if failed(result, workload):
        return "failed"
    return cell([value(r) for r in runs_of(result, workload)])


def driver_cpu(r: Run) -> float:
    return r["driver_cpu_s"] if r["driver_cpu_s"] is not None else r["reader_sys_s"]


def table(header: str, rows: list[list[str]], labels: list[str]) -> str:
    lines = [f"| {header} | " + " | ".join(labels) + " |", "|---|" + "---:|" * len(labels)]
    lines += ["| " + " | ".join(row) + " |" for row in rows]
    return "\n".join(lines)


def device_section(title: str, results: list[dict]) -> str:
    labels = [r["label"] for r in results]
    perf = [[name] + [column(res, w, f) for res in results] for name, w, f in ROWS]
    workloads = list(dict.fromkeys(w for _, w, _ in ROWS))
    cpu = [
        [w] + ["—" if res.get("raw") else column(res, w, driver_cpu) for res in results]
        for w in workloads
    ]
    columns = "\n".join(
        f"- {r['label']}: {r['device']}; kernel {r['kernel']}, {r['cpus']} CPUs ({r['cpu']})" for r in results
    )
    errors = "\n".join(
        f"- {res['label']}, {r['workload']}: {r['error']}" for res in results for r in res["runs"] if "error" in r
    )
    return "\n\n".join(
        [f"### {title}", table("Workload", perf, labels), table("Driver CPU s per run", cpu, labels), columns]
        + ([f"Failures:\n\n{errors}"] if errors else [])
    )


def main(argv: list[str]) -> None:
    groups: list[tuple[str, list[dict]]] = []
    args = iter(argv)
    for arg in args:
        if arg == "--device":
            groups.append((next(args), []))
        elif groups:
            groups[-1][1].append(json.load(open(arg)))
        else:
            sys.exit(__doc__)
    if not groups:
        sys.exit(__doc__)
    print("\n\n".join(device_section(title, results) for title, results in groups))


if __name__ == "__main__":
    main(sys.argv[1:])
