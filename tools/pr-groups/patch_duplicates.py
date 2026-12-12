#!/usr/bin/env python3
"""Find likely duplicate pull-request diffs without changing repository state."""

import argparse
import json
import subprocess
import sys
from collections import defaultdict

DEFAULT_REPO = "larpcity/larp"


def _run(args, operation, *, data=None):
    """Keep the diff byte-for-byte intact across both subprocesses."""
    try:
        result = subprocess.run(args, input=data, capture_output=True)
    except FileNotFoundError:
        raise RuntimeError(f"{args[0]} executable not found") from None
    except OSError as error:
        raise RuntimeError(f"could not run {args[0]}: {error}") from error
    if result.returncode:
        if args[0] == "git" and result.returncode == 129:
            raise RuntimeError("Git 2.39 or newer is required for `git patch-id --verbatim`.")
        detail = result.stderr.decode("utf-8", "replace").strip() or f"exit code {result.returncode}"
        raise RuntimeError(f"{operation} failed: {detail}")
    return result.stdout


def _patch_id_output(data):
    return _run(["git", "patch-id", "--verbatim"], "git patch-id", data=data)


def verbatim_patch_id(patch):
    """Return one verbatim patch ID, or None for an empty/unhashable diff."""
    if isinstance(patch, str):
        patch = patch.encode("utf-8")
    if not patch.strip():
        return None
    lines = _patch_id_output(patch).splitlines()
    if len(lines) > 1:
        raise RuntimeError("git returned multiple patch IDs for a single diff")
    return lines[0].split()[0].decode("ascii") if lines else None


def compare_diffs(diffs):
    """Compare {PR number: patch bytes or text}; return records and matching groups."""
    records = []
    by_id = defaultdict(list)
    for number in sorted(diffs):
        identifier = verbatim_patch_id(diffs[number])
        records.append({"number": number, "patch_id": identifier})
        if identifier is not None:
            by_id[identifier].append(number)
    duplicates = sorted(
        (sorted(numbers) for numbers in by_id.values() if len(numbers) > 1),
        key=lambda group: group[0],
    )
    return {"pull_requests": records, "matches": duplicates}


def fetch_diff(repo, number):
    """Return the PR diff bytes from gh without changing line endings."""
    return _run(["gh", "pr", "diff", str(number), "--repo", repo], f"gh pr diff #{number}")


def render_report(result):
    records = result["pull_requests"]
    lines = [f"Compared {len(records)} pull-request diffs using `git patch-id --verbatim`.", ""]
    duplicates = {number for group in result["matches"] for number in group}
    for record in records:
        number = record["number"]
        identifier = record["patch_id"]
        if identifier is None:
            status = "no patch-id (empty or binary-only diff)"
        elif number in duplicates:
            status = f"matching patch ID `{identifier}`"
        else:
            status = f"no matching patch ID `{identifier}`"
        lines.append(f"- #{number}: {status}")
    lines.append("")
    if result["matches"]:
        lines.append("Matching patch-ID candidates (inspect the diffs before deciding):")
        lines.extend(f"- " + ", ".join(f"#{number}" for number in group) for group in result["matches"])
    else:
        lines.append("No matching patch IDs found; this does not prove the diffs are unrelated.")
    lines.append("")
    lines.append("Matching patch IDs do not compare all context and do not prove semantic equivalence.")
    lines.append(
        "The tool hashes each complete textual diff. It does not detect partial overlap "
        "or compare binary payloads. Inspect the complete diffs before deciding."
    )
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Find possible duplicate open PR diffs by verbatim Git patch-id.",
        epilog="Exit codes: 0 no matches, 1 runtime error, 2 invalid arguments, 3 matching patch IDs.",
    )
    parser.add_argument("--pr", type=int, nargs="+", required=True, help="at least two open PR numbers to compare")
    parser.add_argument("--repo", default=DEFAULT_REPO, help="GitHub repository (owner/name)")
    parser.add_argument("--json", action="store_true", help="print machine-readable JSON")
    args = parser.parse_args(argv)
    if len(args.pr) < 2:
        parser.error("--pr needs at least two PR numbers")
    if len(set(args.pr)) != len(args.pr):
        parser.error("--pr numbers must be unique")
    try:
        # Probe before fetching any PRs, even if every diff turns out to be empty.
        _patch_id_output(b"")
        diffs = {number: fetch_diff(args.repo, number) for number in args.pr}
        result = compare_diffs(diffs)
    except RuntimeError as error:
        print(str(error), file=sys.stderr)
        return 1
    print(json.dumps(result, indent=2) if args.json else render_report(result))
    return 3 if result["matches"] else 0


if __name__ == "__main__":
    sys.exit(main())