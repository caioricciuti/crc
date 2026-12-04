//! What an agent's answer must look like, checked by crc whatever the
//! program that ran it says.
//!
//! The part of JSON Schema both providers take for strict output: `type`
//! (one name), `properties`, `required`, `additionalProperties: false`,
//! `items`, `enum` of text and `description`. A schema with anything else
//! is refused before it is used, as a rule nobody checks is worse than none.

use crate::json::Value;

/// How deep a schema, and so an answer, may nest.
const DEPTH: usize = 12;

/// Whether crc can check everything `schema` says.
pub fn supported(schema: &Value) -> Result<(), String> {
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Err("an answer's schema is an object at its top".into());
    }
    supported_at(schema, "the schema", 0)
}

fn supported_at(schema: &Value, place: &str, depth: usize) -> Result<(), String> {
    if depth > DEPTH {
        return Err(format!("{place} nests too deep"));
    }
    let Value::Object(members) = schema else {
        return Err(format!("{place} is not an object"));
    };
    let kind = schema.get("type").and_then(Value::as_str);
    let allowed: &[&str] = match kind {
        Some("object") => &["properties", "required", "additionalProperties"],
        Some("array") => &["items"],
        Some("string") => &["enum"],
        Some("integer" | "number" | "boolean") => &[],
        _ => {
            return Err(format!(
                "{place} needs a type: object, array, string, integer, number or boolean"
            ));
        }
    };
    for (i, (key, _)) in members.iter().enumerate() {
        if !matches!(key.as_str(), "type" | "description") && !allowed.contains(&key.as_str()) {
            return Err(format!("{place} uses {key}, which crc does not check"));
        }
        if members[..i].iter().any(|(k, _)| k == key) {
            return Err(format!("{place} has {key} twice"));
        }
    }
    match kind {
        Some("object") => {
            let Some(Value::Object(properties)) = schema.get("properties") else {
                return Err(format!("{place} needs properties"));
            };
            // Both providers ask for these two in strict output.
            if schema.get("additionalProperties").and_then(Value::as_bool) != Some(false) {
                return Err(format!("{place} needs additionalProperties: false"));
            }
            let required = names(schema.get("required"));
            let all = required.as_ref().is_some_and(|required| {
                required.len() == properties.len()
                    && properties
                        .iter()
                        .all(|(k, _)| required.contains(&k.as_str()))
            });
            if !all {
                return Err(format!("{place} must list every property in required"));
            }
            for (key, inner) in properties {
                supported_at(inner, &format!("{place}, {key}"), depth + 1)?;
            }
        }
        Some("array") => match schema.get("items") {
            Some(items) => supported_at(items, &format!("{place}, items"), depth + 1)?,
            None => return Err(format!("{place} needs items")),
        },
        Some("string")
            if schema.get("enum").is_some()
                && names(schema.get("enum")).is_none_or(|n| n.is_empty()) =>
        {
            return Err(format!("{place}: enum is a list of text"));
        }
        _ => {}
    }
    Ok(())
}

/// A list whose every item is text.
fn names(value: Option<&Value>) -> Option<Vec<&str>> {
    value?.as_array()?.iter().map(Value::as_str).collect()
}

/// Whether `value` is what `schema`, a [`supported`] one, says.
pub fn check(schema: &Value, value: &Value) -> Result<(), String> {
    check_at(schema, value, "the answer")
}

