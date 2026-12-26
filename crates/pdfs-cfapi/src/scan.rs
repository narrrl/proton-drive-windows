//! What the disk and the tree disagree on, and which side is right.
//!
//! The watch only hears of changes while the host runs. What the user edited,
//! made or renamed before it started, or while change records were lost, is
//! found by comparing every folder Windows has listed with the tree. [`plan`]
//! decides from the two what to do. It knows nothing of Windows, so its tests
//! run on every platform; `watch` reads the disk for it and takes its steps.
//!
//! Nothing is ever deleted on Drive because it is missing on disk: a sync root
//! that was moved away or emptied would take the whole Drive with it. What is
//! missing is put back as an online-only placeholder.

use std::collections::{HashMap, HashSet, VecDeque};

use pdfs_store::db::Db;
use pdfs_vfs::names::Platform;
use proton_drive_rs::proton_sdk::ids::NodeUid;
use tracing::warn;

use crate::identity::Identity;
use crate::provider::{Placeholder, Shown};
use crate::remote::Change;

/// What an item in the sync root is.
#[derive(Clone, Debug)]
pub enum State {
    /// Not a placeholder: made here, or written anew.
    New,
    /// A placeholder of ours. Its uid is the one the tree knows.
    Held { id: Identity, in_sync: bool },
    /// A placeholder this provider did not write.
    Foreign,
}

/// An item found on disk.
#[derive(Clone, Debug)]
pub struct Seen {
    /// Its names from the root down.
    pub path: Vec<String>,
    /// The folder it is in.
    pub folder: NodeUid,
    pub is_dir: bool,
    pub state: State,
}

/// What the disk holds.
#[derive(Clone, Debug, Default)]
pub struct Look {
    /// Outermost first.
    pub seen: Vec<Seen>,
    /// The folders that were read to the end, and where they are. Only of
    /// these is it known what is missing.
    pub read: HashMap<NodeUid, Vec<String>>,
    /// Placeholders inside new folders. They are told to Drive with the folder
    /// that holds them.
    pub in_new_folders: HashSet<NodeUid>,
}

/// Set in the store while changes from Drive are shown on disk.
const SHOWING_KEY: &str = "windows_showing_changes";

/// Record that the disk may be behind the tree, or that it no longer is.
pub fn set_showing(db: &Db, showing: bool) -> Result<(), pdfs_core::error::Error> {
    db.set_state_str(SHOWING_KEY, if showing { "1" } else { "" })
}

/// What the store says about the disk, for the first scan of a start.
pub fn behind(db: &Db) -> Behind {
    match db.state_str(SHOWING_KEY) {
        Ok(Some(value)) if !value.is_empty() => Behind::Disk,
        Ok(_) => Behind::Nothing,
        Err(error) => {
            warn!(%error, "whether the disk is behind could not be read");
            Behind::Disk
        }
    }
}

/// Which side an item in sync that is not where the tree has it follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Behind {
    /// The tree: every change from Drive had reached the disk, so what
    /// differs was done here.
    Nothing,
    /// The disk: the host ended between taking changes from Drive into the
    /// tree and showing them.
    Disk,
    /// The disk, by an unknown stretch: the tree was read from Drive anew.
    /// What it does not have may never have been in it, and stays.
    DiskUnknown,
}

/// One thing to do, in order.
#[derive(Clone, Debug)]
pub enum Step {
    /// Settle the item at this path as a change the watch reported.
    Settle(Vec<String>),
    /// Tell Drive that the item `id` is called `name` in `folder` now.
    Rename {
        id: Identity,
        folder: NodeUid,
        name: String,
    },
    /// Bring the disk in line with the tree.
    Show(Change),
}

impl Look {
    /// Whether something was seen at `path`.
    fn has(&self, path: &[String]) -> bool {
        let same = |a: &String, b: &String| a.to_lowercase() == b.to_lowercase();
        self.seen.iter().any(|seen| {
            seen.path.len() == path.len() && seen.path.iter().zip(path).all(|(a, b)| same(a, b))
        })
    }
}

