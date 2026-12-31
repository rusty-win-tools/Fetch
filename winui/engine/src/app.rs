#[path = "intake.rs"]
mod intake;

use anyhow::{Context, Result, bail, ensure};
use chrono::{Local, Utc};
use rusty_fetch_engine::{
    model::{self, Job, Queue, State},
    transfer::{Progress, transfer},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW};

type TransferResult = Result<Option<(String, u64)>>;

struct Worker {
    stop: Arc<AtomicBool>,
    latest: Arc<Mutex<Progress>>,
    thread: JoinHandle<TransferResult>,
}

impl Worker {
    fn start(job: Job, limit: u32) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let latest = Arc::new(Mutex::new(Progress {
            phase: "Starting",
            ..Default::default()
        }));
        let (cancel, output) = (stop.clone(), latest.clone());
        let thread = thread::Builder::new()
            .name("Fetch transfer".into())
            .spawn(move || {
                if cancel.load(Ordering::Acquire) {
                    return Ok(None);
                }
                validate_folder(job.target.parent().context("No destination folder.")?)?;
                transfer(&job, limit, &cancel, |progress| {
                    if let Ok(mut current) = output.lock() {
                        *current = progress;
                    }
                })
            })?;
        Ok(Self {
            stop,
            latest,
            thread,
        })
    }
}

fn local(path: &Path) -> Result<()> {
    ensure!(
        crate::store::local(path) && !path.components().any(|part| part == Component::ParentDir),
        "Choose a local drive path without parent directory segments."
    );
    let letter = path
        .to_str()
        .context("Unsupported Windows path.")?
        .as_bytes()[0];
    let root = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
    // DRIVE_REMOVABLE or DRIVE_FIXED only. Do not touch mapped network destinations.
    ensure!(
        matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3),
        "Use a local removable or fixed drive."
    );
    Ok(())
}

fn validate_folder(path: &Path) -> Result<()> {
    local(path)?;
    for folder in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let metadata = folder
            .symlink_metadata()
            .context("Choose an existing download folder.")?;
        ensure!(
            metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Choose a local folder without junctions, redirects or symbolic links."
        );
    }
    Ok(())
}

fn clear_owned_part(job: &Job) -> Result<()> {
    validate_folder(job.target.parent().context("No destination folder.")?)?;
    let note = job.note();
    if job.part().try_exists()? {
        let meta = job.part().symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "The partial file was replaced. Files left in place."
        );
    } else if !note.try_exists()? {
        return Ok(());
    }
    let meta = note
        .symlink_metadata()
        .context("Partial download metadata is missing. Files left in place.")?;
    ensure!(
        meta.is_file()
            && meta.len() <= 65536
            && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Cannot verify partial download metadata."
    );
    let checkpoint: Value = serde_json::from_slice(&fs::read(note)?)?;
    ensure!(
        checkpoint["source"] == format!("{:x}", Sha256::digest(job.link.as_bytes())),
        "This partial file belongs to another source."
    );
    job.clear_partial()
}

fn finish(job: &mut Job, result: TransferResult, stopped: bool, attempts: u8, now: i64) {
    job.state = match result {
        Ok(Some((hash, bytes))) => State::Complete {
            hash,
            bytes,
            at: now,
        },
        _ if stopped => return,
        Ok(None) => State::Paused,
        Err(error) if job.retries < attempts && interrupted(&error) => {
            job.start = now + (5 << job.retries.min(8));
            job.retries += 1;
            State::Ready
        }
        Err(error) => State::Failed(format!("{error:#}")),
    };
}

fn interrupted(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|e| e.is_connect() || e.is_timeout() || e.is_body())
            || cause.downcast_ref::<io::Error>().is_some_and(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::NotConnected
                )
            })
    })
}

struct Batch {
    token: u64,
    jobs: Vec<Job>,
    paused: bool,
    at: Instant,
}

