//! Parts of the JSON Schema (for editor completion) that derive cannot generate.
//!
//! `relations` and `collect` are parsed by hand (taken as `serde_json::Value`), so their shape is
//! written here.

use schemars::{Schema, SchemaGenerator, json_schema};

fn string_or_list() -> Schema {
    json_schema!({
        "anyOf": [
            {"type": "string"},
            {"type": "array", "items": {"type": "string"}}
        ]
    })
}

/// Rule `geometry`
pub fn geometry(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "string",
        "enum": ["point", "line", "polygon", "label_point", "centroid", "centroid_if_convex", "innermost_point"],
        "description": "Output geometry (label_point / centroid / centroid_if_convex / innermost_point make a point from any input)"
    })
}

/// `plugins` (built-in plugin settings are free-form; only WASM plugin fields are described)
pub fn plugins(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "array",
        "items": {
            "type": "object",
            "required": ["name"],
            "additionalProperties": true,
            "properties": {
                "name": {"type": "string", "description": "Plugin name (built-in: openmaptiles)"},
                "sources": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Sources the plugin reads (in this order)"
                },
                "wasm": {
                    "type": "string",
                    "description": "WASM plugin module (path relative to the schema file). Setting it makes this a WASM plugin"
                },
                "keys": {
                    "description": "WASM: pass only features with these tags to the module. A list of tag names, or tag name -> value (true matches any value)",
                    "anyOf": [
                        {"type": "array", "items": {"type": "string"}},
                        {
                            "type": "object",
                            "additionalProperties": {
                                "anyOf": [
                                    {"const": true},
                                    {"type": "string"},
                                    {"type": "array", "items": {"type": "string"}}
                                ]
                            }
                        }
                    ]
                },
                "layers": {
                    "description": "WASM: layers the module emits features into (a name or {id, min_zoom, max_zoom, description})",
                    "type": "array",
                    "items": {
                        "anyOf": [
                            {"type": "string"},
                            {
                                "type": "object",
                                "required": ["id"],
                                "additionalProperties": false,
                                "properties": {
                                    "id": {"type": "string"},
                                    "min_zoom": {"type": "integer", "minimum": 0},
                                    "max_zoom": {"type": "integer", "minimum": 0},
                                    "description": {"type": "string"}
                                }
                            }
                        ]
                    }
                },
                "exclude_layers": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Layers not to build"
                },
                "config": {"description": "WASM: settings passed as JSON to the module's planetore_init"}
            }
        }
    })
}

/// `relations`
pub fn relations(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "object",
        "additionalProperties": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "when": {"description": "Relation condition (same syntax as a rule's include_when)"},
                "members": {
                    "description": "Member types (all when omitted)",
                    "anyOf": [
                        {"enum": ["node", "way", "relation"]},
                        {"type": "array", "items": {"enum": ["node", "way", "relation"]}}
                    ]
                },
                "roles": {
                    "description": "Member roles (all when omitted; no role is \"\")",
                    "anyOf": [
                        {"type": "string"},
                        {"type": "array", "items": {"type": "string"}}
                    ]
                },
                "values": {
                    "description": "Values to keep (name -> value). Read with rel_min('definition', 'value') and similar. '$id' is the relation ID",
                    "type": "object"
                },
                "sort_by": {
                    "description": "Name of the value that orders rel_first / rel_list / rel_get (ascending, ties by ID). A list compares by the next name when the previous ones are equal",
                    "anyOf": [
                        {"type": "string"},
                        {"type": "array", "items": {"type": "string"}}
                    ]
                },
                "name_tags": {
                    "description": "Keep the name tags (used by a rule's names.from_relation)",
                    "type": "boolean"
                }
            }
        }
    })
}

/// `collect`
pub fn collects(_: &mut SchemaGenerator) -> Schema {
    let mut source = string_or_list();
    source.insert("description".into(), "Sources to collect from".into());
    let mut join = string_or_list();
    join.insert(
        "description".into(),
        "each: overlaps compares against this table (a join with geometry: true)".into(),
    );
    json_schema!({
        "type": "object",
        "additionalProperties": {
            "type": "object",
            "additionalProperties": false,
            "required": ["source", "reduce"],
            "properties": {
                "source": source,
                "when": {"description": "Condition for features to collect"},
                "each": {
                    "description": "How keys are chosen (the key expression when omitted)",
                    "enum": ["vertices", "relations", "overlaps"]
                },
                "key": {"description": "Key expression (when each is omitted)"},
                "keys_from": {
                    "description": "each: vertices collects these keys (e.g. coordinates of point features)",
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "source": string_or_list(),
                        "when": {},
                        "key": {}
                    }
                },
                "relation": {"description": "each: relations uses this relation definition", "type": "string"},
                "join": join,
                "match": {
                    "description": "each: overlaps compares only against rows whose column matches, when there are any",
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["column", "value"],
                    "properties": {"column": {"type": "string"}, "value": {}}
                },
                "value": {"description": "Value to collect (features with null are skipped; 1 when omitted)"},
                "by": {"description": "Value compared by min_by / max_by / representative"},
                "reduce": {
                    "description": "Reduction",
                    "enum": ["max", "min", "sum", "count", "first", "last", "min_by", "max_by", "representative", "rings"]
                }
            }
        }
    })
}
