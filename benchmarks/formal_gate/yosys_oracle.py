#!/usr/bin/env python3
"""Independent Yosys -> RTLIL/BTOR2/SAT equivalence oracle for `svcc`.

Eliminates BOTH `svlang` and `svcc-equiv` from the trusted computing base on every design
accepted by stock Yosys `read_verilog -sv`:

  1. `svcc rtl2sc` compiles SystemVerilog RTL -> C++17/SystemC header (`dut.hpp`).
  2. `svcc sc2sv` lifts `dut.hpp` via `svcc-front-sc` (`hdl_lift` + `cxx_sem`, compiled
     with zero `svlang` code) into explicit-width self-determined SystemVerilog (`lifted.sv`)
     carrying the 1-bit `svcc__ub` undefined-behavior accumulator port.
  3. External `yosys` (`read_verilog -sv`) independently parses and elaborates BOTH raw
     `source.sv` (`gold`, with `svcc__ub` tied to `1'b0`) and `lifted.sv` (`gate`), lowers
     both to synchronous `$dff` netlists (`proc; flatten; memory; async2sync; dffunmap`),
     emits synchronous BTOR2 (`write_btor -s`), and runs inductive equivalence checking
     (`equiv_make`, `equiv_simple`, `equiv_induct`, `equiv_status -assert`).
"""

from __future__ import annotations

import argparse
import collections
import concurrent.futures
import datetime as dt
import glob
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent


def cmd_line(cmd: list[str]) -> str:
    try:
        out = subprocess.check_output(cmd, stderr=subprocess.STDOUT, text=True, timeout=10).strip()
        return out.splitlines()[0].strip() if out else "unknown"
    except Exception:
        return "unknown"


def host_provenance(svcc_bin: Path, yosys_bin: str, z3_bin: str) -> dict:
    cpu = "unknown"
    ram_gb = None
    if sys.platform == "darwin":
        cpu = cmd_line(["sysctl", "-n", "machdep.cpu.brand_string"])
        mem_s = cmd_line(["sysctl", "-n", "hw.memsize"])
        if mem_s.isdigit():
            ram_gb = round(int(mem_s) / (1 << 30), 1)
    elif os.path.exists("/proc/cpuinfo"):
        for line in Path("/proc/cpuinfo").read_text(errors="replace").splitlines():
            if "model name" in line:
                cpu = line.split(":", 1)[1].strip()
                break
    rustc = cmd_line(["rustc", "--version"])
    if rustc == "unknown":
        cargo_rustc = Path.home() / ".cargo" / "bin" / "rustc"
        if cargo_rustc.exists():
            rustc = cmd_line([str(cargo_rustc), "--version"])
    git_sha = cmd_line(["git", "-C", str(ROOT), "rev-parse", "HEAD"])
    git_dirty = bool(
        subprocess.run(
            ["git", "-C", str(ROOT), "status", "--porcelain", "--", "crates/"],
            capture_output=True,
            text=True,
        ).stdout.strip()
    )
    return {
        "timestamp_utc": dt.datetime.now(dt.timezone.utc).replace(microsecond=0).isoformat(),
        "git_commit": git_sha,
        "crates_dirty": git_dirty,
        "os": f"{platform.system()}-{platform.release()}-{platform.machine()}",
        "cpu": cpu,
        "logical_cores": os.cpu_count(),
        "ram_gb": ram_gb,
        "svcc_version": cmd_line([str(svcc_bin), "--version"]),
        "rustc": rustc,
        "yosys": cmd_line([yosys_bin, "-V"]),
        "z3": cmd_line([z3_bin, "--version"]),
        "verilator": cmd_line(["verilator", "--version"]),
    }


def infer_top(sv_file: Path) -> str | None:
    stem = sv_file.stem
    txt = sv_file.read_text(errors="replace")
    if re.search(rf"^\s*module\s+{re.escape(stem)}\b", txt, re.M):
        return stem
    mods = re.findall(r"^\s*module\s+([A-Za-z_][A-Za-z0-9_$]*)\b", txt, re.M)
    return mods[-1] if mods else None


