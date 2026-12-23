#!/usr/bin/env python3
"""Build cuaPHP's embedded IANA main-format time zone bundle (`src/date/tzdb.zlib`).

Reads an IANA *main*-format zoneinfo tree (such as `/usr/share/zoneinfo` on a system using
main-format `tzdata`), verifies that `Africa/Casablanca` uses main-format (non-rearguard)
negative DST semantics matching PHP 8.5's bundled timelib, deduplicates identical TZif blobs,
packs canonical zone names, legacy `tzdata.zi` links, and `zone.tab`, and compresses with
zlib level 9.

Binary format (`PXTZ1`, big-endian):
  - magic: b"PXTZ1" (5 bytes)
  - blob_count: u32, followed by `blob_count` entries of (len: u32, bytes: [u8; len])
  - zone_count: u32, followed by `zone_count` entries of (name_len: u16, name, blob_idx: u32)
  - link_count: u32, followed by `link_count` entries of (name_len: u16, name, target_len: u16, target)
  - zonetab_len: u32, followed by `zone.tab` bytes
"""

import argparse
import datetime
import hashlib
import os
import sys
import zlib
import zoneinfo


def verify_main_format(zoneinfo_dir: str) -> None:
    casa = os.path.join(zoneinfo_dir, "Africa", "Casablanca")
    if not os.path.isfile(casa):
        raise SystemExit(f"Missing {casa}; cannot verify TZDB format")
    with open(casa, "rb") as fh:
        tz = zoneinfo.ZoneInfo.from_file(fh, key="Africa/Casablanca")
    dt = datetime.datetime.fromtimestamp(1709164800, tz=tz)
    if dt.dst() != datetime.timedelta(0):
        raise SystemExit(
            f"Refusing to bundle rearguard tzdata from {zoneinfo_dir}: "
            f"Africa/Casablanca at 2024-02-29 has dst={dt.dst()} (expected 0 for IANA main format)"
        )


def build_bundle(zoneinfo_dir: str, out_path: str) -> None:
    verify_main_format(zoneinfo_dir)

    blobs: dict[bytes, tuple[int, bytes]] = {}
    zones: dict[str, int] = {}

    for dirpath, dirnames, filenames in os.walk(zoneinfo_dir):
        rel_dir = os.path.relpath(dirpath, zoneinfo_dir)
        if rel_dir == ".":
            dirnames[:] = [d for d in sorted(dirnames) if d not in ("posix", "right")]
            prefix = ""
        else:
            if rel_dir.count("/") >= 3:
                dirnames[:] = []
                continue
            dirnames.sort()
            prefix = rel_dir + "/"

        for fn in sorted(filenames):
            if not fn or not fn[0].isupper() or "." in fn or fn == "Factory":
                continue
            full = os.path.join(dirpath, fn)
            if not os.path.isfile(full):
                continue
            with open(full, "rb") as fh:
                data = fh.read()
            if not data.startswith(b"TZif"):
                continue
            digest = hashlib.sha256(data).digest()
            if digest not in blobs:
                blobs[digest] = (len(blobs), data)
            zones[prefix + fn] = blobs[digest][0]

    links: dict[str, str] = {}
    zi_path = os.path.join(zoneinfo_dir, "tzdata.zi")
    if os.path.isfile(zi_path):
        with open(zi_path, "r", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                if not line.startswith("L "):
                    continue
                parts = line.rstrip("\r\n").split(" ")
                if len(parts) >= 3:
                    target, name = parts[1], parts[2]
                    if name not in zones and target in zones:
                        links[name] = target

    ztab_path = os.path.join(zoneinfo_dir, "zone.tab")
    with open(ztab_path, "rb") as fh:
        ztab = fh.read()

    ordered_blobs: list[bytes] = [b""] * len(blobs)
    for idx, data in blobs.values():
        ordered_blobs[idx] = data

    raw = bytearray(b"PXTZ1")
    raw += len(ordered_blobs).to_bytes(4, "big")
    for b in ordered_blobs:
        raw += len(b).to_bytes(4, "big") + b

    raw += len(zones).to_bytes(4, "big")
    for name, idx in sorted(zones.items()):
        nb = name.encode("utf-8")
        raw += len(nb).to_bytes(2, "big") + nb + idx.to_bytes(4, "big")

    raw += len(links).to_bytes(4, "big")
    for name, target in sorted(links.items()):
        nb, tb = name.encode("utf-8"), target.encode("utf-8")
        raw += len(nb).to_bytes(2, "big") + nb + len(tb).to_bytes(2, "big") + tb

    raw += len(ztab).to_bytes(4, "big") + ztab

    compressed = zlib.compress(bytes(raw), level=9)
    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    with open(out_path, "wb") as fh:
        fh.write(compressed)

    print(
        f"Wrote {out_path}: {len(zones)} zones, {len(links)} links, "
        f"{len(ordered_blobs)} unique TZif blobs "
        f"({len(raw):,} B raw -> {len(compressed):,} B zlib)"
    )


def main() -> None:
    parser = argparse.ArgumentParser(description="Build embedded cuaPHP TZDB bundle.")
    parser.add_argument("--zoneinfo", default="/usr/share/zoneinfo")
    parser.add_argument("--out", default="src/date/tzdb.zlib")
    args = parser.parse_args()
    build_bundle(args.zoneinfo, args.out)


if __name__ == "__main__":
    main()
