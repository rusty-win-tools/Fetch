use super::*;
use anyhow::Result;
use rfd::FileDialog;

const PAGES: [(&str, &str); 5] = [
    ("\u{e896}", "Downloads"),
    ("\u{e710}", "Add links"),
    ("\u{e81c}", "History"),
    ("\u{e774}", "Browser"),
    ("\u{e713}", "Preferences"),
];

impl Fetch {
    pub fn draw(&mut self, ctx: &Context) {
        self.shell
            .nav(ctx, &mut self.page, &PAGES, "Ctrl+N  Add links");
        if self.confirm.is_none() && ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::N)) {
            self.page = 1;
        }
        let t = self.shell.t;
        ui::body(t).show(ctx, |u| {
            ui::header(u, PAGES[self.page].1, |u| {
                if self.page == 0 && ui::primary(u, t, "Add links").clicked() {
                    self.page = 1;
                }
                if self.page == 2 && u.button("Clear history").clicked() {
                    self.confirm = Some(Confirm::Clear)
                }
                if self.page == 1
                    && u.button("Import list").clicked()
                    && let Some(paths) = FileDialog::new()
                        .add_filter("Links", &["txt", "url"])
                        .pick_files()
                {
                    self.import(&paths)
                }
                if self.page <= 1
                    && u.button(if self.queue.paused {
                        "Resume queue"
                    } else {
                        "Pause queue"
                    })
                    .clicked()
                {
                    self.queue.paused = !self.queue.paused;
                    if self.queue.paused {
                        for w in self.running.values() {
                            w.stop.store(true, Ordering::Relaxed);
                        }
                    }
                    self.dirty = true;
                }
            });
            if let Some(error) = self.error.clone() {
                ui::panel(u, t, |u| {
                    u.colored_label(t.danger, error);
                    if !self.locked && u.button("Dismiss").clicked() {
                        self.error = None
                    }
                    if self.locked && u.button("Show data folder").clicked() {
                        let _ = ui::native::reveal(&self.shell.dir);
                    }
                });
            }
            if self.closing {
                u.label("Pausing downloads and saving progress...");
                return;
            }
            u.add_enabled_ui(!self.locked, |u| {
                if self.page == 0 || self.page == 2 {
                    self.list(u, self.page == 2)
                } else {
                    ScrollArea::vertical()
                        .id_salt(self.page)
                        .auto_shrink([false, false])
                        .show(u, |u| match self.page {
                            1 => self.add(u),
                            3 => self.browser_view(u),
                            _ => self.preferences(u),
                        });
                }
            });
        });
        self.confirmation(ctx);
        self.shell.finish(ctx);
    }
    fn list(&mut self, u: &mut Ui, history: bool) {
        let t = self.shell.t;
        let now = Local::now().timestamp();
        if !history {
            let rate = self.running.values().map(|w| w.last.speed).sum();
            let queued = self
                .queue
                .jobs
                .iter()
                .filter(|j| j.state == State::Ready && !self.running.contains_key(&j.id))
                .count();
            let paused = self
                .queue
                .jobs
                .iter()
                .filter(|j| matches!(j.state, State::Failed(_) | State::Paused))
                .count();
            let values = [
                (
                    "Transferring",
                    format!("{} / {}", self.running.len(), self.queue.slots),
                ),
                ("Waiting", queued.to_string()),
                ("Stopped", paused.to_string()),
                ("Total speed", format!("{}/s", ui::bytes(rate))),
            ];
            u.columns(4, |cols| {
                for (column, (label, value)) in cols.iter_mut().zip(values) {
                    ui::panel(column, t, |u| {
                        u.label(ui::small(t, label));
                        u.add(Label::new(ui::section(value.clone()).color(t.accent)).truncate())
                            .on_hover_text(value);
                    });
                }
            });
        }
        u.horizontal(|u| {
            ui::search(
                u,
                &mut self.filter,
                "Filter by name or host",
                u.available_width() - 220.,
            );
            if !history {
                let statuses = ["All transfers", "Active", "Scheduled", "Paused", "Failed"];
                ComboBox::from_id_salt("status")
                    .selected_text(statuses[self.status])
                    .show_ui(u, |u| {
                        for (i, s) in statuses.iter().enumerate() {
                            u.selectable_value(&mut self.status, i, *s);
                        }
                    });
            }
        });
        if self.queue.paused && !history {
            u.colored_label(t.warning, "Queue paused. Scheduled starts will wait.");
        }
        let query = self.filter.to_lowercase();
        let mut rows = self
            .queue
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, j)| {
                j.complete() == history
                    && (query.is_empty()
                        || j.name().to_lowercase().contains(&query)
                        || j.link.to_lowercase().contains(&query))
                    && (history
                        || match self.status {
                            1 => self.running.contains_key(&j.id),
                            2 => j.state == State::Ready && j.start > now,
                            3 => j.state == State::Paused,
                            4 => matches!(j.state, State::Failed(_)),
                            _ => true,
                        })
            })
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        if history {
            rows.sort_by_key(|&i| match self.queue.jobs[i].state {
                State::Complete { at, .. } => -at,
                _ => 0,
            });
        }
        if rows.is_empty() {
            let (title, detail) = if !self.filter.is_empty() || (!history && self.status != 0) {
                ("No matching items", "Clear the filter to see more.")
            } else if history {
                (
                    "Nothing finished yet",
                    "Completed downloads, their sizes and SHA-256 hashes appear here.",
                )
            } else {
                (
                    "Ready for links",
                    "Choose Add links, drop a .url shortcut or text list, or connect your browser.",
                )
            };
            ui::empty(u, t, "\u{e896}", title, detail);
            if !history && self.queue.jobs.iter().all(|j| j.complete()) {
                u.vertical_centered(|u| {
                    if ui::primary(u, t, "Add a download").clicked() {
                        self.page = 1;
                    }
                });
            }
            return;
        }
        let selected = rows
            .iter()
            .copied()
            .find(|&i| self.selected == Some(self.queue.jobs[i].id))
            .unwrap_or(rows[0]);
        self.selected = Some(self.queue.jobs[selected].id);
        let h = u.available_height();
        ScrollArea::vertical()
            .id_salt(("queue", history))
            .auto_shrink([false, false])
            .max_height((h * 0.55).max(80.))
            .show_rows(u, 62., rows.len(), |u, range| {
                for &i in &rows[range] {
                    let job = &self.queue.jobs[i];
                    let desc = if let Some(w) = self.running.get(&job.id) {
                        let p = &w.last;
                        let eta = match p.total {
                            Some(total) if p.speed > 0 => {
                                format!("  /  {} s left", total.saturating_sub(p.bytes) / p.speed)
                            }
                            _ => String::new(),
                        };
                        let amount = p
                            .total
                            .map(|n| {
                                format!(
                                    " of {} ({:.0}%)",
                                    ui::bytes(n),
                                    100. * p.bytes as f64 / n.max(1) as f64
                                )
                            })
                            .unwrap_or_default();
                        format!(
                            "{}  /  {}{}  /  {}/s{eta}",
                            p.phase,
                            ui::bytes(p.bytes),
                            amount,
                            ui::bytes(p.speed)
                        )
                    } else {
                        match &job.state {
                            State::Complete { at, bytes, .. } => format!(
                                "{}  /  {}  /  {}",
                                model::time_label(*at),
                                ui::bytes(*bytes),
                                job.target.display()
                            ),
                            State::Paused => "Paused".into(),
                            State::Ready if job.start > now => format!(
                                "{}  /  {}",
                                if job.retries > 0 {
                                    "Retry"
                                } else {
                                    "Scheduled"
                                },
                                model::time_label(job.start)
                            ),
                            State::Ready => "Queued".into(),
                            State::Failed(e) => format!("Failed  /  {e}"),
                        }
                    };
                    if ui::item(u, t, job.name(), &desc, selected == i).clicked() {
                        self.selected = Some(job.id);
                    }
                }
            });
        ScrollArea::vertical()
            .id_salt(("inspector", selected))
            .auto_shrink([false, true])
            .show(u, |u| {
                self.details(u, selected);
            });
    }
    fn details(&mut self, u: &mut Ui, index: usize) {
        let t = self.shell.t;
        let job = &mut self.queue.jobs[index];
        let id = job.id;
        let mut promote = false;
        ui::panel(u, t, |u| {
            u.horizontal_wrapped(|u| {
                if let Some(w) = self.running.get(&id) {
                    if u.add_enabled(!w.stop.load(Ordering::Relaxed), Button::new("Pause"))
                        .clicked()
                    {
                        job.state = State::Paused;
                        self.dirty = true;
                        w.stop.store(true, Ordering::Relaxed);
                    }
                } else if !job.complete() {
                    if job.state == State::Ready && job.start <= Local::now().timestamp() {
                        if u.button("Pause").clicked() {
                            job.state = State::Paused;
                            self.dirty = true;
                        }
                    } else if ui::primary(
                        u,
                        t,
                        if job.state == State::Ready {
                            "Start now"
                        } else {
                            "Resume"
                        },
                    )
                    .clicked()
                    {
                        job.state = State::Ready;
                        job.start = 0;
                        job.retries = 0;
                        self.dirty = true;
                    }
                    if index > 0 && u.button("Move to front").clicked() {
                        promote = true
                    }
                    if u.button("Restart").clicked() {
                        self.confirm = Some(Confirm::Restart(id))
                    }
                }
                if !self.running.contains_key(&id) && u.button("Remove").clicked() {
                    self.confirm = Some(Confirm::Remove(id))
                }
                if u.button("Show in folder").clicked() {
                    let path = if job.complete() {
                        &job.target
                    } else {
                        job.target.parent().unwrap()
                    };
                    if let Err(e) = ui::native::reveal(path) {
                        self.error = Some(format!("Cannot reveal: {e}"))
                    }
                }
                if u.button("Copy URL").clicked() {
                    u.ctx().copy_text(job.link.clone());
                }
            });
            if let Some(w) = self.running.get(&id)
                && let Some(total) = w.last.total
            {
                ui::meter(u, t, w.last.bytes as f32 / total.max(1) as f32, t.accent);
            }
            let host = model::parse_link(&job.link)
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned))
                .unwrap_or_default();
            ui::property(u, t, "Source", &host);
            ui::property(u, t, "Destination", &job.target.display().to_string());
            match &job.state {
                State::Failed(e) => {
                    u.colored_label(t.danger, e);
                }
                State::Complete { hash, .. } => {
                    ui::property(u, t, "SHA-256", hash);
                    if u.button("Copy checksum").clicked() {
                        u.ctx().copy_text(hash.clone())
                    }
                }
                _ if !job.expected.is_empty() => {
                    ui::property(u, t, "Expected SHA-256", &job.expected)
                }
                _ => {}
            }
        });
        if promote {
            let j = self.queue.jobs.remove(index);
            self.queue.jobs.insert(0, j);
            self.dirty = true;
        }
    }
    fn folder(&mut self, u: &mut Ui) {
        u.horizontal(|u| {
            if u.button("Choose folder").clicked()
                && let Some(folder) = FileDialog::new()
                    .set_directory(&self.queue.folder)
                    .pick_folder()
            {
                self.queue.folder = folder;
                self.dirty = true;
            }
            let path = self.queue.folder.display().to_string();
            u.add(Label::new(&path).truncate()).on_hover_text(path);
        });
    }
    fn add(&mut self, u: &mut Ui) {
        let t = self.shell.t;
        ui::panel(u, t, |u| {
            u.horizontal(|u| {
                u.label(ui::section("Download links"));
                ui::badge(
                    u,
                    t,
                    &format!(
                        "{} links",
                        self.draft
                            .links
                            .lines()
                            .filter(|s| !s.trim().is_empty())
                            .count()
                    ),
                );
                if u.button("Clear").clicked() {
                    self.draft = Draft::default();
                }
            });
            u.add(
                TextEdit::multiline(&mut self.draft.links)
                    .hint_text("Paste HTTP or HTTPS links, one per line")
                    .desired_rows(5)
                    .desired_width(f32::INFINITY),
            );
            self.folder(u);
            ui::property(u, t, "Collision policy", "Keep both files. Never replace.");
        });
        ui::panel(u, t, |u| {
            u.label(ui::section("Schedule and verify"));
            u.horizontal_wrapped(|u| {
                u.add(
                    TextEdit::singleline(&mut self.draft.time)
                        .desired_width(205.)
                        .hint_text("YYYY-MM-DD HH:MM"),
                );
                for (label, minutes) in [("Now", 0), ("In 1 hour", 60), ("Tomorrow", 1440)] {
                    if u.button(label).clicked() {
                        self.draft.time = if minutes == 0 {
                            String::new()
                        } else {
                            model::time_label(Local::now().timestamp() + minutes * 60)
                        };
                    }
                }
            });
            u.label(ui::small(
                t,
                "Local time. Leave blank to queue now. Keep Fetch open to start on time.",
            ));
            for (text, hint) in [
                (&mut self.draft.name, "Optional file name for one link"),
                (&mut self.draft.sha, "Optional SHA-256 for one link"),
            ] {
                u.add(
                    TextEdit::singleline(text)
                        .desired_width(f32::INFINITY)
                        .hint_text(hint),
                );
            }
            if ui::primary(
                u,
                t,
                if self.draft.time.is_empty() {
                    "Add to queue"
                } else {
                    "Schedule downloads"
                },
            )
            .clicked()
            {
                match model::schedule(&self.draft.time).and_then(|start| {
                    self.queue.add(
                        &self.draft.links,
                        self.draft.name.trim(),
                        self.draft.sha.trim(),
                        start,
                    )
                }) {
                    Ok(count) => {
                        self.selected = Some(self.queue.jobs[self.queue.jobs.len() - count].id);
                        self.error = None;
                        self.shell.notice(format!("Added {count} to the queue"));
                        self.dirty = true;
                        self.page = 0;
                        self.status = 0;
                        self.filter.clear();
                        self.draft = Draft::default();
                    }
                    Err(e) => self.error = Some(format!("{e:#}")),
                }
            }
        });
    }
    fn preferences(&mut self, u: &mut Ui) {
        let t = self.shell.t;
        ui::panel(u, t, |u| {
            u.label(ui::section("Download location"));
            self.folder(u);
            u.label(ui::small(t,"Queued files keep their original folder. Choose NTFS for Internet zone information."));
        });
        ui::panel(u, t, |u| {
            u.label(ui::section("Queue limits"));
            self.dirty |= u
                .add(Slider::new(&mut self.queue.slots, 1..=8).text("Concurrent downloads"))
                .changed();
            self.dirty |= u
                .add(Slider::new(&mut self.queue.attempts, 0..=8).text("Automatic network retries"))
                .changed();
            u.horizontal_wrapped(|u| {
                self.dirty |= u
                    .add(
                        DragValue::new(&mut self.queue.limit)
                            .range(0..=1024000)
                            .speed(64),
                    )
                    .changed();
                u.label("KiB/s per transfer (0 = unlimited)");
            });
            u.label(ui::small(t,"Speed limits apply to new or resumed transfers. Existing downloads finish if you reduce the slot count."));
        });
        ui::panel(u, t, |u| {
            u.label(ui::section("Private data"));
            u.label("The queue, links (including query strings) and completion history are saved locally. Remove items to forget them. Fetch never runs a downloaded file.");
            if u.button("Open Fetch data folder").clicked()
                && let Err(e) = ui::native::reveal(&self.shell.dir)
            {
                self.error = Some(e.to_string())
            }
        });
    }
    fn browser_view(&mut self, u: &mut Ui) {
        let t = self.shell.t;
        ui::panel(u, t, |u| {
            u.label(ui::section("1   Load the browser extension"));
            for (i, name) in browser::BROWSERS.iter().enumerate() {
                u.horizontal(|u| {
                    if u.selectable_value(&mut self.browser, i, *name).changed() {
                        self.extension_id = self.installed[i].clone().unwrap_or_default();
                    }
                    if self.installed[i].is_some() {
                        ui::badge(u, t, "Connected")
                    }
                });
            }
            u.label("Export the built-in extension, open the browser's Extensions page, enable Developer mode and choose Load unpacked. Select the exported folder.");
            u.horizontal_wrapped(|u| {
                if ui::primary(u, t, "Export extension").clicked() {
                    match browser::export(&self.shell.dir) {
                        Ok(path) => {
                            u.ctx().copy_text(path.display().to_string());
                            self.shell.notice("Extension folder path copied");
                            let _ = ui::native::reveal(&path);
                        }
                        Err(e) => self.error = Some(e.to_string()),
                    }
                }
                if u.button("Copy extensions page").clicked() {
                    u.ctx().copy_text(
                        if self.browser == 0 {
                            "edge://extensions"
                        } else {
                            "chrome://extensions"
                        }
                        .to_owned(),
                    );
                    self.shell.notice("Paste the address into your browser");
                }
            });
        });
        ui::panel(u, t, |u| {
            u.label(ui::section("2   Connect this copy of Fetch"));
            u.label("Paste the ID from the extension details. This writes a current-user native messaging registration for the selected browser.");
            u.add(
                TextEdit::singleline(&mut self.extension_id)
                    .desired_width(f32::INFINITY)
                    .hint_text("32-letter extension ID"),
            );
            u.horizontal(|u| {
                for (action, label) in [(true, "Connect"), (false, "Disconnect")] {
                    if u.add_enabled(
                        action || self.installed[self.browser].is_some(),
                        Button::new(label),
                    )
                    .clicked()
                    {
                        match browser::set(
                            &self.shell.dir,
                            self.browser,
                            action.then_some(self.extension_id.trim()),
                        ) {
                            Ok(()) => {
                                self.installed[self.browser] =
                                    browser::installed(&self.shell.dir, self.browser);
                                self.error = None;
                                self.shell.notice("Browser registration updated");
                            }
                            Err(e) => self.error = Some(format!("{e:#}")),
                        }
                    }
                }
            });
            u.label(ui::small(t,"Right-click a link or page and choose Send to Rusty Fetch. Review the address here before adding it. Cookies and browser logins are not transferred. Disconnect before moving the EXE."));
        });
    }
    fn confirmation(&mut self, ctx: &Context) {
        let Some(action) = self.confirm.as_ref() else {
            return;
        };
        let (title, body) = match action {
            Confirm::Remove(_) => (
                "Remove this item?",
                "Forget its link and discard any unfinished transfer. Completed files are kept.",
            ),
            Confirm::Restart(_) => (
                "Start from the beginning?",
                "Discard the saved part and download the file from byte zero.",
            ),
            Confirm::Clear => (
                "Clear download history?",
                "Remove finished entries and their links. Files on disk are kept.",
            ),
        };
        let mut yes = false;
        let close = ui::dialog(ctx, self.shell.t, title, |u| {
            u.label(body);
            u.horizontal(|u| {
                yes = ui::primary(u, self.shell.t, "Confirm").clicked();
                u.button("Cancel").clicked() || yes
            })
            .inner
        });
        if close {
            let action = self.confirm.take().unwrap();
            if yes && let Err(e) = self.apply(action) {
                self.error = Some(format!("{e:#}"))
            }
        }
    }
    fn apply(&mut self, action: Confirm) -> Result<()> {
        match action {
            Confirm::Clear => self.queue.jobs.retain(|j| !j.complete()),
            Confirm::Restart(id) | Confirm::Remove(id) => {
                anyhow::ensure!(
                    !self.running.contains_key(&id),
                    "Pause this download first."
                );
                let Some(i) = self.queue.jobs.iter().position(|j| j.id == id) else {
                    return Ok(());
                };
                let j = &mut self.queue.jobs[i];
                if !j.complete() {
                    j.clear_partial()?
                }
                if matches!(action, Confirm::Remove(_)) {
                    self.queue.jobs.remove(i);
                } else {
                    j.start = 0;
                    j.retries = 0;
                    j.state = State::Ready;
                }
            }
        }
        self.dirty = true;
        Ok(())
    }
}
