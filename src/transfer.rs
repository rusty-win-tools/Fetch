use crate::model::{Job, parse_link};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    StatusCode,
    blocking::{Client, Response},
    header::{
        ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_RANGE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE,
    },
    redirect::Policy,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

#[derive(Default, Clone, Debug)]
pub struct Progress {
    pub bytes: u64,
    pub total: Option<u64>,
    pub speed: u64,
    pub phase: &'static str,
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    source: String,
    resolved: String,
    validator: Option<String>,
    total: Option<u64>,
}

fn key(data: &str) -> String {
    format!("{:x}", Sha256::digest(data.as_bytes()))
}

fn validator(response: &Response) -> Option<String> {
    let headers = response.headers();
    headers
        .get(ETAG)
        .and_then(|h| h.to_str().ok())
        .filter(|s| s.starts_with('"') && s.ends_with('"') && s.len() > 1)
        .or_else(|| {
            headers
                .get(LAST_MODIFIED)
                .and_then(|h| h.to_str().ok())
                .filter(|s| s.ends_with(" GMT"))
        })
        .map(String::from)
}

fn content_range(header: &str, offset: u64, len: Option<u64>, total: Option<u64>) -> Result<u64> {
    let (range, size) = header
        .strip_prefix("bytes ")
        .and_then(|s| s.split_once('/'))
        .context("Missing range size")?;
    let (first, last) = range.split_once('-').context("Malformed resume range")?;
    let size = size.parse::<u64>()?;
    ensure!(
        size > offset
            && first.parse::<u64>()? == offset
            && last.parse::<u64>()? == size - 1
            && total.is_none_or(|v| v == size)
            && len.is_none_or(|v| v == size - offset),
        "Server sent an inconsistent range; restart the file"
    );
    Ok(size)
}

fn get(client: &Client, job: &Job, request: Option<(&str, u64)>) -> Result<Response> {
    let mut request_builder = client
        .get(parse_link(&job.link)?)
        .header(ACCEPT_ENCODING, "identity");
    if let Some((tag, offset)) = request {
        request_builder = request_builder
            .header(RANGE, format!("bytes={offset}-"))
            .header(IF_RANGE, tag);
    }
    let response = request_builder.send().map_err(|e| e.without_url())?;
    ensure!(
        response
            .headers()
            .get(CONTENT_ENCODING)
            .is_none_or(|s| s == "identity"),
        "Server did not send uncompressed bytes"
    );
    Ok(response)
}

fn response(
    client: &Client,
    job: &Job,
    meta: &Checkpoint,
    offset: u64,
) -> Result<(Response, u64, Option<u64>)> {
    let request = meta
        .validator
        .as_deref()
        .filter(|_| offset > 0 && meta.total.is_none_or(|n| n > offset))
        .map(|s| (s, offset));
    let mut res = get(client, job, request)?;
    if request.is_some() {
        if res.status() == StatusCode::PARTIAL_CONTENT
            && validator(&res) == meta.validator
            && key(res.url().as_str()) == meta.resolved
        {
            let range = res
                .headers()
                .get(CONTENT_RANGE)
                .context("Missing resume range")?
                .to_str()?;
            let total = content_range(range, offset, res.content_length(), meta.total)?;
            return Ok((res, offset, Some(total)));
        }
        if matches!(
            res.status(),
            StatusCode::PARTIAL_CONTENT
                | StatusCode::RANGE_NOT_SATISFIABLE
                | StatusCode::PRECONDITION_FAILED
        ) {
            res = get(client, job, None)?;
        }
    }
    ensure!(
        res.status() == StatusCode::OK && !res.headers().contains_key(CONTENT_RANGE),
        "Expected a complete file; server returned {}",
        res.status()
    );
    let total = res.content_length();
    Ok((res, 0, total))
}

fn ordinary(path: &Path) -> Result<()> {
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "The partial file was replaced"
    );
    Ok(())
}

fn partial(job: &Job) -> Result<(File, Checkpoint)> {
    let part = job.part();
    let note = job.note();
    let source = key(&job.link);
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    if part.try_exists()? {
        ordinary(&part)?;
        ordinary(&note)?;
        ensure!(
            note.metadata()?.len() <= 65536,
            "Unexpected partial metadata"
        );
        let checkpoint: Checkpoint = serde_json::from_slice(&fs::read(note)?)?;
        ensure!(
            checkpoint.source == source,
            "Partial data belongs to a different link"
        );
        return Ok((options.open(&part)?, checkpoint));
    }
    let checkpoint = Checkpoint {
        source,
        resolved: String::new(),
        validator: None,
        total: None,
    };
    ensure!(
        !note.try_exists()?,
        "Missing partial file. Use Restart to clear the old progress."
    );
    let handle = options.create_new(true).open(part)?;
    let mut output = File::create_new(note)?;
    serde_json::to_writer(&mut output, &checkpoint)?;
    output.sync_all()?;
    Ok((handle, checkpoint))
}

