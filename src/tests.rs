use super::*;
use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    net::{Shutdown, TcpListener},
    sync::mpsc,
};

#[test]
fn batches_are_atomic_and_never_take_existing_names() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("hello world.txt"), "original").unwrap();
    let mut q = Queue::new(dir.path().into());
    assert!(q.add("https://a.org/file\nfile:///bad", "", "", 0).is_err());
    assert!(q.jobs.is_empty());
    assert!(q.add("https://a.org/file", "../parent", "", 0).is_err());
    assert!(q.add("https://a.org/file", "con.txt", "", 0).is_err());
    assert!(
        q.add("https://name:login@example.org/a", "", "", 0)
            .is_err()
    );
    q.add(
        "https://a.org/hello%20world.txt\nhttps://b.org/hello%20world.txt\nhttps://a.org/aux.exe",
        "",
        "",
        100,
    )
    .unwrap();
    assert_eq!(q.jobs[0].name(), "hello world (1).txt");
    assert_eq!(q.jobs[1].name(), "hello world (2).txt");
    assert_eq!(q.jobs[2].name(), "download.bin");
    assert!(q.ready(99, |_| false).is_none());
    q.jobs[0].state = State::Paused;
    let file = dir.path().join("queue.json");
    fs::write(&file, serde_json::to_vec(&q).unwrap()).unwrap();
    let mut q = Queue::load(&file, dir.path().into()).unwrap();
    assert_eq!(
        q.ready(101, |id| id == q.jobs[1].id).unwrap().id,
        q.jobs[2].id
    );
    q.paused = true;
    assert!(q.ready(200, |_| false).is_none());
}

fn serve(replies: Vec<&'static str>) -> (String, JoinHandle<Vec<String>>, mpsc::Sender<()>) {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/part.txt", socket.local_addr().unwrap());
    let (received, checkpoint) = mpsc::channel();
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let (mut stream, _) = socket.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut headers = String::new();
            let mut reader = BufReader::new(&stream);
            while !headers.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut headers).unwrap() > 0);
            }
            requests.push(headers.to_ascii_lowercase());
            stream.write_all(reply.as_bytes()).unwrap();
            if reply == HALF {
                // An immediate EOF may be reported by the HTTP stack before it delivers the body.
                checkpoint.recv_timeout(Duration::from_secs(10)).unwrap();
                stream.shutdown(Shutdown::Write).unwrap();
            }
            // For a complete Content-Length body, let the client close first.
            let _ = io::copy(&mut &stream, &mut io::sink());
        }
        requests
    });
    (url, server, received)
}

const HALF: &str =
    "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nETag: \"first\"\r\nConnection: close\r\n\r\nabc";
const FULL: &str =
    "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nETag: \"second\"\r\nConnection: close\r\n\r\nxyz123";

#[test]
fn partial_resumes_only_with_matching_validator_and_range() {
    for (second, want) in [
        (
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nContent-Length: 3\r\nETag: \"first\"\r\nConnection: close\r\n\r\ndef",
            "abcdef",
        ),
        (FULL, "xyz123"),
        (
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1-3/6\r\nContent-Length: 3\r\nETag: \"first\"\r\nConnection: close\r\n\r\nbcd",
            "",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut q = Queue::new(dir.path().into());
        let (url, s, received) = serve(vec![HALF, second]);
        q.add(&url, "", "", 0).unwrap();
        let job = &q.jobs[0];
        let stop = AtomicBool::new(false);
        let first = transfer::transfer(job, 0, &stop, |p| {
            if p.bytes == 3 {
                received.send(()).unwrap();
            }
        });
        let failure = first.unwrap_err();
        assert!(failure.to_string().contains("interrupted"), "{failure:#}");
        assert!(!job.target.exists());
        assert_eq!(fs::read(job.part()).unwrap(), b"abc");
        let result = transfer::transfer(job, 0, &stop, |_| {});
        let requests = s.join().unwrap();
        assert!(
            requests[1].contains("range: bytes=3-") && requests[1].contains("if-range: \"first\"")
        );
        if want.is_empty() {
            let failure = result.unwrap_err();
            assert!(
                failure.to_string().contains("inconsistent range"),
                "{failure:#}"
            );
            assert!(!job.target.exists());
        } else {
            assert_eq!(result.unwrap().unwrap().1, 6);
            assert_eq!(fs::read_to_string(&job.target).unwrap(), want);
            assert!(!job.part().exists() && !job.note().exists());
        }
    }
}

#[test]
fn failed_checksum_and_late_collisions_keep_target_safe() {
    let dir = tempfile::tempdir().unwrap();
    let mut q = Queue::new(dir.path().into());
    let (url, s, _) = serve(vec![FULL, FULL]);
    q.add(&url, "", &"0".repeat(64), 0).unwrap();
    let job = &mut q.jobs[0];
    let stop = AtomicBool::new(false);
    let failure = transfer::transfer(job, 0, &stop, |_| {}).unwrap_err();
    assert!(
        failure.to_string().contains("SHA-256 mismatch"),
        "{failure:#}"
    );
    assert!(!job.target.exists());
    job.clear_partial().unwrap();
    job.expected.clear();
    let result = transfer::transfer(job, 0, &stop, |p| {
        if p.bytes == 6 {
            fs::write(&job.target, b"existing").unwrap()
        }
    });
    let failure = result.unwrap_err();
    assert!(
        failure.to_string().contains("Cannot publish"),
        "{failure:#}"
    );
    assert_eq!(fs::read(&job.target).unwrap(), b"existing");
    assert_eq!(fs::read(job.part()).unwrap(), b"xyz123");
    s.join().unwrap();
}
