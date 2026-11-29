"""Attribute paired f64 water residuals without instrumenting the installed kernel.

Run with no arguments to check the one-layer regression witness. Supply a bottom-first
CLI input column with --input to investigate another column. The tracer builds
the source twice in a temporary directory and compares the unmodified CLI
output with the traced output before reporting the stage contributions.
"""

import argparse
import ast
from collections import defaultdict
import hashlib
import json
import math
from pathlib import Path
import shutil
import subprocess
import tempfile


WATER_FIELDS = ("qv", "qc", "qr", "qi", "qs", "qg")
WITNESS = "245 0.004 0 0 0 0 5e-10 1e8 0 0 0 0 1 1 100000 100\n"
RUST = Path(__file__).resolve().parents[1]


def trace_line(stage, state):
    values = ", ".join(f"{state}.{field}.value()" for field in WATER_FIELDS)
    return f'    eprintln!("water {stage} {{:?}}", [{values}]);\n'


def instrument_coordinator(path):
    source = path.read_text()

    def replace(anchor, replacement):
        nonlocal source
        if source.count(anchor) != 1:
            raise RuntimeError(f"expected one trace anchor in {path.name}: {anchor.strip()}")
        source = source.replace(anchor, replacement)

    replace("    let therm = ThermoParams::default();\n",
            trace_line("phase_entry", "state") + "    let therm = ThermoParams::default();\n")
    freeze = "    let homogeneous = apply_homogeneous_freeze_supercold(after_melt, &therm, 40.);\n"
    replace(freeze, trace_line("melt", "after_melt") + freeze
            + trace_line("homogeneous_freeze", "homogeneous"))
    diagnose = "    let rates = diagnose_rates(tape, working, rho, pre2, ncmin, dt);\n"
    replace(diagnose, trace_line("inline_freeze", "working") + diagnose)
    # The paired rate application constructs its Layer after clamping the raw
    # updated condensates. Read the raw values before that projection.
    heat_update = "    let t = s.t - heat / cpm * dt;\n"
    replace(heat_update, heat_update
            + '    eprintln!("water raw_rate_update {:?}", [qv, qc, qr, qi, qs, qg].map(|q| q.value()));\n')
    replace("    let final_bg =\n", trace_line("post_rate_positivity", "updated")
            + "    let final_bg =\n")
    for anchor, stage in (
        ("updated = reclassify_ice(updated, rho, &cleanup, reference);", "reclassify_ice"),
        ("updated = reclassify_small_rain_to_cloud(updated, rho, &cleanup);", "reclassify_rain"),
        ("updated.nccn = adjusted.nccn;", "saturation_adjustment"),
        ("updated = apply_threshold_cleanup(updated, &cleanup);", "threshold_cleanup"),
    ):
        line = f"    {anchor}\n"
        replace(line, line + trace_line(stage, "updated"))
    limiter = "limit_numbers(updated, rho, ncmin, &cleanup, reference)"
    replace(f"    {limiter}\n", f"    let limited = {limiter};\n"
            + trace_line("dsd_number_limits", "limited") + "    limited\n")
    path.write_text(source)


def read_column(source):
    column = []
    for line in source.splitlines():
        words = line.partition("#")[0].split()
        if not words:
            continue
        if len(words) != 16:
            raise ValueError("expected 16 CLI fields on each nonempty level")
        column.append([float(word) for word in words])
    if not column:
        raise ValueError("expected a nonempty column")
    # The traced coordinator visits each interval's levels from top to bottom.
    return list(reversed(column))


def source_digest(work):
    digest = hashlib.sha256()
    files = [work / name for name in ("Cargo.toml", "Cargo.lock", "build.rs")]
    files.extend(path for path in (work / "src").rglob("*") if path.is_file())
    for path in sorted(files):
        digest.update(path.relative_to(work).as_posix().encode())
        digest.update(b"\0")
        digest.update(hashlib.sha256(path.read_bytes()).digest())
    return digest.hexdigest()