struct Downloads {
    _lock: File,
    path: PathBuf,
    queue: Queue,
    active: HashMap<u64, Worker>,
    pending: Option<Batch>,
    dirty: bool,
    revision: u64,
}

impl Downloads {
    fn open(dir: &Path) -> Result<Self> {
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(dir.join("queue.lock"))
            .context(
                "Cannot lock the preview queue. Close other Fetch preview windows and retry.",
            )?;
        let path = dir.join("queue.json");
        if path.try_exists()? {
            ensure!(
                path.symlink_metadata()?.is_file(),
                "Not a regular queue file."
            );
        }
        let mut queue = Queue::load(&path, PathBuf::new()).context("Cannot read queue.json. Repair or move the file before reopening Fetch. Nothing was overwritten.")?;
        ensure!(
            queue.limit <= 1_024_000
                && (queue.folder.as_os_str().is_empty() || crate::store::local(&queue.folder))
                && queue
                    .jobs
                    .iter()
                    .all(|job| crate::store::local(&job.target)),
            "Unexpected queue settings or non-local destination."
        );
        // Restored work needs an explicit Resume queue, even if the previous process terminated abruptly.
        if queue.jobs.iter().any(|job| !job.complete()) {
            queue.paused = true;
        }
        Ok(Self {
            _lock: lock,
            path,
            queue,
            active: HashMap::new(),
            pending: None,
            dirty: false,
            revision: Utc::now().timestamp_micros() as u64,
        })
    }

