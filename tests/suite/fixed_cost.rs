//! The fixed-cost gate (0009 spec section 9, 0017 P8t): what every session pays before it does anything. Each limit prints its measure.
use membaton::inject::{self, est_tokens};
use membaton::{mcp, sanitize, scope};
use serde_json::Value;

/// Instruction (the longer variant) and the tool descriptions.
const MCP_MAX: usize = 500;
/// The label sentence and the data block's first line (injection.md's figure).
const PREFACE_MAX: usize = 60;
/// The old sum M + P (mcp 451 and preface 47 at 0012 P4).
const TOTAL_MAX: usize = 500;
/// 0017 U121: M + P + the parameter documents D, all disclosed prose.
const ALL_PROSE_MAX: usize = 300;
/// The whole catalog, descriptions and schemas, at what it measures since the old parameters left it (0089 spec 2): a change that grows it says so.
const CATALOG_MAX: usize = 1268;
/// The catalog without any description string: names, schemas, bounds, requiredness, enums. Re-pinned when `memory_recall` took further
/// wordings and the schemas took the date form, the defaults and the handoff sections' bounds the parameter texts had carried, and when
/// `handoff_edit` took `work` (0051 spec 4), and when `memory_recall` took `project` (0064).
const SHAPE_SHA: &str = "c6c01ad36cb1df16f25bcaf022c7d87badd71a1d6066629d3b9a44c8f7e48989";

fn catalog() -> Vec<Value> {
    mcp::tools_list_result(None)["tools"].as_array().expect("tools").clone()
}

/// Every description string of a schema, nested ones included.
fn docs(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => m.iter().for_each(|(k, x)| match x.as_str() {
            Some(s) if k == "description" => out.push(s.into()),
            _ => docs(x, out),
        }),
        Value::Array(a) => a.iter().for_each(|x| docs(x, out)),
        _ => {}
    }
}

fn without_docs(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.retain(|k, x| !(k == "description" && x.is_string()));
            m.values_mut().for_each(without_docs);
        }
        Value::Array(a) => a.iter_mut().for_each(without_docs),
        _ => {}
    }
}

#[test]
fn the_fixed_cost_stays_within_its_limits() {
    let tools = catalog();
    assert_eq!(tools.len(), 5);
    let mcp_tokens = mcp::description_tokens();
    assert_eq!(mcp_tokens, est_tokens(&mcp::description_text()));
    // the data-only line is the one a real block prints
    let block = sanitize::data_block("x");
    let data_line = block.lines().nth(1).expect("the intro line");
    let preface = est_tokens(&format!("{}\n{data_line}", inject::PREFACE));
    let mut notes = Vec::new();
    tools.iter().for_each(|t| docs(&t["inputSchema"], &mut notes));
    let params = est_tokens(&notes.join("\n"));
    let all = mcp_tokens + preface + params;
    let json = serde_json::to_string(&tools).unwrap();
    println!(
        "fixed cost (estimates): mcp {mcp_tokens}, preface {preface}, old total {}, parameter documents {params} in {} notes, all prose {all}; catalog {} bytes, {} tokens",
        mcp_tokens + preface,
        notes.len(),
        json.len(),
        est_tokens(&json)
    );
    assert!(mcp_tokens <= MCP_MAX, "instruction and descriptions: {mcp_tokens} estimated tokens");
    assert!(preface <= PREFACE_MAX, "preface: {preface} estimated tokens");
    assert!(mcp_tokens + preface <= TOTAL_MAX, "old total: {} estimated tokens", mcp_tokens + preface);
    assert!(all <= ALL_PROSE_MAX, "all prose: {all} estimated tokens");
    assert!(est_tokens(&json) <= CATALOG_MAX, "catalog: {} estimated tokens", est_tokens(&json));
}

/// Prose is the only thing a wording change touches: a canonical hash of the catalog without its description strings.
#[test]
fn the_catalog_shape_is_unchanged() {
    let mut tools = Value::Array(catalog());
    without_docs(&mut tools);
    // serde_json keeps object keys sorted, so the text is canonical
    let sha = scope::sha256_hex(tools.to_string().as_bytes());
    assert_eq!(sha, SHAPE_SHA, "names, schemas, types, bounds, requiredness or enums changed");
}
