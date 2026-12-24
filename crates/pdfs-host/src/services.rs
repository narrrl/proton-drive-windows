//! The control requests answered by the services this client shares with the
//! Linux one: the trash, the versions of a file, sharing, search and the
//! activity log.
//!
//! Nothing here depends on Windows, so it is tested on any system. Only
//! [`NodeAt`], which finds the Drive node of a path in the folder, does.

use std::path::Path;
use std::sync::Arc;

use pdfs_core::control::{ErrorKind, Request, Response};
use pdfs_core::{CoreError, CoreResult};
use pdfs_drive::parse_uid;
use pdfs_store::cache::ContentCache;
use pdfs_store::db::Db;
use pdfs_vfs::ids::{is_local_uid, is_virtual_uid};
use pdfs_vfs::search::Search;
use pdfs_vfs::sharing::Sharing;
use pdfs_vfs::standalone::DriveHost;
use proton_drive_rs::proton_sdk::ids::NodeUid;

/// The Drive node of a path, absolute or below the folder.
pub type NodeAt = Box<dyn Fn(&str) -> CoreResult<NodeUid> + Send + Sync>;

/// How many rows a search or the activity log returns at most.
const MAX_HITS: usize = 1000;

pub struct Services {
    host: DriveHost,
    db: Arc<Db>,
    search: Search,
    /// `None` over a Drive that is not Proton's, in tests.
    sharing: Option<Sharing>,
    node_at: NodeAt,
}

impl Services {
    pub fn new(
        host: DriveHost,
        db: Arc<Db>,
        cache: Arc<ContentCache>,
        sharing: Option<Sharing>,
        node_at: NodeAt,
    ) -> Self {
        // No synced folders and no index of other files here: a hit is always
        // in the one folder.
        let search = Search::new(db.clone(), cache, Arc::new(|_| false), Arc::default());
        Services {
            host,
            db,
            search,
            sharing,
            node_at,
        }
    }

    pub fn answer(&self, request: Request) -> Response {
        self.answered(request).unwrap_or_else(Response::error)
    }

    /// The node of `path`, once Drive has it.
    fn at(&self, path: &str) -> CoreResult<NodeUid> {
        let uid = (self.node_at)(path)?;
        if is_local_uid(&uid) {
            return Err(CoreError::invalid(format!(
                "{path} has not been uploaded yet"
            )));
        }
        Ok(uid)
    }

    /// A node named by its uid, which this account's My files must hold.
    fn known(&self, raw: &str) -> CoreResult<NodeUid> {
        let uid = parse_uid(raw)
            .filter(|uid| !is_local_uid(uid) && !is_virtual_uid(uid))
            .ok_or_else(|| CoreError::invalid(format!("invalid uid: {raw}")))?;
        if self.db.node_by_uid(raw).map_err(CoreError::from)?.is_some() {
            return Ok(uid);
        }
        Err(CoreError::not_found(format!(
            "no such item in My files: {raw}"
        )))
    }

    /// The same for a node to share: also one Drive says this account shares,
    /// which may never have been listed here.
    fn shareable(&self, raw: &str) -> CoreResult<NodeUid> {
        self.known(raw).or_else(|error| match parse_uid(raw) {
            Some(uid) if error.kind == ErrorKind::NotFound => {
                if self.sharing()?.shared_by_me(&uid)? {
                    Ok(uid)
                } else {
                    Err(error)
                }
            }
            _ => Err(error),
        })
    }

    fn sharing(&self) -> CoreResult<&Sharing> {
        self.sharing
            .as_ref()
            .ok_or_else(|| CoreError::internal("sharing needs a Proton session".to_owned()))
    }