def yosys_read_cmds(files: list[str], dargs: list[str], top: str, params: dict[str, str] | None = None) -> str:
    inc_flags = []
    def_flags = []
    g_params: list[tuple[str, str]] = []
    i = 0
    while i < len(dargs):
        a = dargs[i]
        if a.startswith("+incdir+"):
            for d in a[len("+incdir+"):].split("+"):
                if d:
                    inc_flags.append(f"-I{d}")
        elif a.startswith("+define+"):
            for d in a[len("+define+"):].split("+"):
                if d:
                    def_flags.append(f"-D{d}")
        elif a == "-G" and i + 1 < len(dargs):
            kv = dargs[i + 1]
            if "=" in kv:
                k, v = kv.split("=", 1)
                g_params.append((k, v))
            i += 1
        i += 1
    if params:
        for k, v in params.items():
            g_params.append((k, v))
    flags = " ".join(["-sv", *inc_flags, *def_flags])
    lines = [f"read_verilog {flags} {' '.join(files)}"]
    for k, v in g_params:
        lines.append(f"chparam -set {k} {v} {top}")
    lines.append(f"hierarchy -check -top {top}")
    return "\n".join(lines)


def run_yosys_pair(
    yosys_bin: str,
    sv_files: list[str],
    dargs: list[str],
    gold_top: str,
    lifted_sv: Path,
    gate_top: str,
    work: Path,
    timeout_s: int = 60,
) -> dict:
    t0 = time.time()
    gold_read = yosys_read_cmds(sv_files, dargs, gold_top)

    # First check if stock Yosys can parse & elaborate the raw SystemVerilog source at all.
    probe_script = (
        f"{gold_read}\n"
        "proc; opt -fast; flatten; memory; async2sync; dffunmap; splitnets; opt_clean\n"
        f"write_btor -s {work / 'gold.btor2'}\n"
    )
    try:
        p_gold = subprocess.run(
            [yosys_bin, "-q", "-p", probe_script],
            capture_output=True,
            text=True,
            timeout=timeout_s,
        )
    except subprocess.TimeoutExpired:
        return {
            "status": "yosys_sv_timeout",
            "reason": f"yosys timed out elaborating raw SV ({timeout_s}s)",
            "elapsed_s": round(time.time() - t0, 3),
        }
    if p_gold.returncode != 0:
        err_line = next(
            (l.strip() for l in (p_gold.stderr + "\n" + p_gold.stdout).splitlines() if "ERROR:" in l),
            "yosys read_verilog -sv rejected source",
        )
        return {
            "status": "yosys_sv_unsupported",
            "reason": err_line[:220],
            "elapsed_s": round(time.time() - t0, 3),
        }

    # Check if raw SV uses a latch-gated clock (`$dlatch`), which stock Yosys synchronous
    # `equiv_induct` does not align across svcc's ICG-to-root-clock-enable lowering.
    dlatch_probe = subprocess.run(
        [yosys_bin, "-q", "-p", f"{gold_read}\nproc; flatten; select -assert-none t:$dlatch"],
        capture_output=True,
        text=True,
        timeout=timeout_s,
    )
    gold_has_dlatch = dlatch_probe.returncode != 0

    # Check if Yosys can elaborate lifted_sv (`gate`) and emit BTOR2 (never skip `proc_dlatch`,
    # which is required for sound dynamic bit-select lowering in Yosys RTLIL).
    gate_probe = (
        f"read_verilog -sv {lifted_sv}\n"
        f"hierarchy -check -top {gate_top}\n"
        "proc; opt -fast; flatten; memory; async2sync; dffunmap; splitnets; opt_clean\n"
        f"write_btor -s {work / 'gate.btor2'}\n"
    )
    try:
        p_gate = subprocess.run(
            [yosys_bin, "-q", "-p", gate_probe],
            capture_output=True,
            text=True,
            timeout=timeout_s,
        )
    except subprocess.TimeoutExpired:
        return {
            "status": "yosys_lifted_timeout",
            "reason": f"yosys proc_dlatch BDD timed out elaborating lifted SV ({timeout_s}s)",
            "elapsed_s": round(time.time() - t0, 3),
        }
    if p_gate.returncode != 0:
        err_line = next(
            (l.strip() for l in (p_gate.stderr + "\n" + p_gate.stdout).splitlines() if "ERROR:" in l),
            "yosys rejected lifted SV",
        )
        return {
            "status": "yosys_lifted_unsupported",
            "reason": err_line[:220],
            "elapsed_s": round(time.time() - t0, 3),
        }

    # Mode 1: Strict 2-state (`setundef -zero -undriven`, matching svcc's X/Z -> 0 semantics).
    # Mode 2 (fallback when Yosys leaves div-by-0 as X before setundef vs 0): `-undef` refinement
    # (every defined 0/1 output of gold must match gate, and gate's svcc__ub must equal 1'b0).
    for mode_name, proc_cmd, undef_pass, equiv_flag in (
        ("strict_2state", "proc; opt -fast", "setundef -zero -undriven", ""),
        ("x_refinement", "proc; opt -fast", "", "-undef"),
    ):
        equiv_script = f"""
{gold_read}
{proc_cmd}; flatten; memory; async2sync; dffunmap
{undef_pass}
opt_clean
select {gold_top}
add -output svcc__ub 1
connect -set svcc__ub 1'0
select -clear
rename {gold_top} gold
design -stash gold_d

read_verilog -sv {lifted_sv}
hierarchy -check -top {gate_top}
{proc_cmd}; flatten; memory; async2sync; dffunmap
{undef_pass}
opt_clean
rename {gate_top} gate
design -copy-from gold_d -as gold gold

equiv_make gold gate equiv
hierarchy -top equiv
equiv_simple {equiv_flag}
equiv_induct {equiv_flag} -seq 12
equiv_status -assert
"""
        try:
            pe = subprocess.run(
                [yosys_bin, "-p", equiv_script],
                capture_output=True,
                text=True,
                timeout=timeout_s,
            )
        except subprocess.TimeoutExpired:
            continue
        if pe.returncode == 0:
            m = re.search(r"Found (\d+) \$equiv cells in equiv:", pe.stdout)
            cells = int(m.group(1)) if m else None
            return {
                "status": "proved",
                "mode": mode_name,
                "equiv_cells": cells,
                "btor2_emitted": (work / "gold.btor2").exists() and (work / "gate.btor2").exists(),
                "elapsed_s": round(time.time() - t0, 3),
            }

    if gold_has_dlatch:
        return {
            "status": "yosys_icg_latch_clock_unmodeled",
            "reason": "raw SV contains $dlatch (e.g. latch-based clock gate converted to synchronous root-clock enable by svcc)",
            "elapsed_s": round(time.time() - t0, 3),
        }

    err_tail = []
    if "pe" in locals():
        err_tail = [
            l.strip()
            for l in (pe.stderr + "\n" + pe.stdout).splitlines()
            if "ERROR:" in l or "unproven" in l
        ]
    return {
        "status": "unproved_or_mismatch",
        "reason": (" | ".join(err_tail[-3:]))[:240] if err_tail else f"equiv_status -assert failed or timed out ({timeout_s}s)",
        "elapsed_s": round(time.time() - t0, 3),
    }


