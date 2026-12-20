//! Shared folders, the browser side: picking a folder (📁, or one dropped on the room),
//! reading it for the members who browse it, and the folder waiting to be sent.
//!
//! Two kinds of source. A **snapshot** is the list of files the browser handed over once
//! (`<input webkitdirectory>`, a dropped folder in Firefox and Safari): what was there when
//! it was picked. A **live** folder is a `FileSystemDirectoryHandle` (Chromium's
//! `showDirectoryPicker`, read-only): every listing reads the directory again, so new and
//! changed files show up. Nothing is copied or stored: the browser reads a file when a
//! member pulls it. Hidden names (`.git`, `.env`) are never listed or counted.

use leptos::prelude::*;
use protocol::folder::{is_hidden, valid_name};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{window, File};

/// The most folders waiting to be sent at once.
pub const MAX_STAGED_FOLDERS: usize = 4;

/// A directory of a snapshot.
#[derive(Default)]
pub struct Dir {
    dirs: BTreeMap<String, Dir>,
    files: BTreeMap<String, File>,
}

impl Dir {
    fn insert(&mut self, segments: &[&str], file: File) {
        match segments {
            [] => {}
            [name] => {
                self.files.insert(name.to_string(), file);
            }
            [dir, rest @ ..] => self.dirs.entry(dir.to_string()).or_default().insert(rest, file),
        }
    }

    fn find(&self, segments: &[&str]) -> Option<&Dir> {
        match segments {
            [] => Some(self),
            [dir, rest @ ..] => self.dirs.get(*dir)?.find(rest),
        }
    }

    fn totals(&self) -> (u32, u64) {
        let mut totals = (self.files.len() as u32, self.files.values().map(|f| f.size() as u64).sum::<u64>());
        for dir in self.dirs.values() {
            let (files, size) = dir.totals();
            totals = (totals.0.saturating_add(files), totals.1.saturating_add(size));
        }
        totals
    }
}

/// Where a shared folder's listings and files come from.
#[derive(Clone)]
pub enum Source {
    Snapshot(Rc<Dir>),
    /// A `FileSystemDirectoryHandle`.
    Live(JsValue),
}

/// One name in a directory, before it is put on a page.
pub struct Item {
    pub name: String,
    kind: ItemKind,
}

enum ItemKind {
    Dir,
    File(File),
    /// A `FileSystemFileHandle`: its file is read only for the page that shows it.
    Handle(JsValue),
}

impl Item {
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, ItemKind::Dir)
    }

    /// The file behind this entry (`None` for a directory, or one that can't be read).
    pub async fn file(&self) -> Option<File> {
        match &self.kind {
            ItemKind::Dir => None,
            ItemKind::File(file) => Some(file.clone()),
            ItemKind::Handle(handle) => call_async(handle, "getFile", &[]).await?.dyn_into().ok(),
        }
    }
}

impl Source {
    /// What directory `segments` holds, hidden and unusable names left out, in no
    /// particular order; `None` when there is no such directory.
    pub async fn list(&self, segments: &[&str]) -> Option<Vec<Item>> {
        match self {
            Source::Snapshot(root) => {
                let dir = root.find(segments)?;
                let dirs = dir.dirs.keys().map(|name| Item { name: name.clone(), kind: ItemKind::Dir });
                let files = dir.files.iter().map(|(name, file)| Item { name: name.clone(), kind: ItemKind::File(file.clone()) });
                Some(dirs.chain(files).collect())
            }
            Source::Live(root) => {
                let mut dir = root.clone();
                for segment in segments {
                    dir = call_async(&dir, "getDirectoryHandle", &[JsValue::from_str(segment)]).await?;
                }
                let mut items = Vec::new();
                for (name, handle, is_dir) in children(&dir).await? {
                    items.push(Item { name, kind: if is_dir { ItemKind::Dir } else { ItemKind::Handle(handle) } });
                }
                Some(items)
            }
        }
    }

