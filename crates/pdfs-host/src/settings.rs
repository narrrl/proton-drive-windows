//! What the settings window changes in `config.json`, and how it writes and
//! reads a size.

#![cfg_attr(not(windows), allow(dead_code))]

use pdfs_core::config::{AppConfig, DEFAULT_CACHE_BUDGET_BYTES};

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;
/// More than any disk holds or any line carries, in either unit; a larger
/// number is a typing error.
const MOST: f64 = 1_000_000.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// In bytes; 0 for no limit.
    pub cache_budget: u64,
    /// In bytes per second; 0 for no limit.
    pub upload_limit: u64,
    /// The same for downloads.
    pub download_limit: u64,
    pub update_check: bool,
}

/// What the fields of the window say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fields {
    /// In GiB.
    pub cache: String,
    /// In MiB per second.
    pub upload: String,
    /// The same for downloads.
    pub download: String,
    pub update_check: bool,
}

impl Settings {
    pub fn of(config: &AppConfig) -> Settings {
        Settings {
            cache_budget: config.cache_budget.unwrap_or(DEFAULT_CACHE_BUDGET_BYTES),
            upload_limit: config.upload_limit.unwrap_or(0),
            download_limit: config.download_limit.unwrap_or(0),
            update_check: config.update_check,
        }
    }

    pub fn put(&self, config: &mut AppConfig) {
        config.cache_budget = Some(self.cache_budget);
        config.upload_limit = Some(self.upload_limit);
        config.download_limit = Some(self.download_limit);
        config.update_check = self.update_check;
    }

    pub fn fields(&self) -> Fields {
        Fields {
            cache: written(self.cache_budget, GIB),
            upload: written(self.upload_limit, MIB),
            download: written(self.download_limit, MIB),
            update_check: self.update_check,
        }
    }

    /// These settings with what the fields say now.
    pub fn changed(&self, fields: &Fields) -> Result<Settings, &'static str> {
        let before = self.fields();
        // The text is rounded, so an untouched field keeps the exact number.
        let read = |now: &str, before: &str, value, unit| match now.trim() == before {
            true => Some(value),
            false => read(now, unit),
        };
        Ok(Settings {
            cache_budget: read(&fields.cache, &before.cache, self.cache_budget, GIB)
                .ok_or("Enter the size of the cache in GiB, such as 5 or 0.5.")?,
            upload_limit: read(&fields.upload, &before.upload, self.upload_limit, MIB)
                .ok_or("Enter the upload limit in MiB per second, such as 2 or 0.5.")?,
            download_limit: read(&fields.download, &before.download, self.download_limit, MIB)
                .ok_or("Enter the download limit in MiB per second, such as 2 or 0.5.")?,
            update_check: fields.update_check,
        })
    }
}