    fn answered(&self, request: Request) -> CoreResult<Response> {
        use Request as R;
        match request {
            R::ListTrash
            | R::ListTrashedFolder { .. }
            | R::Restore { .. }
            | R::DeleteForever { .. }
            | R::EmptyTrash => self.trash(request),
            R::ListActivity { limit } => Ok(Response::Activity {
                items: self
                    .db
                    .activity_list(limit.min(MAX_HITS))
                    .map_err(CoreError::from)?,
            }),
            R::ListRevisions { path } => self.versions(self.at(&path)?),
            R::ListRevisionsByUid { uid } => self.versions(self.known(&uid)?),
            R::RestoreRevision { path, revision_id } => {
                self.restore_version(self.at(&path)?, &path, &revision_id)
            }
            R::RestoreRevisionByUid { uid, revision_id } => {
                self.restore_version(self.known(&uid)?, &uid, &revision_id)
            }
            R::DeleteRevision { path, revision_id } => {
                self.delete_version(self.at(&path)?, &path, &revision_id)
            }
            R::DeleteRevisionByUid { uid, revision_id } => {
                self.delete_version(self.known(&uid)?, &uid, &revision_id)
            }
            R::SaveRevisionAs {
                path,
                revision_id,
                dest,
            } => self.save_version(self.at(&path)?, &path, &revision_id, &dest),
            R::SaveRevisionAsByUid {
                uid,
                revision_id,
                dest,
            } => self.save_version(self.known(&uid)?, &uid, &revision_id, &dest),
            R::Search {
                query,
                limit,
                scope,
            } => Ok(Response::SearchResults {
                hits: self
                    .search
                    .search(&query, limit.min(MAX_HITS), scope.as_deref())?,
            }),
            R::SearchV2 {
                query,
                limit,
                filters,
            } => {
                let (drive_hits, local_hits) =
                    self.search
                        .search_v2(&query, limit.min(MAX_HITS), &filters)?;
                Ok(Response::SearchResultsV2 {
                    drive_hits,
                    local_hits,
                    local_indexing: false,
                })
            }
            other => self.shares(other),
        }
    }

    fn trash(&self, request: Request) -> CoreResult<Response> {
        let trash = self.host.trash();
        Ok(match request {
            Request::ListTrash => Response::Entries {
                entries: trash.list_trash()?,
            },
            Request::ListTrashedFolder { uid } => Response::Entries {
                entries: trash.list_trashed_folder(&uid)?,
            },
            Request::Restore { uids } => done(format!("restored {}", items(trash.restore(&uids)?))),
            Request::DeleteForever { uids } => done(format!(
                "permanently deleted {}",
                items(trash.delete_forever(&uids)?)
            )),
            // Everything went, but only what was listed before is counted.
            Request::EmptyTrash => done(match trash.empty_trash()? {
                0 => "emptied the trash".to_owned(),
                count => format!("emptied the trash, with {} listed here", items(count)),
            }),
            other => return Err(not_served(&other)),
        })
    }

    fn versions(&self, uid: NodeUid) -> CoreResult<Response> {
        let items = self.host.revisions().list(&uid)?;
        Ok(Response::Revisions { items })
    }

    fn restore_version(&self, uid: NodeUid, label: &str, id: &str) -> CoreResult<Response> {
        self.host.revisions().restore(&uid, id, name_of(label))?;
        Ok(done(format!("restoring version {id} of {label}")))
    }

    fn delete_version(&self, uid: NodeUid, label: &str, id: &str) -> CoreResult<Response> {
        self.host.revisions().delete(&uid, id, name_of(label))?;
        Ok(done(format!("deleted version {id} of {label}")))
    }

    fn save_version(
        &self,
        uid: NodeUid,
        label: &str,
        id: &str,
        dest: &str,
    ) -> CoreResult<Response> {
        let versions = self.host.revisions();
        let written = versions.save_as(&uid, id, name_of(label), Path::new(dest))?;
        Ok(done(format!("wrote {written} bytes to {dest}")))
    }

