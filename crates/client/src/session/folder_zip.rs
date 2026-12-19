//! A member's whole shared folder downloaded as one zip.
//!
//! Nothing new on the wire: the folder is listed directory by directory with the browser's
//! own `FolderList` pages, and every file is pulled with the usual `FileRequest`, one at a
//! time, its chunks written straight into the archive (`crate::zip`): to the file the person
//! picked where the browser has a save picker, else into RAM up to `ZIP_RAM_MAX`. A file
//! that fails is cut out again and counted as skipped; the archive is still a valid zip.

use super::files::{call_stream_method, download_blob, has_save_picker, try_open_save_stream, Purpose};
use super::RoomSession;
use crate::state::{FolderZipUi, ZipPhase};
use crate::zip::{self, Archive};
use leptos::prelude::*;
use protocol::RoomBody;
use std::cell::Cell;
use std::collections::VecDeque;
use std::rc::Rc;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;

/// The largest folder zipped in RAM (browsers without a save picker).
pub const ZIP_RAM_MAX: u64 = 2 * 1024 * 1024 * 1024;
/// More files than this are not zipped in one go.
const MAX_ZIP_FILES: usize = 50_000;
/// A listing that got no answer is asked for again (the sharer keeps only the newest
/// request of a member, so browsing meanwhile can replace ours).
const ASK_AGAIN_MS: f64 = 6000.0;
/// A file that can't be asked for right now (no link at this moment) is tried again.
const RETRY_MS: f64 = 3000.0;
const FOLD_BYTES: usize = 8 * 1024 * 1024;
const UI_EVERY_MS: f64 = 250.0;

enum Sink {
    /// A `FileSystemWritableFileStream`, written through one chain so the order holds.
    Disk { writable: JsValue, chain: Option<js_sys::Promise>, broken: Rc<Cell<bool>> },
    /// Blobs, and the chunks since the last fold. `mark`: how many blobs there were when
    /// the open file began.
    Memory { parts: Vec<JsValue>, pending: Vec<JsValue>, pending_bytes: usize, mark: usize },
}

impl Sink {
    fn queue(&mut self, method: &'static str, arg: JsValue) {
        let Sink::Disk { writable, chain, broken } = self else {
            return;
        };
        let (writable, prev, broken) = (writable.clone(), chain.take(), broken.clone());
        *chain = Some(wasm_bindgen_futures::future_to_promise(async move {
            if let Some(prev) = prev {
                let _ = JsFuture::from(prev).await;
            }
            if call_stream_method(&writable, method, Some(&arg)).await.is_err() {
                broken.set(true);
            }
            Ok(JsValue::UNDEFINED)
        }));
    }

    fn write(&mut self, bytes: &[u8]) {
        let array: JsValue = js_sys::Uint8Array::from(bytes).into();
        match self {
            Sink::Disk { .. } => self.queue("write", array),
            Sink::Memory { pending, pending_bytes, .. } => {
                pending.push(array);
                *pending_bytes += bytes.len();
                if *pending_bytes >= FOLD_BYTES {
                    self.fold();
                }
            }
        }
    }

    fn fold(&mut self) {
        if let Sink::Memory { parts, pending, pending_bytes, .. } = self {
            if pending.is_empty() {
                return;
            }
            let chunks: js_sys::Array = pending.drain(..).collect();
            *pending_bytes = 0;
            if let Ok(blob) = web_sys::Blob::new_with_u8_array_sequence(&chunks) {
                parts.push(blob.into());
            }
        }
    }

    /// A file begins here: what comes after can be cut off again.
    fn mark(&mut self) {
        self.fold();
        if let Sink::Memory { parts, mark, .. } = self {
            *mark = parts.len();
        }
    }