    fn persist(&mut self) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let result = (|| -> Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(
                self.path.parent().context("Missing preview folder.")?,
            )?;
            serde_json::to_writer(&mut file, &self.queue)?;
            ensure!(
                file.as_file().metadata()?.len() < 64 << 20,
                "Queue exceeds 64 MiB."
            );
            file.as_file().sync_all()?;
            file.persist(&self.path)?;
            Ok(())
        })();
        if let Err(error) = result {
            self.pause_queue();
            return Err(error.context(
                "Could not save the queue. Scheduling is paused. Check storage and retry.",
            ));
        }
        self.revision += 1;
        self.dirty = false;
        Ok(())
    }

    fn pause_queue(&mut self) {
        self.queue.paused = true;
        for w in self.active.values() {
            w.stop.store(true, Ordering::Release);
        }
        self.dirty = true;
    }

    fn collect(&mut self, wait: bool) -> Result<()> {
        let now = Local::now().timestamp();
        let done = self
            .active
            .iter()
            .filter(|(_, w)| wait || w.thread.is_finished())
            .map(|(&id, _)| id)
            .collect::<Vec<_>>();
        for id in done {
            if let Some(worker) = self.active.remove(&id)
                && let Some(job) = self.queue.jobs.iter_mut().find(|job| job.id == id)
            {
                let result = worker
                    .thread
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Download worker stopped.")));
                finish(
                    job,
                    result,
                    worker.stop.load(Ordering::Acquire),
                    self.queue.attempts,
                    now,
                );
                self.dirty = true;
            }
        }
        self.persist()
    }

    fn run_ready(&mut self) -> Result<()> {
        self.persist()?;
        let now = Local::now().timestamp();
        while self.active.len() < self.queue.slots {
            let Some(job) = self.queue.ready(now, |id| self.active.contains_key(&id)) else {
                break;
            };
            let id = job.id;
            match Worker::start(job.clone(), self.queue.limit) {
                Ok(worker) => {
                    self.active.insert(id, worker);
                }
                Err(error) => {
                    if let Some(job) = self.queue.jobs.iter_mut().find(|job| job.id == id) {
                        job.state = State::Failed(format!("Cannot start transfer: {error:#}"));
                    }
                    self.pause_queue();
                    self.persist()?;
                    break;
                }
            }
        }
        Ok(())
    }

    fn review(&mut self, request: &Value) -> Result<Value> {
        self.pending = None;
        let folder = PathBuf::from(
            request["folder"]
                .as_str()
                .context("Choose a download folder.")?,
        );
        validate_folder(&folder)?;
        let mut preview = Queue::new(folder);
        preview.jobs.clone_from(&self.queue.jobs);
        let start = model::schedule(request["time"].as_str().unwrap_or_default())?;
        let count = preview.add(
            &request["links"]
                .as_str()
                .context("Enter links.")?
                .replace('\r', "\n"),
            request["name"].as_str().unwrap_or_default().trim(),
            request["hash"].as_str().unwrap_or_default().trim(),
            start,
        )?;
        let jobs = preview.jobs.split_off(self.queue.jobs.len());
        ensure!(
            jobs.iter()
                .all(|job| job.link.len() <= 8192 && crate::store::local(&job.target)),
            "A normalized address or destination path is too long. Shorten it and review again."
        );
        let token = jobs[0].id;
        let names = jobs.iter().map(|job| job.name()).collect::<Vec<_>>();
        let origins = jobs
            .iter()
            .map(|job| model::parse_link(&job.link).map(|link| link.origin().ascii_serialization()))
            .collect::<Result<Vec<_>>>()?;
        let result = json!({
            "token":token, "count":count, "names":names, "origins":origins,
            "insecure":jobs.iter().filter(|job| job.link.starts_with("http:")).count(),
            "folder":preview.folder, "paused":self.queue.paused,
            "start":if start == 0 {"Now".to_owned()} else {model::time_label(start)}
        });
        self.pending = Some(Batch {
            token,
            jobs,
            paused: self.queue.paused,
            at: Instant::now(),
        });
        Ok(result)
    }

    fn commit(&mut self, request: &Value) -> Result<()> {
        let batch = self.pending.take().context("Review these links again.")?;
        ensure!(
            request["confirmed"] == true
                && request["token"].as_u64() == Some(batch.token)
                && self.queue.paused == batch.paused
                && batch.at.elapsed() <= Duration::from_secs(300),
            "Review and confirm the batch again."
        );
        let folder = batch.jobs[0]
            .target
            .parent()
            .context("Missing download folder.")?;
        validate_folder(folder)?;
        for job in &batch.jobs {
            ensure!(
                !job.target.try_exists()?
                    && !job.part().try_exists()?
                    && !job.note().try_exists()?,
                "A destination changed. Review the new names."
            );
        }
        let old_folder = std::mem::replace(&mut self.queue.folder, folder.to_owned());
        let old_count = self.queue.jobs.len();
        self.queue.jobs.extend(batch.jobs);
        self.dirty = true;
        if let Err(error) = self.persist() {
            self.queue.jobs.truncate(old_count);
            self.queue.folder = old_folder;
            return Err(error);
        }
        Ok(())
    }

    fn edit(&mut self, op: &str, request: &Value) -> Result<()> {
        let id = request["id"].as_u64().context("Select a download.")?;
        let index = self
            .queue
            .jobs
            .iter()
            .position(|j| j.id == id)
            .context("Download no longer exists.")?;
        let active = self.active.get(&id);
        ensure!(
            active.is_none() || op == "pause",
            "Pause the download and wait for it to stop first."
        );
        let job = &mut self.queue.jobs[index];
        ensure!(
            !job.complete() || op == "remove",
            "Completed downloads cannot be restarted."
        );
        match op {
            "pause" => {
                job.state = State::Paused;
                if let Some(worker) = active {
                    worker.stop.store(true, Ordering::Release);
                }
            }
            "front" => {
                let first = self.queue.jobs.remove(index);
                self.queue.jobs.insert(0, first);
            }
            "restart" | "resume" | "remove" | "forget" => {
                ensure!(
                    request["confirmed"] == true,
                    "Confirm this download change."
                );
                if matches!(op, "remove" | "restart") && !job.complete() {
                    clear_owned_part(job)?;
                }
                if matches!(op, "remove" | "forget") {
                    self.queue.jobs.remove(index);
                } else {
                    job.start = 0;
                    job.retries = 0;
                    job.state = State::Ready;
                }
            }
            _ => bail!("Unknown download action."),
        }
        self.dirty = true;
        Ok(())
    }

    fn clear_history(&mut self, request: &Value) -> Result<()> {
        ensure!(request["confirmed"] == true, "Confirm clearing history.");
        let reviewed: Vec<u64> = serde_json::from_value(request["ids"].clone())?;
        ensure!(
            !reviewed.is_empty()
                && self
                    .queue
                    .jobs
                    .iter()
                    .filter(|job| job.complete())
                    .map(|job| job.id)
                    .eq(reviewed),
            "History changed. Review completed downloads again."
        );
        let previous = self.queue.jobs.clone();
        self.queue.jobs.retain(|job| !job.complete());
        self.dirty = true;
        if let Err(error) = self.persist() {
            self.queue.jobs = previous;
            return Err(error);
        }
        Ok(())
    }

    fn inspect(&self, op: &str, request: &Value) -> Result<Value> {
        let job = self
            .queue
            .jobs
            .iter()
            .find(|job| Some(job.id) == request["id"].as_u64())
            .context("Select a download first.")?;
        if op == "copy_link" {
            ensure!(
                request["confirmed"] == true,
                "Confirm copying the full link first."
            );
            return Ok(json!(job.link));
        }
        local(&job.target)?;
        let parent = job.target.parent().context("No parent folder.")?;
        validate_folder(parent)?;
        let select = job.complete()
            && job.target.symlink_metadata().is_ok_and(|meta| {
                meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            });
        Ok(json!({"folder":parent, "file":select.then(||job.name())}))
    }

    fn snapshot(&self, revision: Option<u64>) -> Value {
        let jobs = (revision != Some(self.revision)).then(|| self.queue.jobs.iter().map(|j| {
            let (state, error, hash, bytes, at) = match &j.state {
                State::Ready => ("Ready", None, &j.expected, 0, None),
                State::Paused => ("Paused", None, &j.expected, 0, None),
                State::Failed(error) => ("Failed", Some(error), &j.expected, 0, None),
                State::Complete { hash, bytes, at } => ("Complete", None, hash, *bytes, Some(*at)),
            };
            let source = model::parse_link(&j.link).ok().map(|url| url.origin().ascii_serialization());
            json!({"id":j.id, "name":j.name(), "path":j.target, "source":source,
                "state":state,"error":error,"hash":hash,"verified":j.complete() && !j.expected.is_empty(),
                "bytes":bytes,"at":at,"start":j.start,"retries":j.retries})
        }).collect::<Vec<_>>());
        let active = self.active.iter().filter_map(|(&id, w)| {
            let p = w.latest.lock().ok()?;
            Some(json!({"id":id, "phase":if w.stop.load(Ordering::Acquire) {"Pausing"} else {p.phase},
                "bytes":p.bytes,"total":p.total,"speed":p.speed}))
        }).collect::<Vec<_>>();
        json!({
            "revision":self.revision, "paused":self.queue.paused, "folder":self.queue.folder,
            "slots":self.queue.slots,"limit":self.queue.limit,"attempts":self.queue.attempts,
            "jobs":jobs, "active":active
        })
    }

    fn handle(&mut self, request: &Value) -> Result<Value> {
        self.collect(false)?;
        let op = request["op"].as_str().context("Choose a queue command.")?;
        match op {
            "state" => {}
            "review" => return self.review(request),
            "discard" => self.pending = None,
            "add" => self.commit(request)?,
            "pause" | "resume" | "restart" | "remove" | "forget" | "front" => {
                self.edit(op, request)?
            }
            "reveal" | "copy_link" => return self.inspect(op, request),
            "pause_queue" => self.pause_queue(),
            "resume_queue" => {
                ensure!(
                    request["confirmed"] == true,
                    "Confirm before resuming the queue."
                );
                self.queue.paused = false;
                self.dirty = true;
            }
            "settings" => {
                let slots: usize = serde_json::from_value(request["slots"].clone())?;
                let attempts: u8 = serde_json::from_value(request["attempts"].clone())?;
                let limit: u32 = serde_json::from_value(request["limit"].clone())?;
                ensure!(
                    (1..=8).contains(&slots) && attempts <= 8 && limit <= 1_024_000,
                    "Choose 1–8 slots, 0–8 retries and 0–1,024,000 KiB/s."
                );
                let original = (self.queue.slots, self.queue.attempts, self.queue.limit);
                (self.queue.slots, self.queue.attempts, self.queue.limit) =
                    (slots, attempts, limit);
                self.dirty = true;
                if let Err(error) = self.persist() {
                    (self.queue.slots, self.queue.attempts, self.queue.limit) = original;
                    return Err(error);
                }
            }
            "location" => {
                ensure!(
                    request["confirmed"] == true,
                    "Confirm the new folder first."
                );
                let folder = PathBuf::from(
                    request["folder"]
                        .as_str()
                        .context("Choose a download folder.")?,
                );
                validate_folder(&folder)?;
                let original = std::mem::replace(&mut self.queue.folder, folder);
                self.dirty = true;
                if let Err(error) = self.persist() {
                    self.queue.folder = original;
                    return Err(error);
                }
            }
            "clear" => self.clear_history(request)?,
            "shutdown" => {
                if !self.active.is_empty()
                    || (!self.queue.paused
                        && self.queue.jobs.iter().any(|job| job.state == State::Ready))
                {
                    self.pause_queue();
                }
                self.collect(true)?;
            }
            _ => bail!("Unknown queue command."),
        }
        self.run_ready()?;
        Ok(self.snapshot(request["revision"].as_u64()))
    }
}

