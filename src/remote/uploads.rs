//! Files on their way from a phone (docs/mobile-spec.md 4.8): they come in pieces, wait in the
//! `uploads` folder of the attachments, and go out with a message by their number. A phone never
//! gets to know a path, nor makes one by what it says.
//!
//! What becomes of a file hangs on its [`Stored`]: whoever drops the last one deletes the file,
//! unless a message has it by then. So nobody waits for a piece that is being written: whoever ends
//! an upload takes it out of the table, and the file goes when the writer is done.
//!
//! Locks (spec 4.8): a `client_id`, then the device list, then the table here. The table is never
//! held for the disk or for the device list.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{MutexGuard, PoisonError};

use super::phone_port::No;
use super::*;
use crate::attachments::{self, MAX_FILE_BYTES, MAX_FILES, MAX_TOTAL_BYTES};
use crate::phone::Refusal;

/// The most bytes in one piece.
pub(super) const MAX_CHUNK: u64 = 256 * 1024;
/// What a device may have here that hasn't gone out in a message.
const MAX_WAITING: usize = 20;
const MAX_WAITING_BYTES: u64 = 100 * 1024 * 1024;
/// What a device may upload in a day.
const MAX_DAY_BYTES: u64 = 1024 * 1024 * 1024;
/// A day: also how long an upload stays after its last piece.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// Uploads within this time count as one in the day's list, which stays short so.
const DAY_STEP: Duration = Duration::from_secs(60);
/// Pieces of one device at a time: it must not take every place there is.
const CHUNKS_AT_ONCE: usize = 2;
/// As long as a `client_id` may be elsewhere ([`Once`]).
const MAX_ID_CHARS: usize = 200;

pub(super) struct Uploads {
    /// The attachments folder of the store, and the one that takes its place if it can't be used.
    own: PathBuf,
    shared: PathBuf,
    table: Mutex<Table>,
    #[cfg(test)]
    pub(super) hold: Hold,
}

/// Where a test can stop the disk, or break it.
#[cfg(test)]
#[derive(Default)]
pub(super) struct Hold {
    /// Pieces are written, and files moved, only while these can be had.
    pub writing: Mutex<()>,
    pub moving: Mutex<()>,
    /// Half a piece is written, and then the disk is full.
    pub full: AtomicBool,
    /// A message was found to go out with its files, and is about to.
    pub wanted: AtomicBool,
    /// Every upload was made this much earlier.
    pub later: Mutex<Duration>,
}

#[derive(Default)]
struct Table {
    /// By number.
    uploads: HashMap<String, Upload>,
    /// What each device uploaded lately: since when, and how much.
    days: HashMap<String, VecDeque<(Instant, u64)>>,
    /// Pieces that each device is sending now.
    chunks: HashMap<String, usize>,
}

struct Upload {
    device: String,
    client_id: String,
    /// Safe to keep already.
    name: String,
    size: u64,
    /// How much of it is in the file.
    offset: u64,
    /// The last piece.
    touched: Instant,
    /// A message is taking it along: until that is over nobody touches the file.
    in_message: bool,
    /// To be deleted once that message is over, if it didn't take it.
    doomed: bool,
    file: Arc<Stored>,
}

/// A file here. The last one that has it deletes it.
struct Stored {
    /// The attachments folder it is in, and its place there while it waits.
    root: PathBuf,
    home: PathBuf,
    /// Where it is now. Held while it is written to or moved.
    place: Mutex<PathBuf>,
    /// A message has it: it stays.
    sent: AtomicBool,
}

impl Drop for Stored {
    fn drop(&mut self) {
        if !*self.sent.get_mut() {
            std::fs::remove_file(self.place.get_mut().unwrap_or_else(PoisonError::into_inner)).ok();
        }
    }
}

impl Stored {
    fn place(&self) -> MutexGuard<'_, PathBuf> {
        self.place.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Back where uploads wait, if it was moved.
    fn go_home(&self) -> bool {
        let mut place = self.place();
        if *place == self.home {
            return true;
        }
        let moved = attachments::unsend_upload(&place, &self.home).is_ok();
        if moved {
            place.clone_from(&self.home);
        }
        moved
    }
}