    /// Cut everything written since the mark (`offset`: where the archive is then).
    fn rewind(&mut self, offset: u64) {
        match self {
            Sink::Disk { .. } => self.queue("truncate", JsValue::from_f64(offset as f64)),
            Sink::Memory { parts, pending, pending_bytes, mark } => {
                pending.clear();
                *pending_bytes = 0;
                parts.truncate(*mark);
            }
        }
    }

    /// Throw the archive away (a save stream's file is only written on `close`).
    fn discard(self) {
        if let Sink::Disk { writable, chain, .. } = self {
            wasm_bindgen_futures::spawn_local(async move {
                if let Some(chain) = chain {
                    let _ = JsFuture::from(chain).await;
                }
                let _ = call_stream_method(&writable, "abort", None).await;
            });
        }
    }
}

struct ZipFile {
    /// Path inside the folder.
    path: String,
    file_id: String,
    size: u64,
    modified: u64,
}

pub(super) struct ZipJob {
    folder_id: String,
    author: String,
    name: String,
    sink: Sink,
    archive: Archive,
    /// Directories still to list, and the page asked for: `(path, from, when)`.
    dirs: VecDeque<String>,
    asking: Option<(String, u32, f64)>,
    listing: bool,
    files: VecDeque<ZipFile>,
    /// The file being pulled, its checksum and length so far.
    current: Option<ZipFile>,
    crc: crc32fast::Hasher,
    written: u64,
    retry_at: Option<f64>,
    total_files: u32,
    total_bytes: u64,
    done_files: u32,
    done_bytes: u64,
    skipped: u32,
    /// The folder stopped being served before everything was read.
    cut_short: bool,
    ui_at: f64,
}

impl ZipJob {
    fn ui(&self, phase: ZipPhase) -> FolderZipUi {
        let percent = match self.total_bytes {
            0 => 0,
            total => (self.done_bytes as f64 / total as f64 * 100.0).min(100.0) as u8,
        };
        FolderZipUi {
            folder_id: self.folder_id.clone(),
            phase,
            files_done: self.done_files,
            files_total: self.total_files,
            percent,
            skipped: self.skipped,
        }
    }
}

fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_string()
    } else {
        format!("{path}/{name}")
    }
}

impl RoomSession {
    /// Download folder card `folder_id` as a zip. Call it from the click: the save picker
    /// needs it.
    pub fn zip_folder(&self, folder_id: &str) {
        if self.inner.folders.zip.borrow().is_some() || self.inner.folders.zip_starting.get() {
            return;
        }
        let Some((author, name)) = self.offer_author_and_name(folder_id) else {
            return;
        };
        if self.link(&author).is_none() {
            self.toast("file_unreachable");
            return;
        }
        let picker = has_save_picker();
        if !picker && self.offer_size(folder_id).unwrap_or(0) > ZIP_RAM_MAX {
            self.toast("toast_zip_too_large");
            return;
        }
        self.inner.folders.zip_starting.set(true);
        let (s, folder_id) = (self.clone(), folder_id.to_string());
        wasm_bindgen_futures::spawn_local(async move {
            let sink = if picker {
                // Closed without a choice: nothing starts.
                match try_open_save_stream(&format!("{name}.zip")).await {
                    Some((_, writable)) => Some(Sink::Disk { writable, chain: None, broken: Rc::new(Cell::new(false)) }),
                    None => None,
                }
            } else {
                Some(Sink::Memory { parts: Vec::new(), pending: Vec::new(), pending_bytes: 0, mark: 0 })
            };
            s.inner.folders.zip_starting.set(false);
            let Some(sink) = sink else {
                return;
            };
            if s.inner.closed.get() {
                sink.discard();
                return;
            }
            let job = ZipJob {
                folder_id,
                author,
                name,
                sink,
                archive: Archive::default(),
                dirs: VecDeque::from([String::new()]),
                asking: None,
                listing: true,
                files: VecDeque::new(),
                current: None,
                crc: crc32fast::Hasher::new(),
                written: 0,
                retry_at: None,
                total_files: 0,
                total_bytes: 0,
                done_files: 0,
                done_bytes: 0,
                skipped: 0,
                cut_short: false,
                ui_at: 0.0,
            };
            s.inner.signals.folder_zip.set(Some(job.ui(ZipPhase::Listing)));
            *s.inner.folders.zip.borrow_mut() = Some(job);
            s.zip_walk();
        });
    }

