//! Persisted user agents and failure reasons share a size and redaction policy.
//! Public HTTP messages are formatted separately.
pub(crate) fn field(raw: &str) -> String {
    let prefix = raw.chars().take(300).collect::<String>();
    let lower = prefix.to_ascii_lowercase();
    if ["bearer ", "sk-", "key=", "key:"]
        .iter()
        .any(|s| lower.contains(s))
    {
        "[redacted]".into()
    } else {
        prefix
    }
}

#[test]
fn stored_fields_limit_characters_and_redact_sensitive_markers() {
    assert_eq!(field(&"测".repeat(301)), "测".repeat(300));
    for value in ["Bearer sample", "SK-example", "Key=example", "key: sample"] {
        assert_eq!(field(value), "[redacted]");
    }
}
