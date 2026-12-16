#!/usr/bin/env python3
"""Cuts a small test PBF out of a larger one (uses pyosmium)

Writes, in ID order, the nodes inside the bbox, the ways referencing at least one of them (with all
of their nodes), and the relations referencing those (members are not completed).
The header gets Sort.Type_then_ID.

What the tests do not need about people is left out, as in Geofabrik's public extracts: the
editors (user name, user ID, changeset) and contact details and owners in tags (see `personal`). Version
and timestamp are kept. Given a fixture made before as the input, with its bbox, it writes the
same objects without those.

    python3 -m venv .venv && .venv/bin/pip install osmium
    .venv/bin/python scripts/make_fixture.py hokkaido-latest.osm.pbf \\
        tests/fixtures/sapporo.osm.pbf --bbox 141.345,43.062,141.358,43.070
"""

import argparse
import os
import tempfile
import sys

import osmium


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("input")
    ap.add_argument("output")
    ap.add_argument("--bbox", required=True, help="min_lon,min_lat,max_lon,max_lat")
    args = ap.parse_args()
    min_lon, min_lat, max_lon, max_lat = map(float, args.bbox.split(","))
    if same_file(args.input, args.output):
        sys.exit(f"{args.output} is the input; give another output path")

    # Pass 1: nodes inside the bbox
    inside = set()
    for n in osmium.FileProcessor(args.input, osmium.osm.NODE):
        if n.location.valid() and min_lon <= n.location.lon <= max_lon and min_lat <= n.location.lat <= max_lat:
            inside.add(n.id)

    # Pass 2: ways referencing them, plus all nodes of those ways
    ways = set()
    nodes = set(inside)
    for w in osmium.FileProcessor(args.input, osmium.osm.WAY):
        refs = [r.ref for r in w.nodes]
        if any(r in inside for r in refs):
            ways.add(w.id)
            nodes.update(refs)

    # Pass 3: write (the input is in ID order, so the output is too) into a new directory of this
    # run next to the output, then move the file over the output once complete. Nothing else is
    # touched: the directory has a new name and holds only what this run wrote. The file name
    # keeps the output's extension, from which osmium picks the format.
    out_dir = os.path.dirname(os.path.abspath(args.output))
    work = tempfile.mkdtemp(prefix=".make_fixture.", dir=out_dir)
    tmp = os.path.join(work, os.path.basename(args.output))
    try:
        counts = write(args, tmp, nodes, ways, (min_lon, min_lat, max_lon, max_lat))
        # The permissions of the file replaced, else those of a new file
        try:
            mode = os.stat(args.output).st_mode & 0o7777
        except FileNotFoundError:
            mode = 0o666 & ~current_umask()
        os.chmod(tmp, mode)
        os.replace(tmp, args.output)
    finally:
        if os.path.exists(tmp):
            os.remove(tmp)
        os.rmdir(work)
    print(f"wrote {args.output}: {counts['n']} nodes, {counts['w']} ways, {counts['r']} relations, "
          f"{os.path.getsize(args.output)} bytes")


def current_umask():
    mask = os.umask(0)
    os.umask(mask)
    return mask


def same_file(a, b):
    """Whether two paths are the same file (an output that does not exist yet is no input)"""
    try:
        return os.path.samefile(a, b)
    except FileNotFoundError:
        return False


def personal(key):
    """Whether a tag may hold contact details or a person's name: phone, fax, email (also as a
    part, `contact:phone`, `phone:mobile`), any `contact:*`, and `owner` (which can be an account
    or a private person)"""
    parts = key.lower().split(":")
    return parts[0] in ("contact", "owner") or any(p in ("phone", "fax", "email") for p in parts)


def scrubbed(o):
    """`o` without its editor and contact details"""
    tags = {t.k: t.v for t in o.tags if not personal(t.k)}
    return o.replace(user="", uid=0, changeset=0, tags=tags)


def write(args, path, nodes, ways, bbox):
    min_lon, min_lat, max_lon, max_lat = bbox
    header = osmium.io.Header()
    header.set("generator", "planetore scripts/make_fixture.py")
    header.set("sorting", "Type_then_ID")
    header.add_box(osmium.osm.Box(osmium.osm.Location(min_lon, min_lat), osmium.osm.Location(max_lon, max_lat)))
    writer = osmium.SimpleWriter(path, header=header)
    counts = {"n": 0, "w": 0, "r": 0}
    for o in osmium.FileProcessor(args.input):
        if o.is_node() and o.id in nodes:
            writer.add_node(scrubbed(o))
            counts["n"] += 1
        elif o.is_way() and o.id in ways:
            writer.add_way(scrubbed(o))
            counts["w"] += 1
        elif o.is_relation():
            if any((m.type == "n" and m.ref in nodes) or (m.type == "w" and m.ref in ways) for m in o.members):
                writer.add_relation(scrubbed(o))
                counts["r"] += 1
    writer.close()
    return counts


if __name__ == "__main__":
    main()
