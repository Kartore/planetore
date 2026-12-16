#!/usr/bin/env python3
"""Generates GeoParquet test data with nested columns (tests/fixtures/external/nested.parquet)

Three fictional points around Sapporo Station with columns shaped like Overture Maps places
(struct, map, list of struct). Used to test flattening nested columns into attributes like
`names.primary`.

    python3 -m venv .venv && .venv/bin/pip install pyarrow
    .venv/bin/python scripts/make_parquet_fixture.py
"""

import json
import pathlib
import struct

import pyarrow as pa
import pyarrow.parquet as pq

OUT = pathlib.Path(__file__).resolve().parent.parent / "tests" / "fixtures" / "external" / "nested.parquet"


def wkb_point(x, y):
    return struct.pack("<BIdd", 1, 1, x, y)


def main():
    rule = pa.struct([("variant", pa.string()), ("language", pa.string()), ("value", pa.string())])
    names = pa.struct(
        [
            ("primary", pa.string()),
            ("common", pa.map_(pa.string(), pa.string())),
            ("rules", pa.list_(rule)),
        ]
    )
    categories = pa.struct([("primary", pa.string()), ("alternate", pa.list_(pa.string()))])
    bbox = pa.struct([("xmin", pa.float64()), ("xmax", pa.float64()), ("ymin", pa.float64()), ("ymax", pa.float64())])
    schema = pa.schema(
        [
            ("id", pa.string()),
            ("geometry", pa.binary()),
            ("names", names),
            ("categories", categories),
            ("confidence", pa.float64()),
            ("websites", pa.list_(pa.string())),
            ("bbox", bbox),
        ]
    )
    pts = [(141.3507, 43.0686), (141.3545, 43.0663), (141.3520, 43.0640)]
    rows = {
        "id": ["a", "b", "c"],
        "geometry": [wkb_point(x, y) for x, y in pts],
        "names": [
            {
                "primary": "札幌駅",
                "common": [("en", "Sapporo Station"), ("ja-Hira", "さっぽろえき")],
                "rules": [{"variant": "short", "language": "ja", "value": "札駅"}],
            },
            {"primary": "時計台", "common": None, "rules": None},
            None,
        ],
        "categories": [
            {"primary": "train_station", "alternate": ["transportation"]},
            {"primary": "landmark", "alternate": None},
            None,
        ],
        "confidence": [0.9, 0.75, None],
        "websites": [["https://example.com/a"], None, []],
        "bbox": [{"xmin": x, "xmax": x, "ymin": y, "ymax": y} for x, y in pts],
    }
    geo = {
        "version": "1.1.0",
        "primary_column": "geometry",
        "columns": {"geometry": {"encoding": "WKB", "geometry_types": ["Point"]}},
    }
    table = pa.table(rows, schema=schema).replace_schema_metadata({"geo": json.dumps(geo)})
    pq.write_table(table, OUT, compression="zstd")


if __name__ == "__main__":
    main()
