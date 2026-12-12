use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use rhai::{Dynamic, Engine, EvalAltResult, ImmutableString, OptimizationLevel, Position, Scope};
use serde_json::{Value, json};

use crate::runtime::{MAX_VALUE_BYTES, Runner, check_value_size, truncate};
use crate::{Error, Evaluation, Namespace};

const MAX_OUTPUT_BYTES: usize = 8 * 1024;
const MAX_OUTPUT_LINES: usize = 128;
const MAX_FUNCTION_SOURCE_BYTES: usize = 32 * 1024;
const MAX_FUNCTION_CELLS: usize = 32;
const MAX_OBJECT_DEPTH: usize = 32;
const MAX_VARIABLES: usize = 128;

type ScriptResult<T> = Result<T, Box<EvalAltResult>>;

#[derive(Default)]
struct Output {
    lines: Vec<String>,
    bytes: usize,
}

impl Output {
    fn push(&mut self, line: &str) {
        let remaining = MAX_OUTPUT_BYTES.saturating_sub(self.bytes);
        if self.lines.len() >= MAX_OUTPUT_LINES || remaining < 16 {
            return;
        }
        let line = truncate(line.to_owned(), remaining);
        self.bytes += line.len() + 1;
        self.lines.push(line);
    }
}

pub(crate) fn evaluate(
    runner: &Rc<Runner>,
    namespace: &mut Namespace,
    source: &str,
    depth: usize,
) -> Result<(Evaluation, bool), Error> {
    let output = Rc::new(RefCell::new(Output::default()));
    let finished = Rc::new(RefCell::new(None));
    let engine = make_engine(runner, &output, &finished, depth);
    if namespace.values.len() > MAX_VARIABLES {
        return Err(Error::Limit("variable count"));
    }
    let mut scope = restore_scope(namespace)?;

    let current = engine
        .compile(source)
        .map_err(|error| Error::Evaluation(error.to_string()))?;
    let defines_functions = current.iter_functions().next().is_some();
    if defines_functions
        && (namespace.functions.len() >= MAX_FUNCTION_CELLS
            || namespace.functions.iter().map(String::len).sum::<usize>() + source.len()
                > MAX_FUNCTION_SOURCE_BYTES)
    {
        return Err(Error::Limit("saved function source"));
    }
    let mut program = rhai::AST::empty();
    for cell in &namespace.functions {
        let ast = engine
            .compile(cell)
            .map_err(|error| Error::Evaluation(error.to_string()))?;
        program.combine(ast.clone_functions_only());
    }
    program.combine(current);

    let result = engine.eval_ast_with_scope::<Dynamic>(&mut scope, &program);
    runner.check()?;
    let (value, is_finished) = match finished.borrow_mut().take() {
        Some(value) => (value, true),
        None => (
            result
                .map_err(|error| Error::Evaluation(truncate(error.to_string(), MAX_VALUE_BYTES)))?,
            false,
        ),
    };

    let value = json_value(&value)?;
    let (values, constants) = snapshot(&scope)?;
    namespace.values = values;
    namespace.constants = constants;
    if defines_functions {
        namespace.functions.push(source.to_owned());
    }
    let output = std::mem::take(&mut output.borrow_mut().lines);
    Ok((Evaluation { value, output }, is_finished))
}