/// Whether two names on disk are of one name on Drive.
fn same_on_drive(a: &str, b: &str) -> bool {
    Platform::Windows.decode(a) == Platform::Windows.decode(b)
}

struct Place<'a> {
    folder: &'a Shown,
    item: &'a Placeholder,
}

/// A rename to tell Drive of, and the name the item goes by there until then.
struct Renamed {
    id: Identity,
    from: (NodeUid, String),
    to: (NodeUid, String),
    name: String,
}

fn slot(folder: &NodeUid, name: &str) -> (NodeUid, String) {
    (folder.clone(), name.to_lowercase())
}

/// What to do about the difference between `shown`, what the tree has in the
/// folders Windows listed, and `look`, what is there.
///
/// Moving an item on disk changes the path of everything in it, so such moves
/// come alone: take them, look again and plan again.
pub fn plan(shown: &[Shown], look: &Look, behind: Behind) -> Vec<Step> {
    let mut places: HashMap<&NodeUid, Place> = HashMap::new();
    for folder in shown {
        for (uid, item) in &folder.items {
            places.insert(uid, Place { folder, item });
        }
    }
    let on_disk: HashSet<&NodeUid> = look
        .seen
        .iter()
        .filter_map(|seen| match &seen.state {
            State::Held { id, .. } => Some(&id.uid),
            _ => None,
        })
        .chain(&look.in_new_folders)
        .collect();

    let mut moves = Vec::new();
    let mut renames = VecDeque::new();
    let mut steps = Vec::new();
    for seen in &look.seen {
        let State::Held { id, in_sync } = &seen.state else {
            if matches!(seen.state, State::New) {
                steps.push(Step::Settle(seen.path.clone()));
            }
            continue;
        };
        let Some(name) = seen.path.last() else {
            continue;
        };
        let Some(place) = places.get(&id.uid) else {
            if *in_sync && behind == Behind::Disk {
                moves.push(Step::Show(Change::Remove {
                    uid: id.uid.clone(),
                    path: seen.path.clone(),
                }));
            }
            continue;
        };
        if place.folder.uid != seen.folder || place.item.name != *name {
            if place.folder.uid == seen.folder && same_on_drive(name, &place.item.name) {
                // Shown under a stand-in name while another item had its own:
                // the user renamed nothing.
                let mut to = seen.path.clone();
                to.pop();
                to.push(place.item.name.clone());
                if !look.has(&to) {
                    moves.push(Step::Show(Change::Move {
                        uid: id.uid.clone(),
                        from: seen.path.clone(),
                        to,
                    }));
                }
            } else if *in_sync && behind != Behind::Nothing {
                if let Some(folder) = look.read.get(&place.folder.uid) {
                    let mut to = folder.clone();
                    to.push(place.item.name.clone());
                    moves.push(Step::Show(Change::Move {
                        uid: id.uid.clone(),
                        from: seen.path.clone(),
                        to,
                    }));
                }
                continue;
            } else {
                renames.push_back(Renamed {
                    id: id.clone(),
                    from: slot(&place.folder.uid, &place.item.name),
                    to: slot(&seen.folder, name),
                    name: name.clone(),
                });
            }
        }
        if seen.is_dir {
            continue;
        }
        if !in_sync {
            steps.push(Step::Settle(seen.path.clone()));
        } else if behind != Behind::Nothing && place.item.identity.revision != id.revision {
            steps.push(Step::Show(Change::Refresh {
                path: seen.path.clone(),
                identity: place.item.identity.clone(),
                is_dir: false,
                dehydrate: true,
            }));
        }
    }
    if !moves.is_empty() {
        return moves;
    }

    let mut ordered = in_order(renames);
    ordered.append(&mut steps);
    ordered.extend(missing(shown, look, &on_disk));
    ordered
}

