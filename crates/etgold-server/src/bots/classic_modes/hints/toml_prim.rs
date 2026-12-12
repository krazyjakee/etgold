use glam::Vec3;

pub(super) fn strip_toml_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..i],
            _ => {}
        }
    }
    line
}

pub(super) fn parse_toml_string(val: &str, line_no: usize) -> Result<String, String> {
    let trimmed = val.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        Ok(trimmed[1..trimmed.len() - 1].to_owned())
    } else {
        Err(format!(
            "line {line_no}: expected quoted string, got '{val}'"
        ))
    }
}

pub(super) fn parse_toml_f32(val: &str, line_no: usize, field: &str) -> Result<f32, String> {
    let parsed = val
        .parse::<f32>()
        .map_err(|_| format!("line {line_no}: invalid float '{val}'"))?;
    if !parsed.is_finite() {
        return Err(format!("line {line_no}: non-finite {field}"));
    }
    Ok(parsed)
}

pub(super) fn parse_toml_bool(val: &str, line_no: usize) -> Result<bool, String> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(format!("line {line_no}: expected boolean, got '{val}'")),
    }
}

pub(super) fn parse_toml_string_array_bounded(
    val: &str,
    line_no: usize,
    max_items: usize,
    max_item_len: usize,
) -> Result<Vec<String>, String> {
    let trimmed = val.trim();
    if !(trimmed.starts_with('[') && trimmed.ends_with(']')) {
        return Err(format!(
            "line {line_no}: expected string array [...], got '{val}'"
        ));
    }
    let inner = trimmed[1..trimmed.len() - 1].trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    let mut raw_parts: Vec<&str> = Vec::new();

    for (idx, ch) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match in_quote {
            Some(q) => {
                if ch == '\\' && q == '"' {
                    escaped = true;
                } else if ch == q {
                    in_quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => in_quote = Some(ch),
                ',' => {
                    raw_parts.push(&inner[start..idx]);
                    start = idx + 1;
                }
                _ => {}
            },
        }
    }
    raw_parts.push(&inner[start..]);

    for raw_item in raw_parts {
        let item = raw_item.trim();
        if item.is_empty() {
            continue;
        }
        let s = parse_toml_string(item, line_no)?;
        let clean = s.trim();
        if !clean.is_empty() && clean.len() <= max_item_len && out.len() < max_items {
            out.push(clean.to_owned());
        }
    }
    Ok(out)
}

pub(super) fn parse_toml_vec3(val: &str, line_no: usize) -> Result<Vec3, String> {
    let trimmed = val.trim();
    if !(trimmed.starts_with('[') && trimmed.ends_with(']')) {
        return Err(format!(
            "line {line_no}: expected [x, y, z] array, got '{val}'"
        ));
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() != 3 {
        return Err(format!("line {line_no}: expected 3 floats in [x, y, z]"));
    }
    let x = parts[0]
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("line {line_no}: invalid x float"))?;
    let y = parts[1]
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("line {line_no}: invalid y float"))?;
    let z = parts[2]
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("line {line_no}: invalid z float"))?;
    Ok(Vec3::new(x, y, z))
}