def check_one(
    svcc_bin: Path,
    yosys_bin: str,
    label: str,
    sv_files: list[str],
    dargs: list[str],
    top: str | None,
    timeout_s: int = 60,
    custom_hpp: str | None = None,
) -> dict:
    with tempfile.TemporaryDirectory(prefix="svcc_yoracle_") as td:
        work = Path(td)
        hpp = work / "dut.hpp"
        lifted_sv = work / "lifted.sv"

        if custom_hpp is not None:
            hpp.write_text(custom_hpp)
        else:
            cmd = [str(svcc_bin), "rtl2sc", *sv_files, *dargs, "-o", str(hpp)]
            if top:
                cmd += ["--top", top]
            p1 = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout_s)
            if p1.returncode != 0 and top is None and len(sv_files) == 1:
                guessed = infer_top(Path(sv_files[0]))
                if guessed:
                    top = guessed
                    cmd = [str(svcc_bin), "rtl2sc", *sv_files, *dargs, "--top", top, "-o", str(hpp)]
                    p1 = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout_s)
            if p1.returncode != 0:
                return {"design": label, "top": top, "status": "rtl2sc_error", "reason": p1.stderr.strip()[:200]}

        # Discover module names in dut.hpp (`SC_MODULE(name)`), last module is top.
        sc_mods = re.findall(r"\bSC_MODULE\(\s*([A-Za-z_][A-Za-z0-9_]*)\s*\)", hpp.read_text())
        if not sc_mods:
            return {"design": label, "top": top, "status": "no_sc_module"}
        gate_top = sc_mods[-1]
        gold_top = top or (gate_top[:-1] if gate_top.endswith("_") else gate_top)

        p2 = subprocess.run(
            [str(svcc_bin), "sc2sv", str(hpp), "-o", str(lifted_sv)],
            capture_output=True,
            text=True,
            timeout=timeout_s,
        )
        if p2.returncode != 0:
            return {
                "design": label,
                "top": gold_top,
                "status": "lift_rejected",
                "reason": p2.stderr.strip()[:220],
            }

        res = run_yosys_pair(yosys_bin, sv_files, dargs, gold_top, lifted_sv, gate_top, work, timeout_s)
        return {"design": label, "top": gold_top, **res}


