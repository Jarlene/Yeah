//! Read-only context shared by a tree of scoped JavaScript queries.
use std::{collections::BTreeSet, ops::Range, sync::Arc};

use serde_json::{Value, json};

use crate::{Error, runtime::MAX_RESULT};

const CHUNK_BYTES: usize = 2 * 1024;

#[derive(Clone)]
pub(crate) struct Corpus {
    chunks: Arc<[String]>,
    range: Range<usize>,
    read: BTreeSet<usize>,
}

fn index(value: &Value) -> Option<usize> {
    usize::try_from(value.as_u64()?).ok()
}

impl Corpus {
    pub(crate) fn new(mut text: &str) -> Result<Self, Error> {
        if text.is_empty() {
            return Err(Error::Evaluation("RLM requires non-empty text".into()));
        }
        let mut chunks = Vec::new();
        while !text.is_empty() {
            let (head, tail) = text.split_at(text.floor_char_boundary(CHUNK_BYTES));
            chunks.push(head.to_owned());
            text = tail;
        }
        Ok(Self {
            range: 0..chunks.len(),
            chunks: chunks.into(),
            read: BTreeSet::new(),
        })
    }

    pub(crate) fn describe(&self) -> String {
        format!(
            r#"Read-only text query. Absolute chunk IDs are in [{}, {}), end excluded.
tool("search", {{query:"text"}}) returns matching IDs, not evidence.
tool("read", {{id:n}}) returns the original text for chunk n.
tool("recurse", {{task:"question", start:a, end:b}}) queries a subrange [a,b).
Use finish({{answer:"text", citations:[n]}}). Cite only distinct IDs you read or a child cited."#,
            self.range.start, self.range.end
        )
    }

    pub(crate) fn subset(&self, args: &Value) -> Result<Self, Error> {
        let invalid = || Error::Evaluation("Invalid RLM subrange [start, end)".into());
        let start = index(&args["start"]).ok_or_else(invalid)?;
        let end = index(&args["end"]).ok_or_else(invalid)?;
        if start < self.range.start || start >= end || end > self.range.end {
            return Err(invalid());
        }
        Ok(Self {
            chunks: self.chunks.clone(),
            range: start..end,
            read: BTreeSet::new(),
        })
    }

    pub(crate) fn tool(&mut self, name: &str, args: &Value) -> Result<Value, Error> {
        match name {
            "search" => {
                let query = args["query"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Error::Evaluation("Expected non-empty RLM query".into()))?;
                Ok(Value::Array(
                    self.range
                        .clone()
                        .filter(|&id| self.chunks[id].contains(query))
                        .map(Value::from)
                        .collect(),
                ))
            }
            "read" => {
                let id = index(&args["id"])
                    .filter(|id| self.range.contains(id))
                    .ok_or_else(|| {
                        Error::Evaluation("Invalid or unauthorized RLM chunk ID".into())
                    })?;
                self.read.insert(id);
                Ok(Value::String(self.chunks[id].clone()))
            }
            _ => Err(Error::Evaluation(format!("Unavailable RLM tool: {name}"))),
        }
    }

    pub(crate) fn validate(&self, value: &mut Value) -> Result<(), String> {
        let answer = value["answer"]
            .as_str()
            .ok_or("Expected RLM answer string")?;
        let citations = value["citations"]
            .as_array()
            .ok_or("Expected RLM citation array")?;
        let mut seen = BTreeSet::new();
        let mut evidence = Vec::new();
        for citation in citations {
            let id = index(citation)
                .filter(|id| self.read.contains(id))
                .ok_or("RLM citations must be IDs read here or cited by a child")?;
            if !seen.insert(id) {
                return Err("Repeated RLM citation".into());
            }
            evidence.push(json!({"id":id, "text":self.chunks[id]}));
        }
        let result = json!({"answer":answer, "citations":citations, "evidence":evidence});
        if result.to_string().len() > MAX_RESULT {
            return Err("RLM result including evidence exceeds 32 KiB".into());
        }
        *value = result;
        Ok(())
    }

    // Call only on the validated return of an immediate child.
    pub(crate) fn accept(&mut self, child_result: &Value) {
        if let Some(ids) = child_result["citations"].as_array() {
            self.read.extend(
                ids.iter()
                    .filter_map(index)
                    .filter(|id| self.range.contains(id)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_uses_absolute_ids_and_must_read_before_citing() {
        let text = format!("{}查找 503", "a".repeat(CHUNK_BYTES - 1));
        let mut root = Corpus::new(&text).unwrap();
        assert_eq!(root.chunks.concat(), text);
        assert!(root.chunks.iter().all(|s| s.len() <= CHUNK_BYTES));
        root.tool("read", &json!({"id":1})).unwrap();
        let mut child = root.subset(&json!({"start":1,"end":2})).unwrap();
        assert!(child.subset(&json!({"start":0,"end":1})).is_err());
        assert!(child.tool("read", &json!({"id":0})).is_err());
        assert!(child.tool("shell", &json!({})).is_err());
        assert_eq!(
            child.tool("search", &json!({"query":"503"})).unwrap(),
            json!([1])
        );
        let mut result = json!({"answer":"503","citations":[1],"evidence":"fake"});
        assert!(child.validate(&mut result).is_err());
        assert_eq!(child.tool("read", &json!({"id":1})).unwrap(), "查找 503");
        child.validate(&mut result).unwrap();
        assert_eq!(result["evidence"], json!([{"id":1,"text":"查找 503"}]));
    }

    #[test]
    fn only_validated_child_citations_are_inherited() {
        let mut root = Corpus::new(&"x".repeat(CHUNK_BYTES + 1)).unwrap();
        let mut child = root.subset(&json!({"start":0,"end":2})).unwrap();
        for id in 0..2 {
            child.tool("read", &json!({"id":id})).unwrap();
        }
        let mut value = json!({"answer":"ok","citations":[0]});
        child.validate(&mut value).unwrap();
        root.accept(&value);
        root.validate(&mut value).unwrap();
        for ids in [json!([1]), json!([0, 0]), json!([-1]), json!(["0"])] {
            value["citations"] = ids;
            assert!(root.validate(&mut value).is_err());
        }
    }
}