    fn shares(&self, request: Request) -> CoreResult<Response> {
        use Request as R;
        // Each request names its item by a path or by a uid.
        let share = |uid: CoreResult<NodeUid>, emails: &[String], role: &str, note: Option<_>| {
            let note: Option<String> = note;
            let (proton, other) =
                self.sharing()?
                    .share_node(&uid?, emails, role, note.as_deref())?;
            Ok(done(format!(
                "invited {proton} Proton and {other} external user(s)"
            )))
        };
        let members = |uid: CoreResult<NodeUid>| {
            let (entries, link) = self.sharing()?.list_share(&uid?)?;
            Ok(Response::Share { entries, link })
        };
        let stop = |uid: CoreResult<NodeUid>| {
            let outcome = self.sharing()?.stop_sharing(&uid?)?;
            outcome
                .into_result()
                .map(done)
                // What is still shared.
                .map_err(CoreError::remote)
        };
        match request {
            R::ShareNode {
                path,
                emails,
                role,
                message,
            } => share(self.at(&path), &emails, &role, message),
            R::ShareNodeByUid {
                uid,
                emails,
                role,
                message,
            } => share(self.shareable(&uid), &emails, &role, message),
            R::ListShare { path } => members(self.at(&path)),
            R::ListShareByUid { uid } => members(self.shareable(&uid)),
            R::StopSharing { path } => stop(self.at(&path)),
            R::StopSharingByUid { uid } => stop(self.shareable(&uid)),
            R::UpdateShareRole {
                path,
                id,
                kind,
                role,
            } => {
                self.sharing()?
                    .update_share_role(&self.at(&path)?, &id, kind, &role)?;
                Ok(done(format!("role updated to {role}")))
            }
            R::UpdateShareRoleByUid {
                uid,
                id,
                kind,
                role,
            } => {
                self.sharing()?
                    .update_share_role(&self.shareable(&uid)?, &id, kind, &role)?;
                Ok(done(format!("role updated to {role}")))
            }
            R::RemoveShareEntry { path, id, kind } => {
                self.sharing()?
                    .remove_share_entry(&self.at(&path)?, &id, kind)?;
                Ok(done("removed"))
            }
            R::RemoveShareEntryByUid { uid, id, kind } => {
                self.sharing()?
                    .remove_share_entry(&self.shareable(&uid)?, &id, kind)?;
                Ok(done("removed"))
            }
            R::CreatePublicLink {
                path,
                role,
                password,
                expires,
            } => Ok(Response::PublicLink {
                link: self.sharing()?.create_public_link(
                    &self.at(&path)?,
                    &role,
                    password.as_deref(),
                    expires,
                )?,
            }),
            R::CreatePublicLinkByUid {
                uid,
                role,
                password,
                expires,
            } => Ok(Response::PublicLink {
                link: self.sharing()?.create_public_link(
                    &self.shareable(&uid)?,
                    &role,
                    password.as_deref(),
                    expires,
                )?,
            }),
            R::UpdatePublicLink {
                path,
                id,
                role,
                password,
                expires,
            } => Ok(Response::PublicLink {
                link: self.sharing()?.update_public_link(
                    &self.at(&path)?,
                    &id,
                    role.as_deref(),
                    password,
                    expires,
                )?,
            }),
            R::UpdatePublicLinkByUid {
                uid,
                id,
                role,
                password,
                expires,
            } => Ok(Response::PublicLink {
                link: self.sharing()?.update_public_link(
                    &self.shareable(&uid)?,
                    &id,
                    role.as_deref(),
                    password,
                    expires,
                )?,
            }),
            R::RemovePublicLink { path, id } => {
                self.sharing()?.remove_public_link(&self.at(&path)?, &id)?;
                Ok(done("public link removed"))
            }
            R::RemovePublicLinkByUid { uid, id } => {
                self.sharing()?
                    .remove_public_link(&self.shareable(&uid)?, &id)?;
                Ok(done("public link removed"))
            }
            other => self.with_others(other),
        }
    }

