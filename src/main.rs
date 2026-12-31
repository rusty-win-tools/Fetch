#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod browser;
mod model;
#[cfg(test)]
mod tests;
mod transfer;
mod views;

use chrono::Local;
use model::{Queue, State};
use pulse_ui::{self as ui, Shell, eframe, egui::*};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use transfer::Progress;

fn main() {
    if !browser::handle() {
        ui::run("Fetch", Fetch::new)
    }
}

struct Running {
    stop: Arc<AtomicBool>,
    updates: Arc<ui::Latest<Progress>>,
    last: Progress,
    handle: JoinHandle<anyhow::Result<Option<(String, u64)>>>,
}

#[derive(Default)]
struct Draft {
    links: String,
    name: String,
    sha: String,
    time: String,
}

enum Confirm {
    Remove(u64),
    Restart(u64),
    Clear,
}

struct Fetch {
    shell: Shell,
    page: usize,
    queue: Queue,
    draft: Draft,
    running: HashMap<u64, Running>,
    selected: Option<u64>,
    filter: String,
    status: usize,
    browser: usize,
    extension_id: String,
    installed: [Option<String>; 2],
    inbox_check: Instant,
    error: Option<String>,
    locked: bool,
    dirty: bool,
    confirm: Option<Confirm>,
    closing: bool,
}

impl Fetch {
    fn new(_: &eframe::CreationContext<'_>, shell: Shell) -> Self {
        let mut downloads =
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("Downloads");
        if !downloads.is_dir() {
            downloads = shell.dir.clone()
        }
        let data = Queue::load(&shell.dir.join("queue.json"), downloads.clone());
        let error=data.as_ref().err().map(|e|format!("The saved queue could not be read. No changes will be saved. Move or repair queue.json and reopen Fetch. {e}"));
        let installed = std::array::from_fn(|i| browser::installed(&shell.dir, i));
        Self {
            shell,
            page: 0,
            queue: data.unwrap_or_else(|_| Queue::new(downloads)),
            draft: Draft::default(),
            running: HashMap::new(),
            selected: None,
            filter: String::new(),
            status: 0,
            browser: 0,
            extension_id: installed[0].clone().unwrap_or_default(),
            installed,
            inbox_check: Instant::now(),
            locked: error.is_some(),
            error,
            dirty: false,
            confirm: None,
            closing: false,
        }
    }
    fn save_queue(&mut self) {
        if !self.dirty || self.locked {
            return;
        }
        let path = self.shell.dir.join("queue.json");
        let saved = serde_json::to_vec(&self.queue)
            .map_err(std::io::Error::other)
            .and_then(|s| ui::save(&path, s));
        if let Err(e) = saved {
            self.error = Some(format!("Could not save queue: {e}. Scheduling is paused."));
            self.locked = true;
        } else {
            self.dirty = false;
        }
    }
    fn tick(&mut self, ctx: &Context) {
        let now = Local::now().timestamp();
        let mut done = Vec::new();
        for (&id, w) in &mut self.running {
            if let Some(p) = w.updates.take() {
                w.last = p;
            }
            if w.handle.is_finished() {
                done.push(id)
            }
        }
        for id in done {
            let worker = self.running.remove(&id).unwrap();
            let Some(job) = self.queue.jobs.iter_mut().find(|j| j.id == id) else {
                continue;
            };
            let result = worker
                .handle
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Download worker stopped")));
            job.state = match result {
                Ok(Some((hash, bytes))) => {
                    self.shell
                        .notice(format!("Saved {}   /   {}", job.name(), ui::bytes(bytes)));
                    State::Complete {
                        hash,
                        bytes,
                        at: now,
                    }
                }
                _ if worker.stop.load(Ordering::Relaxed) => job.state.clone(),
                Ok(None) => State::Paused,
                Err(e)
                    if job.retries < self.queue.attempts
                        && (e.is::<reqwest::Error>()
                            || e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                                matches!(
                                    e.kind(),
                                    std::io::ErrorKind::TimedOut
                                        | std::io::ErrorKind::UnexpectedEof
                                        | std::io::ErrorKind::ConnectionReset
                                        | std::io::ErrorKind::Other
                                )
                            })) =>
                {
                    job.start = now + (5 << job.retries.min(8));
                    job.retries += 1;
                    self.shell
                        .notice(format!("Retry {} scheduled: {e}", job.retries));
                    State::Ready
                }
                Err(e) => State::Failed(format!("{e:#}")),
            };
            self.dirty = true;
        }
        self.save_queue();
        if self.closing {
            if self.running.is_empty() {
                ctx.send_viewport_cmd(ViewportCommand::Close)
            }
            return;
        }
        while self.running.len() < self.queue.slots && !self.locked {
            let Some(job) = self
                .queue
                .ready(now, |id| self.running.contains_key(&id))
                .cloned()
            else {
                break;
            };
            let id = job.id;
            let limit = self.queue.limit;
            let stop = Arc::new(AtomicBool::new(false));
            let updates = ui::Latest::new(ctx);
            let (cancel, events) = (stop.clone(), updates.clone());
            let repaint = ctx.clone();
            let handle = thread::spawn(move || {
                let result = transfer::transfer(&job, limit, &cancel, |p| events.post(p));
                repaint.request_repaint();
                result
            });
            self.running.insert(
                id,
                Running {
                    handle,
                    stop,
                    updates,
                    last: Progress {
                        phase: "Starting",
                        ..Default::default()
                    },
                },
            );
        }
    }
    fn input(&mut self, ctx: &Context) {
        let files = ui::dropped(ctx);
        if !files.is_empty() {
            self.import(&files)
        }
        if self.inbox_check <= Instant::now() {
            self.inbox_check = Instant::now() + Duration::from_secs(1);
            match browser::receive(&self.shell.dir) {
                Ok(links) if !links.is_empty() => {
                    self.append(&links.join("\n"));
                    self.shell
                        .notice("Browser link received. Review it before queuing.");
                    ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(
                        UserAttentionType::Informational,
                    ));
                }
                Err(e) => self.error = Some(format!("Browser inbox: {e}")),
                _ => {}
            }
        }
    }
    fn import(&mut self, files: &[PathBuf]) {
        match model::imported(files) {
            Ok(text) => self.append(&text),
            Err(e) => self.error = Some(format!("Could not import links: {e:#}")),
        }
    }
    fn append(&mut self, text: &str) {
        if !self.draft.links.is_empty() {
            self.draft.links.push('\n')
        }
        self.draft.links.push_str(text);
        self.page = 1;
    }
}

impl eframe::App for Fetch {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.running.is_empty() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.closing = true;
            for worker in self.running.values() {
                worker.stop.store(true, Ordering::Relaxed)
            }
        }
        if !self.closing {
            self.input(ctx)
        }
        self.tick(ctx);
        self.draw(ctx);
        self.save_queue();
        ctx.request_repaint_after(if self.running.is_empty() {
            Duration::from_secs(1)
        } else {
            Duration::from_millis(250)
        });
    }
}