    /// Ask for the next directory's listing; with none left, start on the files.
    fn zip_walk(&self) {
        let ask = {
            let mut slot = self.inner.folders.zip.borrow_mut();
            let Some(job) = slot.as_mut().filter(|job| job.listing && job.asking.is_none()) else {
                return;
            };
            match job.dirs.pop_front() {
                Some(path) => {
                    job.asking = Some((path.clone(), 0, js_sys::Date::now()));
                    Some(path)
                }
                None => {
                    job.listing = false;
                    None
                }
            }
        };
        match ask {
            Some(path) => self.zip_ask(path, 0),
            None => self.zip_next_file(),
        }
    }

    fn zip_ask(&self, path: String, from: u32) {
        let Some((author, folder_id)) = self.inner.folders.zip.borrow().as_ref().map(|job| (job.author.clone(), job.folder_id.clone())) else {
            return;
        };
        // No link this moment: `zip_tick` asks again.
        self.send_direct(&author, RoomBody::FolderList { to: author.clone(), folder_id, path, from });
    }

    /// A page from `author`: taken only as the answer to what the zip asked them last.
    pub(super) fn on_zip_page(&self, author: &str, body: &RoomBody) {
        let RoomBody::FolderPage { folder_id, path, from, entries, next, .. } = body else {
            return;
        };
        let more = {
            let mut slot = self.inner.folders.zip.borrow_mut();
            let Some(job) = slot.as_mut() else {
                return;
            };
            let expected = job.author == author
                && job.folder_id == *folder_id
                && job.asking.as_ref().is_some_and(|(asked, asked_from, _)| asked == path && asked_from == from);
            if !expected || !body.is_well_formed() {
                return;
            }
            job.asking = None;
            for entry in entries.iter().flatten() {
                let inside = join(path, &entry.name);
                let zipped = format!("{}/{inside}", job.name);
                // The sharer's names were checked with the page; the whole path once more.
                if protocol::folder::path_segments(&inside).is_none() || !zip::fits(&zipped) {
                    continue;
                }
                match &entry.file_id {
                    None => {
                        let header = job.archive.directory(&zipped, entry.modified);
                        job.sink.write(&header);
                        job.dirs.push_back(inside);
                    }
                    Some(file_id) => {
                        job.total_files += 1;
                        job.total_bytes += entry.size;
                        job.files.push_back(ZipFile { path: inside, file_id: file_id.clone(), size: entry.size, modified: entry.modified });
                    }
                }
            }
            if job.files.len() > MAX_ZIP_FILES {
                None
            } else {
                if let Some(next) = next {
                    job.asking = Some((path.clone(), *next, js_sys::Date::now()));
                }
                self.inner.signals.folder_zip.set(Some(job.ui(ZipPhase::Listing)));
                Some(*next)
            }
        };
        match more {
            None => {
                self.toast("toast_zip_too_large");
                self.cancel_folder_zip();
            }
            Some(Some(next)) => self.zip_ask(path.clone(), next),
            Some(None) => self.zip_walk(),
        }
    }

