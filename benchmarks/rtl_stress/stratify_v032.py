#!/usr/bin/env python3
"""Compute stratified v0.3.2 tables & summary JSON from:
  - benchmarks/results/rtl_prove_corpus_v032.jsonl
  - benchmarks/results/rtl_stress_m52_cosim.jsonl  (3,000-step Verilator co-sim baseline)
  - benchmarks/results/yosys_independent_oracle.json
  - ../svlang/docs/reference/census.md             (per-repo non-standalone invalid top counts)
"""

from __future__ import annotations

import collections
import json
import statistics
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent

# Exact non-standalone ("invalid as a top") counts per repository from svlang/docs/reference/census.md
# (modules rejected standalone by BOTH svlang and slang due to placeholder parameters / unconnected SV interface ports).
INVALID_STANDALONE_TOPS = {
    "picorv32": 6,
    "serv": 41,
    "biriscv": 4,
    "verilog-axi": 0,
    "scr1": 1,
    "tech_cells_generic": 0,
    "common_cells": 6,
    "axi": 111,
    "cvfpu": 3,
    "ibex": 3,
    "cv32e40p": 11,
    "cv32e40x": 10,
    "cva6": 68,
    "caliptra-rtl": 27,
    "opentitan": 35,
    "basejump_stl": 285,
}


def classify_rejection(rec: dict) -> str:
    conv = rec.get("convert")
    if conv in ("timeout", "crash"):
        return "resource_or_limit"
    msgs = " | ".join((rec.get("constructs") or []) + (rec.get("messages") or [])).lower()
    if any(
        k in msgs
        for k in (
            "interface port",
            "type parameter",
            "has no constant value",
            "non-positive width",
            "negative or reversed",
            "unknown module",
            "must be read before",
            "cannot stand alone",
            "parameter",
        )
    ):
        return "non_standalone_or_param_template"
    if any(
        k in msgs
        for k in (
            "initial",
            "$isunknown",
            "task call",
            "assertion",
            "assumption",
            "string",
            "inout",
            "drive strength",
            "delay",
            "plusargs",
            "system function",
        )
    ):
        return "behavioral_or_sim_sv"
    return "synthesizable_subset_gap"


def classify_notcovered(rec: dict) -> str:
    reason = (rec.get("prove_reason") or "").lower()
    if "clock" in reason:
        return "multi_or_derived_clock"
    if "hdl-lift" in reason or "cxx" in reason:
        return "cpp_lifter_form"
    if "array" in reason or "memory" in reason:
        return "array_or_mem_init"
    return "other_proof_boundary"


