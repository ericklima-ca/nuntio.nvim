use std::time::Duration;

/// Parse human-readable duration strings such as `500ms`, `10s`, `2m`, `1h`, or `1m30s`.
/// Requires an explicit unit and a strictly positive finite duration.
pub fn parse_duration(input: &str) -> Result<Duration, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("timeout duration cannot be empty".to_string());
    }
    if trimmed.starts_with('-') || trimmed.starts_with('+') {
        return Err(format!(
            "invalid timeout '{input}': expected a positive duration such as 500ms, 10s, or 2m"
        ));
    }

    let bytes = trimmed.as_bytes();
    let mut idx = 0;
    let mut total_nanos: u128 = 0;
    let mut saw_part = false;

    while idx < bytes.len() {
        let num_start = idx;
        let mut saw_digit = false;
        let mut saw_dot = false;
        while idx < bytes.len() {
            let b = bytes[idx];
            if b.is_ascii_digit() {
                saw_digit = true;
                idx += 1;
            } else if b == b'.' && !saw_dot {
                saw_dot = true;
                idx += 1;
            } else {
                break;
            }
        }
        if !saw_digit {
            return Err(format!(
                "invalid timeout '{input}': expected a positive duration such as 500ms, 10s, or 2m"
            ));
        }
        let num_str = &trimmed[num_start..idx];

        let unit_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_alphabetic() {
            idx += 1;
        }
        if unit_start == idx {
            return Err(format!(
                "invalid timeout '{input}': missing unit (use ms, s, m, or h)"
            ));
        }
        let unit = trimmed[unit_start..idx].to_ascii_lowercase();
        let unit_nanos: u128 = match unit.as_str() {
            "ms" => 1_000_000,
            "s" => 1_000_000_000,
            "m" => 60 * 1_000_000_000,
            "h" => 3600 * 1_000_000_000,
            _ => {
                return Err(format!(
                    "invalid timeout '{input}': unsupported unit '{unit}' (use ms, s, m, or h)"
                ));
            }
        };

        let part_nanos: u128 = if saw_dot {
            let val: f64 = num_str.parse().map_err(|_| {
                format!("invalid timeout '{input}': could not parse number '{num_str}'")
            })?;
            if !val.is_finite() || val < 0.0 {
                return Err(format!(
                    "invalid timeout '{input}': duration must be finite"
                ));
            }
            let nanos = val * (unit_nanos as f64);
            if !nanos.is_finite() || nanos > (u64::MAX as f64) * 1_000_000_000.0 {
                return Err(format!("invalid timeout '{input}': duration is too large"));
            }
            nanos.round() as u128
        } else {
            let val: u128 = num_str.parse().map_err(|_| {
                format!("invalid timeout '{input}': number '{num_str}' is too large")
            })?;
            val.checked_mul(unit_nanos)
                .ok_or_else(|| format!("invalid timeout '{input}': duration is too large"))?
        };

        total_nanos = total_nanos
            .checked_add(part_nanos)
            .ok_or_else(|| format!("invalid timeout '{input}': duration is too large"))?;
        saw_part = true;
    }

    if !saw_part || total_nanos == 0 {
        return Err(format!(
            "invalid timeout '{input}': duration must be greater than zero"
        ));
    }

    let secs = total_nanos / 1_000_000_000;
    let subsec_nanos = (total_nanos % 1_000_000_000) as u32;
    let secs_u64 = u64::try_from(secs)
        .map_err(|_| format!("invalid timeout '{input}': duration is too large"))?;
    Ok(Duration::new(secs_u64, subsec_nanos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_durations() {
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("10s").unwrap(), Duration::from_secs(10));
        assert_eq!(parse_duration("2m").unwrap(), Duration::from_secs(120));
        assert_eq!(parse_duration("1h").unwrap(), Duration::from_secs(3600));
        assert_eq!(parse_duration("1m30s").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("1.5s").unwrap(), Duration::from_millis(1500));
    }

    #[test]
    fn rejects_invalid_durations() {
        assert!(parse_duration("").is_err());
        assert!(parse_duration("0s").is_err());
        assert!(parse_duration("0ms").is_err());
        assert!(parse_duration("-5s").is_err());
        assert!(parse_duration("10").is_err());
        assert!(parse_duration("10d").is_err());
        assert!(parse_duration("abc").is_err());
    }
}