    /// Start pulling the next file into the archive; with none left, finish it.
    fn zip_next_file(&self) {
        let (author, folder_id, file) = {
            let mut slot = self.inner.folders.zip.borrow_mut();
            let Some(job) = slot.as_mut().filter(|job| !job.listing && job.current.is_none()) else {
                return;
            };
            job.retry_at = None;
            match job.files.pop_front() {
                Some(file) => (job.author.clone(), job.folder_id.clone(), file),
                None => {
                    drop(slot);
                    self.finish_zip();
                    return;
                }
            }
        };
        let name = file.path.rsplit('/').next().unwrap_or_default().to_string();
        // An id that stands for something else is never pulled as this folder's file.
        if !self.offer_folder_file(&author, &file.file_id, &name, file.size) {
            if let Some(job) = self.inner.folders.zip.borrow_mut().as_mut() {
                job.skipped += 1;
            }
            return self.zip_next_file();
        }
        self.note_folder_file(&file.file_id, &folder_id);
        // Not right now (no link this moment, or the person is downloading that very file):
        // it stays first in line.
        if !self.start_download(&file.file_id, Purpose::Zip) {
            if let Some(job) = self.inner.folders.zip.borrow_mut().as_mut() {
                job.files.push_front(file);
                job.retry_at = Some(js_sys::Date::now() + RETRY_MS);
            }
            return;
        }
        if let Some(job) = self.inner.folders.zip.borrow_mut().as_mut() {
            job.sink.mark();
            let header = job.archive.start_file(&format!("{}/{}", job.name, file.path), file.size, file.modified);
            job.sink.write(&header);
            job.crc = crc32fast::Hasher::new();
            job.written = 0;
            job.current = Some(file);
            self.inner.signals.folder_zip.set(Some(job.ui(ZipPhase::Downloading)));
        }
    }

    /// Whether `file_id` is the file the zip is pulling now.
    fn zip_current(&self, file_id: &str) -> bool {
        self.inner.folders.zip.borrow().as_ref().is_some_and(|job| job.current.as_ref().is_some_and(|f| f.file_id == file_id))
    }

    /// The next bytes of the file being zipped, in order.
    pub(super) fn zip_data(&self, file_id: &str, chunk: &[u8]) {
        if !self.zip_current(file_id) {
            return;
        }
        let mut slot = self.inner.folders.zip.borrow_mut();
        let Some(job) = slot.as_mut() else {
            return;
        };
        job.crc.update(chunk);
        job.written += chunk.len() as u64;
        job.done_bytes += chunk.len() as u64;
        job.sink.write(chunk);
        let now = js_sys::Date::now();
        if now - job.ui_at >= UI_EVERY_MS {
            job.ui_at = now;
            self.inner.signals.folder_zip.set(Some(job.ui(ZipPhase::Downloading)));
        }
    }

    /// Every chunk of the file being zipped arrived.
    pub(super) fn zip_file_done(&self, file_id: &str) {
        if !self.zip_current(file_id) {
            return;
        }
        if let Some(job) = self.inner.folders.zip.borrow_mut().as_mut() {
            match job.archive.finish_file(job.written, job.crc.clone().finalize()) {
                Some(descriptor) => {
                    job.sink.write(&descriptor);
                    job.done_files += 1;
                }
                // Larger than its listing said, past what its header can hold.
                None => {
                    if let Some(offset) = job.archive.abandon_file() {
                        job.sink.rewind(offset);
                    }
                    job.done_bytes -= job.written;
                    job.skipped += 1;
                }
            }
            job.current = None;
        }
        self.zip_next_file();
    }

    /// The download of the file being zipped ended early: it is cut out of the archive.
    pub(super) fn zip_file_failed(&self, file_id: &str) {
        if !self.zip_current(file_id) {
            return;
        }
        if let Some(job) = self.inner.folders.zip.borrow_mut().as_mut() {
            if let Some(offset) = job.archive.abandon_file() {
                job.sink.rewind(offset);
            }
            job.done_bytes -= job.written;
            job.skipped += 1;
            job.current = None;
        }
        self.zip_next_file();
    }