/// `bytes` in `unit`, with two decimals at most, but never as 0 when it is
/// not: that would read as no limit.
fn written(bytes: u64, unit: u64) -> String {
    let value = bytes as f64 / unit as f64;
    if bytes > 0 && value < 0.01 {
        return "0.01".into();
    }
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// A number of `unit`s as bytes, with a point or a comma before the decimals.
fn read(text: &str, unit: u64) -> Option<u64> {
    let text = text.trim().replace(',', ".");
    if !text.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let value: f64 = text.parse().ok()?;
    let bytes = (value * unit as f64).round() as u64;
    // So small a number that it rounds to 0 would mean no limit at all.
    (value <= MOST && (bytes > 0 || value == 0.0)).then_some(bytes)
}

/// A rate as the `limit` command takes it: bytes per second, with K, M or G
/// for KiB, MiB or GiB.
pub fn parse_rate(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let (number, scale) = match text.chars().last() {
        Some('K' | 'k') => (&text[..text.len() - 1], 1 << 10),
        Some('M' | 'm') => (&text[..text.len() - 1], MIB),
        Some('G' | 'g') => (&text[..text.len() - 1], GIB),
        _ => (text, 1),
    };
    let number: Option<u64> = number.parse().ok();
    number
        .and_then(|n| n.checked_mul(scale))
        .ok_or_else(|| "use a whole number with an optional K, M or G, such as 2M".into())
}

/// Both limits in one line.
pub fn limits_text(upload: u64, download: u64) -> String {
    let rate = |bytes| match bytes {
        0 => "no limit".to_owned(),
        bytes if bytes < MIB => format!("{} KiB/s", written(bytes, 1 << 10)),
        bytes => format!("{} MiB/s", written(bytes, MIB)),
    };
    format!("upload {}, download {}", rate(upload), rate(download))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings {
            cache_budget: 5_000_000_000,
            upload_limit: 1_000,
            download_limit: 0,
            update_check: false,
        }
    }

    #[test]
    fn a_size_is_read_as_people_write_it() {
        assert_eq!(read("5", GIB), Some(5 << 30));
        assert_eq!(read(" 0.5 ", GIB), Some(1 << 29));
        assert_eq!(read("0,5", MIB), Some(1 << 19));
        assert_eq!(read("0", GIB), Some(0));
        for wrong in ["", ".", "five", "-1", "1e3", "inf", "1.2.3", "99999999"] {
            assert_eq!(read(wrong, GIB), None, "{wrong}");
        }
    }

    #[test]
    fn a_tiny_number_does_not_become_no_limit() {
        assert_eq!(read("0.0000000001", GIB), None);
        assert_eq!(written(1, MIB), "0.01");
    }

    #[test]
    fn a_size_is_shown_without_needless_decimals() {
        assert_eq!(written(DEFAULT_CACHE_BUDGET_BYTES, GIB), "5");
        assert_eq!(written(1 << 29, GIB), "0.5");
        assert_eq!(written(10 << 30, GIB), "10");
        assert_eq!(written(0, GIB), "0");
    }

    #[test]
    fn untouched_fields_keep_their_exact_bytes() {
        let before = settings();
        let fields = Fields {
            download: "2".into(),
            update_check: true,
            ..before.fields()
        };
        let expected = Settings {
            download_limit: 2 << 20,
            update_check: true,
            ..before.clone()
        };
        assert_eq!(before.changed(&fields), Ok(expected));
    }

    #[test]
    fn a_wrong_field_is_named() {
        let before = settings();
        let wrong = || "a lot".to_owned();
        let cache = Fields {
            cache: wrong(),
            ..before.fields()
        };
        assert!(before.changed(&cache).unwrap_err().contains("cache"));
        let upload = Fields {
            upload: wrong(),
            ..before.fields()
        };
        assert!(before.changed(&upload).unwrap_err().contains("upload"));
        let download = Fields {
            download: wrong(),
            ..before.fields()
        };
        assert!(before.changed(&download).unwrap_err().contains("download"));
    }

    #[test]
    fn other_settings_stay() {
        let mut config = AppConfig {
            small_uploads: Some(false),
            ..AppConfig::default()
        };
        settings().put(&mut config);
        assert_eq!(config.small_uploads, Some(false));
        assert_eq!(Settings::of(&config), settings());
    }

    #[test]
    fn a_rate_takes_the_units_of_the_linux_command() {
        assert_eq!(parse_rate("500K"), Ok(500 << 10));
        assert_eq!(parse_rate("2m"), Ok(2 << 20));
        assert_eq!(parse_rate("0"), Ok(0));
        for wrong in [
            "",
            "M",
            "2.5M",
            "-1",
            "2é",
            "99999999999999999999G",
            "18446744073709551615K",
        ] {
            assert!(parse_rate(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn limits_are_told_in_a_fitting_unit() {
        assert_eq!(
            limits_text(512 << 10, 0),
            "upload 512 KiB/s, download no limit"
        );
        assert_eq!(
            limits_text(0, 5 << 19),
            "upload no limit, download 2.5 MiB/s"
        );
    }
}