/// `steps` without the renames, if one of them is of an item in
/// `being_renamed`: for that one the disk is behind the tree, not ahead, and
/// the others may count on it. Returns whether the renames stayed.
pub fn hold_renames(steps: &mut Vec<Step>, being_renamed: &HashSet<NodeUid>) -> bool {
    let early = steps
        .iter()
        .any(|step| matches!(step, Step::Rename { id, .. } if being_renamed.contains(&id.uid)));
    if early {
        steps.retain(|step| !matches!(step, Step::Rename { .. }));
    }
    !early
}

/// Renames in an order in which none takes a name another still has to give
/// up. Two items that swapped names go through a name of their own.
fn in_order(mut renames: VecDeque<Renamed>) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut waited = 0;
    while let Some(mut next) = renames.pop_front() {
        if renames.iter().any(|other| other.from == next.to) {
            waited += 1;
            if waited > renames.len() {
                let aside = format!("{} (renaming {})", next.name, steps.len());
                steps.push(Step::Rename {
                    id: next.id.clone(),
                    folder: next.from.0.clone(),
                    name: aside.clone(),
                });
                next.from = slot(&next.from.0, &aside);
                waited = 0;
            }
            renames.push_back(next);
            continue;
        }
        waited = 0;
        steps.push(Step::Rename {
            id: next.id,
            folder: next.to.0,
            name: next.name,
        });
    }
    steps
}

