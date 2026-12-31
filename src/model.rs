use anyhow::{Context, Result, bail, ensure};
use chrono::{Local, NaiveDateTime, TimeZone};
use percent_encoding::percent_decode_str;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

pub const MAX_LINKS: usize = 500;

pub fn parse_link(s: &str) -> Result<Url> {
    ensure!(
        s.len() <= 8192 && !s.chars().any(char::is_control),
        "Invalid or very long link"
    );
    let mut url = Url::parse(s.trim()).context("Enter a complete HTTP or HTTPS link")?;
    ensure!(
        matches!(url.scheme(), "https" | "http") && url.host().is_some(),
        "Only HTTP and HTTPS links are supported"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "Links with embedded logins are not supported"
    );
    url.set_fragment(None);
    Ok(url)
}

fn valid_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim()
        .to_uppercase();
    !name.is_empty()
        && name.encode_utf16().count() <= 200
        && !name.ends_with([' ', '.'])
        && !name.starts_with(' ')
        && !name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        && !matches!(
            stem.as_str(),
            "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
        )
        && !(["COM", "LPT"].iter().any(|s| {
            stem.strip_prefix(s).is_some_and(|v| {
                v.chars().count() == 1
                    && v.contains([
                        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³',
                    ])
            })
        }))
}

fn suggested(url: &Url) -> String {
    let raw = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .unwrap_or("");
    let name: String = percent_decode_str(raw)
        .decode_utf8_lossy()
        .chars()
        .take(150)
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    if valid_name(&name) {
        name
    } else {
        "download.bin".to_owned()
    }
}

pub fn schedule(input: &str) -> Result<i64> {
    if input.trim().is_empty() {
        return Ok(0);
    }
    let dt = NaiveDateTime::parse_from_str(input.trim(), "%Y-%m-%d %H:%M")
        .context("Use local time: YYYY-MM-DD HH:MM")?;
    let when = Local
        .from_local_datetime(&dt)
        .single()
        .context("Ambiguous or missing clock time. Choose a different time.")?
        .timestamp();
    ensure!(
        when > Local::now().timestamp(),
        "The scheduled time must be in the future"
    );
    Ok(when)
}

