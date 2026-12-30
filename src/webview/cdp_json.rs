//! JavaScript strings can contain unpaired UTF-16 code units. CDP escapes
//! those as JSON, but a Rust string can represent only Unicode scalars.

pub(super) fn parse(body: String) -> Result<serde_json::Value, String> {
    match serde_json::from_str(&body) {
        Ok(value) => Ok(value),
        Err(error) => {
            let Some(repaired) = repair(&body) else {
                return Err(error.to_string());
            };
            serde_json::from_str(&repaired).map_err(|_| error.to_string())
        }
    }
}

fn unit(s: &str) -> Option<u16> {
    let digits = s.strip_prefix("\\u")?.get(..4)?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(digits, 16).ok()
}

fn repair(mut rest: &str) -> Option<String> {
    let mut fixed = String::new();
    let mut start = 0;
    while let Some(offset) = rest[start..].find('\\') {
        start += offset;
        let escape = &rest[start..];
        match unit(escape) {
            Some(0xd800..=0xdbff) if matches!(unit(&escape[6..]), Some(0xdc00..=0xdfff)) => {
                start += 12;
            }
            Some(0xd800..=0xdfff) => {
                fixed.push_str(&rest[..start]);
                fixed.push('\u{fffd}');
                rest = &escape[6..];
                start = 0;
            }
            _ if escape.starts_with("\\\\") => start += 2,
            _ => start += 1,
        }
    }
    if fixed.is_empty() {
        return None;
    }
    fixed.push_str(rest);
    Some(fixed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_pairs_and_literal_escapes_around_a_split_character() {
        let reply = r#"{"value":["x\uD83D","\udc00a","\ud800\uDC00","\\ud800"]}"#;
        assert_eq!(
            parse(reply.into()).unwrap()["value"],
            serde_json::json!(["x\u{fffd}", "\u{fffd}a", "\u{10000}", "\\ud800"])
        );
    }

    #[test]
    fn malformed_json_is_still_an_error() {
        assert!(parse(r#"["\ud800", "\u12"]"#.into()).is_err());
        assert!(parse(r#""\uD8GG""#.into()).is_err());
    }
}
