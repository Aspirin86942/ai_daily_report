//! Interpret saved and received model replies independently of retries and call storage.
use super::{
    personal::{
        step::{invalid_response, FrozenStep, PersonalOutput},
        validation,
    },
    plan::{BOUNDED_PLAN_VERSION, DETAILED_PLAN_VERSION},
    transport::HttpResponse,
};
use crate::{infra::json::read_frozen_report_json, ReportError};
use serde_json::Value;

const LEGACY_CONTENT_BYTES: usize = 128 * 1024;

fn service_json(body: &[u8]) -> Value {
    // 非 JSON 的错误页仍要按 HTTP 状态分类。成功响应缺少 choices 时由下方明确拒绝。
    serde_json::from_slice(body).unwrap_or(Value::Null)
}

pub(super) fn received(
    frozen: &FrozenStep<'_>,
    response: &HttpResponse,
) -> (Result<PersonalOutput, ReportError>, Value) {
    let mut parsed = service_json(&response.body);
    // 即使业务校验失败也审计用量，保留字段由存储层从预约记录恢复。
    let usage = parsed.get_mut("usage").map_or(Value::Null, Value::take);
    let output = if (200..300).contains(&response.status) {
        decode_success(frozen, &response.body, Some(parsed))
    } else {
        Err(classify_http_error(response.status, &parsed))
    };
    (output, usage)
}

pub(super) fn saved(frozen: &FrozenStep<'_>, body: &[u8]) -> Result<PersonalOutput, ReportError> {
    decode_success(frozen, body, None)
}

fn decode_success(
    frozen: &FrozenStep<'_>,
    body: &[u8],
    parsed: Option<Value>,
) -> Result<PersonalOutput, ReportError> {
    let version = frozen.plan.version;
    let response = if version == BOUNDED_PLAN_VERSION {
        parsed.unwrap_or_else(|| service_json(body))
    } else {
        // v6/v7 的冻结数字解码不同于用量审计，不能用普通 JSON 的结果替换。
        drop(parsed);
        std::str::from_utf8(body)
            .map_err(|_| invalid_response())
            .and_then(|text| read_frozen_report_json(text).map_err(|_| invalid_response()))?
    };
    let choices = response["choices"]
        .as_array()
        .filter(|c| c.len() == 1)
        .ok_or_else(invalid_response)?;
    let choice = &choices[0];
    if choice["finish_reason"] == "length" {
        return Err(ReportError::new(
            "MODEL_OUTPUT_TRUNCATED",
            "模型输出超过上限",
        ));
    }
    if choice["finish_reason"] != "stop" || !choice["message"]["refusal"].is_null() {
        return Err(invalid_response());
    }
    // The transport bounds the whole response. Detailed reports apply their combined
    // byte ceiling to the rendered body and evidence, after decoding the model JSON.
    let text = choice["message"]["content"]
        .as_str()
        .filter(|s| {
            matches!(version, DETAILED_PLAN_VERSION | BOUNDED_PLAN_VERSION)
                || s.len() <= LEGACY_CONTENT_BYTES
        })
        .ok_or_else(invalid_response)?;
    let content = serde_json::from_str(text).map_err(|_| invalid_response())?;
    validation::validate_response(frozen, content)
}

fn http_error_field(value: Option<&Value>) -> Option<String> {
    let text = value?
        .as_str()?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

fn quota_exhausted(code: Option<&str>, kind: Option<&str>, message: Option<&str>) -> bool {
    let tagged = [code, kind].into_iter().flatten().any(|tag| {
        matches!(
            tag.to_ascii_lowercase().as_str(),
            "insufficient_quota"
                | "credit_balance_exhausted"
                | "quota_exceeded"
                | "billing_hard_limit_reached"
        )
    });
    tagged
        || message.is_some_and(|message| {
            let lower = message.to_ascii_lowercase();
            [
                "no credits remaining",
                "credit_balance_exhausted",
                "insufficient_quota",
                "insufficient balance",
            ]
            .iter()
            .any(|needle| lower.contains(needle))
        })
}

fn classify_http_error(status: u16, parsed: &Value) -> ReportError {
    let field = |key: &str| parsed["error"].get(key).or_else(|| parsed.get(key));
    let code = http_error_field(field("code"));
    let kind = http_error_field(parsed["error"].get("type"));
    let message = http_error_field(field("message"));
    let classification = match status {
        429 if quota_exhausted(code.as_deref(), kind.as_deref(), message.as_deref()) => {
            "MODEL_QUOTA_EXHAUSTED"
        }
        401 | 403 => "MODEL_AUTH_FAILED",
        _ => "MODEL_HTTP_ERROR",
    };
    let detail = match (code.or(kind), message) {
        (Some(tag), Some(message)) if !message.contains(&tag) => format!("{tag}: {message}"),
        (_, Some(message)) => message,
        (tag, None) => tag.unwrap_or_default(),
    };
    let mut summary = format!("模型服务返回 HTTP {status}");
    if !detail.is_empty() {
        summary.push('（');
        summary.extend(detail.chars().take(160));
        summary.push('）');
    }
    ReportError::new(classification, summary)
}

#[cfg(test)]
mod tests {
    use super::{classify_http_error, service_json};

    #[test]
    fn http_errors_classify_quota_auth_and_generic_failures() {
        let quota = classify_http_error(
            429,
            &service_json(br#"{"error":{"message":"OpenAI: You have no credits remaining.\nAdd credits.","type":"insufficient_quota","code":"credit_balance_exhausted"}}"#),
        );
        assert_eq!(quota.code, "MODEL_QUOTA_EXHAUSTED");
        assert!(!quota.retryable());
        assert!(quota.message.starts_with("模型服务返回 HTTP 429（"));
        assert!(quota.message.contains("credit_balance_exhausted"));
        assert!(!quota.message.contains('\n'));

        let rate_limit = classify_http_error(
            429,
            &service_json(br#"{"error":{"message":"Too many requests","type":"requests","code":"rate_limit_exceeded"}}"#),
        );
        assert_eq!(rate_limit.code, "MODEL_HTTP_ERROR");
        assert!(rate_limit.message.contains("rate_limit_exceeded"));

        let auth = classify_http_error(
            401,
            &service_json(br#"{"error":{"message":"Invalid API key"}}"#),
        );
        assert_eq!(auth.code, "MODEL_AUTH_FAILED");
        assert!(auth.message.contains("Invalid API key"));

        let generic = classify_http_error(400, &service_json(b"{}"));
        assert_eq!(generic.code, "MODEL_HTTP_ERROR");
        assert_eq!(generic.message, "模型服务返回 HTTP 400");
    }
}