    /// What this account shares, and what others share with it.
    fn with_others(&self, request: Request) -> CoreResult<Response> {
        use Request as R;
        Ok(match request {
            R::ListSharedByMe => Response::SharedByMe {
                items: self.sharing()?.list_shared_by_me()?,
            },
            R::ListSharedWithMe => Response::Entries {
                entries: self.sharing()?.list_shared_with_me()?,
            },
            R::ListSharedFolder { uid } => Response::Entries {
                entries: self.sharing()?.list_shared_folder(&uid)?,
            },
            R::OpenSharedFile { uid } => Response::FilePath {
                path: self
                    .sharing()?
                    .open_shared_file(&uid)?
                    .display()
                    .to_string(),
            },
            R::LeaveShared { uid } => {
                self.sharing()?.leave_shared(&uid)?;
                done("left shared item")
            }
            R::ListInvitations => Response::Invitations {
                items: self.sharing()?.list_invitations()?,
            },
            R::AcceptInvitation { id } => {
                self.sharing()?.accept_invitation(&id)?;
                done("invitation accepted")
            }
            R::RejectInvitation { id } => {
                self.sharing()?.reject_invitation(&id)?;
                done("invitation rejected")
            }
            R::ListBookmarks => Response::Bookmarks {
                items: self.sharing()?.list_bookmarks()?,
            },
            R::CreateBookmark { url, password } => {
                self.sharing()?.create_bookmark(&url, password.as_deref())?;
                done("bookmark saved")
            }
            R::DeleteBookmark { token } => {
                self.sharing()?.delete_bookmark(&token)?;
                done("bookmark removed")
            }
            other => return Err(not_served(&other)),
        })
    }
}

/// The name of a request, without what it carries: a password of a public link
/// is not for the log.
pub fn request_name(request: &Request) -> String {
    match serde_json::to_value(request) {
        Ok(serde_json::Value::String(name)) => name,
        Ok(serde_json::Value::Object(map)) => map.keys().next().cloned().unwrap_or_default(),
        _ => "this request".to_owned(),
    }
}

fn not_served(request: &Request) -> CoreError {
    CoreError::invalid(format!(
        "the Windows host does not serve {} yet",
        request_name(request)
    ))
}

fn done(message: impl Into<String>) -> Response {
    Response::Ok {
        message: message.into(),
    }
}

fn items(count: usize) -> String {
    match count {
        1 => "1 item".to_owned(),
        n => format!("{n} items"),
    }
}

