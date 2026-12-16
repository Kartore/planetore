#!/usr/bin/env python3
"""Generates test data for external sources (tests/fixtures/external/)

Converts the hand-written areas.geojson to FlatGeobuf and GeoPackage with GDAL (pyogrio).
Tests check that all three formats produce the same PMTiles.

    python3 -m venv .venv && .venv/bin/pip install pyogrio
    .venv/bin/python scripts/make_external_fixtures.py
"""

import pathlib

import pyogrio.raw

DIR = pathlib.Path(__file__).resolve().parent.parent / "tests" / "fixtures" / "external"


def main():
    src = DIR / "areas.geojson"
    meta, fids, geometry, field_data = pyogrio.raw.read(src)
    for name, driver, extra in [
        ("areas.fgb", "FlatGeobuf", {"layer_options": {"SPATIAL_INDEX": "NO"}}),
        # With a spatial index (features get reordered in Hilbert order), for testing --bounds skipping.
        # Indexed FlatGeobuf cannot hold rows without geometry, so those rows are dropped.
        ("areas-indexed.fgb", "FlatGeobuf", {"layer_options": {"SPATIAL_INDEX": "YES"}}),
        ("areas.gpkg", "GPKG", {"layer": "areas"}),
    ]:
        out = DIR / name
        out.unlink(missing_ok=True)
        geom, fields = geometry, field_data
        if name == "areas-indexed.fgb":
            keep = [i for i, g in enumerate(geometry) if g is not None]
            geom = geometry[keep]
            fields = [f[keep] for f in field_data]
        pyogrio.raw.write(
            out,
            geom,
            fields,
            meta["fields"],
            driver=driver,
            geometry_type="Unknown",
            crs=meta["crs"],
            encoding="UTF-8",
            **extra,
        )
        print(f"wrote {out} ({out.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
