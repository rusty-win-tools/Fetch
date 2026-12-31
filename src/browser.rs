use crate::model::parse_link;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use windows_registry::CURRENT_USER;

const NAME: &str = "com.rusty.fetch";
pub const BROWSERS: [&str; 2] = ["Microsoft Edge", "Google Chrome"];
const ROOTS: [&str; 2] = [
    r"Software\Microsoft\Edge\NativeMessagingHosts",
    r"Software\Google\Chrome\NativeMessagingHosts",
];

pub fn export(dir: &Path) -> Result<PathBuf> {
    let extension = dir.join("browser-extension");
    fs::create_dir_all(&extension)?;
    for (file, data) in [
        ("manifest.json", include_str!("..\\browser\\manifest.json")),
        ("worker.js", include_str!("..\\browser\\worker.js")),
    ] {
        pulse_ui::save(&extension.join(file), data)?;
    }
    Ok(extension)
}

fn manifest(dir: &Path, browser: usize) -> PathBuf {
    dir.join(format!("browser-{browser}.json"))
}

fn origin(id: &str) -> Result<String> {
    ensure!(
        id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b)),
        "Use the 32-letter ID shown on the browser's extensions page."
    );
    Ok(format!("chrome-extension://{id}/"))
}
fn registration(browser: usize) -> String {
    format!("{}\\{NAME}", ROOTS[browser])
}

pub fn installed(dir: &Path, browser: usize) -> Option<String> {
    let file = manifest(dir, browser);
    let installed = CURRENT_USER
        .open(registration(browser))
        .ok()?
        .get_string("")
        .ok()?;
    if Path::new(&installed) != file {
        return None;
    }
    let config: Value = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
    if Path::new(config["path"].as_str()?) != std::env::current_exe().ok()? {
        return None;
    }
    let id = config["allowed_origins"][0]
        .as_str()?
        .strip_prefix("chrome-extension://")?
        .strip_suffix('/')?;
    origin(id).ok()?;
    Some(id.into())
}

pub fn set(dir: &Path, browser: usize, id: Option<&str>) -> Result<()> {
    let file = manifest(dir, browser);
    let path = file.to_str().context("Use a Unicode installation path")?;
    let key = registration(browser);
    if let Ok(k) = CURRENT_USER.open(&key)
        && let Ok(existing) = k.get_string("")
    {
        ensure!(
            existing == path,
            "A different native host is registered. Remove it in its original copy."
        );
    }
    if let Some(id) = id {
        let data = json!({"name":NAME,"description":"Review links in Rusty Fetch","path":std::env::current_exe()?,"type":"stdio","allowed_origins":[origin(id)?]});
        pulse_ui::save(&file, serde_json::to_vec_pretty(&data)?)?;
        CURRENT_USER.create(key)?.set_string("", path)?;
        ensure!(
            installed(dir, browser).as_deref() == Some(id),
            "Browser registration could not be verified"
        );
    } else {
        ensure!(file.is_file(), "No host registration found");
        let host = CURRENT_USER.options().read().write().open(key)?;
        ensure!(host.get_string("")? == path, "Different native host");
        host.remove_value("")?;
        fs::remove_file(file)?;
    }
    Ok(())
}

fn message(mut input: impl Read) -> Result<String> {
    let mut prefix = [0; 4];
    input.read_exact(&mut prefix)?;
    let n = u32::from_le_bytes(prefix) as usize;
    ensure!((1..=16384).contains(&n), "Invalid message size");
    let mut data = vec![0; n];
    input.read_exact(&mut data)?;
    let msg: Value = serde_json::from_slice(&data)?;
    Ok(parse_link(msg["url"].as_str().context("Expected a link")?)?.into())
}

fn enqueue(sender: &str) -> Result<()> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("Local profile not found")?)
        .join("Rusty")
        .join("Fetch");
    ensure!(
        (0..2)
            .filter_map(|b| installed(&dir, b))
            .any(|id| origin(&id).ok().as_deref() == Some(sender)),
        "Unregistered browser extension"
    );
    let link = message(std::io::stdin().lock())?;
    let inbox = dir.join("inbox");
    fs::create_dir_all(&inbox)?;
    ensure!(fs::read_dir(&inbox)?.take(500).count() < 500, "Inbox full");
    let mut msg = tempfile::NamedTempFile::new_in(&inbox)?;
    msg.write_all(link.as_bytes())?;
    let path = msg.path().with_added_extension("url");
    msg.persist_noclobber(path)?;
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("session.lock"))?;
    if lock.try_lock().is_ok() {
        drop(lock);
        Command::new(std::env::current_exe()?)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
    }
    Ok(())
}

pub fn handle() -> bool {
    let Some(sender) = std::env::args_os()
        .nth(1)
        .and_then(|s| s.into_string().ok())
    else {
        return false;
    };
    if !sender.starts_with("chrome-extension://") {
        return false;
    }
    let data = json!({"ok":enqueue(&sender).is_ok()}).to_string();
    let mut out = std::io::stdout().lock();
    let _ = out
        .write_all(&(data.len() as u32).to_le_bytes())
        .and_then(|_| out.write_all(data.as_bytes()))
        .and_then(|_| out.flush());
    true
}

pub fn receive(dir: &Path) -> Result<Vec<String>> {
    let inbox = dir.join("inbox");
    let mut links = Vec::new();
    if !inbox.try_exists()? {
        return Ok(links);
    }
    for item in fs::read_dir(inbox)?.take(500) {
        let file = item?;
        if file.file_type()?.is_file()
            && file.path().extension().is_some_and(|e| e == "url")
            && file.metadata()?.len() <= 8192
        {
            let link = fs::read_to_string(file.path())?;
            if let Ok(url) = parse_link(&link) {
                links.push(url.to_string())
            }
            fs::remove_file(file.path())?;
        }
    }
    Ok(links)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_frames_are_bounded_and_checked() {
        let frame = |s: &str| [&(s.len() as u32).to_le_bytes()[..], s.as_bytes()].concat();
        assert_eq!(
            message(&frame(r#"{"url":"https://example.org/a?b=c#d"}"#)[..]).unwrap(),
            "https://example.org/a?b=c"
        );
        assert!(message(&frame(r#"{"url":"file:///etc/passwd"}"#)[..]).is_err());
        assert!(message(&u32::MAX.to_le_bytes()[..]).is_err());
        assert!(origin(&"z".repeat(32)).is_err());
        assert!(origin(&"b".repeat(32)).is_ok());
    }
}