/// The last name of a path as a Windows user writes it.
fn name_of(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use pdfs_cfapi::test_support::Fixture;

    use super::*;

    /// The services over a fake Drive, whose top folder was listed. A path is the
    /// name of an item in it.
    fn services(f: &Fixture) -> Services {
        let parts = f.provider.parts();
        let root = f.provider.root().clone();
        // Lists the folder, as Explorer would have.
        f.provider.placeholders(&root).unwrap();
        let known = parts.clone();
        let node_at = move |path: &str| {
            let st = known.state();
            let found = st.entries.values().find(|entry| entry.node.name == path);
            found
                .map(|entry| entry.uid.clone())
                .ok_or_else(|| CoreError::not_found(format!("no {path}")))
        };
        Services::new(
            f.drive_host(),
            parts.db.clone(),
            parts.cache.clone(),
            None,
            Box::new(node_at),
        )
    }

    fn message(response: Response) -> String {
        match response {
            Response::Ok { message } => message,
            other => panic!("not done: {other:?}"),
        }
    }

    fn error_of(response: Response) -> String {
        match response {
            Response::Error { message, .. } => message,
            other => panic!("no error: {other:?}"),
        }
    }

    #[test]
    fn a_trashed_file_is_listed_restored_and_deleted() {
        let f = Fixture::new();
        let services = services(&f);
        f.drive.device().trash("a.txt");
        let Response::Entries { entries } = services.answer(Request::ListTrash) else {
            panic!("no trash");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "a.txt");
        let uids = vec![entries[0].uid.clone()];
        let restored = services.answer(Request::Restore { uids: uids.clone() });
        assert_eq!(message(restored), "restored 1 item");
        assert!(f.drive.tree().contains_key("a.txt"));

        f.drive.device().trash("a.txt");
        let deleted = services.answer(Request::DeleteForever { uids });
        assert_eq!(message(deleted), "permanently deleted 1 item");
        assert!(!f.drive.tree().contains_key("a.txt"));
    }

    #[test]
    fn emptying_a_trash_nobody_listed_does_not_say_that_nothing_went() {
        let f = Fixture::new();
        let services = services(&f);
        f.drive.device().trash("a.txt");
        let emptied = services.answer(Request::EmptyTrash);
        assert_eq!(message(emptied), "emptied the trash");
        let Response::Entries { entries } = services.answer(Request::ListTrash) else {
            panic!("no trash");
        };
        assert!(entries.is_empty());
    }

    #[test]
    fn the_versions_of_a_file_are_listed_saved_and_restored() {
        let f = Fixture::new();
        f.drive.device().write("a.txt", b"second");
        let services = services(&f);
        let path = || "a.txt".to_owned();
        let Response::Revisions { items } =
            services.answer(Request::ListRevisions { path: path() })
        else {
            panic!("no versions");
        };
        assert_eq!(items.len(), 2);
        let old = items.iter().find(|item| !item.is_active).unwrap();
        let dest = f.dir.0.join("old.txt");
        let saved = services.answer(Request::SaveRevisionAs {
            path: path(),
            revision_id: old.id.clone(),
            dest: dest.display().to_string(),
        });
        assert!(message(saved).starts_with("wrote 5 bytes"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"alpha");
        let restored = services.answer(Request::RestoreRevision {
            path: path(),
            revision_id: old.id.clone(),
        });
        assert!(message(restored).contains("of a.txt"));
    }

    #[test]
    fn a_search_finds_what_was_listed() {
        let f = Fixture::new();
        let services = services(&f);
        let found = services.answer(Request::Search {
            query: "big".into(),
            limit: 10,
            scope: None,
        });
        let Response::SearchResults { hits } = found else {
            panic!("no hits: {found:?}");
        };
        assert_eq!(hits.len(), 1);
        assert_eq!(
            (hits[0].name.as_str(), hits[0].path.as_str()),
            ("big.bin", "big.bin")
        );
    }

    #[test]
    fn what_was_done_is_in_the_activity_log() {
        let f = Fixture::new();
        f.drive.device().write("a.txt", b"second");
        let services = services(&f);
        let listed = |limit| match services.answer(Request::ListActivity { limit }) {
            Response::Activity { items } => items,
            other => panic!("no activity: {other:?}"),
        };
        assert!(listed(10).is_empty());
        let Response::Revisions { items } = services.answer(Request::ListRevisions {
            path: "a.txt".into(),
        }) else {
            panic!("no versions");
        };
        let old = items.iter().find(|item| !item.is_active).unwrap();
        message(services.answer(Request::RestoreRevision {
            path: "a.txt".into(),
            revision_id: old.id.clone(),
        }));
        let items = listed(10);
        assert_eq!((items.len(), items[0].target.as_str()), (1, "a.txt"));
        assert!(items[0].ok && listed(0).is_empty());
    }

    #[test]
    fn only_items_of_my_files_can_be_named_by_uid() {
        let f = Fixture::new();
        let services = services(&f);
        for uid in ["not a uid", "local~a", "other~node"] {
            let refused = services.answer(Request::ListRevisionsByUid { uid: uid.into() });
            assert!(error_of(refused).contains(uid));
        }
    }

    #[test]
    fn a_file_that_is_not_uploaded_yet_says_so() {
        let f = Fixture::new();
        let mut services = services(&f);
        services.node_at = Box::new(|_| Ok(parse_uid("local~a").unwrap()));
        let refused = services.answer(Request::ListRevisions { path: "new".into() });
        assert_eq!(error_of(refused), "new has not been uploaded yet");
    }

    #[test]
    fn a_request_nobody_serves_is_named_without_what_it_carries() {
        let f = Fixture::new();
        let refused = services(&f).answer(Request::ListDir {
            path: "secret".into(),
        });
        let text = error_of(refused);
        assert!(
            text.contains("ListDir") && !text.contains("secret"),
            "{text}"
        );
        let link = Request::CreatePublicLink {
            path: "a".into(),
            role: "viewer".into(),
            password: Some("hunter2".into()),
            expires: None,
        };
        assert_eq!(request_name(&link), "CreatePublicLink");
    }
}