    /// Files and bytes in the whole tree.
    async fn totals(&self) -> (u32, u64) {
        match self {
            Source::Snapshot(root) => root.totals(),
            Source::Live(root) => {
                let (mut files, mut size) = (0_u32, 0_u64);
                let mut todo = vec![root.clone()];
                while let Some(dir) = todo.pop() {
                    for (_, handle, is_dir) in children(&dir).await.unwrap_or_default() {
                        if is_dir {
                            todo.push(handle);
                        } else if let Some(file) = call_async(&handle, "getFile", &[]).await.and_then(|f| f.dyn_into::<File>().ok()) {
                            files = files.saturating_add(1);
                            size = size.saturating_add(file.size() as u64);
                        }
                    }
                }
                (files, size)
            }
        }
    }
}

/// The listable entries of a directory handle: `(name, handle, is a directory)`.
async fn children(dir: &JsValue) -> Option<Vec<(String, JsValue, bool)>> {
    let values = call(dir, "values", &[])?;
    let mut found = Vec::new();
    loop {
        let step = call_async(&values, "next", &[]).await?;
        if get(&step, "done").is_some_and(|d| d.is_truthy()) {
            return Some(found);
        }
        let handle = get(&step, "value")?;
        let name = get(&handle, "name").and_then(|n| n.as_string()).unwrap_or_default();
        if !valid_name(&name) || is_hidden(&name) {
            continue;
        }
        let is_dir = get(&handle, "kind").and_then(|k| k.as_string()).as_deref() == Some("directory");
        found.push((name, handle, is_dir));
    }
}

fn get(target: &JsValue, key: &str) -> Option<JsValue> {
    js_sys::Reflect::get(target, &key.into()).ok().filter(|v| !v.is_undefined() && !v.is_null())
}

fn call(target: &JsValue, method: &str, args: &[JsValue]) -> Option<JsValue> {
    let function: js_sys::Function = get(target, method)?.dyn_into().ok()?;
    let args: js_sys::Array = args.iter().collect();
    function.apply(target, &args).ok()
}

/// Call a method that returns a promise and wait for it.
async fn call_async(target: &JsValue, method: &str, args: &[JsValue]) -> Option<JsValue> {
    let promise: js_sys::Promise = call(target, method, args)?.dyn_into().ok()?;
    JsFuture::from(promise).await.ok()
}

/// Call a callback-style method (`method(...args, onSuccess, onError)`) and wait for it.
async fn call_back(target: &JsValue, method: &str) -> Option<JsValue> {
    let function: js_sys::Function = get(target, method)?.dyn_into().ok()?;
    let target = target.clone();
    let promise = js_sys::Promise::new(&mut |resolve, reject| {
        if function.call2(&target, &resolve, &reject).is_err() {
            let _ = reject.call0(&JsValue::NULL);
        }
    });
    JsFuture::from(promise).await.ok()
}

/// A folder the person picked, ready to share.
#[derive(Clone)]
pub struct Picked {
    pub name: String,
    pub files: u32,
    pub size: u64,
    pub source: Source,
}

async fn picked(name: String, source: Source) -> Option<Picked> {
    if !valid_name(&name) {
        return None;
    }
    let (files, size) = source.totals().await;
    Some(Picked { name, files, size, source })
}

/// The folder behind an `<input webkitdirectory>` selection: every file carries its path
/// from the folder's name down.
pub async fn from_file_list(files: Vec<File>) -> Option<Picked> {
    let mut root = Dir::default();
    let mut name = None;
    for file in files {
        let path = get(&file, "webkitRelativePath").and_then(|p| p.as_string()).unwrap_or_default();
        let segments: Vec<&str> = path.split('/').collect();
        let [folder, inside @ ..] = segments.as_slice() else {
            continue;
        };
        name.get_or_insert_with(|| folder.to_string());
        if !inside.is_empty() && inside.iter().all(|s| valid_name(s) && !is_hidden(s)) {
            root.insert(inside, file);
        }
    }
    picked(name?, Source::Snapshot(Rc::new(root))).await
}

/// A folder from a directory handle (`showDirectoryPicker`, or a drop in Chromium).
pub async fn from_handle(handle: JsValue) -> Option<Picked> {
    let name = get(&handle, "name")?.as_string()?;
    picked(name, Source::Live(handle)).await
}

