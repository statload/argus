//! A JSON Schema validator for the subset the checked-in protocol schemas use
//! (docs/protocol/*.schema.json): `type`, `properties`, `required`, `items`, `enum`, `const`,
//! `additionalProperties`, `minimum`, `minLength`, `maxLength` and local `$ref`.
//!
//! Test support, not a general validator — and strict about that: a keyword it does not
//! implement makes it panic instead of passing, so a schema can never promise more than these
//! tests check.

use serde_json::Value;

const ANNOTATIONS: &[&str] = &["$schema", "$id", "$defs", "title", "description"];

fn type_matches(name: &str, v: &Value) -> bool {
    match name {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        other => panic!("schema uses unknown type {other:?}"),
    }
}

fn resolve<'a>(root: &'a Value, reference: &str) -> &'a Value {
    let pointer = reference.strip_prefix('#').unwrap_or_else(|| panic!("only local $ref is supported, got {reference:?}"));
    root.pointer(pointer).unwrap_or_else(|| panic!("$ref {reference:?} does not resolve"))
}

fn check(root: &Value, schema: &Value, value: &Value, path: &str, errors: &mut Vec<String>) {
    let schema = schema.as_object().unwrap_or_else(|| panic!("schema at {path} is not an object"));
    for (keyword, rule) in schema {
        match keyword.as_str() {
            k if ANNOTATIONS.contains(&k) => {}
            "$ref" => check(root, resolve(root, rule.as_str().expect("$ref is a string")), value, path, errors),
            "type" => {
                let allowed: Vec<&str> = match rule {
                    Value::String(one) => vec![one.as_str()],
                    Value::Array(many) => many.iter().map(|t| t.as_str().expect("type name")).collect(),
                    _ => panic!("type at {path} is neither a string nor a list"),
                };
                if !allowed.iter().any(|t| type_matches(t, value)) {
                    errors.push(format!("{path}: expected {}, got {value}", allowed.join(" or ")));
                }
            }
            "const" => {
                if value != rule {
                    errors.push(format!("{path}: expected the constant {rule}, got {value}"));
                }
            }
            "enum" => {
                if !rule.as_array().expect("enum is a list").contains(value) {
                    errors.push(format!("{path}: {value} is not one of {rule}"));
                }
            }
            "required" => {
                for name in rule.as_array().expect("required is a list") {
                    let name = name.as_str().expect("required name");
                    // Present-but-null is present: nullability is the property's own `type`.
                    if value.is_object() && value.get(name).is_none() {
                        errors.push(format!("{path}: required property {name:?} is missing"));
                    }
                }
            }
            "properties" => {
                for (name, sub) in rule.as_object().expect("properties is an object") {
                    if let Some(child) = value.get(name) {
                        check(root, sub, child, &format!("{path}/{name}"), errors);
                    }
                }
            }
            "additionalProperties" => {
                let known = schema.get("properties").and_then(Value::as_object);
                for (name, child) in value.as_object().into_iter().flatten().filter(|(n, _)| !known.is_some_and(|k| k.contains_key(*n))) {
                    match rule {
                        Value::Bool(true) => {}
                        Value::Bool(false) => errors.push(format!("{path}: unexpected property {name:?}")),
                        sub => check(root, sub, child, &format!("{path}/{name}"), errors),
                    }
                }
            }
            "items" => {
                for (n, item) in value.as_array().into_iter().flatten().enumerate() {
                    check(root, rule, item, &format!("{path}/{n}"), errors);
                }
            }
            "minimum" => {
                if value.as_f64().is_some_and(|n| n < rule.as_f64().expect("minimum is a number")) {
                    errors.push(format!("{path}: {value} is below the minimum {rule}"));
                }
            }
            "minLength" | "maxLength" => {
                let limit = rule.as_u64().expect("length is an integer") as usize;
                if let Some(len) = value.as_str().map(|s| s.chars().count())
                    && ((keyword == "minLength" && len < limit) || (keyword == "maxLength" && len > limit))
                {
                    errors.push(format!("{path}: string of length {len} violates {keyword} {limit}"));
                }
            }
            other => panic!("schema keyword {other:?} at {path} is not implemented by this validator"),
        }
    }
}

/// Every violation of `schema` by `value`, as `"<json pointer>: <what>"`. Empty means valid.
pub fn violations(schema: &Value, value: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    check(schema, schema, value, "", &mut errors);
    errors
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn violations_are_found_and_located() {
        let schema = json!({
            "type": "object", "required": ["a", "list"],
            "properties": {
                "a": { "type": ["string", "null"], "minLength": 2 },
                "list": { "type": "array", "items": { "$ref": "#/$defs/item" } },
                "kind": { "enum": ["x", "y"] }, "v": { "const": 1 },
            },
            "$defs": { "item": { "type": "object", "required": ["n"], "properties": { "n": { "type": "integer", "minimum": 1 } }, "additionalProperties": false } }
        });
        assert!(violations(&schema, &json!({ "a": null, "list": [{ "n": 1 }], "kind": "x", "v": 1, "more": true })).is_empty());
        let errors = violations(&schema, &json!({ "a": "x", "list": [{ "n": 0, "z": 1 }, 3], "kind": "q", "v": 2 }));
        for needle in [
            "/a: string of length 1",
            "/list/0/n: 0 is below",
            "/list/0: unexpected property \"z\"",
            "/list/1: expected object",
            "/kind: \"q\" is not one of",
            "/v: expected the constant 1",
        ] {
            assert!(errors.iter().any(|e| e.contains(needle)), "missing {needle:?} in {errors:?}");
        }
        assert_eq!(violations(&schema, &json!({ "list": [] })), ["/: required property \"a\" is missing".replace("/:", ":")]);
    }

    #[test]
    #[should_panic(expected = "not implemented")]
    fn an_unsupported_keyword_is_an_error_not_a_pass() {
        violations(&json!({ "pattern": "^a" }), &json!("a"));
    }
}
