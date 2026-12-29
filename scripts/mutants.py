#!/usr/bin/env python3
"""Does the simulator notice bugs that nobody designed it for?

Applies the mutants in scripts/mutants/mutants.toml, one at a time, to a scratch copy of the
workspace, and runs random correct-mode scenarios until one fails. Prints a Markdown table.
Never writes to the working tree.

  scripts/mutants.py [--seeds 100000] [--scratch DIR] [--threads 2] [NAME...]
"""
import argparse, os, pathlib, shutil, subprocess, sys, tempfile, tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
CRATES = ["raft", "kv", "storage", "replica", "check", "sim"]
COMMAND = ["cargo", "build", "--release", "-q", "-p", "sb-sim", "--example", "find_violation"]


def copy(scratch):
    """A workspace with only the crates the simulator is made of."""
    crates = scratch / "crates"
    shutil.rmtree(crates, ignore_errors=True)
    for crate in CRATES:
        # `shutil.copy` leaves the modification time behind, which cargo would take for a sign
        # that nothing changed since the last mutant.
        shutil.copytree(ROOT / "crates" / crate, crates / crate, copy_function=shutil.copy)
    for name in ["Cargo.toml", "Cargo.lock"]:
        shutil.copy(ROOT / name, scratch / name)


def measure(args, env):
    """(seed, rule, detail) of the first failure."""
    built = subprocess.run(COMMAND, cwd=args.scratch, env=env, capture_output=True, text=True)
    if built.returncode:
        return "-", "does not compile", built.stderr.strip().splitlines()[0]
    program = pathlib.Path(env["CARGO_TARGET_DIR"]) / "release/examples/find_violation"
    # A mutant can make a node loop forever, which no simulated clock would notice.
    limit = 60 + args.seeds / 200
    try:
        ran = subprocess.run([program, str(args.seeds)], env=env, capture_output=True, text=True, timeout=limit)
    except subprocess.TimeoutExpired:
        return "-", "hangs", f"no result within {limit:.0f} s"
    if ran.returncode:
        return "-", "simulator crashed", ran.stderr.strip().splitlines()[-1]
    return ran.stdout.rstrip("\n").split("\t", 2)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    parser.add_argument("--seeds", type=int, default=100_000, help="give up on a mutant after this many")
    parser.add_argument("--scratch", type=pathlib.Path)
    parser.add_argument("--threads", default="2")
    parser.add_argument("names", nargs="*", help="only these mutants")
    args = parser.parse_args()
    args.scratch = (args.scratch or pathlib.Path(tempfile.mkdtemp(prefix="mutants-"))).resolve()
    if args.scratch == ROOT:
        sys.exit("the scratch copy must not be the working tree")
    args.scratch.mkdir(parents=True, exist_ok=True)
    env = os.environ | {
        "CARGO_TARGET_DIR": str(args.scratch / "target"),
        "CARGO_BUILD_JOBS": args.threads,
        "SB_THREADS": args.threads,
        # Builds dominate, so do not spend time on optimising across crates.
        "CARGO_PROFILE_RELEASE_LTO": "off",
        "CARGO_PROFILE_RELEASE_DEBUG": "0",
    }
    mutants = tomllib.loads((ROOT / "scripts/mutants/mutants.toml").read_text())["mutant"]
    if unknown := set(args.names) - {m["name"] for m in mutants}:
        sys.exit(f"no such mutant: {', '.join(sorted(unknown))}")

    copy(args.scratch)
    seed, rule, detail = measure(args, env)
    if rule != "survived":
        sys.exit(f"the unmodified code fails already: {seed} {rule} {detail}")

    print("| mutant | mistake | seeds until caught | violated rule |\n|---|---|---|---|", flush=True)
    caught = total = 0
    for m in mutants:
        if args.names and m["name"] not in args.names:
            continue
        path = args.scratch / m["file"]
        original = path.read_text()
        if original.count(m["find"]) != 1:
            sys.exit(f"{m['name']}: `find` occurs {original.count(m['find'])} times in {m['file']}")
        path.write_text(original.replace(m["find"], m["replace"]))
        seed, rule, detail = measure(args, env)
        path.write_text(original)
        total += 1
        caught += rule not in ("survived", "does not compile")
        seeds = f"{int(seed) + 1}" if seed != "-" else f"> {args.seeds}" if rule == "survived" else "-"
        print(f"| {m['name']} | {m['why']} | {seeds} | {rule} |", flush=True)
        print(f"{m['name']}: {detail}", file=sys.stderr)
    print(f"\n{caught} of {total} caught within {args.seeds} seeds")


if __name__ == "__main__":
    main()
