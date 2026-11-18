//! Reading numbers and lists out of a server's JSON reply. A field that is missing or the wrong
//! kind reads as zero or empty, so an older server never fails a sync over a counter it lacks.

use serde_json::Value;

pub fn field_u64(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(Value::as_u64).unwrap_or(0)
}

pub fn field_strings(v: &Value, k: &str) -> Vec<String> {
    v.get(k)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn missing_or_mistyped_fields_read_as_empty() {
        let v = json!({"n": 7, "s": ["a", 3, "b"], "bad": "x"});
        assert_eq!(field_u64(&v, "n"), 7);
        assert_eq!(field_u64(&v, "bad"), 0);
        assert_eq!(field_u64(&v, "absent"), 0);
        assert_eq!(field_strings(&v, "s"), ["a", "b"]);
        assert!(field_strings(&v, "n").is_empty());
    }
}