/// A dropped folder where there are no handles: its `FileSystemDirectoryEntry`, read once.
pub async fn from_entry(entry: JsValue) -> Option<Picked> {
    let name = get(&entry, "name")?.as_string()?;
    let mut root = Dir::default();
    // (directory entry, its path inside the folder)
    let mut todo = vec![(entry, Vec::<String>::new())];
    while let Some((dir, path)) = todo.pop() {
        let Some(reader) = call(&dir, "createReader", &[]) else {
            continue;
        };
        // A reader hands its entries over in batches, until an empty one.
        loop {
            let batch: js_sys::Array = match call_back(&reader, "readEntries").await.map(JsCast::dyn_into) {
                Some(Ok(batch)) => batch,
                _ => break,
            };
            if batch.length() == 0 {
                break;
            }
            for child in batch.iter() {
                let child_name = get(&child, "name").and_then(|n| n.as_string()).unwrap_or_default();
                if !valid_name(&child_name) || is_hidden(&child_name) {
                    continue;
                }
                let mut child_path = path.clone();
                child_path.push(child_name);
                if get(&child, "isDirectory").is_some_and(|d| d.is_truthy()) {
                    todo.push((child, child_path));
                } else if let Some(file) = call_back(&child, "file").await.and_then(|f| f.dyn_into::<File>().ok()) {
                    let segments: Vec<&str> = child_path.iter().map(String::as_str).collect();
                    root.insert(&segments, file);
                }
            }
        }
    }
    picked(name, Source::Snapshot(Rc::new(root))).await
}

/// Whether this browser can hand a folder over at all (phones mostly can't).
pub fn can_pick() -> bool {
    has_picker()
        || window()
            .and_then(|w| w.document())
            .and_then(|d| d.create_element("input").ok())
            .is_some_and(|input| js_sys::Reflect::has(&input, &"webkitdirectory".into()).unwrap_or(false))
}

/// Whether folders are picked as live handles (`showDirectoryPicker`).
pub fn has_picker() -> bool {
    window().and_then(|w| get(&w, "showDirectoryPicker")).is_some_and(|f| f.is_function())
}

/// Open the folder picker (read-only). Call it straight from the click. `None`: closed
/// without a choice.
pub async fn pick_live() -> Option<Picked> {
    let win: JsValue = window()?.into();
    let options = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&options, &"mode".into(), &"read".into());
    let handle = call_async(&win, "showDirectoryPicker", &[options.into()]).await?;
    from_handle(handle).await
}

/// What a dropped item is, read while the drop event is still being handled (afterwards
/// the browser no longer says).
pub enum Dropped {
    /// A promise of a `FileSystemHandle` (Chromium).
    Handle(js_sys::Promise),
    /// A `FileSystemDirectoryEntry`.
    Entry(JsValue),
}

/// The folders in a drop.
pub fn dropped_folders(transfer: &web_sys::DataTransfer) -> Vec<Dropped> {
    let items = transfer.items();
    let mut folders = Vec::new();
    for i in 0..items.length() {
        let Some(item) = items.get(i).filter(|item| item.kind() == "file") else {
            continue;
        };
        let Some(entry) = item.webkit_get_as_entry().ok().flatten().filter(|entry| entry.is_directory()) else {
            continue;
        };
        match call(&item, "getAsFileSystemHandle", &[]).and_then(|p| p.dyn_into::<js_sys::Promise>().ok()) {
            Some(promise) => folders.push(Dropped::Handle(promise)),
            None => folders.push(Dropped::Entry(entry.into())),
        }
    }
    folders
}

pub async fn from_dropped(dropped: Dropped) -> Option<Picked> {
    match dropped {
        Dropped::Handle(promise) => from_handle(JsFuture::from(promise).await.ok()?).await,
        Dropped::Entry(entry) => from_entry(entry).await,
    }
}

/// A folder waiting to be sent.
#[derive(Clone)]
pub struct StagedFolder {
    pub key: u64,
    /// Browser objects: only ever touched on the one thread wasm runs on.
    pub picked: send_wrapper::SendWrapper<Picked>,
}

thread_local! {
    static NEXT_KEY: Cell<u64> = const { Cell::new(1) };
}

/// Stage `picked` after the folders already waiting; `false` when there is no room.
pub fn stage(staged: RwSignal<Vec<StagedFolder>, LocalStorage>, picked: Picked) -> bool {
    if staged.with_untracked(|s| s.len()) >= MAX_STAGED_FOLDERS {
        return false;
    }
    let key = NEXT_KEY.with(|k| {
        let key = k.get();
        k.set(key + 1);
        key
    });
    staged.update(|s| s.push(StagedFolder { key, picked: send_wrapper::SendWrapper::new(picked) }));
    true
}

