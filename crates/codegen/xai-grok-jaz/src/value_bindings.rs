//! Convert validated host data and console captures to Rust literals for the sandboxed REPL.

use serde_json::{Map, Value};

use crate::runtime::MAX_CELL_BYTES;
use crate::{Error, ValueType};

pub(crate) const LAST_RESULT_NAME: &str = "jaz_last";

pub(crate) fn validate_name(name: &str) -> Result<(), Error> {
    // Rust keywords (including reserved and edition-specific keywords) cannot be
    // introduced as local bindings. Limit the accepted grammar to ASCII names so
    // a name never alters the structure of the cell we generate.
    let mut chars = name.bytes();
    let valid_identifier = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == b'_');
    let reserved = matches!(
        name,
        "_" | "Self"
            | "abstract"
            | "as"
            | "async"
            | "await"
            | "become"
            | "box"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "do"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "final"
            | "fn"
            | "for"
            | "gen"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "macro"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "override"
            | "priv"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "try"
            | "type"
            | "typeof"
            | "union"
            | "unsafe"
            | "unsized"
            | "use"
            | "virtual"
            | "where"
            | "while"
            | "yield"
    );
    if name.len() > 128 || !valid_identifier || reserved {
        return Err(Error::Evaluation(format!(
            "{name:?} is not a valid Jaz binding name. Use a Rust identifier such as `answer`."
        )));
    }
    Ok(())
}

pub(crate) fn validate_data_name(name: &str) -> Result<(), Error> {
    validate_name(name)?;
    if matches!(
        name,
        LAST_RESULT_NAME
            | "inputs_json"
            | "JazValue"
            | "finish"
            | "finish_json"
            | "invoke"
            | "tool"
            | "None"
            | "Some"
            | "Ok"
            | "Err"
    ) || name.starts_with("__grok_jaz_")
        || name.starts_with("evcxr_")
    {
        return Err(Error::Evaluation(format!(
            "{name:?} is reserved by Jaz or Rust."
        )));
    }
    Ok(())
}

pub(crate) fn data_source(value: &Value, name: &str) -> String {
    format!(
        "let {name}: {} = {};",
        rust_type(value),
        rust_literal(value)
    )
}

pub(crate) fn child_inputs_source(inputs: &Map<String, Value>) -> Result<String, Error> {
    let json = serde_json::to_string(inputs).expect("serialize Jaz input object");
    let mut source = format!("let inputs_json = {json:?};");
    if source.len() > MAX_CELL_BYTES {
        return Err(Error::Limit("nested input cell size"));
    }
    // Keep the entire object accessible through inputs_json when a key is
    // reserved or when binding its typed literal separately would exceed the cell limit.
    for (name, value) in inputs {
        if validate_data_name(name).is_err() {
            continue;
        }
        let binding = data_source(value, name);
        if source.len() + 1 + binding.len() <= MAX_CELL_BYTES {
            source.push('\n');
            source.push_str(&binding);
        }
    }
    Ok(source)
}

pub(crate) fn capture_source(value: &Value, expected: ValueType, name: Option<&str>) -> String {
    let (expression, ty) = if matches!(expected, ValueType::Number)
        && let Some(number) = value.as_f64()
    {
        (format!("{number:?}_f64"), "f64")
    } else {
        (rust_literal(value), rust_type(value))
    };
    let mut source = format!("let {LAST_RESULT_NAME}: {ty} = {expression};");
    if let Some(name) = name.filter(|name| *name != LAST_RESULT_NAME) {
        source.push_str(&format!("\nlet {name}: {ty} = {LAST_RESULT_NAME}.clone();"));
    }
    source
}

// Evcxr must recover the type across cells, including for nested containers.
fn rust_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "()",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_i64() => "i64",
        Value::Number(number) if number.is_u64() => "u64",
        Value::Number(_) => "f64",
        Value::String(_) => "String",
        Value::Array(_) => "Vec<JazValue>",
        Value::Object(_) => "std::collections::BTreeMap<String, JazValue>",
    }
}

fn rust_literal(value: &Value) -> String {
    match value {
        Value::Null => "()".into(),
        Value::Bool(value) => value.to_string(),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                format!("{value}_i64")
            } else if let Some(value) = number.as_u64() {
                format!("{value}_u64")
            } else {
                format!("{:?}_f64", number.as_f64().expect("JSON number"))
            }
        }
        Value::String(value) => format!("{value:?}.to_owned()"),
        Value::Array(values) => {
            let items = values
                .iter()
                .map(tagged_literal)
                .collect::<Vec<_>>()
                .join(", ");
            format!("Vec::<JazValue>::from([{items}])")
        }
        Value::Object(values) => {
            let entries = values
                .iter()
                .map(|(key, value)| format!("({key:?}.to_owned(), {})", tagged_literal(value)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("std::collections::BTreeMap::<String, JazValue>::from([{entries}])")
        }
    }
}

fn tagged_literal(value: &Value) -> String {
    let tag = match value {
        Value::Null => return "JazValue::Null".into(),
        Value::Bool(_) => "Boolean",
        Value::Number(number) if number.is_i64() => "Integer",
        Value::Number(number) if number.is_u64() => "Unsigned",
        Value::Number(_) => "Number",
        Value::String(_) => "Text",
        Value::Array(_) => "Array",
        Value::Object(_) => "Object",
    };
    format!("JazValue::{tag}({})", rust_literal(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn capture_names_and_values_cannot_insert_code() {
        for invalid in ["", "_", "gen", "name; run()", "r#name", "a\nlet x", "self"] {
            assert!(validate_name(invalid).is_err());
        }
        assert!(validate_name("_answer_42").is_ok());
        let value = json!("\"); malicious(); //\n");
        assert_eq!(
            capture_source(&value, ValueType::String, Some("answer")),
            "let jaz_last: String = \"\\\"); malicious(); //\\n\".to_owned();\nlet answer: String = jaz_last.clone();"
        );
    }

    #[test]
    fn structured_values_generate_typed_literals() {
        assert_eq!(
            capture_source(&json!(42), ValueType::Number, None),
            "let jaz_last: f64 = 42.0_f64;"
        );
        assert_eq!(
            capture_source(&json!({"items": [1, true, null]}), ValueType::Object, None),
            concat!(
                "let jaz_last: std::collections::BTreeMap<String, JazValue> = ",
                "std::collections::BTreeMap::<String, JazValue>::from(",
                "[(\"items\".to_owned(), JazValue::Array(Vec::<JazValue>::from(",
                "[JazValue::Integer(1_i64), JazValue::Boolean(true), JazValue::Null])))]);"
            )
        );
    }

    #[test]
    fn child_bindings_skip_reserved_names_and_keep_large_values_in_complete_json() {
        let value = json!({
            "evcxr_variable_store": "preserve compiler state",
            "invoke": "preserve Jaz helper",
            "large": "x".repeat(MAX_CELL_BYTES / 2),
            "seed": 21,
        });
        let source = child_inputs_source(value.as_object().unwrap()).unwrap();
        let lines: Vec<_> = source.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("let inputs_json = "));
        assert!(lines[0].contains("preserve compiler state"));
        assert!(lines[0].contains("preserve Jaz helper"));
        assert!(lines[0].contains(&"x".repeat(MAX_CELL_BYTES / 2)));
        assert_eq!(lines[1], "let seed: i64 = 21_i64;");
    }
}
