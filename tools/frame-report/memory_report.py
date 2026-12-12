"""Summarize host memory samples from Larp logs.

The process's private bytes are commit charge, not bytes currently paged out.
The working set is total resident memory. GlobalMemoryStatusEx supplies
available physical memory and how much more the calling process can commit.
Use a diagnostics build that logs larp_gpu::copystat at DEBUG. The shorter
INFO line ("memory: process ... MB private and resident") lacks these counters.
Run from this directory:
    python memory_report.py run.log 2026-12-07T19:00:00Z 2026-12-07T20:00:00Z memory
The command writes memory.csv and memory.json.
"""
import argparse
import csv
import json
import re
from pathlib import Path

from frame_report import _logical_lines, log_encoding, timestamp

FIELDS = (
    "private_commit_mb",
    "working_set_mb",
    "available_physical_mb",
    "commit_headroom_mb",
    "host_copies_mb",
    "snapshot_buffers_mb",
    "host_textures_mb",
    "upload_buffers_mb",
    "shared_buffers_mb",
    "card_buffers_mb",
)

MEMORY_LINE = re.compile(
    r"memory:\s+([\d.]+) MB private "
    r"\(([\d.]+) MB of it in memory; the PC has "
    r"([\d.]+) MB free and ([\d.]+) MB left to commit\)"
)
OPTIONAL = {
    "host_copies_mb": r"host copies of title memory: \d+ alive ([\d.]+) MB",
    "snapshot_buffers_mb": r"snapshot buffers kept: \d+ reserving ([\d.]+) MB",
    "host_textures_mb": r"host textures: \d+ alive ([\d.]+) MB",
    "upload_buffers_mb": r"made so far: \d+ upload buffers ([\d.]+) MB",
    "shared_buffers_mb": r"\d+ shared buffers ([\d.]+) MB",
    "card_buffers_mb": r"\d+ card buffers ([\d.]+) MB",
}


def memory_samples(lines, start=None, end=None, *, require_records=False):
    """Yield detailed samples in [start, end). The CLI also checks the capture format."""
    seen_record = False
    for lineno, line in _logical_lines(lines):
        match = MEMORY_LINE.search(line)
        if not match:
            continue
        seen_record = True
        try:
            instant = timestamp(line.split(maxsplit=1)[0])
        except (ValueError, IndexError) as exc:
            raise ValueError(f"line {lineno}: {exc}") from exc
        if (start is not None and instant < start) or (end is not None and instant >= end):
            continue

        values = [float(value) for value in match.groups()]
        sample = {
            "utc": instant.isoformat().replace("+00:00", "Z"),
            "private_commit_mb": values[0],
            "working_set_mb": values[1],
            "available_physical_mb": values[2],
            "commit_headroom_mb": values[3],
        }
        for field, pattern in OPTIONAL.items():
            value = re.search(pattern, line)
            sample[field] = float(value[1]) if value else None
        yield sample
    if require_records and not seen_record:
        raise ValueError(
            "No detailed memory records in this log. Use a diagnostics build with "
            "larp_gpu::copystat at DEBUG. The INFO memory summary lacks these counters."
        )


def summarize(samples):
    if not samples:
        raise ValueError("No matching host memory samples")

    def peak(field):
        values = [sample[field] for sample in samples if sample.get(field) is not None]
        return round(max(values), 2) if values else None

    def minimum(field):
        values = [sample[field] for sample in samples if sample.get(field) is not None]
        return round(min(values), 2) if values else None

    return {
        "start": samples[0]["utc"],
        "end": samples[-1]["utc"],
        "samples": len(samples),
        "peak_private_commit_mb": peak("private_commit_mb"),
        "peak_working_set_mb": peak("working_set_mb"),
        "minimum_available_physical_mb": minimum("available_physical_mb"),
        "minimum_commit_headroom_mb": minimum("commit_headroom_mb"),
        "peak_host_copies_mb": peak("host_copies_mb"),
        "peak_snapshot_buffers_mb": peak("snapshot_buffers_mb"),
        "peak_host_textures_mb": peak("host_textures_mb"),
        "peak_upload_buffers_mb": peak("upload_buffers_mb"),
        "peak_shared_buffers_mb": peak("shared_buffers_mb"),
        "peak_card_buffers_mb": peak("card_buffers_mb"),
        "coverage": {field: sum(sample.get(field) is not None for sample in samples)
                     for field in FIELDS},
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("start", help="inclusive ISO timestamp with Z or a numeric offset")
    parser.add_argument("end", help="exclusive ISO timestamp with Z or a numeric offset")
    parser.add_argument("output", type=Path, help="new output stem for CSV and JSON")
    args = parser.parse_args(argv)
    try:
        start, end = timestamp(args.start), timestamp(args.end)
        if start >= end:
            parser.error("start must be earlier than end")
        with args.log.open(encoding=log_encoding(args.log), errors="replace") as src:
            samples = list(memory_samples(src, start, end, require_records=True))
    except (ValueError, OSError) as exc:
        parser.error(str(exc))
    if not samples:
        parser.error("No host memory samples in this UTC range")
    csv_path = args.output.parent / (args.output.name + ".csv")
    json_path = args.output.parent / (args.output.name + ".json")
    if csv_path.exists() or json_path.exists():
        parser.error("Choose a new output name")

    with csv_path.open("x", newline="", encoding="utf-8") as dest:
        writer = csv.DictWriter(dest, fieldnames=("utc", *FIELDS))
        writer.writeheader()
        writer.writerows(samples)
    result = summarize(samples)
    result["series"] = samples
    output = json.dumps(result, indent=2)
    with json_path.open("x", encoding="utf-8") as dest:
        dest.write(output + "\n")
    print(output)


if __name__ == "__main__":
    main()