/// What the tree has and the disk does not, put back.
fn missing(shown: &[Shown], look: &Look, on_disk: &HashSet<&NodeUid>) -> Vec<Step> {
    let taken: HashSet<(NodeUid, String)> = look
        .seen
        .iter()
        .filter_map(|seen| Some(slot(&seen.folder, seen.path.last()?)))
        .collect();
    let mut steps = Vec::new();
    for folder in shown {
        let Some(path) = look.read.get(&folder.uid) else {
            continue;
        };
        let mut gone: Vec<&Placeholder> = folder
            .items
            .iter()
            .filter(|(uid, item)| {
                !on_disk.contains(uid) && !taken.contains(&slot(&folder.uid, &item.name))
            })
            .map(|(_, item)| item)
            .collect();
        gone.sort_by(|a, b| a.name.cmp(&b.name));
        steps.extend(gone.into_iter().map(|item| {
            Step::Show(Change::Create {
                folder: path.clone(),
                item: item.clone(),
            })
        }));
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::Local;
    use crate::test_support::Fixture;

    /// The fake Drive's root and `docs`, listed, and a disk that shows them.
    struct Both {
        shown: Vec<Shown>,
        look: Look,
        _f: Fixture,
    }

    /// A disk that shows just what the tree has.
    fn as_shown(shown: &[Shown]) -> Look {
        let mut look = Look::default();
        for folder in shown {
            look.read.insert(folder.uid.clone(), folder.path.clone());
            for item in folder.items.values() {
                let mut path = folder.path.clone();
                path.push(item.name.clone());
                look.seen.push(Seen {
                    path,
                    folder: folder.uid.clone(),
                    is_dir: item.is_dir,
                    state: State::Held {
                        id: item.identity.clone(),
                        in_sync: true,
                    },
                });
            }
        }
        look
    }

    fn both() -> Both {
        let f = Fixture::new();
        let root = f.provider.root().clone();
        let top = f.provider.placeholders(&root).unwrap().items;
        let docs = top.iter().find(|p| p.name == "docs").unwrap();
        f.provider.placeholders(&docs.identity.uid).unwrap();
        let shown = f.provider.shown();
        let look = as_shown(&shown);
        Both { shown, look, _f: f }
    }

    impl Both {
        fn at(&mut self, path: &str) -> &mut Seen {
            self.look
                .seen
                .iter_mut()
                .find(|seen| seen.path.join("/") == path)
                .unwrap()
        }

        fn folder(&self, path: &str) -> NodeUid {
            let folder = self.shown.iter().find(|f| f.path.join("/") == path);
            folder.unwrap().uid.clone()
        }

        fn rename(&mut self, from: &str, to: &str, in_sync: bool) {
            let (folder, _) = to.rsplit_once('/').unwrap_or(("", to));
            let folder = self.folder(folder);
            let seen = self.at(from);
            seen.path = to.split('/').map(str::to_owned).collect();
            seen.folder = folder;
            if let State::Held { in_sync: state, .. } = &mut seen.state {
                *state = in_sync;
            }
        }

        fn edit(&mut self, path: &str) {
            if let State::Held { in_sync, .. } = &mut self.at(path).state {
                *in_sync = false;
            }
        }

        fn forget(&mut self, path: &str) {
            self.look.seen.retain(|seen| seen.path.join("/") != path);
        }

        fn plan(&self, behind: Behind) -> Vec<String> {
            let names: HashMap<NodeUid, String> = self
                .shown
                .iter()
                .flat_map(|f| f.items.iter())
                .map(|(uid, item)| (uid.clone(), item.name.clone()))
                .collect();
            plan(&self.shown, &self.look, behind)
                .into_iter()
                .map(|step| match step {
                    Step::Settle(path) => format!("settle {}", path.join("/")),
                    Step::Rename { id, folder, name } => format!(
                        "rename {} to {}/{name}",
                        names[&id.uid],
                        names.get(&folder).map_or("", String::as_str)
                    ),
                    Step::Show(Change::Create { folder, item }) => {
                        format!("create {}/{}", folder.join("/"), item.name)
                    }
                    Step::Show(Change::Move { from, to, .. }) => {
                        format!("move {} to {}", from.join("/"), to.join("/"))
                    }
                    Step::Show(Change::Remove { path, .. }) => format!("remove {}", path.join("/")),
                    Step::Show(Change::Refresh { path, .. }) => {
                        format!("refresh {}", path.join("/"))
                    }
                })
                .collect()
        }
    }

    #[test]
    fn a_disk_like_the_tree_needs_nothing() {
        let b = both();
        for behind in [Behind::Nothing, Behind::Disk, Behind::DiskUnknown] {
            assert!(b.plan(behind).is_empty());
        }
    }

    #[test]
    fn an_edit_and_a_new_file_are_settled() {
        let mut b = both();
        b.edit("docs/b.txt");
        let folder = b.folder("");
        b.look.seen.push(Seen {
            path: vec!["new.txt".into()],
            folder,
            is_dir: false,
            state: State::New,
        });
        assert_eq!(
            b.plan(Behind::Nothing),
            ["settle docs/b.txt", "settle new.txt"]
        );
    }

    #[test]
    fn what_is_missing_is_put_back_and_never_deleted_on_drive() {
        let mut b = both();
        b.forget("a.txt");
        b.forget("docs/b.txt");
        assert_eq!(
            b.plan(Behind::Nothing),
            ["create /a.txt", "create docs/b.txt"]
        );
        // A folder that could not be read says nothing about what it holds.
        let docs = b.folder("docs");
        b.look.read.remove(&docs);
        assert_eq!(b.plan(Behind::Nothing), ["create /a.txt"]);
    }

    #[test]
    fn a_file_written_anew_takes_the_place_of_the_missing_one() {
        let mut b = both();
        b.at("a.txt").state = State::New;
        assert_eq!(b.plan(Behind::Nothing), ["settle a.txt"]);
    }

    /// Two items had one name, and one was shown with a tag. Once it has the
    /// name to itself it is shown under it, and Drive is told of no rename.
    #[test]
    fn a_name_for_the_time_of_a_clash_is_taken_back() {
        for behind in [Behind::Nothing, Behind::Disk] {
            let mut b = both();
            b.rename("a.txt", "a‛~07f3e6d9.txt", true);
            assert_eq!(b.plan(behind), ["move a‛~07f3e6d9.txt to a.txt"]);
        }
        let mut b = both();
        b.rename("a.txt", "a‛~07f3e6d9.txt", true);
        let folder = b.folder("");
        b.look.seen.push(Seen {
            path: vec!["A.txt".into()],
            folder,
            is_dir: false,
            state: State::New,
        });
        assert_eq!(b.plan(Behind::Nothing), ["settle A.txt"]);
    }

    #[test]
    fn a_rename_and_a_move_here_are_told_to_drive() {
        let mut b = both();
        b.rename("a.txt", "docs/z.txt", false);
        assert_eq!(
            b.plan(Behind::Nothing),
            ["rename a.txt to docs/z.txt", "settle docs/z.txt"]
        );
    }

    /// Windows announces a rename before it does it, so the tree has the new
    /// name while the disk still shows the old one.
    #[test]
    fn a_rename_windows_has_yet_to_do_is_not_taken_back() {
        let f = Fixture::new();
        let local = Local::new(f.provider.parts().clone(), f.drive_host());
        let top = f.provider.root_identity();
        let items = f.provider.placeholders(&top.uid).unwrap().items;
        let docs = &items.iter().find(|p| p.name == "docs").unwrap().identity;
        let look = as_shown(&f.provider.shown());

        local.scanning(true);
        local.rename(docs, &top, "papers").unwrap();
        let planned = || plan(&f.provider.shown(), &look, Behind::Nothing);
        let mut steps = planned();
        assert!(matches!(&steps[..], [Step::Rename { name, .. }] if name == "docs"));
        assert!(!hold_renames(&mut steps, &local.being_renamed()));
        assert!(steps.is_empty(), "{steps:?}");

        // Windows never did it: a later scan goes by the disk.
        let mut steps = planned();
        assert!(hold_renames(&mut steps, &HashSet::new()));
        assert_eq!(steps.len(), 1);
    }

    #[test]
    fn a_move_from_drive_that_was_not_shown_is_not_undone() {
        let mut b = both();
        b.rename("a.txt", "old.txt", true);
        assert_eq!(b.plan(Behind::Disk), ["move old.txt to a.txt"]);
        // With nothing outstanding the same difference was made here.
        assert_eq!(b.plan(Behind::Nothing), ["rename a.txt to /old.txt"]);
        // An edit made here since keeps its file out of the way of both.
        b.edit("old.txt");
        assert_eq!(
            b.plan(Behind::Disk),
            ["rename a.txt to /old.txt", "settle old.txt"]
        );
    }

    #[test]
    fn swapped_names_do_not_replace_each_other() {
        let mut b = both();
        b.rename("a.txt", "swap", false);
        b.rename("big.bin", "a.txt", false);
        b.rename("swap", "big.bin", false);
        let steps = b.plan(Behind::Nothing);
        assert_eq!(steps.len(), 5, "{steps:?}");
        assert!(steps[0].contains("(renaming 0)"), "{steps:?}");
        // By the time a name is taken its holder has given it up.
        let mut named = HashMap::from([("a.txt", "a.txt"), ("big.bin", "big.bin")]);
        for step in steps.iter().take(3) {
            let (item, to) = step
                .strip_prefix("rename ")
                .and_then(|s| s.split_once(" to /"))
                .unwrap();
            assert!(!named.values().any(|name| *name == to), "{steps:?}");
            named.insert(item, to);
        }
        assert_eq!(named["a.txt"], "big.bin");
        assert_eq!(named["big.bin"], "a.txt");
    }

    #[test]
    fn an_item_the_tree_does_not_know_goes_only_when_drive_removed_it() {
        let mut b = both();
        let known = b.shown[0]
            .items
            .iter()
            .find(|(_, item)| item.name == "a.txt")
            .map(|(uid, _)| uid.clone())
            .unwrap();
        b.shown[0].items.remove(&known);
        assert!(b.plan(Behind::Nothing).is_empty());
        assert!(b.plan(Behind::DiskUnknown).is_empty());
        assert_eq!(b.plan(Behind::Disk), ["remove a.txt"]);
        b.edit("a.txt");
        assert!(b.plan(Behind::Disk).is_empty(), "a local edit stays");
    }
}