impl Table {
    /// An upload of this device's that it can still do something with.
    fn known(&mut self, device: &str, id: &str) -> Option<&mut Upload> {
        self.uploads.get_mut(id).filter(|u| u.device == device && !u.doomed)
    }

    /// The upload made with this `client_id` before, or whether there is room for another.
    fn room(&self, device: &str, new: &New, now: Instant) -> Result<Option<Value>, No> {
        let mine = || self.uploads.iter().filter(|(_, u)| u.device == device && !u.doomed);
        if let Some((id, u)) = mine().find(|(_, u)| u.client_id == new.client_id) {
            return if u.name == new.name && u.size == new.size {
                Ok(Some(told(id, u)))
            } else {
                Err(No::unreadable())
            };
        }
        let waiting: u64 = mine().map(|(_, u)| u.size).sum();
        if mine().count() >= MAX_WAITING || waiting + new.size > MAX_WAITING_BYTES {
            return Err(FULL);
        }
        let day = self.days.get(device).into_iter().flatten();
        let day: u64 = day.filter(|(since, _)| !over(*since, now)).map(|(_, bytes)| bytes).sum();
        if day + new.size > MAX_DAY_BYTES { Err(FULL_TODAY) } else { Ok(None) }
    }

    fn count(&mut self, device: &str, bytes: u64, now: Instant) {
        let day = self.days.entry(device.to_string()).or_default();
        match day.back_mut() {
            Some((since, sum)) if now.saturating_duration_since(*since) < DAY_STEP => *sum += bytes,
            _ => day.push_back((now, bytes)),
        }
    }
}

const FULL: No = No::new(409, "upload_full", "보내지 않은 첨부가 많아요. 쓰지 않는 첨부를 빼고 다시 해 주세요");
const FULL_TODAY: No =
    No::new(409, "upload_full", "하루에 올릴 수 있는 양을 다 썼어요. 내일 다시 하거나 PC에서 보내 주세요");

fn over(since: Instant, now: Instant) -> bool {
    now.saturating_duration_since(since) >= DAY
}

fn told(id: &str, u: &Upload) -> Value {
    json!({ "upload": id, "offset": u.offset, "size": u.size })
}

/// The files of these uploads aren't there: the phone has to upload them again.
fn gone(uploads: Vec<String>) -> No {
    No::new(409, "upload_gone", "첨부한 파일이 PC에 없어요. 다시 붙여 주세요").about(uploads)
}

/// `why` says what the disk did. A folder's path may be in it, but no file's name or number: those
/// stay out of the log.
fn not_stored(why: &dyn std::fmt::Display) -> No {
    crate::daemon_log::line(&format!("휴대폰이 보낸 첨부를 저장하지 못했어요: {why}"));
    No::new(500, "storage", "PC에 파일을 저장하지 못했어요. PC의 디스크가 찼는지 확인해 주세요")
}

/// What `POST /api/uploads` asks for.
struct New {
    client_id: String,
    name: String,
    size: u64,
}

impl New {
    fn read(body: &Value) -> Result<Self, No> {
        let text = |key: &str| body[key].as_str().ok_or_else(No::unreadable);
        let (client_id, name) = (text("client_id")?.to_string(), attachments::sanitize_name(text("name")?));
        let size = body["size"].as_u64().ok_or_else(No::unreadable)?;
        if client_id.is_empty() || client_id.chars().count() > MAX_ID_CHARS {
            return Err(No::unreadable());
        }
        if size > MAX_FILE_BYTES {
            return Err(No::new(413, "too_long", "20MB보다 큰 파일은 첨부할 수 없어요"));
        }
        Ok(Self { client_id, name, size })
    }
}

