//! How the notification area shows the host: which icon, which tooltip, and
//! which menu.

/// The icons, as the Linux tray has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Synced,
    Syncing,
    Paused,
    /// A change keeps failing, or the folder is not served.
    Attention,
    Offline,
    Disconnected,
    /// Only a sign-in helps.
    SignIn,
}

/// The host while it serves the folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub username: String,
    pub online: bool,
    /// Changes that have not reached Drive yet.
    pub waiting: u64,
    pub failing: u64,
    pub failing_error: Option<String>,
    pub paused: bool,
    /// Proton ended the session.
    pub session_expired: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Starting,
    Up(Summary),
    SignedOut,
    /// The folder holds the files of another account.
    OtherAccount,
    Failed(String),
    Ending,
}

/// What a menu item does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    OpenFolder,
    /// List what went to Drive lately.
    Activity,
    /// Show the trash.
    Trash,
    ShowFailing,
    Pause,
    Resume,
    SignIn,
    SignOut,
    TakeOver,
    /// Open the page of a newer release.
    Update,
    Settings,
    OpenLog,
    Help,
    Quit,
}

impl Action {
    pub const ALL: [Action; 14] = [
        Action::OpenFolder,
        Action::Activity,
        Action::Trash,
        Action::ShowFailing,
        Action::Pause,
        Action::Resume,
        Action::SignIn,
        Action::SignOut,
        Action::TakeOver,
        Action::Update,
        Action::Settings,
        Action::OpenLog,
        Action::Help,
        Action::Quit,
    ];

    fn text(self) -> &'static str {
        match self {
            Action::OpenFolder => "&Open Proton Drive",
            Action::Activity => "Recent &activity…",
            Action::Trash => "&View the trash…",
            Action::ShowFailing => "Show &failing changes…",
            Action::Pause => "&Pause",
            Action::Resume => "&Resume",
            Action::SignIn => "&Sign in…",
            Action::SignOut => "Sign ou&t…",
            Action::TakeOver => "&Use this account here…",
            // The menu names the version.
            Action::Update => "&Get the new version",
            Action::Settings => "S&ettings…",
            Action::OpenLog => "Open the &log",
            Action::Help => "&Help",
            Action::Quit => "&Quit",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// Says something and does nothing.
    Line(String),
    Do(Action, String),
    Separator,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub icon: Icon,
    /// What the user reads: the tooltip and the menu's first line.
    pub text: String,
    pub menu: Vec<Item>,
    /// What a click on the icon does.
    pub click: Option<Action>,
    /// Worth a notification when it is new.
    pub notice: Option<&'static str>,
}

fn changes(n: u64) -> String {
    match n {
        1 => "1 change".into(),
        n => format!("{n} changes"),
    }
}

impl Look {
    /// `newer` is the version of a release to tell about.
    pub fn of(standing: &Standing, newer: Option<&str>) -> Look {
        use Action::*;
        let (icon, text, actions, notice): (Icon, String, &[Action], _) = match standing {
            Standing::Starting => (Icon::Disconnected, "Starting…".into(), &[], None),
            Standing::Ending => (Icon::Disconnected, "Stopping…".into(), &[], None),
            Standing::SignedOut => (Icon::SignIn, "Not signed in".into(), &[SignIn], None),
            Standing::OtherAccount => (
                Icon::Attention,
                "The folder belongs to another account".into(),
                &[TakeOver, SignIn, SignOut],
                Some(
                    "The Proton Drive folder on this PC belongs to another account. Right-click \
                     the icon to use it with this one.",
                ),
            ),
            Standing::Failed(why) => (
                Icon::Attention,
                format!("The folder is not available: {why}"),
                &[SignIn, SignOut],
                Some("The Proton Drive folder is not available. The log says why."),
            ),
            Standing::Up(up) if up.session_expired => (
                Icon::SignIn,
                "Proton ended the session. Sign in again".into(),
                &[OpenFolder, SignIn, SignOut],
                Some("Proton ended the session. Changes wait here until you sign in again."),
            ),
            Standing::Up(up) => {
                let actions: &[Action] = match (up.failing > 0, up.paused) {
                    (true, true) => &[OpenFolder, ShowFailing, Activity, Trash, Resume, SignOut],
                    (true, false) => &[OpenFolder, ShowFailing, Activity, Trash, Pause, SignOut],
                    (false, true) => &[OpenFolder, Activity, Trash, Resume, SignOut],
                    (false, false) => &[OpenFolder, Activity, Trash, Pause, SignOut],
                };
                let waiting = match up.waiting {
                    0 => String::new(),
                    n => format!(", {} waiting", changes(n)),
                };
                let (icon, text) = if up.failing > 0 {
                    let keep = if up.failing == 1 { "keeps" } else { "keep" };
                    let text = format!("{} {keep} failing", changes(up.failing));
                    (Icon::Attention, text)
                } else if up.paused {
                    (Icon::Paused, format!("Paused{waiting}"))
                } else if !up.online {
                    (Icon::Offline, format!("Offline{waiting}"))
                } else if up.waiting > 0 {
                    (Icon::Syncing, format!("Uploading {}", changes(up.waiting)))
                } else {
                    (Icon::Synced, "Up to date".into())
                };
                let notice = (up.failing > 0)
                    .then_some("A change keeps failing. Click the icon to see which.");
                (icon, text, actions, notice)
            }
        };
        let mut menu = vec![Item::Line(text.clone())];
        if let Standing::Up(up) = standing {
            menu.push(Item::Line(up.username.clone()));
        }
        menu.push(Item::Separator);
        menu.extend(actions.iter().map(|&a| Item::Do(a, a.text().into())));
        if !actions.is_empty() {
            menu.push(Item::Separator);
        }
        if let Some(version) = newer {
            menu.push(Item::Do(Update, format!("&Get version {version}")));
        }
        let last = [Settings, OpenLog, Help, Quit];
        menu.extend(last.map(|a| Item::Do(a, a.text().into())));
        let version = concat!("Version ", env!("CARGO_PKG_VERSION"));
        menu.insert(menu.len() - 1, Item::Line(version.into()));
        let click = match standing {
            Standing::Up(up) if up.session_expired => Some(SignIn),
            Standing::Up(up) if up.failing > 0 => Some(ShowFailing),
            _ => actions.first().copied(),
        };
        Look {
            icon,
            text,
            menu,
            click,
            notice,
        }
    }