def main() -> None:
    v032_path = ROOT / "benchmarks" / "results" / "rtl_prove_corpus_v032.jsonl"
    cosim_path = ROOT / "benchmarks" / "results" / "rtl_stress_m52_cosim.jsonl"
    yor_path = ROOT / "benchmarks" / "results" / "yosys_independent_oracle.json"

    meta = {}
    recs = []
    for line in v032_path.read_text().splitlines():
        obj = json.loads(line)
        if "meta" in obj:
            meta = obj["meta"]
        else:
            recs.append(obj)

    cosim_map: dict[tuple[str, str], str] = {}
    if cosim_path.exists():
        for line in cosim_path.read_text().splitlines():
            obj = json.loads(line)
            if "design" in obj and "module" in obj and "cosim" in obj:
                cosim_map[(obj["design"], obj["module"])] = obj["cosim"]

    yor = json.loads(yor_path.read_text()) if yor_path.exists() else {}
    yor_corpus = {
        tuple(r["design"].split("/", 1)): r["status"]
        for r in yor.get("open_source_corpus", {}).get("results", [])
        if "/" in r.get("design", "")
    }

    # 1. Per-codebase funnel
    designs = sorted({r["design"] for r in recs})
    per_repo = []
    totals = collections.Counter()
    for d in designs:
        rs = [r for r in recs if r["design"] == d]
        n_mod = len(rs)
        n_inv = INVALID_STANDALONE_TOPS.get(d, 0)
        n_valid = n_mod - n_inv
        n_conv = sum(1 for r in rs if r.get("convert") == "ok")
        n_cc = sum(1 for r in rs if r.get("compile") == "ok")
        n_cosim = sum(1 for r in rs if cosim_map.get((d, r["module"])) == "pass")
        n_proved = sum(1 for r in rs if r.get("prove") == "proved")
        n_bounded = sum(1 for r in rs if r.get("prove") == "bounded")
        n_fail = sum(1 for r in rs if r.get("prove") in ("fail", "error", "timeout"))
        n_notcov = sum(1 for r in rs if r.get("prove") == "notcovered")
        n_yor_proved = sum(1 for r in rs if yor_corpus.get((d, r["module"])) == "proved")
        row = {
            "design": d,
            "modules": n_mod,
            "invalid_top": n_inv,
            "valid_top": n_valid,
            "converted": n_conv,
            "cpp_compiles": n_cc,
            "cosim_pass_m52": n_cosim,
            "proved": n_proved,
            "bounded": n_bounded,
            "fail_or_timeout": n_fail,
            "notcovered": n_notcov,
            "yosys_proved": n_yor_proved,
        }
        per_repo.append(row)
        for k, v in row.items():
            if isinstance(v, int):
                totals[k] += v

    # 2. Register-bucket stratification (over modules where prove ran and states_paired is known)
    reg_buckets = [
        ("0 (Combinational)", lambda p: p == 0),
        ("1--32 registers", lambda p: 1 <= p <= 32),
        ("33--256 registers", lambda p: 33 <= p <= 256),
        ("257+ registers", lambda p: p >= 257),
    ]
    reg_table = []
    max_paired_proved = 0
    for label, pred in reg_buckets:
        sub = [r for r in recs if r.get("prove_paired") is not None and pred(int(r["prove_paired"]))]
        p_cnt = sum(1 for r in sub if r.get("prove") == "proved")
        b_cnt = sum(1 for r in sub if r.get("prove") == "bounded")
        f_cnt = sum(1 for r in sub if r.get("prove") in ("fail", "error", "timeout"))
        z3_ms = [r["prove_z3_us"] / 1000.0 for r in sub if r.get("prove") == "proved" and r.get("prove_z3_us") is not None]
        for r in sub:
            if r.get("prove") == "proved":
                max_paired_proved = max(max_paired_proved, int(r["prove_paired"]))
        reg_table.append(
            {
                "bucket": label,
                "checked": len(sub),
                "proved": p_cnt,
                "bounded": b_cnt,
                "fail_or_timeout": f_cnt,
                "median_z3_ms": round(statistics.median(z3_ms), 1) if z3_ms else None,
                "p95_z3_ms": round(sorted(z3_ms)[int(0.95 * (len(z3_ms) - 1))], 1) if z3_ms else None,
                "max_z3_ms": round(max(z3_ms), 1) if z3_ms else None,
            }
        )

    # 3. Clock-topology stratification (over all C++-compiled modules)
    compiled_recs = [r for r in recs if r.get("compile") == "ok"]
    clk_buckets = [
        ("0 clocks (combinational)", lambda c: c == 0),
        ("1 root clock (incl. ICG -> enable)", lambda c: c == 1),
        (">=2 clocks (multi-clock)", lambda c: c >= 2),
    ]
    clk_table = []
    for label, pred in clk_buckets:
        sub = [r for r in compiled_recs if pred(int(r.get("sc_clocks", 0)))]
        clk_table.append(
            {
                "topology": label,
                "compiled": len(sub),
                "proved": sum(1 for r in sub if r.get("prove") == "proved"),
                "bounded": sum(1 for r in sub if r.get("prove") == "bounded"),
                "fail_or_timeout": sum(1 for r in sub if r.get("prove") in ("fail", "error", "timeout")),
                "notcovered": sum(1 for r in sub if r.get("prove") == "notcovered"),
            }
        )

    # 4. Non-converted & NotCovered taxonomy
    non_conv = [r for r in recs if r.get("convert") != "ok"]
    conv_stage_counts = collections.Counter(r.get("convert") for r in non_conv)
    rej_buckets = collections.Counter(classify_rejection(r) for r in non_conv)
    notcov_recs = [r for r in compiled_recs if r.get("prove") == "notcovered"]
    notcov_buckets = collections.Counter(classify_notcovered(r) for r in notcov_recs)
    fail_recs = [r for r in compiled_recs if r.get("prove") in ("fail", "error", "timeout")]
    import run_stress  # type: ignore

    fail_causes = collections.Counter(
        ("timeout" if r.get("prove") == "timeout" else run_stress.fail_cause(r)) for r in fail_recs
    )

    all_proved_z3 = sorted(
        r["prove_z3_us"] / 1000.0
        for r in compiled_recs
        if r.get("prove") == "proved" and r.get("prove_z3_us") is not None
    )

    summary = {
        "meta": meta,
        "totals": dict(totals),
        "max_paired_registers_proved": max_paired_proved,
        "proved_z3_ms": {
            "median": round(statistics.median(all_proved_z3), 1) if all_proved_z3 else None,
            "p95": round(all_proved_z3[int(0.95 * (len(all_proved_z3) - 1))], 1) if all_proved_z3 else None,
            "max": round(max(all_proved_z3), 1) if all_proved_z3 else None,
        },
        "per_repository": per_repo,
        "by_register_depth": reg_table,
        "by_clock_topology": clk_table,
        "non_converted_stage": dict(conv_stage_counts),
        "non_converted_taxonomy": dict(rej_buckets),
        "notcovered_taxonomy": dict(notcov_buckets),
        "fail_or_timeout_causes": dict(fail_causes),
        "yosys_repo_suite": yor.get("repo_suite", {}).get("summary", {}),
        "yosys_open_source_corpus": yor.get("open_source_corpus", {}).get("summary", {}),
    }
    out_json = ROOT / "benchmarks" / "results" / "v032_stratified_summary.json"
    out_json.write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
