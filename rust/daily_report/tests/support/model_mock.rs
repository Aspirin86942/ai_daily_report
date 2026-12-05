use serde_json::{json, Value};

pub fn reply(request: &Value) -> Value {
    let text = request["messages"][1]["content"].as_str().unwrap();
    let input: Value = serde_json::from_str(text).unwrap();
    assert!(request["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("schema_version=5"));
    let sources = input["sources"].as_array().unwrap();
    let source = sources
        .iter()
        .find(|s| {
            s["text"]
                .as_str()
                .is_some_and(|s| s.contains("100") && s.contains("120"))
        })
        .unwrap_or(&sources[0]);
    let kind = if source["source_kind"] == "user_statement" {
        "user_statement"
    } else if source["text_unverified"] == true {
        "uncertain"
    } else {
        "observed"
    };
    json!({"schema_version":5,"items":[
        {"title":"报价仍待审批","text":"金额由 100 元调整为 120 元；预算内且复核通过后生效，仍待审批。","kind":"attention","statement_kind":kind,"source_ids":[source["source_id"]]},
        {"title":"跟进建议","text":"建议确认审批责任人与截止日期；材料尚未给出明确截止时间。","kind":"next_step","statement_kind":"suggestion","source_ids":[source["source_id"]]}
    ]})
}
