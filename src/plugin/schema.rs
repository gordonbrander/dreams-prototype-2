//! The JSON Schema subset plugin entries declare (SPEC §10.7): `type`,
//! `properties`, `required`, `items`, `enum` and a boolean
//! `additionalProperties` are checked; `description`, `title`, `default`
//! and `examples` are read past; anything else is refused at check time, so
//! a schema never says more than is enforced.

use serde_json::Value as Json;

const CHECKED: [&str; 6] = ["type", "properties", "required", "items", "enum", "additionalProperties"];
const IGNORED: [&str; 4] = ["description", "title", "default", "examples"];
const TYPES: [&str; 7] = ["object", "array", "string", "number", "integer", "boolean", "null"];

/// Refuse a schema that uses a keyword outside the subset, or uses one wrongly.
pub fn check(schema: &Json) -> Result<(), String> {
    let Some(o) = schema.as_object() else { return Err("a schema must be an object".into()) };
    for (k, v) in o {
        if IGNORED.contains(&k.as_str()) {
            continue;
        }
        if !CHECKED.contains(&k.as_str()) {
            return Err(format!("schema keyword {k} isn't supported"));
        }
        match k.as_str() {
            "type" => {
                let names: Vec<&Json> = match v {
                    Json::Array(a) => a.iter().collect(),
                    one => vec![one],
                };
                if names.is_empty() || !names.iter().all(|n| n.as_str().is_some_and(|n| TYPES.contains(&n))) {
                    return Err(format!("type must be one of {} or a list of them", TYPES.join(", ")));
                }
            }
            "properties" => {
                let props = v.as_object().ok_or("properties must be an object")?;
                props.values().try_for_each(check)?;
            }
            "required" => {
                if !v.as_array().is_some_and(|a| a.iter().all(Json::is_string)) {
                    return Err("required must be a list of names".into());
                }
            }
            "items" => check(v)?,
            "enum" => {
                if !v.is_array() {
                    return Err("enum must be a list".into());
                }
            }
            "additionalProperties" => {
                if !v.is_boolean() {
                    return Err("additionalProperties must be true or false".into());
                }
            }
            _ => unreachable!("every checked keyword is matched"),
        }
    }
    Ok(())
}

/// Check `value` against `schema`: the first error, naming its JSON pointer.
pub fn validate(schema: &Json, value: &Json) -> Result<(), String> {
    at(schema, value, "")
}

fn at(schema: &Json, value: &Json, pointer: &str) -> Result<(), String> {
    let here = || if pointer.is_empty() { "/" } else { pointer };
    if let Some(t) = schema.get("type") {
        let names: Vec<&str> = match t {
            Json::Array(a) => a.iter().filter_map(Json::as_str).collect(),
            one => one.as_str().into_iter().collect(),
        };
        if !names.iter().any(|n| is(n, value)) {
            return Err(format!("{}: expected {}", here(), names.join(" or ")));
        }
    }
    if let Some(options) = schema.get("enum").and_then(Json::as_array)
        && !options.contains(value)
    {
        let shown: Vec<String> = options.iter().map(Json::to_string).collect();
        return Err(format!("{}: expected one of {}", here(), shown.join(", ")));
    }
    if let Some(o) = value.as_object() {
        let props = schema.get("properties").and_then(Json::as_object);
        for name in schema.get("required").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str) {
            if !o.contains_key(name) {
                return Err(format!("{pointer}/{name}: is required"));
            }
        }
        for (k, v) in o {
            let path = format!("{pointer}/{}", k.replace('~', "~0").replace('/', "~1"));
            match props.and_then(|p| p.get(k)) {
                Some(s) => at(s, v, &path)?,
                None if schema.get("additionalProperties") == Some(&Json::Bool(false)) => {
                    return Err(format!("{path}: is not allowed"));
                }
                None => {}
            }
        }
    }
    if let (Some(items), Some(a)) = (schema.get("items"), value.as_array()) {
        for (i, v) in a.iter().enumerate() {
            at(items, v, &format!("{pointer}/{i}"))?;
        }
    }
    Ok(())
}

fn is(name: &str, v: &Json) -> bool {
    match name {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "number" => v.is_number(),
        "integer" => v.as_f64().is_some_and(|n| n.fract() == 0.0),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_subset_is_checked_and_errors_name_the_pointer() {
        let s = json!({"type": "object", "required": ["query"], "additionalProperties": false, "properties": {
            "query": {"type": "string", "description": "words"},
            "n": {"type": "integer"},
            "tags": {"type": "array", "items": {"enum": ["a", "b"]}}}});
        check(&s).unwrap();
        validate(&s, &json!({"query": "x", "n": 3, "tags": ["a"]})).unwrap();
        assert_eq!(validate(&s, &json!({"query": 1})).unwrap_err(), "/query: expected string");
        assert_eq!(validate(&s, &json!({})).unwrap_err(), "/query: is required");
        assert_eq!(validate(&s, &json!({"query": "x", "n": 1.5})).unwrap_err(), "/n: expected integer");
        assert_eq!(
            validate(&s, &json!({"query": "x", "tags": ["c"]})).unwrap_err(),
            "/tags/0: expected one of \"a\", \"b\""
        );
        assert_eq!(validate(&s, &json!({"query": "x", "z": 1})).unwrap_err(), "/z: is not allowed");
        assert_eq!(validate(&s, &json!([])).unwrap_err(), "/: expected object");
        assert_eq!(check(&json!({"pattern": "x"})).unwrap_err(), "schema keyword pattern isn't supported");
        assert!(check(&json!({"properties": {"a": {"oneOf": []}}})).is_err());
    }
}
