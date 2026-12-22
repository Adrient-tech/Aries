//! Export of bookmarks and history to files other browsers can read.
//!
//! Bookmarks use the Netscape HTML format. History is a CSV with the columns
//! `url,title,visit_count,last_visit` (unix seconds).

use crate::bookmarks::BookmarkStore;
use crate::db::Result;
use crate::history::HistoryStore;

/// Most rows a history export writes.
const MAX_ROWS: usize = 500_000;

pub fn bookmarks_html(bookmarks: &BookmarkStore) -> Result<String> {
    bookmarks.export_html()
}

/// A CSV field: quoted when it holds a comma, quote or line break, and
/// defused when a spreadsheet would read it as a formula.
fn field(text: &str) -> String {
    let text = text.replace(['\r', '\n'], " ");
    let guarded = if text.starts_with(['=', '+', '-', '@']) {
        format!("'{text}")
    } else {
        text
    };
    if guarded.contains([',', '"']) {
        format!("\"{}\"", guarded.replace('"', "\"\""))
    } else {
        guarded
    }
}

pub fn history_csv(history: &HistoryStore) -> Result<String> {
    let mut out = String::from("url,title,visit_count,last_visit\n");
    for entry in history.recent(MAX_ROWS, None)? {
        out.push_str(&format!(
            "{},{},{},{}\n",
            field(&entry.url),
            field(&entry.title),
            entry.visit_count,
            entry.last_visit
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_quotes_and_defuses_formulas() {
        assert_eq!(field("a,b"), "\"a,b\"");
        assert_eq!(field("=SUM(A1)"), "'=SUM(A1)");
        assert_eq!(field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(field("two\nlines"), "two lines");
    }
}
