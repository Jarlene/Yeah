//! Convert validated host data and console captures to Python literals (TASK-007).

use serde_json::{Map, Value};

use crate::runtime::MAX_CELL_BYTES;
use crate::{Error, ValueType};

pub(crate) const LAST_RESULT_NAME: &str = "jaz_last";

pub(crate) fn validate_name(name: &str) -> Result<(), Error> {
    // Python keywords and Jaz internals cannot be introduced as bindings. Limit
    // the accepted grammar to ASCII identifiers so a name never alters the
    // structure of the generated cell.
    let mut chars = name.bytes();
    let valid_identifier = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == b'_');
    let reserved = matches!(
        name,
        "_" | "self"
            | "cls"
            | "False"
            | "None"
            | "True"
            | "and"
            | "as"
            | "assert"
            | "async"
            | "await"
            | "break"
            | "class"
            | "continue"
            | "def"
            | "del"
            | "elif"
            | "else"
            | "except"
            | "finally"
            | "for"
            | "from"
            | "global"
            | "if"
            | "import"
            | "in"
            | "is"
            | "lambda"
            | "nonlocal"
            | "not"
            | "or"
            | "pass"
            | "raise"
            | "return"
            | "try"
            | "while"
            | "with"
            | "yield"
    );
    if name.len() > 128 || !valid_identifier || reserved || name.starts_with("__") {
        return Err(Error::Evaluation(format!(
            "{name:?} is not a valid Jaz binding name. Use a Python identifier such as `answer`."
        )));
    }
    Ok(())
}

pub(crate) fn valid_inspect_name(name: &str) -> bool {
    name == "_"
        || (validate_name(name).is_ok()
            && !matches!(
                name,
                LAST_RESULT_NAME | "inputs_json" | "finish" | "finish_json" | "invoke"
            ))
}

pub(crate) fn validate_data_name(name: &str) -> Result<(), Error> {
    validate_name(name)?;
    if matches!(
        name,
        LAST_RESULT_NAME | "inputs_json" | "finish" | "finish_json" | "invoke" | "REPLMemoryError"
    ) || name.starts_with("__")
    {
        return Err(Error::Evaluation(format!("{name:?} is reserved by Jaz.")));
    }
    Ok(())
}

/// Assign a JSON value to `name` using a Python literal.
pub(crate) fn data_source(value: &Value, name: &str) -> String {
    format!("{name} = {}", python_literal(value))
}

pub(crate) fn child_inputs_source(inputs: &Map<String, Value>) -> Result<String, Error> {
    let json = serde_json::to_string(inputs).expect("serialize Jaz input object");
    let mut source = format!("inputs_json = _jaz_loads({json:?})");
    if source.len() > MAX_CELL_BYTES {
        return Err(Error::Limit("nested input cell size"));
    }
    // Keep the entire object accessible through `inputs_json` when a key is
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

pub(crate) fn capture_source(value: &Value, _expected: ValueType, name: Option<&str>) -> String {
    let mut source = format!("{LAST_RESULT_NAME} = {}", python_literal(value));
    if let Some(name) = name.filter(|name| *name != LAST_RESULT_NAME) {
        source.push_str(&format!("\n{name} = {LAST_RESULT_NAME}"));
    }
    source
}

/// Render a JSON value as a Python literal (SDD 3.1.4).
pub(crate) fn python_literal(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(value) => if *value { "True" } else { "False" }.into(),
        Value::Number(number) => {
            if let Some(digits) = number.as_u64() {
                if digits > (1 << 53) {
                    return format!("\"{digits}\"");
                }
                return digits.to_string();
            }
            if let Some(digits) = number.as_i64() {
                if digits < 0 {
                    return format!("({digits})");
                }
                return digits.to_string();
            }
            let float = number.as_f64().expect("JSON number");
            if float.is_nan() {
                "float('nan')".into()
            } else if float.is_infinite() {
                if float > 0.0 {
                    "float('inf')".into()
                } else {
                    "float('-inf')".into()
                }
            } else {
                format!("{float:?}")
            }
        }
        Value::String(text) => format!("{text:?}"),
        Value::Array(items) => {
            let parts = items
                .iter()
                .map(python_literal)
                .collect::<Vec<_>>()
                .join(", ");
            format!("[{parts}]")
        }
        Value::Object(map) => {
            let parts = map
                .iter()
                .map(|(key, value)| format!("{key:?}: {}", python_literal(value)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{parts}}}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn capture_names_and_values_cannot_insert_code() {
        for invalid in [
            "",
            "_",
            "class",
            "name; run()",
            "a\nlet x",
            "self",
            "__builtins__",
        ] {
            assert!(validate_name(invalid).is_err());
        }
        assert!(validate_name("_answer_42").is_ok());
        let value = json!("\"); malicious(); //\n");
        assert_eq!(
            capture_source(&value, ValueType::String, Some("answer")),
            "jaz_last = \"\\\"); malicious(); //\\n\"\nanswer = jaz_last"
        );
    }

    #[test]
    fn structured_values_generate_python_literals() {
        assert_eq!(
            capture_source(&json!(42), ValueType::Integer, None),
            "jaz_last = 42"
        );
        assert_eq!(
            capture_source(&json!({"items": [1, true, null]}), ValueType::Object, None),
            "jaz_last = {\"items\": [1, True, None]}"
        );
        assert_eq!(python_literal(&json!(true)), "True");
        assert_eq!(python_literal(&json!(null)), "None");
    }

    #[test]
    fn child_bindings_skip_reserved_names_and_keep_large_values_in_complete_json() {
        let value = json!({
            "__builtins__": "preserve compiler state",
            "invoke": "preserve Jaz helper",
            "large": "x".repeat(MAX_CELL_BYTES / 2),
            "seed": 21,
        });
        let source = child_inputs_source(value.as_object().unwrap()).unwrap();
        let lines: Vec<_> = source.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("inputs_json = _jaz_loads("));
        assert!(lines[0].contains("preserve compiler state"));
        assert!(lines[0].contains("preserve Jaz helper"));
        assert!(lines[0].contains(&"x".repeat(MAX_CELL_BYTES / 2)));
        assert_eq!(lines[1], "seed = 21");
    }
}
