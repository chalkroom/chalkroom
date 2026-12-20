//! Shared folders. The sharer posts one card (`FileOffer.folder`) and answers each member's
//! `FolderList` with a `FolderPage` read from the folder at that moment; every listed file
//! gets an id and is then pulled like any offered file (`files.rs`). Listings are
//! direct-only, never logged and never relayed; a member browses one directory at a time.

use super::RoomSession;
use crate::folder::{Picked, Shared};
use crate::state::{FileTransferStatus, FolderView};
use leptos::prelude::*;
use protocol::folder::{join, page_len, path_segments, sort_entries, FolderEntry, FolderInfo};
use protocol::RoomBody;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

struct ListRequest {
    folder_id: String,
    path: String,
    from: u32,
}

#[derive(Default)]
pub(super) struct Folders {
    /// Folders this tab shares, by the id of their card.
    shared: RefCell<HashMap<String, Rc<Shared>>>,
    /// The folder each listed file belongs to (ours, and those we browsed).
    file_folder: RefCell<HashMap<String, String>>,
    /// Members whose listing is being read, and the request each sent meanwhile (only the
    /// newest is kept): one directory read at a time per member.
    lists: RefCell<HashMap<String, Option<ListRequest>>>,
    /// The folder being downloaded as a zip (`folder_zip.rs`), one at a time; and whether
    /// As a sharer: when each member last asked for a folder to be read again.
    refresh_asked: RefCell<HashMap<(String, String), f64>>,
    /// one is about to start (its save picker is open).
    pub(super) zip: RefCell<Option<super::folder_zip::ZipJob>>,
    pub(super) zip_starting: std::cell::Cell<bool>,
}

impl RoomSession {
    // ---- Sharer side ------------------------------------------------------------------

    /// Post a folder card to the room; members then browse it and pull files from us.
    /// Returns the card's id.
    pub fn share_folder(&self, picked: Picked, caption: Option<String>) -> Result<String, String> {
        let folder_id = uuid::Uuid::new_v4().to_string();
        let body = RoomBody::FileOffer {
            file_id: folder_id.clone(),
            name: picked.name,
            size: picked.size,
            mime_type: String::new(),
            caption,
            media: None,
            folder: Some(FolderInfo { files: picked.files, live: matches!(picked.source, crate::folder::Source::Live(_)) }),
            hash: None,
        };
        if !body.is_well_formed() {
            return Err("Not a folder name".into());
        }
        self.inner.folders.shared.borrow_mut().insert(folder_id.clone(), Rc::new(Shared::new(picked.source)));
        if self.publish(body).is_none() {
            self.inner.folders.shared.borrow_mut().remove(&folder_id);
            return Err("Failed to sign folder offer".into());
        }
        Ok(folder_id)
    }

    /// Stop sharing a folder of ours: its files can no longer be pulled, running uploads
    /// stop. `false`: `folder_id` is not a folder we share.
    pub(super) fn withdraw_folder(&self, folder_id: &str) -> bool {
        let Some(folder) = self.inner.folders.shared.borrow_mut().remove(folder_id) else {
            return false;
        };
        let ids = folder.file_ids();
        self.inner.folders.file_folder.borrow_mut().retain(|_, f| f != folder_id);
        self.stop_serving(&ids);
        self.publish(RoomBody::FileCancel { to: None, file_id: folder_id.to_string() });
        true
    }

    /// The sharer picked the folder again: the card now serves what was picked. Files
    /// listed before stop being served (their ids end with the old reading), so members
    /// list the folder again. `false`: `folder_id` is not a folder we share.
    pub fn refresh_folder(&self, folder_id: &str, picked: Picked) -> bool {
        let old = {
            let mut shared = self.inner.folders.shared.borrow_mut();
            let Some(slot) = shared.get_mut(folder_id) else {
                return false;
            };
            std::mem::replace(slot, Rc::new(Shared::new(picked.source)))
        };
        self.inner.folders.file_folder.borrow_mut().retain(|_, f| f != folder_id);
        self.stop_serving(&old.file_ids());
        self.inner.signals.folder_asks.update(|asks| {
            asks.remove(folder_id);
        });
        true
    }

    /// Ask the sharer of a snapshot folder to read it again. `false`: not such a card, or
    /// no direct link to its sharer.
    pub fn ask_folder_refresh(&self, folder_id: &str) -> bool {
        let snapshot = matches!(
            self.inner.log.borrow().view(folder_id).map(|view| &view.root.body),
            Some(RoomBody::FileOffer { folder: Some(info), .. }) if !info.live
        );
        let Some((author, _)) = self.offer_author_and_name(folder_id).filter(|_| snapshot) else {
            return false;
        };
        author != self.inner.me && self.send_direct(&author, RoomBody::FolderRefreshAsk { to: author.clone(), folder_id: folder_id.to_string() })
    }

