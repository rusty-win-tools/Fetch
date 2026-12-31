use super::{local, validate_folder};
use anyhow::{Context, Result, bail, ensure};
use rusty_fetch_engine::model::{MAX_LINKS, parse_link};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::Read,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

const LIST_LIMIT: u64 = 1024 * 1024;
const DRAFT_LIMIT: usize = MAX_LINKS * (8192 + 2);

fn read_list(path: &Path) -> Result<String> {
    local(path)?;
    let shortcut = match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("url") => true,
        Some(ext) if ext.eq_ignore_ascii_case("txt") => false,
        _ => bail!("Choose UTF-8 .txt lists or .url shortcuts."),
    };
    validate_folder(path.parent().context("Missing list folder.")?)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .context("Choose a local file, not a folder or redirect.")?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Choose a local file, not a redirect."
    );
    ensure!(meta.len() <= LIST_LIMIT, "Each list is limited to 1 MiB.");
    let mut data = String::new();
    file.take(LIST_LIMIT + 1)
        .read_to_string(&mut data)
        .context("Choose a UTF-8 list or shortcut.")?;
    ensure!(data.len() as u64 <= LIST_LIMIT, "List exceeds 1 MiB.");
    let text = data.trim_start_matches('\u{feff}').trim();
    if !shortcut {
        return Ok(text.to_owned());
    }
    // A selected classic Fetch inbox file holds just one URL; Windows shortcuts use URL=.
    if text.lines().count() == 1 && parse_link(text).is_ok() {
        return Ok(text.to_owned());
    }
    let mut lines = text.lines().filter_map(|line| {
        line.split_once('=')
            .filter(|(key, _)| key.trim().eq_ignore_ascii_case("url"))
            .map(|(_, value)| value.trim())
    });
    let link = lines.next().context("Shortcut has no URL.")?;
    ensure!(lines.next().is_none(), "Shortcut contains multiple URLs.");
    parse_link(link)?;
    Ok(link.to_owned())
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split(['\r', '\n'])
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
}

pub fn review(request: &Value) -> Result<Value> {
    let current = request["existing"].as_str().unwrap_or_default();
    ensure!(
        current.len() <= DRAFT_LIMIT,
        "The current draft is too large."
    );
    let mut seen = HashSet::new();
    let mut count = 0;
    for link in lines(current) {
        count += 1;
        ensure!(
            count < MAX_LINKS,
            "The current draft already has 500 links."
        );
        let link = parse_link(link).context("Finish editing the current draft first.")?;
        ensure!(
            link.as_str().len() <= 8192 && seen.insert(link),
            "The current draft contains a repeated or oversized address."
        );
    }
    let mut links = Vec::new();
    let mut origins = Vec::new();
    let mut insecure = 0;
    let mut append = |text: &str| -> Result<()> {
        ensure!(text.len() <= DRAFT_LIMIT, "Choose up to 500 links.");
        let before = links.len();
        for raw in lines(text) {
            ensure!(
                count + links.len() < MAX_LINKS,
                "Up to 500 links including the current draft."
            );
            let link = parse_link(raw)?;
            ensure!(link.as_str().len() <= 8192, "This address is too long.");
            ensure!(
                seen.insert(link.clone()),
                "A link is repeated or already in the draft."
            );
            insecure += usize::from(link.scheme() == "http");
            let origin = link.origin().ascii_serialization();
            if !origins.contains(&origin) {
                origins.push(origin);
            }
            links.push(link.to_string());
        }
        ensure!(links.len() > before, "No HTTP or HTTPS links were found.");
        Ok(())
    };
    if request["op"] == "import" {
        let paths: Vec<PathBuf> = serde_json::from_value(request["paths"].clone())?;
        ensure!((1..=64).contains(&paths.len()), "Choose 1–64 link lists.");
        for (index, path) in paths.iter().enumerate() {
            read_list(path)
                .and_then(|text| append(&text))
                .with_context(|| format!("File {}", index + 1))?;
        }
    } else {
        append(
            request["links"]
                .as_str()
                .context("Paste one or more links.")?,
        )?;
    }
    let links_text = links.join("\r\n");
    ensure!(
        current.len() + links_text.len() + 2 <= DRAFT_LIMIT,
        "The combined draft is too large."
    );
    Ok(json!({
        "links":links_text, "count":links.len(), "existing":count,
        "origins":origins, "insecure":insecure
    }))
}