/// `12 files · 3.4 MB`.
pub fn summary(lang: crate::i18n::Language, files: u32, size: u64) -> String {
    let count = crate::i18n::t_replace_1(lang, if files == 1 { "folder_file_count_one" } else { "folder_file_count" }, "{n}", &files.to_string());
    format!("{count} · {}", crate::state::format_file_size(size))
}

/// A folder waiting to be sent: its name, what it holds, ✕.
pub fn staged_chip(lang: ReadSignal<crate::i18n::Language>, staged: RwSignal<Vec<StagedFolder>, LocalStorage>, item: StagedFolder) -> impl IntoView {
    use crate::i18n::t;
    let key = item.key;
    let (files, size) = (item.picked.files, item.picked.size);
    // Without a directory handle (Firefox, Safari, some drops) the folder is read once.
    let snapshot = matches!(item.picked.source, Source::Snapshot(_));
    view! {
        <div class="attachment-chip folder-chip" data-ready="true" data-live=(!snapshot).to_string()>
            <span class="attachment-icon">"📁"</span>
            <span class="attachment-name" dir="auto">{item.picked.name.clone()}</span>
            <span class="attachment-size">{move || format!("({})", summary(lang.get(), files, size))}</span>
            <button class="btn-remove-attachment" title=move || t(lang.get(), "file_remove_title")
                on:click=move |_| staged.update(|s| s.retain(|i| i.key != key))>
                "✕"
            </button>
            {snapshot.then(|| view! {
                <span class="folder-snapshot-note">{move || t(lang.get(), "folder_snapshot_note")}</span>
            })}
        </div>
    }
}

/// A folder this tab shares: where it reads from, and the id each listed file is pulled
/// with (by its path inside the folder). A file that changed since it was listed gets a
/// new id, so nobody resumes a download across two versions of it.
pub struct Shared {
    pub source: Source,
    /// path → (file id, size, modified)
    ids: std::cell::RefCell<std::collections::HashMap<String, (String, u64, u64)>>,
}

impl Shared {
    pub fn new(source: Source) -> Self {
        Self { source, ids: Default::default() }
    }

    /// The id for the file at `path` as it is now, and the id it replaces, if any.
    pub fn id_for(&self, path: &str, size: u64, modified: u64) -> (String, Option<String>) {
        let mut ids = self.ids.borrow_mut();
        match ids.get(path) {
            Some((id, s, m)) if (*s, *m) == (size, modified) => (id.clone(), None),
            _ => {
                let id = uuid::Uuid::new_v4().to_string();
                let old = ids.insert(path.to_string(), (id.clone(), size, modified)).map(|(old, _, _)| old);
                (id, old)
            }
        }
    }

    /// Every file id handed out so far.
    pub fn file_ids(&self) -> Vec<String> {
        self.ids.borrow().values().map(|(id, _, _)| id.clone()).collect()
    }
}

// ---- Browsing a member's folder -------------------------------------------------------

use crate::held_media::HeldMedia;
use crate::i18n::{t, t_replace_1};
use crate::media_card::{preview_of, MediaCtx, ViewerItem};
use crate::state::{format_file_size, FileOfferInfo, FileTransferStatus, FolderView, LinkUi};
use crate::FileAction;
use protocol::folder::{join, FolderEntry};
use protocol::media::{mime_from_name, MediaKind};
use std::collections::HashMap;

/// Where the person goes in the folder browser.
pub enum Nav {
    /// Show this directory (the current one: read it again).
    Open(String),
    More,
    Close,
}

/// A status without its numbers: what decides which buttons a row has.
fn phase(status: Option<&FileTransferStatus>) -> FileTransferStatus {
    match status {
        Some(FileTransferStatus::Downloading { .. }) => FileTransferStatus::Downloading { progress: 0, speed_kb: 0, connections: 1 },
        Some(status) => status.clone(),
        None => FileTransferStatus::Offered,
    }
}

fn icon(kind: Option<MediaKind>) -> &'static str {
    match kind {
        Some(MediaKind::Image) => "🖼️",
        Some(MediaKind::Video) => "🎬",
        Some(MediaKind::Audio | MediaKind::Voice) => "🎵",
        None => "📄",
    }
}