    /// The tooltip, which Windows cuts at 127 UTF-16 units.
    pub fn tip(&self) -> String {
        cut(&format!("Proton Drive: {}", self.text), 127)
    }
}

/// `text` in at most `max` UTF-16 units, ending in an ellipsis when it was
/// longer. Never cuts a character in half.
pub fn cut(text: &str, max: usize) -> String {
    if text.encode_utf16().count() <= max {
        return text.to_owned();
    }
    let mut left = max - 1;
    let mut out: String = text
        .chars()
        .take_while(|c| {
            let fits = c.len_utf16() <= left;
            left = left.saturating_sub(c.len_utf16());
            fits
        })
        .collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(change: impl FnOnce(&mut Summary)) -> Look {
        let mut summary = Summary {
            username: "tester".into(),
            online: true,
            ..Summary::default()
        };
        change(&mut summary);
        Look::of(&Standing::Up(summary), None)
    }

    fn does(look: &Look, action: Action) -> bool {
        look.menu
            .iter()
            .any(|item| matches!(item, Item::Do(a, _) if *a == action))
    }

    #[test]
    fn the_icon_says_the_worst_that_is_true() {
        assert_eq!(up(|_| {}).icon, Icon::Synced);
        assert_eq!(up(|s| s.waiting = 2).icon, Icon::Syncing);
        let offline = up(|s| (s.online, s.waiting) = (false, 1));
        assert_eq!(offline.icon, Icon::Offline);
        assert_eq!(offline.text, "Offline, 1 change waiting");
        assert_eq!(
            up(|s| (s.online, s.paused) = (false, true)).icon,
            Icon::Paused
        );
        let failing = up(|s| (s.paused, s.failing) = (true, 1));
        assert_eq!(failing.icon, Icon::Attention);
        assert_eq!(failing.text, "1 change keeps failing");
        assert_eq!(failing.click, Some(Action::ShowFailing));
        let ended = up(|s| (s.failing, s.session_expired) = (1, true));
        assert_eq!(ended.icon, Icon::SignIn);
        assert_eq!(ended.click, Some(Action::SignIn));
    }

    #[test]
    fn the_menu_offers_what_applies() {
        let running = up(|_| {});
        assert!(does(&running, Action::Pause) && !does(&running, Action::Resume));
        assert!(does(&running, Action::Trash));
        assert!(!does(&running, Action::SignIn));
        let paused = up(|s| s.paused = true);
        assert!(does(&paused, Action::Resume) && !does(&paused, Action::Pause));
        let out = Look::of(&Standing::SignedOut, None);
        assert!(does(&out, Action::SignIn) && !does(&out, Action::OpenFolder));
        assert!(!does(&out, Action::Trash));
        assert_eq!(out.click, Some(Action::SignIn));
        assert!(does(
            &Look::of(&Standing::OtherAccount, None),
            Action::TakeOver
        ));
        for standing in [Standing::Starting, Standing::Failed("x".into())] {
            assert!(does(&Look::of(&standing, None), Action::Quit));
        }
    }

    #[test]
    fn a_newer_release_is_in_every_menu() {
        for standing in [Standing::SignedOut, Standing::Up(Summary::default())] {
            assert!(!does(&Look::of(&standing, None), Action::Update));
            let look = Look::of(&standing, Some("1.2.3"));
            let item = Item::Do(Action::Update, "&Get version 1.2.3".into());
            assert!(look.menu.contains(&item), "{:?}", look.menu);
        }
    }

    #[test]
    fn a_long_tooltip_is_cut_between_characters() {
        let look = Look::of(&Standing::Failed("🗂".repeat(200)), None);
        let tip = look.tip();
        assert!(tip.encode_utf16().count() <= 127);
        assert!(tip.ends_with('…'));
        assert_eq!(cut("short", 127), "short");
        assert_eq!(cut("abcdef", 4), "abc…");
    }
}