impl Uploads {
    /// `store`: the folder of the backend's store.
    pub(super) fn new(store: &Path) -> Self {
        let own = attachments::attachments_dir_for(store);
        // Tests leave the one of this PC alone.
        let shared = if cfg!(test) { own.with_extension("shared") } else { attachments::fallback_dir() };
        Self {
            own,
            shared,
            table: Mutex::default(),
            #[cfg(test)]
            hold: Hold::default(),
        }
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Instant {
        #[cfg(test)]
        return Instant::now() + *self.hold.later.lock().unwrap();
        #[cfg(not(test))]
        Instant::now()
    }

    /// Before the first phone comes, whether they are let in or not: nobody knows any more what the
    /// backend before this one had. Another store's backend may use the shared folder just now.
    pub(super) fn sweep(&self) {
        if self.own != self.shared {
            attachments::clear_uploads(&self.own, None);
        }
        attachments::clear_uploads(&self.shared, Some(DAY));
    }

    /// `POST /api/uploads`, with a new number for it. `connected` runs what it is given if the
    /// device still is, and keeps it so meanwhile.
    pub(super) fn create(
        &self,
        device: &str,
        body: &Value,
        number: impl FnOnce() -> Option<String>,
        connected: impl FnOnce(&mut dyn FnMut()) -> Result<(), Refusal>,
    ) -> Result<Value, No> {
        let new = New::read(body)?;
        if let Some(known) = self.table().room(device, &new, self.now())? {
            return Ok(known);
        }
        let id = number().ok_or_else(|| No::failed(&"no random numbers"))?;
        // Before it is in the table: the disk is waited for without any lock. What isn't put in
        // there deletes its file again.
        let (root, home) = attachments::new_upload(&self.own, &self.shared, &id).map_err(|e| {
            let why = e.root_cause().downcast_ref::<std::io::Error>().map(std::io::Error::kind);
            not_stored(&why.map_or_else(|| "?".into(), |kind| kind.to_string()))
        })?;
        let file = Stored { root, place: Mutex::new(home.clone()), home, sent: AtomicBool::new(false) };
        let mut file = Some(Arc::new(file));
        let mut put = Err(No::missing());
        connected(&mut || {
            let now = self.now();
            let mut table = self.table();
            put = table.room(device, &new, now).map(|known| {
                known.unwrap_or_else(|| {
                    let upload = Upload {
                        device: device.to_string(),
                        client_id: new.client_id.clone(),
                        name: new.name.clone(),
                        size: new.size,
                        offset: 0,
                        touched: now,
                        in_message: false,
                        doomed: false,
                        file: file.take().expect("asked once"),
                    };
                    let answer = told(&id, &upload);
                    table.uploads.insert(id.clone(), upload);
                    table.count(device, new.size, now);
                    answer
                })
            });
        })?;
        put
    }

    /// A place for one more piece of this device's, before its body is read.
    pub(super) fn begin_chunk(&self, device: &str) -> Option<Sending<'_>> {
        let mut table = self.table();
        let count = table.chunks.entry(device.to_string()).or_default();
        (*count < CHUNKS_AT_ONCE).then(|| {
            *count += 1;
            Sending { uploads: self, device: device.to_string() }
        })
    }