impl Drop for Downloads {
    fn drop(&mut self) {
        if !self.active.is_empty() || self.dirty {
            self.pause_queue();
            let _ = self.collect(true);
        }
    }
}

#[derive(Default)]
pub struct Engine {
    downloads: Option<Downloads>,
}

impl Engine {
    pub fn handle(&mut self, request: &Value) -> Result<Value> {
        if request["op"] == "shutdown" && self.downloads.is_none() {
            return Ok(json!(true));
        }
        if matches!(request["op"].as_str(), Some("import" | "browser")) {
            return intake::review(request);
        }
        if request["op"] == "data_folder" {
            let folder = crate::data_dir()?;
            validate_folder(&folder)?;
            return Ok(json!(folder));
        }
        if request["op"] == "validate_folder" {
            let folder = PathBuf::from(
                request["folder"]
                    .as_str()
                    .context("Choose a download folder.")?,
            );
            validate_folder(&folder)?;
            return Ok(json!(folder));
        }
        if request["op"] == "downloads_folder" {
            let folder = PathBuf::from(
                std::env::var_os("USERPROFILE").context("Choose a download folder manually.")?,
            )
            .join("Downloads");
            validate_folder(&folder)?;
            return Ok(json!(folder));
        }
        if self.downloads.is_none() {
            self.downloads = Some(Downloads::open(&crate::data_dir()?)?);
        }
        self.downloads
            .as_mut()
            .context("Queue unavailable.")?
            .handle(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_is_atomic_offline_and_single_use() -> Result<()> {
        let dir = tempfile::tempdir_in(std::env::current_dir()?)?;
        let mut engine = Downloads::open(dir.path())?;
        engine.handle(&json!({"op":"pause_queue"}))?;
        fs::write(dir.path().join("a.txt"), b"original")?;
        let mut draft = json!({"op":"review","links":"https://example.invalid/a.txt\nfile:///bad", "folder":dir.path()});
        assert!(engine.handle(&draft).is_err());
        assert!(engine.queue.jobs.is_empty());
        draft["links"] = json!("https://example.invalid/a.txt?private=something");
        let review = engine.handle(&draft)?;
        assert_eq!(review["names"][0], "a (1).txt");
        assert!(engine.queue.jobs.is_empty());
        let commit = json!({"op":"add","confirmed":true, "token":review["token"]});
        let status = engine.handle(&commit)?;
        assert!(!status.to_string().contains("private="));
        assert!(engine.handle(&commit).is_err());
        assert!(engine.active.is_empty());
        assert_eq!(fs::read(dir.path().join("a.txt"))?, b"original");
        Ok(())
    }

    #[test]
    fn importing_a_drop_only_returns_validated_draft_text() -> Result<()> {
        let dir = tempfile::tempdir_in(std::env::current_dir()?)?;
        let text = dir.path().join("links.txt");
        let shortcut = dir.path().join("link.url");
        fs::write(&text, b"# Comments\nhttps://example.invalid/a\n")?;
        fs::write(
            &shortcut,
            b"[InternetShortcut]\nURL=https://example.invalid/b\n",
        )?;
        let mut engine = Engine::default();
        let request = json!({"op":"import","paths":[text,shortcut]});
        let draft = engine.handle(&request)?;
        assert_eq!(
            draft["links"],
            "https://example.invalid/a\r\nhttps://example.invalid/b"
        );
        assert_eq!(draft["origins"], json!(["https://example.invalid"]));
        fs::write(&shortcut, b"http://example.invalid/b#discarded")?;
        let draft = engine.handle(&request)?;
        assert_eq!(draft["insecure"], 1);
        assert_eq!(
            draft["links"],
            "https://example.invalid/a\r\nhttp://example.invalid/b"
        );
        fs::write(&shortcut, b"URL=file:///invalid\n")?;
        assert!(engine.handle(&request).is_err());
        assert!(engine.downloads.is_none());
        Ok(())
    }

    #[test]
    fn invalid_handoffs_reject_the_whole_selection_without_touching_queue_or_sources() -> Result<()>
    {
        let dir = tempfile::tempdir_in(std::env::current_dir()?)?;
        let list = dir.path().join("links.txt");
        let folder = dir.path().join("folder.txt");
        let large = dir.path().join("too-big.txt");
        let malformed = dir.path().join("bad.url");
        let empty = dir.path().join("empty.txt");
        fs::create_dir(&folder)?;
        fs::write(&list, b"https://example.invalid/a")?;
        fs::write(&empty, b"# no links\r\n")?;
        File::create(&large)?.set_len(1024 * 1024 + 1)?;
        fs::write(
            &malformed,
            b"URL=https://example.invalid/b\nURL=https://example.invalid/c",
        )?;
        let mut engine = Engine::default();
        for paths in [
            vec![],
            vec![list.clone(); 65],
            vec![list.clone(), folder],
            vec![list.clone(), large],
            vec![list.clone(), malformed],
            vec![list.clone(), empty],
            vec![list.clone(), dir.path().join("bad.bin")],
            vec![list.clone(), PathBuf::from("relative.txt")],
            vec![
                list.clone(),
                PathBuf::from(format!("{}:other.txt", list.display())),
            ],
        ] {
            assert!(
                engine
                    .handle(&json!({"op":"import", "paths":paths}))
                    .is_err()
            );
        }
        assert!(engine.downloads.is_none());
        assert_eq!(fs::read(&list)?, b"https://example.invalid/a");
        Ok(())
    }

    #[test]
    fn browser_handoff_never_queues_and_respects_the_existing_draft() -> Result<()> {
        let mut engine = Engine::default();
        let mut request = json!({"op":"browser","existing":"https://example.invalid/original",
            "links":"https://example.invalid/one\rhttp://example.invalid/two#fragment"});
        let draft = engine.handle(&request)?;
        assert_eq!(draft["count"], 2);
        assert_eq!(draft["existing"], 1);
        assert_eq!(draft["insecure"], 1);
        assert!(!draft["links"].as_str().unwrap().contains('#'));
        for invalid in [
            "https://example.invalid/original#again",
            "https://user@example.invalid/",
            "https://example.invalid/good\rfile:///not-a-link",
            "",
        ] {
            request["links"] = json!(invalid);
            assert!(engine.handle(&request).is_err());
        }
        request["links"] = json!(
            (0..500)
                .map(|i| format!("https://example.invalid/{i}"))
                .collect::<Vec<_>>()
                .join("\r")
        );
        assert!(engine.handle(&request).is_err());
        assert!(engine.downloads.is_none());
        Ok(())
    }

    #[test]
    fn an_unsaved_review_cannot_be_added_by_a_later_retry() -> Result<()> {
        let dir = tempfile::tempdir_in(std::env::current_dir()?)?;
        let mut downloads = Downloads::open(dir.path())?;
        let review = downloads.review(&json!({"links":"https://example.invalid/a\rhttps://example.invalid/b", "folder":dir.path()}))?;
        assert_eq!(review["count"], 2);
        let path = downloads.path.clone();
        downloads.path = dir.path().join("unavailable").join("queue.json");
        assert!(
            downloads
                .commit(&json!({"token":review["token"],"confirmed":true}))
                .is_err()
        );
        downloads.path = path;
        downloads.persist()?;
        assert!(downloads.queue.jobs.is_empty() && downloads.queue.paused);
        assert!(
            Queue::load(&downloads.path, PathBuf::new())?
                .jobs
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn review_does_not_start_a_batch_if_the_pause_decision_changes() -> Result<()> {
        let dir = tempfile::tempdir_in(std::env::current_dir()?)?;
        let mut downloads = Downloads::open(dir.path())?;
        downloads.handle(&json!({"op":"pause_queue"}))?;
        let review =
            downloads.review(&json!({"links":"https://example.invalid/a", "folder":dir.path()}))?;
        downloads.handle(&json!({"op":"resume_queue", "confirmed":true}))?;
        assert!(
            downloads
                .commit(&json!({"token":review["token"],"confirmed":true}))
                .is_err()
        );
        assert!(downloads.queue.jobs.is_empty() && downloads.active.is_empty());
        Ok(())
    }

    #[test]
    fn folder_and_clipboard_actions_do_not_require_running_a_job() -> Result<()> {
        let dir = tempfile::tempdir_in(std::env::current_dir()?)?;
        let mut downloads = Downloads::open(dir.path())?;
        downloads.handle(&json!({"op":"pause_queue"}))?;
        let mut change = json!({"op":"location", "folder":dir.path()});
        assert!(downloads.handle(&change).is_err());
        change["confirmed"] = json!(true);
        downloads.handle(&change)?;
        assert_eq!(
            Queue::load(&downloads.path, PathBuf::new())?.folder,
            dir.path()
        );
        let link = "https://example.invalid/file?private=example";
        downloads.queue.add(link, "", "", 0)?;
        let id = downloads.queue.jobs[0].id;
        let reveal = downloads.handle(&json!({"op":"reveal","id":id}))?;
        assert_eq!(reveal["folder"], json!(dir.path()));
        assert!(reveal["file"].is_null());
        let mut copy = json!({"op":"copy_link","id":id});
        assert!(downloads.handle(&copy).is_err());
        copy["confirmed"] = json!(true);
        assert_eq!(downloads.handle(&copy)?, link);
        assert!(!downloads.snapshot(None).to_string().contains("private="));
        assert!(downloads.active.is_empty());
        Ok(())
    }

    #[test]
    fn clearing_history_rechecks_the_completed_ids_and_preserves_entries_on_write_failure()
    -> Result<()> {
        let dir = tempfile::tempdir_in(std::env::current_dir()?)?;
        let mut downloads = Downloads::open(dir.path())?;
        downloads.queue.folder = dir.path().to_owned();
        downloads.queue.add(
            "https://example.invalid/a\nhttps://example.invalid/b",
            "",
            "",
            0,
        )?;
        downloads.queue.paused = true;
        let ids = downloads
            .queue
            .jobs
            .iter_mut()
            .map(|job| {
                finish(job, Ok(Some(("a".repeat(64), 1))), false, 2, 100);
                job.id
            })
            .collect::<Vec<_>>();
        let mut request = json!({"op":"clear","ids":[ids[0]],"confirmed":true});
        assert!(downloads.handle(&request).is_err());
        request["ids"] = json!(ids);
        let path = downloads.path.clone();
        downloads.path = dir.path().join("unavailable").join("queue.json");
        assert!(downloads.handle(&request).is_err());
        assert_eq!(downloads.queue.jobs.len(), 2);
        downloads.path = path;
        downloads.handle(&request)?;
        assert!(
            Queue::load(&downloads.path, PathBuf::new())?
                .jobs
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn forgetting_an_unavailable_task_keeps_its_unverified_files() -> Result<()> {
        let dir = tempfile::tempdir_in(std::env::current_dir()?)?;
        let mut downloads = Downloads::open(dir.path())?;
        downloads.queue.folder = dir.path().to_owned();
        downloads
            .queue
            .add("https://example.invalid/f", "", "", 0)?;
        let first = &downloads.queue.jobs[0];
        let part = first.part();
        fs::write(&part, b"keep")?;
        let mut request = json!({"id":first.id});
        assert!(downloads.edit("forget", &request).is_err());
        request["confirmed"] = json!(true);
        assert!(downloads.edit("remove", &request).is_err());
        downloads.edit("forget", &request)?;
        assert!(downloads.queue.jobs.is_empty());
        assert_eq!(fs::read(part)?, b"keep");
        Ok(())
    }

    #[test]
    fn restored_queue_never_starts_without_resume_and_keeps_individual_pauses() -> Result<()> {
        let dir = tempfile::tempdir_in(std::env::current_dir()?)?;
        let mut q = Queue::new(dir.path().to_owned());
        q.add("https://example.invalid/a", "", "", 0)?;
        let id = q.jobs[0].id;
        fs::write(dir.path().join("queue.json"), serde_json::to_vec(&q)?)?;
        let mut engine = Downloads::open(dir.path())?;
        assert!(engine.queue.paused);
        assert!(engine.handle(&json!({"op":"resume_queue"})).is_err());
        engine.handle(&json!({"op":"pause", "id":id}))?;
        engine.handle(&json!({"op":"resume_queue","confirmed":true}))?;
        assert!(engine.active.is_empty());
        assert_eq!(engine.queue.jobs[0].state, State::Paused);
        Ok(())
    }

    #[test]
    fn closing_preserves_idle_preferences_but_pauses_scheduled_work() -> Result<()> {
        let dir = tempfile::tempdir_in(std::env::current_dir()?)?;
        let mut downloads = Downloads::open(dir.path())?;
        let close = json!({"op":"shutdown"});
        downloads.handle(&close)?;
        assert!(!downloads.queue.paused);
        downloads.queue.folder = dir.path().to_owned();
        downloads
            .queue
            .add("https://example.invalid/a", "", "", i64::MAX)?;
        downloads.handle(&close)?;
        let saved = Queue::load(&downloads.path, PathBuf::new())?;
        assert!(saved.paused);
        assert_eq!(saved.jobs[0].start, i64::MAX);
        assert!(downloads.active.is_empty());
        Ok(())
    }

    #[test]
    fn only_network_interruptions_schedule_a_retry() {
        let mut job = Job {
            id: 1,
            link: "https://example.invalid/file".into(),
            target: "file".into(),
            state: State::Ready,
            expected: String::new(),
            retries: 0,
            start: 0,
        };
        finish(
            &mut job,
            Err(io::Error::from(io::ErrorKind::TimedOut).into()),
            false,
            2,
            100,
        );
        assert_eq!((job.retries, job.start), (1, 105));
        finish(
            &mut job,
            Err(anyhow::anyhow!("SHA-256 mismatch")),
            false,
            2,
            105,
        );
        assert!(matches!(job.state, State::Failed(_)));
    }
}