fn make_engine(
    runner: &Rc<Runner>,
    output: &Rc<RefCell<Output>>,
    finished: &Rc<RefCell<Option<Dynamic>>>,
    depth: usize,
) -> Engine {
    let mut engine = Engine::new();
    engine
        .set_optimization_level(OptimizationLevel::None)
        .set_max_operations(runner.operations_per_cell())
        .set_max_call_levels(32)
        .set_max_expr_depths(64, 32)
        .set_max_string_size(MAX_VALUE_BYTES)
        .set_max_array_size(1024)
        .set_max_map_size(1024)
        .set_max_variables(MAX_VARIABLES)
        .set_max_functions(32)
        .set_module_resolver(rhai::module_resolvers::DummyModuleResolver::new())
        .disable_symbol("eval")
        .disable_symbol("import")
        .disable_symbol("export");
    engine.register_fn("timestamp", || -> ScriptResult<()> {
        Err(script_error("timestamp() is not available in a Jaz cell"))
    });
    engine.register_fn("sleep", |_seconds: Dynamic| -> ScriptResult<()> {
        Err(script_error("sleep() is not available in a Jaz cell"))
    });

    let progress = runner.clone();
    engine.on_progress(move |_| progress.check().err().map(|_| Dynamic::UNIT));
    let debug = output.clone();
    engine.on_debug(move |line, _, _| debug.borrow_mut().push(line));
    let print = output.clone();
    engine.on_print(move |line| print.borrow_mut().push(line));

    let finish = finished.clone();
    engine.register_fn("finish", move |value: Dynamic| -> ScriptResult<()> {
        *finish.borrow_mut() = Some(value);
        Err(Box::new(EvalAltResult::ErrorTerminated(
            Dynamic::UNIT,
            Position::NONE,
        )))
    });
    let tools = runner.clone();
    engine.register_fn(
        "tool",
        move |name: ImmutableString, args: Dynamic| -> ScriptResult<Dynamic> {
            let args = json_value(&args).map_err(script_error)?;
            let result = tools.call_tool(name.as_str(), args).map_err(script_error)?;
            dynamic(&result).map_err(script_error)
        },
    );
    let delegate = runner.clone();
    engine.register_fn(
        "invoke",
        move |task: ImmutableString| -> ScriptResult<Dynamic> {
            let result = delegate
                .child(task.as_str(), json!({}), depth + 1)
                .map_err(script_error)?;
            dynamic(&result).map_err(script_error)
        },
    );
    let delegate = runner.clone();
    engine.register_fn(
        "invoke",
        move |task: ImmutableString, inputs: Dynamic| -> ScriptResult<Dynamic> {
            let inputs = json_value(&inputs).map_err(script_error)?;
            let result = delegate
                .child(task.as_str(), inputs, depth + 1)
                .map_err(script_error)?;
            dynamic(&result).map_err(script_error)
        },
    );
    engine
}

fn restore_scope(namespace: &Namespace) -> Result<Scope<'static>, Error> {
    let mut scope = Scope::new();
    for (name, value) in &namespace.values {
        let value = dynamic(value)?;
        if namespace.constants.contains(name) {
            scope.push_constant_dynamic(name.clone(), value);
        } else {
            scope.push_dynamic(name.clone(), value);
        }
    }
    Ok(scope)
}

fn snapshot(scope: &Scope) -> Result<(BTreeMap<String, Value>, BTreeSet<String>), Error> {
    let mut values = BTreeMap::new();
    let mut constants = BTreeSet::new();
    let mut total_bytes = 0;
    // `iter_raw` returns newest bindings first, which keeps the visible value of a shadowed name.
    for (name, constant, value) in scope.iter_raw() {
        if values.contains_key(name) {
            continue;
        }
        let value = json_value(value)?;
        total_bytes += name.len() + value.to_string().len();
        if total_bytes > MAX_VALUE_BYTES {
            return Err(Error::Limit("namespace size"));
        }
        if values.len() >= MAX_VARIABLES {
            return Err(Error::Limit("variable count"));
        }
        values.insert(name.to_owned(), value);
        if constant {
            constants.insert(name.to_owned());
        }
    }
    Ok((values, constants))
}

fn json_value(value: &Dynamic) -> Result<Value, Error> {
    check_dynamic(value, 0, &mut { MAX_VALUE_BYTES })?;
    let value = rhai::serde::from_dynamic(value).map_err(|error| {
        Error::Evaluation(format!("Jaz values must be JSON-compatible: {error}"))
    })?;
    check_value_size(&value)?;
    Ok(value)
}

fn check_dynamic(value: &Dynamic, depth: usize, left: &mut usize) -> Result<(), Error> {
    if depth > MAX_OBJECT_DEPTH {
        return Err(Error::Limit("value nesting depth"));
    }
    let bytes = value
        .read_lock::<ImmutableString>()
        .map_or(1, |text| text.len().max(1));
    *left = left.checked_sub(bytes).ok_or(Error::Limit("value size"))?;
    if let Some(array) = value.read_lock::<rhai::Array>() {
        for item in array.iter() {
            check_dynamic(item, depth + 1, left)?;
        }
    } else if let Some(map) = value.read_lock::<rhai::Map>() {
        for (key, item) in map.iter() {
            *left = left
                .checked_sub(key.len())
                .ok_or(Error::Limit("value size"))?;
            check_dynamic(item, depth + 1, left)?;
        }
    }
    Ok(())
}

fn dynamic(value: &Value) -> Result<Dynamic, Error> {
    rhai::serde::to_dynamic(value).map_err(|error| {
        Error::Evaluation(format!(
            "Jaz could not expose a JSON value to Rhai: {error}"
        ))
    })
}

fn script_error(error: impl ToString) -> Box<EvalAltResult> {
    Box::new(EvalAltResult::ErrorRuntime(
        error.to_string().into(),
        Position::NONE,
    ))
}