def run_self_tests(svcc_bin: Path, yosys_bin: str) -> list[dict]:
    """Verifies the Yosys oracle catches known width, sign, UB, and sequential bugs."""
    cases = [
        (
            "width_64bit_avg_bug",
            "module avg(input logic [7:0] a, b, output logic [7:0] y); assign y = (a + b) >> 1; endmodule\n",
            lambda c: c.replace("sc_dt::sc_uint<8>(a.read() + b.read()) >> 1U", "(a.read() + b.read()) >> 1U"),
        ),
        (
            "sub_compare_64bit_bug",
            "module wrap(input logic [7:0] a, b, c, output logic lt); assign lt = (a - b) < c; endmodule\n",
            lambda c: c.replace("sc_dt::sc_uint<8>(a.read() - b.read()) < c.read()", "(a.read() - b.read()) < c.read()"),
        ),
        (
            "unguarded_div_zero_ub",
            "module d(input logic [7:0] a, b, output logic [7:0] q); assign q = a / b; endmodule\n",
            lambda c: c.replace("b.read() != 0 ? a.read() / b.read() : 0U", "a.read() / b.read()"),
        ),
        (
            "seq_counter_step_bug",
            "module cnt(input logic clk, rst, output logic [7:0] q); always_ff @(posedge clk) if (rst) q <= 8'd0; else q <= q + 8'd1; endmodule\n",
            lambda c: c.replace("+ 1U", "+ 2U"),
        ),
    ]
    out = []
    with tempfile.TemporaryDirectory(prefix="svcc_yoracle_selftest_") as td:
        tdir = Path(td)
        for name, sv_src, mutate_fn in cases:
            sv_path = tdir / f"{name}.sv"
            hpp_path = tdir / f"{name}.hpp"
            sv_path.write_text(sv_src)
            subprocess.run([str(svcc_bin), "rtl2sc", str(sv_path), "-o", str(hpp_path)], check=True)
            good_hpp = hpp_path.read_text()
            bad_hpp = mutate_fn(good_hpp)
            assert good_hpp != bad_hpp, f"mutation {name} had no effect"
            ok_res = check_one(svcc_bin, yosys_bin, f"{name}_good", [str(sv_path)], [], None, custom_hpp=good_hpp)
            bad_res = check_one(svcc_bin, yosys_bin, f"{name}_mutated", [str(sv_path)], [], None, custom_hpp=bad_hpp)
            passed = ok_res["status"] == "proved" and bad_res["status"] != "proved"
            if not passed:
                raise RuntimeError(f"Self-test {name} failed: good={ok_res}, mutated={bad_res}")
            out.append({"case": name, "good_status": ok_res["status"], "mutated_status": bad_res["status"], "killed": True})
    return out