    /// A member asks us to read a folder of ours again: shown on its card, at most once a
    /// minute per member and folder. Nothing is read without the sharer's click.
    pub(super) fn on_folder_refresh_ask(&self, requester: &str, folder_id: &str) {
        const ASK_AGAIN_MS: f64 = 60_000.0;
        let ours = self
            .inner
            .folders
            .shared
            .borrow()
            .get(folder_id)
            .is_some_and(|folder| matches!(folder.source, crate::folder::Source::Snapshot(_)));
        if !ours || !self.inner.present.borrow().contains(requester) {
            return;
        }
        let now = js_sys::Date::now();
        {
            let mut asked = self.inner.folders.refresh_asked.borrow_mut();
            asked.retain(|_, at| now - *at < ASK_AGAIN_MS);
            let key = (requester.to_string(), folder_id.to_string());
            if asked.contains_key(&key) {
                return;
            }
            asked.insert(key, now);
        }
        self.inner.signals.folder_asks.update(|asks| {
            let who = asks.entry(folder_id.to_string()).or_default();
            if !who.iter().any(|pk| pk == requester) {
                who.push(requester.to_string());
            }
        });
    }

    /// The folder's card ran out of time (disappearing messages): its files stop being
    /// served, without a withdrawal (every member drops the card alike).
    pub(super) fn expire_folder(&self, folder_id: &str) {
        if let Some(folder) = self.inner.folders.shared.borrow_mut().remove(folder_id) {
            self.inner.folders.file_folder.borrow_mut().retain(|_, f| f != folder_id);
            self.stop_serving(&folder.file_ids());
        }
    }

    pub(super) fn on_folder_list(&self, requester: &str, folder_id: &str, path: &str, from: u32) {
        let request = ListRequest { folder_id: folder_id.to_string(), path: path.to_string(), from };
        if let Some(waiting) = self.inner.folders.lists.borrow_mut().get_mut(requester) {
            *waiting = Some(request);
            return;
        }
        self.inner.folders.lists.borrow_mut().insert(requester.to_string(), None);
        let s = self.clone();
        let requester = requester.to_string();
        wasm_bindgen_futures::spawn_local(async move {
            let mut request = request;
            loop {
                let (entries, next) = match s.list_page(&request).await {
                    Some((entries, next)) => (Some(entries), next),
                    None => (None, None),
                };
                s.send_direct(
                    &requester,
                    RoomBody::FolderPage {
                        to: requester.clone(),
                        folder_id: request.folder_id,
                        path: request.path,
                        from: request.from,
                        entries,
                        next,
                    },
                );
                let waiting = s.inner.folders.lists.borrow_mut().get_mut(&requester).and_then(Option::take);
                match waiting {
                    Some(newer) => request = newer,
                    None => {
                        s.inner.folders.lists.borrow_mut().remove(&requester);
                        return;
                    }
                }
            }
        });
    }

    /// One page of a directory of a folder we share, and where the next page starts.
    async fn list_page(&self, request: &ListRequest) -> Option<(Vec<FolderEntry>, Option<u32>)> {
        let folder = self.inner.folders.shared.borrow().get(&request.folder_id).cloned()?;
        let segments = path_segments(&request.path)?;
        let mut items = folder.source.list(&segments).await?;
        sort_entries(&mut items, |item| (item.is_dir(), item.name.as_str()));
        let from = (request.from as usize).min(items.len());
        let end = from + page_len(items[from..].iter().map(|item| item.name.len()));
        let mut entries = Vec::new();
        let mut files = Vec::new();
        for item in &items[from..end] {
            if item.is_dir() {
                entries.push(FolderEntry { name: item.name.clone(), size: 0, modified: 0, file_id: None });
                continue;
            }
            // Gone since the directory was read: left out.
            let Some(file) = item.file().await else {
                continue;
            };
            let (size, modified) = (file.size() as u64, file.last_modified().max(0.0) as u64);
            let (id, replaced) = folder.id_for(&join(&request.path, &item.name), size, modified);
            entries.push(FolderEntry { name: item.name.clone(), size, modified, file_id: Some(id.clone()) });
            files.push((id, file, replaced));
        }
        // Withdrawn while it was being read: nothing of it is served.
        if !self.inner.folders.shared.borrow().contains_key(&request.folder_id) {
            return None;
        }
        for (id, file, replaced) in files {
            if let Some(old) = replaced {
                self.inner.folders.file_folder.borrow_mut().remove(&old);
                self.stop_serving(std::slice::from_ref(&old));
            }
            self.inner.folders.file_folder.borrow_mut().insert(id.clone(), request.folder_id.clone());
            self.serve_file(&id, file);
        }
        Some((entries, (end < items.len()).then_some(end as u32)))
    }

    /// Folders this tab shares, for the next session after a rekey.
    pub(super) fn shared_folders(&self) -> HashMap<String, Rc<Shared>> {
        self.inner.folders.shared.borrow().clone()
    }

    /// After a rekey: our folders stay browsable, and their listed files keep their ids.
    pub(super) fn restore_folders(&self, shared: HashMap<String, Rc<Shared>>) {
        let mut file_folder = self.inner.folders.file_folder.borrow_mut();
        for (folder_id, folder) in &shared {
            file_folder.extend(folder.file_ids().into_iter().map(|id| (id, folder_id.clone())));
        }
        *self.inner.folders.shared.borrow_mut() = shared;
    }