pub fn time_label(stamp: i64) -> String {
    Local
        .timestamp_opt(stamp, 0)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub enum State {
    Ready,
    Paused,
    Failed(String),
    Complete { hash: String, bytes: u64, at: i64 },
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Job {
    pub id: u64,
    pub link: String,
    pub target: PathBuf,
    pub expected: String,
    pub start: i64,
    pub retries: u8,
    pub state: State,
}

impl Job {
    pub fn name(&self) -> &str {
        self.target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Unknown")
    }
    pub fn part(&self) -> PathBuf {
        self.target
            .with_file_name(format!(".rusty-{:016x}.part", self.id))
    }
    pub fn note(&self) -> PathBuf {
        self.part().with_added_extension("json")
    }
    pub fn complete(&self) -> bool {
        matches!(self.state, State::Complete { .. })
    }
    pub fn clear_partial(&self) -> Result<()> {
        for path in [self.part(), self.note()] {
            if path.try_exists()? {
                ensure!(path.symlink_metadata()?.is_file(), "Not an ordinary file");
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub struct Queue {
    pub folder: PathBuf,
    pub slots: usize,
    pub limit: u32,
    pub attempts: u8,
    pub jobs: Vec<Job>,
    pub paused: bool,
}

impl Queue {
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            slots: 3,
            limit: 0,
            attempts: 2,
            jobs: Vec::new(),
            paused: false,
        }
    }
    pub fn load(path: &Path, default: PathBuf) -> Result<Self> {
        if !path.try_exists()? {
            return Ok(Self::new(default));
        }
        ensure!(fs::metadata(path)?.len() < 64 << 20, "Queue exceeds 64 MiB");
        let q: Self = serde_json::from_slice(&fs::read(path)?)?;
        let mut seen = HashSet::new();
        ensure!(
            (1..=8).contains(&q.slots) && q.attempts <= 8 && q.jobs.len() <= 5000,
            "Unexpected queue settings"
        );
        for job in &q.jobs {
            parse_link(&job.link)?;
            ensure!(
                job.target.is_absolute() && valid_name(job.name()) && seen.insert(job.id),
                "Invalid saved task"
            );
        }
        Ok(q)
    }
    pub fn add(&mut self, links: &str, name: &str, hash: &str, start: i64) -> Result<usize> {
        let links = links
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
            .collect::<Vec<_>>();
        ensure!(
            (1..=MAX_LINKS).contains(&links.len()) && links.len() + self.jobs.len() <= 5000,
            "Enter 1-500 links. The queue holds 5,000 entries including history."
        );
        ensure!(
            links.len() == 1 || (name.is_empty() && hash.is_empty()),
            "Name and checksum apply to one file only"
        );
        ensure!(
            name.is_empty() || valid_name(name),
            "Choose a valid Windows file name, not a path"
        );
        ensure!(
            hash.is_empty() || (hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit())),
            "Enter a 64-character SHA-256 value or leave it empty"
        );
        ensure!(
            self.folder.is_absolute() && self.folder.is_dir(),
            "Choose an existing download folder"
        );
        let mut targets: HashSet<String> = self
            .jobs
            .iter()
            .filter(|j| !j.complete())
            .map(|j| j.target.to_string_lossy().to_lowercase())
            .collect();
        let mut seen: HashSet<String> = self
            .jobs
            .iter()
            .filter(|j| !j.complete())
            .map(|j| j.link.clone())
            .collect();
        let mut pending = Vec::new();
        let mut id = (chrono::Utc::now().timestamp_micros() as u64).max(
            self.jobs
                .iter()
                .map(|j| j.id)
                .max()
                .unwrap_or_default()
                .saturating_add(1),
        );
        for (i, raw) in links.iter().enumerate() {
            let url = parse_link(raw).with_context(|| format!("Link {}", i + 1))?;
            let link = url.to_string();
            ensure!(
                seen.insert(link.clone()),
                "Link {} is already queued",
                i + 1
            );
            let original = if name.is_empty() {
                suggested(&url)
            } else {
                name.to_owned()
            };
            let file = Path::new(&original);
            let mut target = self.folder.join(file);
            for suffix in 1..=10000 {
                if !target.try_exists()? && targets.insert(target.to_string_lossy().to_lowercase())
                {
                    break;
                }
                ensure!(name.is_empty(), "This name is taken. Choose a new name.");
                ensure!(suffix < 10000, "Too many name conflicts");
                let stem = file.file_stem().unwrap_or_default().to_string_lossy();
                let ext = file
                    .extension()
                    .map_or(String::new(), |x| format!(".{}", x.to_string_lossy()));
                target = self.folder.join(format!("{stem} ({suffix}){ext}"));
            }
            let job = Job {
                id,
                link,
                target,
                expected: hash.to_ascii_lowercase(),
                start,
                retries: 0,
                state: State::Ready,
            };
            ensure!(
                valid_name(job.name()) && !job.part().try_exists()? && !job.note().try_exists()?,
                "Choose a different output name and retry"
            );
            pending.push(job);
            id = id.checked_add(1).context("Queue identifier exhausted")?;
        }
        let count = pending.len();
        self.jobs.extend(pending);
        Ok(count)
    }
    pub fn ready(&self, now: i64, active: impl Fn(u64) -> bool) -> Option<&Job> {
        if self.paused {
            return None;
        }
        self.jobs
            .iter()
            .find(|j| j.state == State::Ready && j.start <= now && !active(j.id))
    }
}

pub fn imported(files: &[PathBuf]) -> Result<String> {
    let mut links = Vec::new();
    ensure!(files.len() <= 64, "Choose up to 64 files");
    for f in files {
        ensure!(
            f.metadata()?.len() <= 1024 * 1024,
            "Link files are limited to 1 MiB"
        );
        let data = fs::read_to_string(f)?;
        let text = data.trim_start_matches('\u{feff}');
        match f
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "url" => links.push(
                text.lines()
                    .find_map(|s| {
                        s.split_once('=')
                            .filter(|(k, _)| k.eq_ignore_ascii_case("url"))
                            .map(|(_, v)| v.to_owned())
                    })
                    .context("Missing internet shortcut URL")?,
            ),
            "txt" => links.extend(
                text.lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.starts_with('#'))
                    .take(MAX_LINKS + 1)
                    .map(String::from),
            ),
            _ => bail!("Choose .url shortcuts or UTF-8 .txt lists"),
        }
        ensure!(links.len() <= MAX_LINKS, "Up to 500 links per batch");
    }
    for link in &links {
        parse_link(link)?;
    }
    Ok(links.join("\n"))
}
