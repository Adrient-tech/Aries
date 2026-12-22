//! Minimal CSV reader and writer for password export and import (the
//! `name,url,username,password,note` layout other browsers use).

/// Parses CSV text into rows of fields. Handles quoted fields with commas,
/// doubled quotes and line breaks. A leading byte order mark is ignored.
pub fn parse(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }
        match ch {
            '"' if field.is_empty() => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                if !(row.len() == 1 && row[0].is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            other => field.push(other),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

fn quote(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

/// Writes the header and the rows.
pub fn write(rows: &[[String; 5]]) -> String {
    let mut out = String::from("name,url,username,password,note\n");
    for row in rows {
        let line: Vec<String> = row.iter().map(|f| quote(f)).collect();
        out.push_str(&line.join(","));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_fields() {
        let rows = parse("a,b\n\"x, y\",\"he said \"\"hi\"\"\"\n");
        assert_eq!(rows[1], vec!["x, y".to_owned(), "he said \"hi\"".to_owned()]);
    }

    #[test]
    fn write_then_parse() {
        let text = write(&[["h".into(), "https://a".into(), "u,1".into(), "p\"q".into(), String::new()]]);
        let rows = parse(&text);
        assert_eq!(rows[1][2], "u,1");
        assert_eq!(rows[1][3], "p\"q");
    }
}
