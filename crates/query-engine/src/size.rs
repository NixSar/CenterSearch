//! `size:` values: `>10mb`, `>=10mb`, `<1kb`, `<=1kb`, `1mb..5mb`, `5mb`.

/// Sizes from `.0` up to and including `.1`.
pub(crate) fn parse(value: &str) -> Result<(u64, u64), &'static str> {
    let v = value.trim();
    if let Some((a, b)) = v.split_once("..") {
        let (lo, _) = amount(a)?;
        let (hi, _) = amount(b)?;
        if lo > hi {
            return Err("the range ends before it starts");
        }
        return Ok((lo, hi));
    }
    for (op, f) in [
        (">=", (|n, _| (n, u64::MAX)) as fn(u64, u64) -> (u64, u64)),
        ("<=", |n, _| (0, n)),
        (">", |n, _| (n.saturating_add(1), u64::MAX)),
        ("<", |n, _| (0, n.saturating_sub(1))),
    ] {
        if let Some(rest) = v.strip_prefix(op) {
            let (n, unit) = amount(rest)?;
            if op == "<" && n == 0 {
                return Err("no size is below 0");
            }
            return Ok(f(n, unit));
        }
    }
    // A bare amount: up to the next whole unit.
    let (n, unit) = amount(v)?;
    Ok((n, n.saturating_add(unit - 1)))
}

/// An amount in bytes, and its unit in bytes.
fn amount(s: &str) -> Result<(u64, u64), &'static str> {
    let s = s.trim().to_ascii_lowercase();
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let unit = match unit.trim() {
        "" | "b" => 1u64,
        "kb" | "k" => 1 << 10,
        "mb" | "m" => 1 << 20,
        "gb" | "g" => 1 << 30,
        "tb" | "t" => 1 << 40,
        _ => return Err("the unit must be b, kb, mb, gb or tb"),
    };
    if num.is_empty() {
        return Err("a size is a number with a unit, such as 10mb");
    }
    let n: f64 = num
        .parse()
        .map_err(|_| "a size is a number with a unit, such as 10mb")?;
    let bytes = n * unit as f64;
    if !bytes.is_finite() || bytes >= u64::MAX as f64 {
        return Err("the size is too large");
    }
    Ok((bytes as u64, unit))
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn forms() {
        const MB: u64 = 1 << 20;
        assert_eq!(parse(">10mb"), Ok((10 * MB + 1, u64::MAX)));
        assert_eq!(parse(">=10MB"), Ok((10 * MB, u64::MAX)));
        assert_eq!(parse("<1kb"), Ok((0, 1023)));
        assert_eq!(parse("<=1kb"), Ok((0, 1024)));
        assert_eq!(parse("1mb..5mb"), Ok((MB, 5 * MB)));
        assert_eq!(parse("5mb"), Ok((5 * MB, 6 * MB - 1)));
        assert_eq!(parse("500"), Ok((500, 500)));
        assert_eq!(parse("1.5kb"), Ok((1536, 1536 + 1023)));
        assert!(parse("abc").is_err());
        assert!(parse("10xb").is_err());
        assert!(parse("5mb..1mb").is_err());
        assert!(parse("<0").is_err());
        assert!(parse("").is_err());
        assert!(parse("99999999999tb").is_err());
    }
}