fn check_at(schema: &Value, value: &Value, place: &str) -> Result<(), String> {
    let kind = schema.get("type").and_then(Value::as_str).unwrap_or("");
    let fits = match (kind, value) {
        ("object", Value::Object(_))
        | ("array", Value::Array(_))
        | ("string", Value::String(_))
        | ("number", Value::Number(_))
        | ("boolean", Value::Bool(_)) => true,
        // As written: `as_i64` rounds.
        ("integer", Value::Number(n)) => n.parse::<i64>().is_ok(),
        _ => false,
    };
    if !fits {
        return Err(format!("{place} is not of type {kind}"));
    }
    match value {
        Value::Object(members) => {
            let Some(Value::Object(properties)) = schema.get("properties") else {
                return Err(format!("{place} has no properties to check against"));
            };
            for (i, (key, inner)) in members.iter().enumerate() {
                let Some((_, schema)) = properties.iter().find(|(k, _)| k == key) else {
                    return Err(format!("{place} has {key}, which was not asked for"));
                };
                // Which of two counts is up to who reads it.
                if members[..i].iter().any(|(k, _)| k == key) {
                    return Err(format!("{place} has {key} twice"));
                }
                check_at(schema, inner, &format!("{place}, {key}"))?;
            }
            for key in names(schema.get("required")).unwrap_or_default() {
                if value.get(key).is_none() {
                    return Err(format!("{place} has no {key}"));
                }
            }
        }
        Value::Array(items) => {
            let Some(schema) = schema.get("items") else {
                return Err(format!("{place} has no items to check against"));
            };
            for (i, item) in items.iter().enumerate() {
                check_at(schema, item, &format!("{place}, item {}", i + 1))?;
            }
        }
        Value::String(text) => {
            if let Some(allowed) = names(schema.get("enum"))
                && !allowed.contains(&text.as_str())
            {
                return Err(format!("{place} is not one of {}", allowed.join(", ")));
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse;

    const REVIEW: &str = r#"{"type":"object","additionalProperties":false,
        "required":["verdict","findings"],"properties":{
        "verdict":{"type":"string","enum":["approve","change"]},
        "findings":{"type":"array","items":{"type":"object","additionalProperties":false,
            "required":["file","line"],"properties":{
            "file":{"type":"string","description":"where"},"line":{"type":"integer"}}}}}}"#;

    #[test]
    fn an_answer_is_held_to_every_part_of_its_schema() {
        let schema = parse(REVIEW).unwrap();
        supported(&schema).unwrap();
        let said = |text: &str| check(&schema, &parse(text).unwrap());
        assert_eq!(
            said(r#"{"verdict":"change","findings":[{"file":"a","line":3}]}"#),
            Ok(())
        );
        for (text, why) in [
            (r#"[]"#, "the answer is not of type object"),
            (r#"{"verdict":"approve"}"#, "has no findings"),
            (
                r#"{"verdict":"Approve","findings":[]}"#,
                "not one of approve",
            ),
            (
                r#"{"verdict":"approve","findings":null}"#,
                "findings is not of type array",
            ),
            (
                r#"{"verdict":"approve","findings":[],"ok":true}"#,
                "has ok, which was not asked for",
            ),
            (
                r#"{"verdict":"change","verdict":"approve","findings":[]}"#,
                "has verdict twice",
            ),
            (
                r#"{"verdict":"change","findings":[{"file":"a","line":1.5}]}"#,
                "findings, item 1, line is not of type integer",
            ),
        ] {
            let error = said(text).unwrap_err();
            assert!(error.contains(why), "{text}: {error}");
        }
    }

    #[test]
    fn a_schema_with_a_rule_crc_does_not_check_is_refused() {
        for (text, why) in [
            (r#"{"type":"string"}"#, "an object at its top"),
            (r#"{"type":"object"}"#, "needs properties"),
            (
                r#"{"type":"object","properties":{},"required":[]}"#,
                "additionalProperties: false",
            ),
            (
                r#"{"type":"object","additionalProperties":false,"required":[],"properties":{"a":{"type":"string"}}}"#,
                "every property in required",
            ),
            (
                r#"{"type":"object","additionalProperties":false,"required":["a"],"properties":{"a":{"type":"string","pattern":"x"}}}"#,
                "a uses pattern",
            ),
            (
                r#"{"type":"object","additionalProperties":false,"required":["a"],"properties":{"a":{"type":["string","null"]}}}"#,
                "needs a type",
            ),
            (
                r#"{"type":"object","additionalProperties":false,"required":["a"],"properties":{"a":{"type":"array"}}}"#,
                "needs items",
            ),
        ] {
            let error = supported(&parse(text).unwrap()).unwrap_err();
            assert!(error.contains(why), "{text}: {error}");
        }
    }
}