fn day(lang: crate::i18n::Language, modified: u64) -> String {
    if modified == 0 {
        return String::new();
    }
    let date = js_sys::Date::new(&JsValue::from_f64(modified as f64));
    String::from(date.to_locale_date_string(lang.code(), &JsValue::UNDEFINED))
}

/// Download as zip for folder card `folder_id`: the button, then how far it is (with
/// Cancel), then what came of it. One folder at a time.
pub fn zip_controls(
    lang: ReadSignal<crate::i18n::Language>,
    folder_id: String,
    on_action: impl Fn(FileAction, String) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    use crate::state::{FolderZip, ZipPhase};
    let zip = use_context::<FolderZip>().map(|z| z.0);
    move || {
        let state = zip.and_then(|z| z.get());
        let busy_elsewhere =
            state.as_ref().is_some_and(|z| z.folder_id != folder_id && matches!(z.phase, ZipPhase::Listing | ZipPhase::Downloading));
        let mine = state.filter(|z| z.folder_id == folder_id);
        let button = |action: FileAction, class: &'static str, key: &'static str, id: String, disabled: bool| {
            view! {
                <button class=class disabled=disabled title=move || t(lang.get(), "folder_zip_title")
                    on:click=move |_| on_action(action, id.clone())>
                    {move || t(lang.get(), key)}
                </button>
            }
        };
        let start = button(FileAction::Zip, "btn btn-sm btn-secondary folder-zip-btn", "folder_zip", folder_id.clone(), busy_elsewhere);
        let Some(z) = mine else {
            return start.into_any();
        };
        let skipped = (z.skipped > 0).then(|| {
            view! {
                <span class="folder-zip-skipped">
                    {move || format!(" · {}", t_replace_1(lang.get(), "folder_zip_skipped", "{n}", &z.skipped.to_string()))}
                </span>
            }
        });
        let phase = match z.phase {
            ZipPhase::Listing => "listing",
            ZipPhase::Downloading => "downloading",
            ZipPhase::ReadyToSave => "ready",
            ZipPhase::Done => "done",
            ZipPhase::Failed => "failed",
        };
        let text = move || match z.phase {
            ZipPhase::Listing => t_replace_1(lang.get(), "folder_zip_listing", "{n}", &z.files_total.to_string()),
            ZipPhase::Downloading => t_replace_1(lang.get(), "folder_zip_progress", "{done}", &z.files_done.to_string())
                .replace("{total}", &z.files_total.to_string())
                .replace("{percent}", &z.percent.to_string()),
            ZipPhase::ReadyToSave | ZipPhase::Done => t_replace_1(lang.get(), "folder_zip_done", "{n}", &z.files_done.to_string()),
            ZipPhase::Failed => t(lang.get(), "folder_zip_failed").to_string(),
        };
        let after = match z.phase {
            ZipPhase::Listing | ZipPhase::Downloading => {
                button(FileAction::ZipCancel, "btn btn-sm btn-danger folder-zip-cancel", "btn_cancel", folder_id.clone(), false).into_any()
            }
            ZipPhase::ReadyToSave => button(FileAction::Save, "btn btn-sm btn-primary folder-zip-save", "file_save", folder_id.clone(), false).into_any(),
            ZipPhase::Done | ZipPhase::Failed => start.into_any(),
        };
        view! {
            <span class="folder-zip-status" data-phase=phase>
                <span class="file-status-text">{text}{skipped}</span>
                {after}
            </span>
        }
        .into_any()
    }
}

