//! Keep ordinary code at script scope. Only the final completion expression
//! is lowered, and the engine exports its actual value before returning.
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use xai_js_repl::{
    Callback, Error, Evaluation, Repl,
    syntax::{self, Kind, Node},
};

const RESULT_BYTES: usize = 1024 * 1024;
pub(crate) const PRELUDE: &str = r#"
let _;
const __setResult = value => { _ = value; };
const print = (...args) => __log(args.map(x => typeof x === "object" ? JSON.stringify(x) : String(x)).join(" "));
const console = Object.freeze({ log: print, error: print });
const finish = () => { throw new Error("Use finish(value) as the final top-level statement"); };
"#;

#[derive(Debug)]
pub(crate) enum Outcome {
    Continue(Evaluation),
    Return(Value),
    Raise(String),
}

/// Strip a single Markdown wrapper only. Never search prose for executable code
/// or replace backticks in a JavaScript template literal.
pub(crate) fn javascript_source(source: &str) -> &str {
    let Some((opening, rest)) = source.trim().split_once('\n') else {
        return source;
    };
    let Some(language) = opening.strip_prefix("```") else {
        return source;
    };
    let language = language.trim();
    if !["", "js", "javascript", "js/javascript"]
        .iter()
        .any(|tag| language.eq_ignore_ascii_case(tag))
    {
        return source;
    }
    let Some((body, closing)) = rest.rsplit_once('\n') else {
        return if rest.trim() == "```" { "" } else { source };
    };
    if closing.trim() != "```" || body.lines().any(|line| line.trim() == "```") {
        return source;
    }
    body.strip_suffix('\r').unwrap_or(body)
}

pub(crate) async fn execute(
    repl: &mut Repl,
    source: &str,
    sdk: bool,
    callback: &mut dyn Callback,
    cancel: CancellationToken,
) -> Result<Outcome, Error> {
    let Some((script, raises)) = terminal(source, sdk)? else {
        return repl
            .evaluate_cancellable(source, callback, cancel)
            .await
            .map(Outcome::Continue);
    };
    let result = repl
        .evaluate_json(&script, callback, cancel, RESULT_BYTES)
        .await?;
    if sdk && !result.output.is_empty() {
        return Err(Error::Evaluation(format!(
            "{}\nFinish in a separate cell after printing output",
            result.output.join("\n")
        )));
    }
    if raises {
        Ok(Outcome::Raise(
            result.value.as_str().unwrap_or_default().to_owned(),
        ))
    } else {
        Ok(Outcome::Return(result.value))
    }
}

fn syntax_error() -> Error {
    Error::Evaluation("Expected a final top-level return expression or finish(value)".into())
}

fn terminal(source: &str, sdk: bool) -> Result<Option<(String, bool)>, Error> {
    // Parse a function body so the JS grammar accepts return and await.
    // Never execute this wrapper; that would hide all of the cell's bindings.
    const PREFIX: &str = "async function __cell(){\n";
    let wrapped = format!("{PREFIX}{source}\n}}");
    let nodes = syntax::parse(&wrapped)?;
    let child = |n: &Node| n.first_child.map(|id| &nodes[id.index()]);
    let next = |n: &Node| n.next.map(|id| &nodes[id.index()]);
    let root = nodes.last().and_then(child).ok_or_else(syntax_error)?;
    let body = child(root)
        .and_then(next)
        .and_then(next)
        .ok_or_else(syntax_error)?;
    if root.next.is_some() || body.kind != Kind::Block || body.span.end as usize != wrapped.len() {
        return Err(syntax_error());
    }
    let mut stmt = child(body);
    while let Some(node) = stmt {
        stmt = next(node);
        let expr = match node.kind {
            Kind::Return | Kind::Throw if sdk => child(node).ok_or_else(syntax_error)?,
            Kind::ExpressionStatement if !sdk => {
                let Some(call) = child(node).filter(|n| n.kind == Kind::Call) else {
                    continue;
                };
                let Some(name) = child(call).filter(|n| {
                    n.kind == Kind::Identifier && n.span.text(&wrapped) == Some("finish")
                }) else {
                    continue;
                };
                next(name)
                    .filter(|n| n.next.is_none() && n.kind != Kind::Spread)
                    .ok_or_else(syntax_error)?
            }
            _ => continue,
        };
        if stmt.is_some() {
            return Err(syntax_error());
        }
        let prefix = wrapped
            .get(PREFIX.len()..node.span.start as usize)
            .ok_or_else(syntax_error)?;
        let text = expr.span.text(&wrapped).ok_or_else(syntax_error)?;
        let raises = node.kind == Kind::Throw;
        let mut result = if raises {
            format!("String(({text}\n))")
        } else {
            format!("({text}\n)")
        };
        if expr.kind == Kind::Await {
            result = format!("(async () => {result})()");
        }
        return Ok(Some((format!("{prefix}\n;{result}"), raises)));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fences_only_wrap_whole_javascript_cells() {
        let js = "const value = `line 1\nline 2`;";
        let fenced = format!("```JavaScript\n{js}\n```");
        assert_eq!(javascript_source(&fenced), js);
        for input in [
            js.to_owned(),
            format!("example\n{fenced}"),
            format!("{fenced}\n{fenced}"),
            format!("```python\n{js}\n```"),
            format!("```js\n{js}"),
        ] {
            assert_eq!(javascript_source(&input), input);
        }
    }

    async fn run(repl: &mut Repl, source: &str, sdk: bool) -> Result<Outcome, Error> {
        execute(repl, source, sdk, &mut (), CancellationToken::new()).await
    }

    #[tokio::test]
    async fn terminal_expressions_preserve_scope_and_disambiguate_exceptions() {
        let mut repl = Repl::start(PRELUDE).await.unwrap();
        let source = "let n = 7; function f() { return n * 6; } /* 中文 return */ return await Promise.resolve(f())";
        assert!(
            matches!(run(&mut repl, source, true).await.unwrap(), Outcome::Return(v) if v == 42)
        );
        assert!(
            matches!(run(&mut repl, "finish({n, value:f()});", false).await.unwrap(), Outcome::Return(v) if v == json!({"n":7, "value":42}))
        );
        assert!(
            matches!(run(&mut repl, "throw new Error('done')", true).await.unwrap(), Outcome::Raise(s) if s.contains("done"))
        );
        assert!(
            matches!(run(&mut repl, "try { throw 1; } catch (_) {} return 'return';", true).await.unwrap(), Outcome::Return(v) if v == "return")
        );
        assert!(matches!(
            run(&mut repl, "function fail(){ throw 7; } fail()", true).await,
            Err(Error::Evaluation(_))
        ));
        assert!(
            matches!(run(&mut repl, "print(n); return n", true).await, Err(Error::Evaluation(s)) if s.contains('7'))
        );
        assert!(
            run(&mut repl, "finish(1); finish(2);", false)
                .await
                .is_err()
        );
        assert!(run(&mut repl, "return 1; n=99", true).await.is_err());
        assert!(
            run(&mut repl, "return 1; } function f() { return 2", true)
                .await
                .is_err()
        );
        assert_eq!(repl.eval("n").await.unwrap().value, 7);
    }
}
