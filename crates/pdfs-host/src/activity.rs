//! The activity log as the user reads it, in the menu's window and as a command.

use pdfs_core::control::ActivityEntry;

/// How long before `now` something at `time` was.
pub fn ago(time: i64, now: i64) -> String {
    let count = |n: i64, what: &str| match n {
        1 => format!("1 {what} ago"),
        n => format!("{n} {what}s ago"),
    };
    // A clock set back leaves entries in the future.
    match (now - time).max(0) {
        0..60 => "just now".into(),
        secs @ 60..3600 => count(secs / 60, "minute"),
        secs @ 3600..86400 => count(secs / 3600, "hour"),
        secs => count(secs / 86400, "day"),
    }
}

/// One line about `entry`: `a.txt: uploaded (2 minutes ago)`.
pub fn line(entry: &ActivityEntry, now: i64) -> String {
    let what = match (entry.ok, entry.detail.as_str()) {
        (true, "") => "done".to_owned(),
        (true, detail) => detail.to_owned(),
        (false, "") => "failed".to_owned(),
        (false, detail) => format!("failed: {detail}"),
    };
    format!("{}: {what} ({})", entry.target, ago(entry.time, now))
}

#[cfg(test)]
mod tests {
    use pdfs_core::control::ActivityKind;

    use super::*;

    #[test]
    fn a_line_says_what_happened_and_when() {
        let mut entry = ActivityEntry {
            time: 1_000_000,
            kind: ActivityKind::Upload,
            target: "a.txt".into(),
            detail: "uploaded".into(),
            ok: true,
        };
        let now = 1_000_120;
        assert_eq!(line(&entry, now), "a.txt: uploaded (2 minutes ago)");
        entry.ok = false;
        entry.detail = "its folder is gone".into();
        assert_eq!(
            line(&entry, entry.time),
            "a.txt: failed: its folder is gone (just now)"
        );
    }

    #[test]
    fn the_time_is_told_in_its_largest_unit() {
        for (secs, text) in [
            (-5, "just now"),
            (59, "just now"),
            (60, "1 minute ago"),
            (3599, "59 minutes ago"),
            (3600, "1 hour ago"),
            (86_400, "1 day ago"),
            (200_000, "2 days ago"),
        ] {
            assert_eq!(ago(1_000_000, 1_000_000 + secs), text);
        }
    }
}