/// The folder browser: the open directory of a member's shared folder, over the room.
/// Files are pulled one by one with the same buttons as a file card; pictures, videos and
/// audio open from their name (loaded into RAM like a media card's).
pub fn browser(
    ctx: MediaCtx,
    view: RwSignal<Option<FolderView>>,
    statuses: RwSignal<HashMap<String, FileTransferStatus>>,
    on_action: impl Fn(FileAction, String) + Copy + Send + Sync + 'static,
    on_nav: impl Fn(Nav) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let lang = ctx.lang;
    // The file whose preview was asked for: shown as soon as it is loaded.
    let wanted = RwSignal::new(None::<(String, String, MediaKind)>);
    Effect::new(move |_| {
        let Some((id, name, kind)) = wanted.get() else {
            return;
        };
        if view.with(Option::is_none) {
            wanted.set(None);
            return;
        }
        if let Some(url) = ctx.held.with(|held| held.url(&id)) {
            wanted.set(None);
            ctx.held.update_untracked(|held| {
                held.touch(&id);
                held.protect(&id, true);
            });
            ctx.viewer.set(Some(ViewerItem { file_id: id, url, kind, name }));
        }
    });
    // Rebuilt only when another directory (or folder) is shown, not with every page.
    let place = Memo::new(move |_| view.with(|v| v.as_ref().map(|v| (v.folder_id.clone(), v.author.clone(), v.name.clone(), v.path.clone()))));
    move || {
        place.get().map(|(folder_id, author, name, path)| {
            let reachable = {
                let author = author.clone();
                move || ctx.members.with(|m| m.iter().any(|x| x.pubkey == author && x.link == LinkUi::Direct))
            };
            // Breadcrumbs: the folder, then each directory down to the one shown.
            let mut crumbs = vec![(name.clone(), String::new())];
            let mut so_far = String::new();
            for segment in path.split('/').filter(|s| !s.is_empty()) {
                so_far = join(&so_far, segment);
                crumbs.push((segment.to_string(), so_far.clone()));
            }
            let last = crumbs.len() - 1;
            let crumbs = crumbs
                .into_iter()
                .enumerate()
                .map(|(i, (label, target))| {
                    view! {
                        {(i > 0).then(|| view! { <span class="folder-crumb-sep">"/"</span> })}
                        <button class="folder-crumb" class:current=i == last data-path=target.clone() dir="auto"
                            on:click=move |_| on_nav(Nav::Open(target.clone()))>
                            {label}
                        </button>
                    }
                })
                .collect_view();
            let entries = move || view.with(|v| v.as_ref().map(|v| v.entries.clone()).unwrap_or_default());
            let row = {
                let (path, author) = (path.clone(), author.clone());
                move |entry: FolderEntry| entry_row(ctx, statuses, wanted, &path, &author, entry, on_action, on_nav)
            };
            let reload_path = path.clone();
            let zip_id = folder_id.clone();
            view! {
                <div class="modal-backdrop folder-browser-backdrop"
                    on:click=move |ev| {
                        let on_backdrop = ev
                            .target()
                            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                            .is_some_and(|el| el.class_list().contains("folder-browser-backdrop"));
                        if on_backdrop {
                            on_nav(Nav::Close);
                        }
                    }>
                    <div class="modal-content folder-browser" role="dialog" aria-modal="true" data-folder-id=folder_id data-path=path.clone()>
                        <div class="folder-browser-header">
                            <span class="folder-browser-icon">"📁"</span>
                            <nav class="folder-crumbs">{crumbs}</nav>
                            <button class="btn btn-secondary folder-reload" title=move || t(lang.get(), "folder_reload")
                                on:click=move |_| on_nav(Nav::Open(reload_path.clone()))>"↻"</button>
                            <button class="btn btn-secondary folder-close" title=move || t(lang.get(), "title_close")
                                on:click=move |_| on_nav(Nav::Close)>"✕"</button>
                        </div>
                        <div class="folder-zip-row">{zip_controls(lang, zip_id.clone(), on_action)}</div>
                        {move || (!reachable()).then(|| view! {
                            <p class="folder-browser-note folder-unreachable">{move || t(lang.get(), "file_unreachable")}</p>
                        })}
                        <div class="folder-entries">
                            <For each=entries key=|entry| (entry.name.clone(), entry.file_id.clone()) children=row.clone() />
                            {move || {
                                let (loading, missing, empty, more) = view.with(|v| {
                                    v.as_ref().map_or((false, false, false, false), |v| (v.loading, v.missing, v.entries.is_empty(), v.next.is_some()))
                                });
                                if loading {
                                    view! { <p class="folder-browser-note folder-loading">{move || t(lang.get(), "folder_loading")}</p> }.into_any()
                                } else if missing {
                                    view! { <p class="folder-browser-note folder-missing">{move || t(lang.get(), "folder_missing")}</p> }.into_any()
                                } else if more {
                                    view! {
                                        <button class="btn btn-secondary folder-more" on:click=move |_| on_nav(Nav::More)>
                                            {move || t(lang.get(), "folder_more")}
                                        </button>
                                    }
                                    .into_any()
                                } else if empty {
                                    view! { <p class="folder-browser-note folder-empty">{move || t(lang.get(), "folder_empty")}</p> }.into_any()
                                } else {
                                    ().into_any()
                                }
                            }}
                        </div>
                    </div>
                </div>
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn entry_row(
    ctx: MediaCtx,
    statuses: RwSignal<HashMap<String, FileTransferStatus>>,
    wanted: RwSignal<Option<(String, String, MediaKind)>>,
    path: &str,
    author: &str,
    entry: FolderEntry,
    on_action: impl Fn(FileAction, String) + Copy + Send + Sync + 'static,
    on_nav: impl Fn(Nav) + Copy + Send + Sync + 'static,
) -> AnyView {
    let lang = ctx.lang;
    let Some(file_id) = entry.file_id.clone() else {
        let target = join(path, &entry.name);
        return view! {
            <button class="folder-entry folder-dir" data-name=entry.name.clone() on:click=move |_| on_nav(Nav::Open(target.clone()))>
                <span class="folder-entry-icon">"📁"</span>
                <span class="folder-entry-name" dir="auto">{entry.name.clone()}</span>
            </button>
        }
        .into_any();
    };
    let info = FileOfferInfo {
        file_id: file_id.clone(),
        name: entry.name.clone(),
        size: entry.size,
        mime_type: mime_from_name(&entry.name).unwrap_or_default().to_string(),
        media: None,
        folder: None,
        status: FileTransferStatus::Offered,
    };
    // What this browser can show: opened from the name, held in RAM like a media card's.
    let preview = ctx.failed.with_untracked(|failed| preview_of(&info, failed)).filter(|p| p.playable);
    let kind = preview.map(|p| p.kind);
    let state = {
        let id = file_id.clone();
        Memo::new(move |_| statuses.with(|s| phase(s.get(&id))))
    };
    let live = {
        let id = file_id.clone();
        Memo::new(move |_| statuses.with(|s| Some(s.get(&id).cloned().unwrap_or(FileTransferStatus::Offered))))
    };
    let actions = {
        let (info, author) = (info.clone(), author.to_string());
        move || {
            let info = FileOfferInfo { status: state.get(), ..info.clone() };
            crate::file_actions(lang, &info, live, author.clone(), ctx.members, on_action, kind.map(|kind| (ctx.held, kind)))
        }
    };
    let meta = {
        let (size, modified) = (entry.size, entry.modified);
        move || {
            let date = day(lang.get(), modified);
            if date.is_empty() {
                format_file_size(size)
            } else {
                format!("{} · {date}", format_file_size(size))
            }
        }
    };
    let name = match kind {
        Some(kind) => {
            let (id, name) = (file_id.clone(), entry.name.clone());
            view! {
                <button class="folder-entry-name folder-entry-open" dir="auto" title=move || t(lang.get(), "folder_open_file")
                    on:click=move |_| {
                        let held = ctx.held.with_untracked(|h: &HeldMedia| h.url(&id).is_some());
                        // Audio plays in its row; pictures and videos open over everything.
                        if kind != MediaKind::Audio && kind != MediaKind::Voice {
                            wanted.set(Some((id.clone(), name.clone(), kind)));
                        }
                        if !held {
                            on_action(FileAction::Load, id.clone());
                        }
                    }>
                    {entry.name.clone()}
                </button>
            }
            .into_any()
        }
        None => view! { <span class="folder-entry-name" dir="auto">{entry.name.clone()}</span> }.into_any(),
    };
    let player = matches!(kind, Some(MediaKind::Audio | MediaKind::Voice)).then(|| {
        let id = file_id.clone();
        let url = Memo::new(move |_| ctx.held.with(|h| h.url(&id)));
        move || url.get().map(|src| view! { <audio class="chat-media folder-entry-audio" src=src controls=true preload="metadata"></audio> })
    });
    view! {
        <div class="folder-entry folder-file" data-name=entry.name.clone() data-file-id=file_id>
            <div class="folder-entry-main">
                <span class="folder-entry-icon">{icon(kind)}</span>
                {name}
                <span class="folder-entry-meta">{meta}</span>
            </div>
            <div class="file-card-actions">{actions}</div>
            {player}
        </div>
    }
    .into_any()
}
