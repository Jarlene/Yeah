//! Inspect syntax before a host rewrites a cell. Offsets are UTF-8 byte
//! positions in the original source. The last node is the script root.
use crate::{Error, Policy, native::NativeHost};
use jillclimb::Budget;
pub use jillclimb_parser::{Id, Kind, Node, Span};

pub fn parse(source: &str) -> Result<Vec<Node>, Error> {
    let policy = Policy::bounded();
    let mut budget = Budget::new(&policy);
    let host = NativeHost::default();
    let tree = crate::native::drive(Box::pin(jillclimb_parser::parse(
        &host,
        &mut budget,
        source,
        false,
        false,
    )))
    .map_err(Error::Evaluation)?;
    tree.nodes()
        .map(<[Node]>::to_vec)
        .ok_or_else(|| Error::Worker("invalid JillClimb parse tree".into()))
}

#[test]
fn real_spans_skip_literal_returns() {
    let s = r#"function f() { /* return 0 */ return "return 2"; }"#;
    let nodes = parse(s).unwrap();
    let returns: Vec<_> = nodes
        .iter()
        .filter(|n| n.kind == Kind::Return)
        .map(|n| n.span.text(s).unwrap())
        .collect();
    assert_eq!(returns, [r#"return "return 2";"#]);
}
