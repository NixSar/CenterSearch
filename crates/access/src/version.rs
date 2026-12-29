//! Comparing versions: an older installer leaves a newer service alone.

/// Whether version `a` comes before version `b`, both as `1.2.3`.
pub(crate) fn older(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u32> {
        let numbers = v.trim().split('.').map(str::parse);
        numbers.map(|n| n.unwrap_or(0)).collect()
    };
    parts(a) < parts(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_version_does_not_replace_a_newer_one() {
        assert!(older("1.0.0", "1.1.0") && older("1.9.0", "1.10.0\n"));
        assert!(!older("1.1.0", "1.1.0") && !older("2.0.0", "1.9.9"));
        // One that does not say its version is replaced.
        assert!(!older("1.0.0", ""));
    }
}