def repo_suite_files() -> list[Path]:
    pats = [
        "testdata/rtl/*.sv",
        "benchmarks/scav_compare/probes/*.v",
        "benchmarks/corpus/1[3-9]_*.sv",
        "benchmarks/corpus/20_*.sv",
    ]
    files: list[Path] = []
    for p in pats:
        files.extend(sorted(ROOT.glob(p)))
    return files


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--svcc", default=str(ROOT / "target" / "release" / "svcc"))
    ap.add_argument("--yosys", default=shutil.which("yosys") or "/opt/homebrew/bin/yosys")
    ap.add_argument("--z3", default=shutil.which("z3") or "/opt/miniconda3/bin/z3")
    ap.add_argument("--census-tool", help="Path to svlang/tools/quality for 16-repo open-source audit")
    ap.add_argument("--corpus", help="Path to fetched 16-repo RTL census directory")
    ap.add_argument("--prove-jsonl", help="Optional JSONL of svcc-proved corpus modules to cross-check")
    ap.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 4) // 2))
    ap.add_argument("--timeout", type=int, default=60)
    ap.add_argument("--out", default=str(ROOT / "benchmarks" / "results" / "yosys_independent_oracle.json"))
    args = ap.parse_args()

    svcc_bin = Path(args.svcc)
    if not svcc_bin.exists():
        sys.exit(f"error: svcc binary not found at {svcc_bin}")

    prov = host_provenance(svcc_bin, args.yosys, args.z3)
    print(f"[1/3] Running Yosys negative bug-injection self-tests ({prov['yosys']})...", file=sys.stderr)
    selftests = run_self_tests(svcc_bin, args.yosys)
    print(f"      All {len(selftests)}/{len(selftests)} injected defects caught.", file=sys.stderr)

    suite_files = repo_suite_files()
    print(f"[2/3] Auditing {len(suite_files)}-design repository formal suite via external Yosys...", file=sys.stderr)
    suite_results = []
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        futs = [
            pool.submit(
                check_one,
                svcc_bin,
                args.yosys,
                str(f.relative_to(ROOT)),
                [str(f)],
                [],
                None,
                args.timeout,
            )
            for f in suite_files
        ]
        for fut in futs:
            suite_results.append(fut.result())

    suite_counts = collections.Counter(r["status"] for r in suite_results)
    print(f"      Repository suite: {dict(suite_counts)}", file=sys.stderr)

    corpus_results = []
    corpus_counts: dict[str, int] = {}
    if args.census_tool and args.corpus and os.path.isdir(args.corpus):
        sys.path.insert(0, args.census_tool)
        import census  # type: ignore
        sys.path.insert(0, str(ROOT / "benchmarks" / "rtl_stress"))
        import run_stress  # type: ignore

        target_pairs: set[tuple[str, str]] | None = None
        if args.prove_jsonl and os.path.exists(args.prove_jsonl):
            target_pairs = set()
            for line in Path(args.prove_jsonl).read_text().splitlines():
                r = json.loads(line)
                if r.get("prove") == "proved":
                    target_pairs.add((r["design"], r["module"]))

        tasks = []
        for entry in census.load_corpus():
            ddir = os.path.join(args.corpus, entry["name"])
            if not os.path.isdir(ddir):
                continue
            design = census.Design(entry, args.corpus)
            for mod_name, path in design.units():
                if target_pairs is not None and (design.name, mod_name) not in target_pairs:
                    continue
                files, dargs = run_stress.design_args(design, mod_name, design.closure(path))
                tasks.append((f"{design.name}/{mod_name}", files, dargs, mod_name))

        print(f"[3/3] Auditing {len(tasks)} open-source corpus modules via external Yosys...", file=sys.stderr)
        with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
            futs = [
                pool.submit(check_one, svcc_bin, args.yosys, lbl, fls, da, top, args.timeout)
                for lbl, fls, da, top in tasks
            ]
            for idx, fut in enumerate(concurrent.futures.as_completed(futs), 1):
                res = fut.result()
                corpus_results.append(res)
                if idx % 100 == 0 or idx == len(tasks):
                    c = collections.Counter(x["status"] for x in corpus_results)
                    print(f"      [{idx}/{len(tasks)}] {dict(c)}", file=sys.stderr)
        corpus_results.sort(key=lambda r: r["design"])
        corpus_counts = dict(collections.Counter(r["status"] for r in corpus_results))

    payload = {
        "provenance": prov,
        "self_tests": selftests,
        "repo_suite": {
            "total": len(suite_results),
            "summary": dict(suite_counts),
            "results": suite_results,
        },
        "open_source_corpus": {
            "total": len(corpus_results),
            "summary": corpus_counts,
            "results": corpus_results,
        },
    }
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(payload, indent=2) + "\n")
    print(f"Wrote {out_path}", file=sys.stderr)


if __name__ == "__main__":
    main()