def summarize(output, trace, column):
    keys = dict(part.split("=") for line in output.splitlines()[:3]
                for part in line.split() if "=" in part)
    trace_stages = (
        "phase_entry", "melt", "homogeneous_freeze", "inline_freeze", "raw_rate_update",
        "post_rate_positivity", "reclassify_ice", "reclassify_rain", "saturation_adjustment",
        "threshold_cleanup", "dsd_number_limits",
    )
    intervals = int(keys["cloud_intervals"])
    if intervals == 0:
        raise ValueError("the trace requires at least one active cloud interval")
    rows = [line.split(" ", 2)[1:] for line in trace.splitlines() if line.startswith("water ")]
    if tuple(stage for stage, _ in rows) != trace_stages * (len(column) * intervals):
        raise RuntimeError("unexpected trace stage order or count")

    before = [level[1:7] for level in column]
    weights = [level[12] * level[15] for level in column]
    changes = defaultdict(lambda: [[] for _ in WATER_FIELDS])
    nr_stages = len(trace_stages)
    clamp_cells = []
    for index, (stage, vector) in enumerate(rows):
        interval, k = divmod(index // nr_stages, len(column))
        after = ast.literal_eval(vector)
        if len(after) != len(WATER_FIELDS) or not all(map(math.isfinite, after)):
            raise RuntimeError("expected six finite water moments in every trace row")
        if stage == "phase_entry":
            stage = "transport_and_entry_projection"
        for field, (start, end) in enumerate(zip(before[k], after)):
            change = (end - start) * weights[k]
            changes[stage][field].append(change)
            if stage == "post_rate_positivity" and change:
                clamp_cells.append({
                    "interval": interval + 1,
                    "native_level": len(column) - k,
                    "field": WATER_FIELDS[field],
                    "preclamp_kg_kg": start,
                    "delta_kg_m2": change,
                })
        before[k] = after

    reported = {
        name: list(map(float, values))[::-1]
        for name, *values in (line.split() for line in output.splitlines()[3:])
        if name in WATER_FIELDS
    }
    for field, name in enumerate(WATER_FIELDS):
        if reported.get(name) != [level[field] for level in before]:
            raise RuntimeError(f"trace does not reach the returned {name} state")

    export = float(keys["total_export_kg_m2"])
    residual = float(keys["water_residual_kg_m2"])
    stages = {
        stage: {"by_species_kg_m2": dict(zip(WATER_FIELDS, map(math.fsum, fields))),
                "total_kg_m2": math.fsum(value for species in fields for value in species)}
        for stage, fields in changes.items()
    }
    explained = math.fsum([entry["total_kg_m2"] for entry in stages.values()] + [export])
    return {
        "levels": len(column),
        "cloud_intervals": intervals,
        "trace_preserved_cli_output": True,
        "surface_export_kg_m2": export,
        "water_residual_kg_m2": residual,
        "stages": stages,
        "post_rate_positivity_cells": clamp_cells,
        "summed_stage_deltas_plus_export_kg_m2": explained,
        "residual_minus_trace_sum_kg_m2": residual - explained,
        "transport_and_entry_projection_plus_export_kg_m2":
            stages["transport_and_entry_projection"]["total_kg_m2"] + export,
    }


def verify_witness(report):
    stages = report["stages"]
    cleanup = stages["threshold_cleanup"]["total_kg_m2"]
    graupel = stages["threshold_cleanup"]["by_species_kg_m2"]["qg"]
    if not (-1.0e-7 < cleanup < -9.9e-8
            and cleanup == graupel
            and report["surface_export_kg_m2"] == 0.
            and stages["post_rate_positivity"]["total_kg_m2"] == 0.
            and stages["dsd_number_limits"]["total_kg_m2"] == 0.
            and abs(report["water_residual_kg_m2"] - cleanup) < 5.e-16):
        raise RuntimeError("one-layer witness no longer closes with graupel threshold cleanup")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", type=Path, help="bottom-first CLI-formatted native column")
    parser.add_argument("--dt", type=float, default=20.)
    parser.add_argument("--surface", choices=("land", "sea"))
    parser.add_argument("--ncmin-land", type=float, default=0.)
    parser.add_argument("--ncmin-sea", type=float, default=0.)
    args = parser.parse_args()
    if not math.isfinite(args.dt) or args.dt <= 0:
        parser.error("dt must be finite and positive")
    source = args.input.read_bytes() if args.input else WITNESS.encode()
    column = read_column(source.decode())

    with tempfile.TemporaryDirectory(prefix="kdm6-water-trace-") as directory:
        work = Path(directory)
        for name in ("Cargo.toml", "Cargo.lock", "build.rs"):
            shutil.copy2(RUST / name, work / name)
        shutil.copytree(RUST / "src", work / "src")
        snapshot_sha256 = source_digest(work)
        input_path = work / "input.txt"
        input_path.write_bytes(source)
        cli = [str(work / "target/release/kdm6ad-rust"), "--precision", "f64",
               "--sedimentation", "paired", "--dt", str(args.dt), "--input", str(input_path)]
        if args.surface:
            cli.extend(["--surface", args.surface, "--ncmin-land", str(args.ncmin_land),
                        "--ncmin-sea", str(args.ncmin_sea)])
        build = ["cargo", "build", "--offline", "--locked", "--release", "--bin", "kdm6ad-rust",
                 "--target-dir", str(work / "target")]
        subprocess.run(build, cwd=work, check=True)
        baseline = subprocess.run(cli, check=True, stdout=subprocess.PIPE).stdout
        instrument_coordinator(work / "src/coordinator.rs")
        subprocess.run(build, cwd=work, check=True)
        traced = subprocess.run(cli, check=True, capture_output=True)
        if traced.stdout != baseline:
            raise RuntimeError("trace changed the reference CLI output")

    report = summarize(baseline.decode(), traced.stderr.decode(), column)
    report["source_snapshot_sha256"] = snapshot_sha256
    report["input_sha256"] = hashlib.sha256(source).hexdigest()
    report["dt_s"] = args.dt
    report["surface"] = args.surface
    report["options"] = {"precision": "f64", "sedimentation": "paired", "number_coordinate": "volume",
                         "ncmin_land": args.ncmin_land, "ncmin_sea": args.ncmin_sea}
    if args.input is None and args.dt == 20. and args.surface is None:
        verify_witness(report)
        report["synthetic_witness_passed"] = True
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
