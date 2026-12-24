//! What the settings window changes in `config.json`, and how it writes and
//! reads a size.

use pdfs_core::config::{AppConfig, DEFAULT_CACHE_BUDGET_BYTES};

const GIB: f64 = (1u64 << 30) as f64;
/// More than any disk holds; a larger number is a typing error.
const MOST_GIB: f64 = 1_000_000.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// In bytes; 0 for no limit.
    pub cache_budget: u64,
    pub update_check: bool,
}

impl Settings {
    pub fn of(config: &AppConfig) -> Settings {
        Settings {
            cache_budget: config.cache_budget.unwrap_or(DEFAULT_CACHE_BUDGET_BYTES),
            update_check: config.update_check,
        }
    }

    pub fn put(&self, config: &mut AppConfig) {
        config.cache_budget = Some(self.cache_budget);
        config.update_check = self.update_check;
    }

    /// These settings with what the window's fields say.
    pub fn changed(&self, cache: &str, update_check: bool) -> Result<Settings, &'static str> {
        // The text is rounded, so an untouched field keeps the exact number.
        let cache_budget = if cache.trim() == gib(self.cache_budget) {
            self.cache_budget
        } else {
            parse_gib(cache).ok_or("Enter the size of the cache in GiB, such as 5 or 0.5.")?
        };
        Ok(Settings {
            cache_budget,
            update_check,
        })
    }
}

/// `bytes` in GiB, with two decimals at most.
pub fn gib(bytes: u64) -> String {
    let text = format!("{:.2}", bytes as f64 / GIB);
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// A size in GiB as bytes, with a point or a comma before the decimals.
fn parse_gib(text: &str) -> Option<u64> {
    let text = text.trim().replace(',', ".");
    if !text.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let value: f64 = text.parse().ok()?;
    let bytes = (value * GIB).round() as u64;
    // So small a size that it rounds to 0 would mean no limit at all.
    (value <= MOST_GIB && (bytes > 0 || value == 0.0)).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_is_read_as_people_write_it() {
        assert_eq!(parse_gib("5"), Some(5 << 30));
        assert_eq!(parse_gib(" 0.5 "), Some(1 << 29));
        assert_eq!(parse_gib("0,5"), Some(1 << 29));
        assert_eq!(parse_gib("0"), Some(0));
        for wrong in ["", ".", "five", "-1", "1e3", "inf", "1.2.3", "99999999"] {
            assert_eq!(parse_gib(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_tiny_size_does_not_become_no_limit() {
        assert_eq!(parse_gib("0.0000000001"), None);
    }

    #[test]
    fn a_size_is_shown_without_needless_decimals() {
        assert_eq!(gib(DEFAULT_CACHE_BUDGET_BYTES), "5");
        assert_eq!(gib(1 << 29), "0.5");
        assert_eq!(gib(10 << 30), "10");
        assert_eq!(gib(0), "0");
    }

    #[test]
    fn an_untouched_size_keeps_its_exact_bytes() {
        let odd = Settings {
            cache_budget: 5_000_000_000,
            update_check: false,
        };
        let saved = odd.changed(&gib(odd.cache_budget), true).unwrap();
        assert_eq!(saved.cache_budget, 5_000_000_000);
        assert!(saved.update_check);
        assert!(odd.changed("a lot", true).is_err());
    }

    #[test]
    fn other_settings_stay() {
        let mut config = AppConfig {
            upload_limit: Some(7),
            ..AppConfig::default()
        };
        let settings = Settings {
            cache_budget: 1 << 30,
            update_check: true,
        };
        settings.put(&mut config);
        assert_eq!(config.upload_limit, Some(7));
        assert_eq!(Settings::of(&config), settings);
    }
}