    // ---- Browsing side ----------------------------------------------------------------

    /// Open a member's folder card: show its top directory.
    pub fn open_folder(&self, folder_id: &str) {
        let Some((author, name)) = self.offer_author_and_name(folder_id) else {
            return;
        };
        self.show_directory(FolderView {
            folder_id: folder_id.to_string(),
            author,
            name,
            path: String::new(),
            entries: Vec::new(),
            loading: true,
            asked: 0,
            next: None,
            missing: false,
        });
    }

    /// Show directory `path` of the open folder (also: read the current one again).
    pub fn browse_folder(&self, path: &str) {
        let Some(view) = self.inner.signals.folder_view.get_untracked() else {
            return;
        };
        self.show_directory(FolderView { path: path.to_string(), entries: Vec::new(), loading: true, asked: 0, next: None, missing: false, ..view });
    }

    fn show_directory(&self, view: FolderView) {
        let request = RoomBody::FolderList { to: view.author.clone(), folder_id: view.folder_id.clone(), path: view.path.clone(), from: 0 };
        let author = view.author.clone();
        self.inner.signals.folder_view.set(Some(view));
        if !request.is_well_formed() || !self.send_direct(&author, request) {
            self.inner.signals.folder_view.update(|v| {
                if let Some(v) = v {
                    v.loading = false;
                    v.missing = true;
                }
            });
        }
    }

    /// Ask for the next page of the directory on screen.
    pub fn more_of_folder(&self) {
        let Some(view) = self.inner.signals.folder_view.get_untracked() else {
            return;
        };
        let Some(from) = view.next.filter(|_| !view.loading) else {
            return;
        };
        let request = RoomBody::FolderList { to: view.author.clone(), folder_id: view.folder_id, path: view.path, from };
        if self.send_direct(&view.author, request) {
            self.inner.signals.folder_view.update(|v| {
                if let Some(v) = v {
                    v.loading = true;
                    v.asked = from;
                }
            });
        }
    }

    pub fn close_folder(&self) {
        self.inner.signals.folder_view.set(None);
    }

    /// A page from `author`: taken only as the answer to what we asked them last.
    pub(super) fn on_folder_page(&self, author: &str, body: &RoomBody) {
        self.on_zip_page(author, body);
        let RoomBody::FolderPage { folder_id, path, from, entries, next, .. } = body else {
            return;
        };
        let expected = self.inner.signals.folder_view.with_untracked(|v| {
            v.as_ref().is_some_and(|v| v.loading && v.author == author && v.folder_id == *folder_id && v.path == *path && v.asked == *from)
        });
        if !expected || !body.is_well_formed() {
            return;
        }
        // Each listed file becomes an offer of the folder's author, pulled like any other
        // (never one that would stand in for a card or file someone else offered).
        let mut shown = Vec::new();
        for entry in entries.iter().flatten() {
            if let Some(id) = &entry.file_id {
                if !self.offer_folder_file(author, id, &entry.name, entry.size) {
                    continue;
                }
                self.inner.folders.file_folder.borrow_mut().insert(id.clone(), folder_id.clone());
            }
            shown.push(entry.clone());
        }
        let missing = entries.is_none();
        let next = *next;
        self.inner.signals.folder_view.update(|v| {
            if let Some(v) = v {
                v.entries.extend(shown);
                v.loading = false;
                v.next = next;
                v.missing = missing;
            }
        });
    }

    /// The author withdrew folder card `folder_id`: downloads from it stop, its browser closes.
    pub(super) fn on_folder_withdrawn(&self, folder_id: &str) {
        self.end_zip_of(Some(folder_id), None);
        let files: Vec<String> =
            self.inner.folders.file_folder.borrow().iter().filter(|(_, f)| f.as_str() == folder_id).map(|(id, _)| id.clone()).collect();
        for file_id in files {
            self.abort_download(&file_id, FileTransferStatus::Withdrawn);
        }
        if self.inner.signals.folder_view.with_untracked(|v| v.as_ref().is_some_and(|v| v.folder_id == folder_id)) {
            self.close_folder();
        }
    }

    /// `author` is no longer in the room: a folder of theirs can't be browsed any more.
    pub(super) fn on_folder_author_gone(&self, author: &str) {
        self.end_zip_of(None, Some(author));
        if self.inner.signals.folder_view.with_untracked(|v| v.as_ref().is_some_and(|v| v.author == author)) {
            self.close_folder();
        }
    }

    /// `file_id` is a file listed in folder `folder_id`.
    pub(super) fn note_folder_file(&self, file_id: &str, folder_id: &str) {
        self.inner.folders.file_folder.borrow_mut().insert(file_id.to_string(), folder_id.to_string());
    }

    /// Whether `file_id` is a file listed in a folder (its status shows in the browser, not
    /// on a card).
    pub(super) fn is_folder_file(&self, file_id: &str) -> bool {
        self.inner.folders.file_folder.borrow().contains_key(file_id)
    }
}