fn mark_download(path: &Path) -> Result<()> {
    let mut zone = OsString::from(path);
    zone.push(":Zone.Identifier");
    fs::write(zone, b"[ZoneTransfer]\r\nZoneId=3\r\n")
        .context("Cannot attach the Windows Internet zone. Choose a local NTFS destination.")
}

pub fn transfer(
    job: &Job,
    limit: u32,
    stop: &AtomicBool,
    mut post: impl FnMut(Progress),
) -> Result<Option<(String, u64)>> {
    ensure!(
        !job.target.try_exists()?,
        "Destination already exists. Choose another name."
    );
    let client = Client::builder()
        .user_agent(concat!("RustyFetch/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .referer(false)
        .redirect(Policy::custom(|a| {
            if a.previous().len() >= 8
                || parse_link(a.url().as_str()).is_err()
                || a.previous()
                    .last()
                    .is_some_and(|u| u.scheme() == "https" && a.url().scheme() == "http")
            {
                a.error("Unsafe redirect or too many redirects")
            } else {
                a.follow()
            }
        }))
        .build()?;
    let (mut file, previous) = partial(job)?;
    let size = file.metadata()?.len();
    post(Progress {
        phase: "Connecting",
        bytes: size,
        total: previous.total,
        ..Default::default()
    });
    let (mut response, start, total) = response(&client, job, &previous, size)?;
    if stop.load(Ordering::Relaxed) {
        return Ok(None);
    }
    if start == 0 {
        file.set_len(0)?;
    }
    let checkpoint = Checkpoint {
        source: previous.source,
        resolved: key(response.url().as_str()),
        validator: validator(&response),
        total,
    };
    let mut side = tempfile::NamedTempFile::new_in(job.target.parent().unwrap())?;
    serde_json::to_writer(&mut side, &checkpoint)?;
    side.as_file().sync_all()?;
    side.persist(job.note())?;
    let mut bytes = start;
    let mut hash = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    if start > 0 {
        post(Progress {
            phase: "Reading saved part",
            bytes,
            total,
            speed: 0,
        });
        file.rewind()?;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
    }
    let clock = Instant::now();
    let mut last = None::<Instant>;
    let max_chunk = if limit == 0 {
        buf.len()
    } else {
        buf.len().min(limit as usize * 128)
    };
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = response
            .read(&mut buf[..max_chunk])
            .context("Connection interrupted")?;
        if n == 0 {
            break;
        }
        bytes = bytes.checked_add(n as u64).context("Download too large")?;
        ensure!(
            total.is_none_or(|size| bytes <= size),
            "Server exceeded the declared size"
        );
        file.write_all(&buf[..n])?;
        hash.update(&buf[..n]);
        if limit != 0 {
            let due = Duration::from_secs_f64((bytes - start) as f64 / (limit as f64 * 1024.));
            while let Some(wait) = due.checked_sub(clock.elapsed()) {
                if stop.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                thread::sleep(wait.min(Duration::from_millis(50)));
            }
        }
        if last.is_none_or(|last| last.elapsed() >= Duration::from_millis(150)) {
            last = Some(Instant::now());
            let speed = ((bytes - start) as f64 / clock.elapsed().as_secs_f64().max(0.01)) as u64;
            post(Progress {
                phase: if start == 0 {
                    "Downloading"
                } else {
                    "Resuming"
                },
                bytes,
                total,
                speed,
            });
        }
    }
    ensure!(
        total.is_none_or(|v| v == bytes),
        "Incomplete response. Resume to try again."
    );
    if stop.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let actual = format!("{:x}", hash.finalize());
    if !job.expected.is_empty() && job.expected != actual {
        bail!("SHA-256 mismatch. File withheld. Received {actual}")
    }
    file.sync_all()?;
    drop(file);
    mark_download(&job.part())?;
    let mut path = tempfile::TempPath::try_from_path(job.part())?;
    path.disable_cleanup(true);
    path.persist_noclobber(&job.target)
        .context("Cannot publish this download. Check the destination and file name.")?;
    let _ = fs::remove_file(job.note());
    Ok(Some((actual, bytes)))
}