    /// `PUT /api/uploads/{id}?at=N`: puts `bytes` at the end if that is at `at`, and answers where
    /// the end is, whether they were put there or not.
    pub(super) fn chunk(
        &self,
        device: &str,
        id: &str,
        at: u64,
        bytes: &[u8],
        connected: impl FnOnce() -> Result<(), Refusal>,
    ) -> Result<Value, No> {
        let file = self.table().known(device, id).ok_or_else(No::missing)?.file.clone();
        // One after the other, for this file alone. Whoever ends the upload doesn't wait for this.
        let place = file.place();
        let (offset, size) = self.table().known(device, id).map(|u| (u.offset, u.size)).ok_or_else(No::missing)?;
        if at != offset {
            return Ok(json!({ "offset": offset }));
        }
        let len = bytes.len() as u64;
        if len > size - offset {
            return Err(No::unreadable());
        }
        if len == 0 {
            return Ok(json!({ "offset": offset }));
        }
        connected()?;
        if let Err(e) = self.write(&place, offset, bytes) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(not_stored(&e));
            }
            // Somebody deleted it: the phone begins again.
            self.end(|key, _| key == id);
            return Err(No::missing());
        }
        let mut table = self.table();
        let upload = table.known(device, id).ok_or_else(No::missing)?;
        upload.offset += len;
        upload.touched = self.now();
        Ok(json!({ "offset": upload.offset }))
    }

    fn write(&self, path: &Path, offset: u64, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::{Seek as _, SeekFrom};
        let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
        #[cfg(test)]
        {
            drop(self.hold.writing.lock().unwrap());
            if self.hold.full.load(Ordering::Relaxed) {
                file.seek(SeekFrom::Start(offset))?;
                file.write_all(&bytes[..bytes.len() / 2])?;
                file.set_len(offset)?;
                return Err(std::io::ErrorKind::StorageFull.into());
            }
        }
        let written = file.seek(SeekFrom::Start(offset)).and_then(|_| file.write_all(bytes));
        if written.is_err() {
            // The next try writes over it all the same.
            file.set_len(offset).ok();
        }
        written
    }

    /// `DELETE /api/uploads/{id}`: whether there was one.
    pub(super) fn delete(&self, device: &str, id: &str) -> bool {
        let known = self.table().known(device, id).is_some();
        if known {
            self.end(|key, u| key == id && u.device == device);
        }
        known
    }

    /// The device isn't connected any more.
    pub(super) fn forget(&self, device: &str) {
        self.end(|_, u| u.device == device);
        self.table().days.remove(device);
    }

    /// The phone link was turned off.
    pub(super) fn clear(&self) {
        self.end(|_, _| true);
    }

    /// Ends what had no piece for a day, or belongs to a device that isn't `connected` any more.
    pub(super) fn tidy(&self, connected: impl Fn(&str) -> bool) {
        let now = self.now();
        let devices: HashSet<String> = {
            let mut table = self.table();
            table.days.retain(|_, day| {
                day.retain(|(since, _)| !over(*since, now));
                !day.is_empty()
            });
            table.uploads.values().map(|u| u.device.clone()).chain(table.days.keys().cloned()).collect()
        };
        for device in devices.iter().filter(|device| !connected(device)) {
            self.forget(device);
        }
        self.end(|_, u| over(u.touched, now));
    }

    /// Ends these uploads. Their files are deleted now, or as soon as the piece that is being written
    /// is; one that a message is taking along is only marked.
    fn end(&self, which: impl Fn(&str, &Upload) -> bool) {
        let mut ended = Vec::new();
        let mut table = self.table();
        table.uploads.retain(|id, u| {
            if !which(id, u) {
                return true;
            }
            if u.in_message {
                u.doomed = true;
                return true;
            }
            ended.push(u.file.clone());
            false
        });
        drop(table);
        drop(ended);
    }

    /// Takes these uploads along with a message: all of them, or none and which aren't there. They
    /// are free again when [`Taken`] is dropped, however that comes.
    pub(super) fn take(&self, device: &str, ids: Vec<String>) -> Result<Taken<'_>, No> {
        const TOO_MUCH: No = No::new(400, "unreadable", "한 번에 10개, 50MB까지 첨부할 수 있어요");
        if ids.iter().collect::<HashSet<_>>().len() != ids.len() {
            return Err(No::unreadable());
        }
        if ids.len() > MAX_FILES {
            return Err(TOO_MUCH);
        }
        let mut table = self.table();
        let mut whole = |id: &String| table.known(device, id).is_some_and(|u| u.offset == u.size && !u.in_message);
        let missing: Vec<String> = ids.iter().filter(|id| !whole(id)).cloned().collect();
        if !missing.is_empty() {
            return Err(gone(missing));
        }
        if ids.iter().map(|id| table.uploads[id].size).sum::<u64>() > MAX_TOTAL_BYTES {
            return Err(TOO_MUCH);
        }
        let files = ids.into_iter().map(|id| {
            let u = table.uploads.get_mut(&id).expect("just seen");
            u.in_message = true;
            TakenFile { name: u.name.clone(), size: u.size, file: u.file.clone(), id }
        });
        let files = files.collect();
        Ok(Taken { uploads: self, files })
    }
}