    /// Write the table of contents and hand the archive over.
    fn finish_zip(&self) {
        let Some(mut job) = self.inner.folders.zip.borrow_mut().take() else {
            return;
        };
        let signal = self.inner.signals.folder_zip;
        // Files were listed and none arrived, or it ended before any was: no archive worth keeping.
        if (job.total_files > 0 || job.cut_short) && job.archive.files() == 0 {
            signal.set(Some(job.ui(ZipPhase::Failed)));
            job.sink.discard();
            return;
        }
        let tail = job.archive.finish();
        job.sink.write(&tail);
        job.sink.fold();
        log::info!("Zipped {} files ({} bytes, {} skipped)", job.done_files, job.archive.offset(), job.skipped);
        let (done, failed, ready) = (job.ui(ZipPhase::Done), job.ui(ZipPhase::Failed), job.ui(ZipPhase::ReadyToSave));
        match job.sink {
            Sink::Disk { writable, chain, broken } => wasm_bindgen_futures::spawn_local(async move {
                if let Some(chain) = chain {
                    let _ = JsFuture::from(chain).await;
                }
                let closed = call_stream_method(&writable, "close", None).await.is_ok();
                signal.set(Some(if closed && !broken.get() { done } else { failed }));
            }),
            Sink::Memory { parts, .. } => {
                let bag = web_sys::FilePropertyBag::new();
                bag.set_type("application/zip");
                let parts: js_sys::Array = parts.into_iter().collect();
                let name = format!("{}.zip", job.name);
                let Ok(file) = web_sys::File::new_with_blob_sequence_and_options(&parts, &name, &bag) else {
                    signal.set(Some(failed));
                    return;
                };
                // iOS hands a file over only from a tap (the share sheet): it waits for Save.
                if crate::pwa::is_ios() {
                    self.inner.signals.ready_files.update_value(|ready| {
                        ready.insert(job.folder_id.clone(), file);
                    });
                    signal.set(Some(ready));
                } else {
                    signal.set(Some(if download_blob(&file, &name).is_ok() { done } else { failed }));
                }
            }
        }
    }

    /// Stop the zip and throw away what was written.
    pub fn cancel_folder_zip(&self) {
        let Some(job) = self.inner.folders.zip.borrow_mut().take() else {
            return;
        };
        if let Some(file) = &job.current {
            self.cancel_download(&file.file_id);
        }
        job.sink.discard();
        self.inner.signals.folder_zip.set(None);
    }

    /// The folder is no longer served (withdrawn, or its sharer left): the zip ends with
    /// the files it has.
    pub(super) fn end_zip_of(&self, folder_id: Option<&str>, author: Option<&str>) {
        let current = {
            let mut slot = self.inner.folders.zip.borrow_mut();
            let Some(job) = slot.as_mut() else {
                return;
            };
            if folder_id.is_some_and(|id| id != job.folder_id) || author.is_some_and(|a| a != job.author) {
                return;
            }
            job.skipped += job.files.len() as u32;
            job.cut_short = true;
            job.files.clear();
            job.dirs.clear();
            job.asking = None;
            job.listing = false;
            job.current.as_ref().map(|f| f.file_id.clone())
        };
        match current {
            // Its abort cuts the half-written file out and, with no file left, finishes.
            Some(file_id) => self.abort_download(&file_id, crate::state::FileTransferStatus::Interrupted),
            None => self.zip_next_file(),
        }
    }

    /// Every tick: a listing without an answer is asked for again, a file that could not be
    /// asked for is tried again.
    pub(super) fn zip_tick(&self) {
        let now = js_sys::Date::now();
        let (ask, retry) = {
            let mut slot = self.inner.folders.zip.borrow_mut();
            let Some(job) = slot.as_mut() else {
                return;
            };
            let ask = match job.asking.as_mut() {
                Some((path, from, at)) if now - *at >= ASK_AGAIN_MS => {
                    *at = now;
                    Some((path.clone(), *from))
                }
                _ => None,
            };
            (ask, job.retry_at.is_some_and(|at| now >= at))
        };
        if let Some((path, from)) = ask {
            self.zip_ask(path, from);
        }
        if retry {
            self.zip_next_file();
        }
    }
}
