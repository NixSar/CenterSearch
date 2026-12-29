//! A reading model's character list, taken from the `inference.yml` that
//! PaddleOCR ships with the model: the rows under `character_dict:`.

/// The characters in the file's order, or why they cannot be taken.
pub fn from_yml(yml: &str) -> Result<Vec<String>, String> {
    let mut rows = yml
        .lines()
        .skip_while(|row| row.trim() != "character_dict:")
        .skip(1);
    let mut characters = Vec::new();
    for row in &mut rows {
        let Some(value) = row.trim_start().strip_prefix("- ") else {
            break;
        };
        characters.push(scalar(value)?);
    }
    if characters.is_empty() {
        return Err("The model's file names no characters.".into());
    }
    Ok(characters)
}

/// One value as YAML writes it: plain, in single quotes (`''` is a quote)
/// or in double quotes (with `\\`, `\"`, `\xNN`, `\uNNNN`).
fn scalar(value: &str) -> Result<String, String> {
    let bad = || format!("The model's file has a character that cannot be read: {value}");
    if let Some(inner) = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
        return Ok(inner.replace("''", "'"));
    }
    let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return Ok(value.trim().to_owned());
    };
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let digits = match chars.next().ok_or_else(bad)? {
            '\\' => {
                out.push('\\');
                continue;
            }
            '"' => {
                out.push('"');
                continue;
            }
            'x' => 2,
            'u' => 4,
            'U' => 8,
            _ => return Err(bad()),
        };
        let hex: String = chars.by_ref().take(digits).collect();
        let code = u32::from_str_radix(&hex, 16).map_err(|_| bad())?;
        out.push(char::from_u32(code).ok_or_else(bad)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_characters_are_the_rows_under_character_dict() {
        let yml = "Global:\n  model_name: x\nPostProcess:\n  name: CTCLabelDecode\n  \
                   character_dict:\n  - '!'\n  - ''''\n  - \"\\\"\"\n  - \"\\\\\"\n  - a\n  \
                   - č\n  - \"\\u4E00\"\n  - '#'\nOther:\n  - not this\n";
        assert_eq!(
            from_yml(yml).unwrap(),
            ["!", "'", "\"", "\\", "a", "č", "一", "#"]
        );
    }

    #[test]
    fn a_file_without_characters_is_refused() {
        assert!(from_yml("Global:\n  model_name: x\n").is_err());
        assert!(from_yml("  character_dict:\nOther: 1\n").is_err());
        assert!(from_yml("  character_dict:\n  - \"\\q\"\n").is_err());
    }
}