/// A piece being sent, counted for its device until it is dropped.
pub(super) struct Sending<'a> {
    uploads: &'a Uploads,
    device: String,
}

impl Drop for Sending<'_> {
    fn drop(&mut self) {
        let mut table = self.uploads.table();
        if let Some(count) = table.chunks.get_mut(&self.device) {
            *count -= 1;
            if *count == 0 {
                table.chunks.remove(&self.device);
            }
        }
    }
}

/// Uploads that a message is taking along.
pub(super) struct Taken<'a> {
    uploads: &'a Uploads,
    files: Vec<TakenFile>,
}

struct TakenFile {
    id: String,
    name: String,
    size: u64,
    file: Arc<Stored>,
}

impl Taken<'_> {
    /// Moves the files to where a message's attachments are, and answers `text` with their links,
    /// as the app writes them. Not with the device list locked: the disk can take long.
    pub(super) fn compose(&self, text: &str) -> Result<String, No> {
        let (mut images, mut files) = (Vec::new(), Vec::new());
        for taken in &self.files {
            #[cfg(test)]
            drop(self.uploads.hold.moving.lock().unwrap());
            let mut place = taken.file.place();
            let sent = attachments::send_upload(&taken.file.root, &place, &taken.name, taken.size);
            let path = sent.map_err(|e| {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return not_stored(&e);
                }
                self.uploads.end(|id, _| id == taken.id);
                gone(vec![taken.id.clone()])
            })?;
            place.clone_from(&path);
            if attachments::is_image_path(&path) { images.push(path) } else { files.push(path) }
        }
        Ok(attachments::compose_message(text, &images, &files))
    }

    /// Whether they may go out: not if one of them was to be deleted meanwhile.
    pub(super) fn still_wanted(&self) -> Result<(), No> {
        let table = self.uploads.table();
        let doomed = self.files.iter().filter(|f| table.uploads.get(&f.id).is_none_or(|u| u.doomed));
        let doomed: Vec<String> = doomed.map(|f| f.id.clone()).collect();
        #[cfg(test)]
        self.uploads.hold.wanted.store(doomed.is_empty(), Ordering::Relaxed);
        if doomed.is_empty() { Ok(()) } else { Err(gone(doomed)) }
    }

    /// The message is in: from now on nothing here deletes them. With the device list still locked,
    /// so that no `[끊기]` comes in between.
    pub(super) fn sent(&self) {
        let mut table = self.uploads.table();
        for f in &self.files {
            f.file.sent.store(true, Ordering::Release);
            table.uploads.remove(&f.id);
        }
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        for f in &self.files {
            if f.file.sent.load(Ordering::Acquire) {
                continue;
            }
            let home = f.file.go_home();
            let mut table = self.uploads.table();
            if let Some(u) = table.uploads.get_mut(&f.id) {
                u.in_message = false;
                if u.doomed || !home {
                    // `f` has the file still: it is deleted with that, after the lock.
                    table.uploads.remove(&f.id);
                }
            }
        }
    }
}

#[cfg(test)]
impl Uploads {
    pub(super) fn folders(&self) -> [&Path; 2] {
        [&self.own, &self.shared]
    }

    /// How many pieces of this phone are being read or written.
    pub(super) fn pieces(&self, device: &str) -> usize {
        self.table().chunks.get(device).copied().unwrap_or(0)
    }

    /// Whether a message is taking this one along.
    pub(super) fn in_message(&self, id: &str) -> bool {
        self.table().uploads.get(id).is_some_and(|u| u.in_message)
    }
}
