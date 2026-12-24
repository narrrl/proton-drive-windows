//! The trash as the user reads it in its window.

use pdfs_core::control::DirEntry;

use crate::activity::ago;
use crate::cli::size;

/// The columns, each with its share of the width in percent.
pub const COLUMNS: [(&str, i32); 4] = [("Name", 38), ("Was in", 30), ("Deleted", 18), ("Size", 14)];

/// What the columns say about `entry`.
pub fn row(entry: &DirEntry, now: i64) -> [String; 4] {
    [
        entry.name.clone(),
        match entry.trashed_from.as_deref() {
            Some("") => "Proton Drive".into(),
            Some(from) => from.trim_matches('/').replace('/', "\\"),
            None => String::new(),
        },
        match entry.trashed_at {
            0 => String::new(),
            time => ago(time, now),
        },
        if entry.is_dir {
            "Folder".into()
        } else {
            size(entry.size)
        },
    ]
}

/// How many items there are.
pub fn count(items: usize) -> String {
    match items {
        0 => "The trash is empty.".into(),
        1 => "1 item".into(),
        n => format!("{n} items"),
    }
}

/// What to ask before `chosen` are deleted for good.
pub fn question(chosen: &[&DirEntry]) -> String {
    let what = match chosen {
        [one] => format!("“{}”", crate::ui::look::cut(&one.name, 120)),
        more => format!("these {} items", more.len()),
    };
    format!("Permanently delete {what}?\n\nThis cannot be undone.")
}

/// An answer of the host as a sentence: "restored 1 item" as "Restored 1 item."
pub fn sentence(answer: &str) -> String {
    let mut chars = answer.chars();
    let mut text: String = chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default();
    if !text.is_empty() && !text.ends_with(['.', '!', '?']) {
        text.push('.');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> DirEntry {
        serde_json::from_value(serde_json::json!({
            "name": name, "is_dir": false, "size": 2048, "modified": 0, "pinned": false,
            "uid": "volume~link", "trashed_at": 1_000_000, "trashed_from": "Work/Old",
        }))
        .unwrap()
    }

    #[test]
    fn a_row_says_where_an_item_was_and_since_when_it_is_gone() {
        let mut item = entry("a.txt");
        let now = 1_000_000 + 7200;
        assert_eq!(
            row(&item, now),
            ["a.txt", "Work\\Old", "2 hours ago", "2.0 KiB"]
        );
        item.trashed_from = Some(String::new());
        item.is_dir = true;
        assert_eq!(
            row(&item, now),
            ["a.txt", "Proton Drive", "2 hours ago", "Folder"]
        );
        (item.trashed_from, item.trashed_at) = (None, 0);
        assert_eq!(row(&item, now), ["a.txt", "", "", "Folder"]);
    }

    #[test]
    fn the_columns_fill_the_list_and_match_a_row() {
        assert_eq!(COLUMNS.iter().map(|(_, share)| share).sum::<i32>(), 100);
        assert_eq!(COLUMNS.len(), row(&entry("a.txt"), 0).len());
    }

    #[test]
    fn the_number_of_items_is_told_in_words_that_fit() {
        assert_eq!(count(0), "The trash is empty.");
        assert_eq!(count(1), "1 item");
        assert_eq!(count(2), "2 items");
    }

    #[test]
    fn the_question_names_a_single_item() {
        let (a, b) = (entry("a.txt"), entry("b.txt"));
        assert!(question(&[&a]).contains("“a.txt”"));
        assert!(question(&[&a, &b]).contains("these 2 items"));
    }

    #[test]
    fn an_answer_reads_as_a_sentence() {
        assert_eq!(sentence("restored 1 item"), "Restored 1 item.");
        assert_eq!(sentence("Drive is offline."), "Drive is offline.");
        assert_eq!(sentence(""), "");
    }
}
